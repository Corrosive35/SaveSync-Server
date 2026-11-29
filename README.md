# SaveSync-Server

**Français** · [English](README.en.md)

Serveur auto-hébergé de **SaveSync**. Il reçoit les sauvegardes de jeux envoyées par l'app
[SaveSync](https://github.com/Corrosive35/SaveSync), en garde les versions et les restitue sur une nouvelle
installation. Il fonctionne dans un conteneur Docker (amd64 et arm64), avec Unraid comme cible principale.

> **État : version 0.1 en développement.** Le serveur est fonctionnel et testé, mais l'image Docker n'est pas encore
> publiée sur un registre : en attendant, construisez-la vous-même (voir [Construire l'image](#construire-limage)).
> L'app SaveSync, elle, ne sait pas encore se relier au serveur ni lui envoyer de sauvegardes.

## Fonctionnalités

- **Stockage sans doublons** : chaque fichier est rangé une seule fois, quel que soit le nombre de versions ou
  d'appareils qui l'envoient.
- **Versions complètes et immuables** pour chaque jeu, numérotées par le serveur. Si deux appareils envoient des parties
  différentes, aucune n'est perdue : le jeu est marqué « À vérifier ».
- **Découverte automatique** : le serveur s'annonce sur le réseau local, l'app le trouve sans saisir d'adresse.
- **Appairage sécurisé** : chaque nouvel appareil affiche un code à 6 chiffres, à comparer puis autoriser dans
  l'interface web. Le code est lié au certificat du serveur, ce qui déjoue un faux serveur sur le réseau.
- **HTTPS dès l'installation** : certificat auto-signé créé au premier démarrage (ou le vôtre).
- **Interface web** en français : état et espace utilisé, appareils, jeux et versions (épingler, télécharger en ZIP),
  nombre de versions à garder.
- **Garde-fous** contre la perte de données (voir plus bas).

## Installer avec Docker

### Unraid

1. Ajoutez le template `unraid/savesync-server.xml` (Docker > Add Container > Template, ou un dépôt de templates).
2. Laissez le réseau **host** (ou choisissez **Custom : br0** avec une adresse IP fixe) : c'est ce qui permet à l'app
   de trouver le serveur toute seule. En réseau bridge, il faudra saisir l'adresse dans l'app.
3. Renseignez deux dossiers :
   - **Sauvegardes** (`/data`) : un partage de l'array convient (`/mnt/user/savesync`) ;
   - **Base de données** (`/db`) : sur le cache, avec un chemin `/mnt/cache/appdata/savesync` (ou `/mnt/<pool>/…`),
     **jamais** `/mnt/user/…`, où SQLite est peu fiable.
4. Démarrez le conteneur, puis ouvrez son journal (« Logs ») pour lire la **clé d'administration**.

### Docker Compose

Copiez [`docker-compose.example.yml`](docker-compose.example.yml) en `docker-compose.yml`, adaptez les chemins des
volumes, puis :

```bash
docker compose up -d --build
docker compose logs savesync
```

Les dossiers montés doivent être accessibles en écriture par l'UID 99 / GID 100.

## Premier démarrage

1. Lisez la **clé d'administration** dans le journal du conteneur. Elle y est réaffichée à chaque démarrage tant que
   personne ne s'est connecté.
2. Ouvrez l'interface web : `https://<adresse du serveur>:7420/`. Le navigateur avertit que le certificat est
   auto-signé : c'est normal.
3. Connectez-vous avec la clé.
4. Pour relier un appareil, lancez SaveSync sur celui-ci : sa demande apparaît dans l'interface web avec un code.
   Vérifiez que c'est le même que sur l'appareil, puis cliquez sur **Autoriser**.

Clé perdue :

```bash
docker exec savesync /usr/local/bin/savesync-server reset-admin-key
```

## Garde-fous

- Le serveur **refuse de démarrer** si `/data` (et le dossier de la base, s'il est ailleurs) n'est pas un volume monté
  depuis l'hôte : sinon, tout serait perdu à la mise à jour du conteneur.
- Il refuse les nouveaux envois (HTTP 507) quand il reste moins de `SAVESYNC_MIN_FREE_MB` sur le disque des données.
- Une copie de la base est faite chaque jour, si elle a changé, dans `/data/backups`. Le disque des sauvegardes
  contient ainsi de quoi tout reconstruire si le cache est perdu.
- Rien n'est écrit sur le disque quand personne ne se sert du serveur : les disques peuvent se mettre en veille.

## Variables d'environnement

| Variable | Défaut | Rôle |
|---|---|---|
| `SAVESYNC_DATA_DIR` | `/data` | Sauvegardes (`blobs/`), certificat (`tls/`), copies de la base (`backups/`) |
| `SAVESYNC_DB_PATH` | `<données>/savesync.sqlite` | Fichier de la base SQLite (Unraid : `/db/savesync.sqlite`, sur le cache) |
| `SAVESYNC_PORT` | `7420` | Port HTTPS (API et interface web) |
| `SAVESYNC_BIND` | `0.0.0.0` | Adresse d'écoute |
| `SAVESYNC_SERVER_NAME` | nom de la machine | Nom affiché par l'app |
| `SAVESYNC_MDNS` | `true` | Annonce `_savesync._tcp` sur le réseau local |
| `SAVESYNC_ADVERTISE_URL` | — | Adresse annoncée à la place de celle détectée (ex. `https://192.168.1.20:7420`) |
| `SAVESYNC_ADMIN_KEY` | — | Impose la clé d'administration (12 caractères au moins) ; sinon, elle est créée et écrite dans le journal |
| `SAVESYNC_TLS_CERT`, `SAVESYNC_TLS_KEY` | — | Certificat et clé PEM à utiliser à la place du certificat auto-signé |
| `SAVESYNC_KEEP_LAST` | `20` | Versions gardées par jeu au premier démarrage (ensuite : réglage de l'interface web) |
| `SAVESYNC_MIN_FREE_MB` | `1024` | Espace libre minimal sur le disque des données |
| `SAVESYNC_MAX_FILE_MB` | `16384` | Taille maximale d'un fichier envoyé |
| `SAVESYNC_GC_INTERVAL_HOURS` | `24` | Intervalle du ménage et de la copie de la base |
| `SAVESYNC_GC_GRACE_HOURS` | `24` | Âge minimal d'un fichier inutilisé avant sa suppression |
| `SAVESYNC_ALLOW_UNMOUNTED` | `false` | Accepte des dossiers non montés (développement hors conteneur) |
| `SAVESYNC_LOG` | `info` | Niveau du journal : `warn`, `info` ou `debug` |

Commandes du binaire : `savesync-server [healthcheck | reset-admin-key | version]`.

## Construire l'image

```bash
docker buildx build --platform linux/amd64,linux/arm64 -t savesync-server .
```

Binaire statique (musl) dans une image vide, exécuté en `99:100`, avec un contrôle de santé intégré.

## Stockage

- Chaque fichier sauvegardé est rangé sous son empreinte SHA-256 (`/data/blobs/ab/cd/<sha256>`), compressé en zstd,
  et n'est jamais modifié : 100 versions d'une save qui change peu coûtent à peine plus qu'une seule.
- Écriture sûre : fichier temporaire, empreinte vérifiée pendant la réception, écriture forcée sur le disque, puis
  renommage. Une coupure ne laisse jamais de fichier abîmé visible ; les restes sont supprimés au démarrage suivant.
- La liste des fichiers de chaque version est elle aussi rangée dans `/data/blobs` : la base SQLite n'est qu'un
  index. Vérifier un fichier sans SaveSync : `zstd -dc <fichier> | sha256sum`.
- Rétention : les N dernières versions de chaque jeu (20 par défaut), plus la version actuelle et les versions
  épinglées, qui ne sont jamais supprimées.

## Développer

Le dépôt contient deux crates Rust :

| Crate | Rôle |
|---|---|
| `crates/savesync-core` | Format partagé avec l'app : clés de jeux, chemins portables, empreintes, versions, appairage, objets de l'API |
| `crates/savesync-server` | Le serveur (axum, SQLite, rustls, mDNS) et son interface web (`web/`) |

L'app utilise `savesync-core` par un chemin relatif : clonez les deux dépôts côte à côte.

```
projets/
├── SaveSync/
└── SaveSync-Server/
```

Rust stable récent :

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Lancer le serveur hors conteneur :

```bash
SAVESYNC_DATA_DIR=./data SAVESYNC_ALLOW_UNMOUNTED=1 cargo run -p savesync-server
```

Publier une version : poussez un tag `vX.Y.Z` égal à la version de `Cargo.toml`. L'image amd64 + arm64 est alors
construite et publiée sur `ghcr.io/corrosive35/savesync-server` (`X.Y.Z`, `X.Y` et `latest`).
