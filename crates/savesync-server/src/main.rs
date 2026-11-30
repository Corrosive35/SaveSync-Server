use std::process::ExitCode;

use std::path::PathBuf;

use savesync_server::config::Config;
use savesync_server::db::Db;
use savesync_server::{archive, auth, healthcheck, server};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
Usage : savesync-server [commande]

Commandes :
  (aucune)                  démarre le serveur
  healthcheck               vérifie que le serveur local répond (code de sortie 0)
  reset-admin-key           crée une nouvelle clé d'administration et ferme les sessions ouvertes
  export <fichier.zip>      écrit une archive complète (versions et fichiers), pour changer de serveur
  import <fichier.zip>      reprend une archive complète dans un serveur vide (empreintes vérifiées)
  version                   affiche la version

Réglages : variables d'environnement SAVESYNC_* (voir le README).";

fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "" | "serve" => {}
        "version" | "--version" | "-V" => {
            println!("savesync-server {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        "healthcheck" | "reset-admin-key" | "export" | "import" => {}
        other => {
            eprintln!("commande inconnue : {other}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    let filter = EnvFilter::try_from_env("SAVESYNC_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    // Pas de couleurs ANSI hors terminal : le journal du conteneur (Unraid, `docker logs`) reste lisible.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(ansi)
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("configuration : {e}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("démarrage impossible : {e}");
            return ExitCode::FAILURE;
        }
    };
    match command.as_str() {
        "healthcheck" => match runtime.block_on(healthcheck::check(healthcheck::target(config.bind))) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "reset-admin-key" => reset_admin_key(&config),
        "export" | "import" => {
            let Some(path) = std::env::args().nth(2).map(PathBuf::from) else {
                eprintln!("fichier attendu : savesync-server {command} <fichier.zip>");
                return ExitCode::from(2);
            };
            if command == "export" {
                export(&config, &path)
            } else {
                import(&config, &path)
            }
        }
        _ => runtime.block_on(serve(config)),
    }
}

fn reset_admin_key(config: &Config) -> ExitCode {
    let result = Db::open(&config.db_path).map_err(|e| e.to_string()).and_then(|db| {
        db.call_blocking(|conn| auth::reset_admin_key(conn))
            .map_err(|e| e.to_string())
    });
    match result {
        Ok(key) => {
            println!("Nouvelle clé d'administration : {key}");
            if config.admin_key.is_some() {
                println!("Attention : SAVESYNC_ADMIN_KEY est définie et reprendra le dessus au prochain démarrage.");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn export(config: &Config, path: &std::path::Path) -> ExitCode {
    match archive::export_to_file(config, path) {
        Ok(index) => {
            let versions: usize = index.games.iter().map(|g| g.snapshots.len()).sum();
            println!(
                "Archive écrite : {} ({} jeu(x), {versions} version(s), {} fichier(s)).",
                path.display(),
                index.games.len(),
                index.blobs.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("export impossible : {e}");
            ExitCode::FAILURE
        }
    }
}

fn import(config: &Config, path: &std::path::Path) -> ExitCode {
    match archive::import(config, path) {
        Ok(report) => {
            println!(
                "Import terminé : {} jeu(x), {} version(s), {} fichier(s) vérifié(s).",
                report.games, report.snapshots, report.blobs
            );
            if !report.skipped.is_empty() {
                println!(
                    "Versions incomplètes sur le serveur d'origine, non reprises : {}",
                    report.skipped.join(", ")
                );
            }
            println!("Les appareils devront être reliés à nouveau à ce serveur.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("import impossible : {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(config: Config) -> ExitCode {
    let running = match server::start(config).await {
        Ok(running) => running,
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    wait_for_stop_signal().await;
    tracing::info!("arrêt demandé");
    match running.shutdown().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("arrêt : {e}");
            ExitCode::FAILURE
        }
    }
}

async fn wait_for_stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
