use std::fs;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::serve::Listener;
use hyper::body::Incoming;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use savesync_core::api::ServerInfo;
use savesync_core::ids::ServerId;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tower::Service;

use crate::api;
use crate::auth;
use crate::blobs::BlobStore;
use crate::config::Config;
use crate::db::{self, Db, DbError, meta_keys};
use crate::maintenance;
use crate::mdns::{self, Announcer};
use crate::mounts::{self, MountCheck};
use crate::state::AppState;
use crate::tls::{self, ClientAddr, TlsError, TlsListener};

#[derive(Debug, Error)]
pub enum StartError {
    #[error("{0}")]
    Volume(String),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Tls(#[from] TlsError),
    #[error("{context} : {source}")]
    Io { context: String, source: io::Error },
}

fn io_error(context: impl Into<String>) -> impl FnOnce(io::Error) -> StartError {
    let context = context.into();
    move |source| StartError::Io { context, source }
}

pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub info: ServerInfo,
    pub state: AppState,
    shutdown: watch::Sender<bool>,
    serve: JoinHandle<io::Result<()>>,
    maintenance: JoinHandle<()>,
    announcer: Option<Announcer>,
}

impl RunningServer {
    pub async fn shutdown(self) -> io::Result<()> {
        self.state.events.close();
        let _ = self.shutdown.send(true);
        let served = self.serve.await.map_err(io::Error::other)?;
        let _ = self.maintenance.await;
        if let Some(announcer) = self.announcer {
            let _ = tokio::task::spawn_blocking(move || announcer.stop()).await;
        }
        tracing::info!("serveur arrêté");
        served
    }
}

/// `axum::serve` ne règle aucun délai de lecture des en-têtes : un client lent garderait sa connexion indéfiniment.
async fn serve(
    mut listener: TlsListener,
    app: Router,
    header_read_timeout: Duration,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut http1 = http1::Builder::new();
    http1.timer(TokioTimer::new()).header_read_timeout(header_read_timeout);
    let http2 = http2::Builder::new(TokioExecutor::new());
    let graceful = GracefulShutdown::new();
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = stop.changed() => break,
        };
        let wants_h2 = stream.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
        let router = app.clone();
        let service = service_fn(move |mut request: Request<Incoming>| {
            request.extensions_mut().insert(ConnectInfo(ClientAddr(peer)));
            router.clone().call(request)
        });
        let io = TokioIo::new(stream);
        if wants_h2 {
            let connection = graceful.watch(http2.serve_connection(io, service));
            tokio::spawn(connection);
        } else {
            let connection = graceful.watch(http1.serve_connection(io, service));
            tokio::spawn(connection);
        }
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
}

fn check_volumes(config: &Config) -> Result<(), StartError> {
    let advice = "Montez un dossier de l'hôte à cet endroit (template Unraid, `-v` de docker run), ou définissez \
                  SAVESYNC_ALLOW_UNMOUNTED=1 pour un essai sans conteneur.";
    let db_dir = config.db_path.parent().map(ToOwned::to_owned).unwrap_or_default();
    let mut dirs = vec![(config.data_dir.clone(), "données")];
    if config.db_outside_data() {
        dirs.push((db_dir.clone(), "base"));
    }
    for (dir, label) in dirs {
        if !dir.is_dir() {
            if config.allow_unmounted {
                fs::create_dir_all(&dir).map_err(io_error(format!("création de {}", dir.display())))?;
            } else {
                return Err(StartError::Volume(format!(
                    "dossier des {label} {} absent. {advice}",
                    dir.display()
                )));
            }
        }
        match mounts::check(&dir) {
            MountCheck::MountPoint(_) => {}
            MountCheck::NotAMountPoint(_) if config.allow_unmounted => {
                tracing::warn!(
                    "{} n'est pas un volume monté (accepté : SAVESYNC_ALLOW_UNMOUNTED)",
                    dir.display()
                );
            }
            MountCheck::NotAMountPoint(_) => {
                return Err(StartError::Volume(format!(
                    "{} (dossier des {label}) n'est pas un volume monté : les sauvegardes seraient perdues à la \
                     mise à jour du conteneur. {advice}",
                    dir.display()
                )));
            }
            MountCheck::Unknown => {
                tracing::debug!("points de montage illisibles : contrôle de {} sauté", dir.display())
            }
        }
    }
    if let Ok(text) = fs::read_to_string("/proc/self/mountinfo")
        && let Ok(canonical) = db_dir.canonicalize()
        && let Some(mount) = mounts::mount_for(&mounts::parse_mountinfo(&text), &canonical)
        && mount.is_fuse()
    {
        tracing::warn!(
            "la base ({}) est sur un système de fichiers FUSE ({}) : sous Unraid, rangez-la sur le cache \
             (/mnt/cache/appdata/…) via SAVESYNC_DB_PATH, pas sous /mnt/user",
            config.db_path.display(),
            mount.fs_type
        );
    }
    Ok(())
}

pub async fn start(config: Config) -> Result<RunningServer, StartError> {
    check_volumes(&config)?;
    let blobs = BlobStore::open(config.blobs_dir(), config.tmp_dir(), config.zstd_level)
        .map_err(io_error(format!("dossier des blobs {}", config.blobs_dir().display())))?;
    let cleaned = blobs.cleanup_tmp().map_err(io_error("nettoyage de tmp/"))?;
    if cleaned > 0 {
        tracing::info!("{cleaned} fichier(s) temporaire(s) d'un envoi interrompu supprimé(s)");
    }
    let db = {
        let path = config.db_path.clone();
        tokio::task::spawn_blocking(move || Db::open(&path))
            .await
            .map_err(|e| io_error("ouverture de la base")(io::Error::other(e)))??
    };
    let initial_keep_last = config.default_keep_last;
    let imposed_key = config.admin_key.clone();
    let (server_id, admin_key) = db
        .call_blocking(|conn| -> rusqlite::Result<_> {
            let server_id = match db::get_meta(conn, meta_keys::SERVER_ID)?.and_then(|id| id.parse().ok()) {
                Some(id) => id,
                None => {
                    let id = ServerId::generate();
                    db::set_meta(conn, meta_keys::SERVER_ID, &id.to_string())?;
                    id
                }
            };
            if db::get_meta(conn, meta_keys::DEFAULT_KEEP_LAST)?.is_none() {
                db::set_meta(conn, meta_keys::DEFAULT_KEEP_LAST, &initial_keep_last.to_string())?;
            }
            let shown = auth::ensure_admin_key(conn, imposed_key.as_deref())?;
            Ok((server_id, shown))
        })
        .map_err(|source| {
            StartError::Db(DbError::Sqlite {
                path: config.db_path.clone(),
                source,
            })
        })?;

    let provided = config.tls_cert.as_deref().zip(config.tls_key.as_deref());
    let identity = tls::load_or_create(&config.tls_dir(), provided, &config.server_name, &server_id.to_string())?;
    if identity.generated {
        tracing::info!("certificat TLS auto-signé créé dans {}", config.tls_dir().display());
    }
    let tls_config = tls::server_config(&identity)?;

    let tcp = TcpListener::bind(config.bind)
        .await
        .map_err(io_error(format!("écoute sur {}", config.bind)))?;
    let local_addr = tcp.local_addr().map_err(io_error("adresse d'écoute"))?;
    let listener = TlsListener::new(tcp, tls_config).map_err(io_error("écoute TLS"))?;

    let mdns_enabled = config.mdns;
    let advertise = config.advertise.clone();
    let state = AppState::new(config, db, blobs, server_id, identity.fingerprint);
    let info = state.server_info();
    let app = api::router(state.clone());
    let (shutdown, shutdown_signal) = watch::channel(false);
    let serve = tokio::spawn(serve(
        listener,
        app,
        state.config.header_read_timeout,
        shutdown_signal.clone(),
    ));
    let maintenance = tokio::spawn(maintenance::run(state.clone(), shutdown_signal));
    let announcer = if mdns_enabled {
        let info = info.clone();
        let port = local_addr.port();
        tokio::task::spawn_blocking(move || mdns::announce(&info, port, advertise.as_ref()))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    tracing::info!(
        "SaveSync-Server {} « {} » prêt sur https://{local_addr} (empreinte du certificat {})",
        info.server_version,
        info.name,
        info.tls_fingerprint
    );
    if let Some(key) = admin_key {
        tracing::warn!(
            "Clé d'administration de l'interface web : {key}  (réaffichée à chaque démarrage jusqu'à la première \
             connexion ; « savesync-server reset-admin-key » en crée une nouvelle)"
        );
    }
    Ok(RunningServer {
        local_addr,
        info,
        state,
        shutdown,
        serve,
        maintenance,
        announcer,
    })
}
