# SaveSync-Server

**Français** · [English](README.en.md)

Serveur auto-hébergé de **SaveSync**. Il reçoit les sauvegardes de jeux envoyées par l'app
[SaveSync](https://github.com/Corrosive35/SaveSync), en garde les versions et les restitue sur une nouvelle
installation. Il fonctionne dans un conteneur Docker (amd64 et arm64), avec Unraid comme cible principale.

> **État : version 0.1.0 publiée ; préversion de test 0.3.0-beta.1** (synchro entre appareils, emplacements de
> sauvegarde partagés, corbeille, interface web complète, registre Windows, invitations). Image :
> `ghcr.io/corrosive35/savesync-server` (amd64, arm64) : `latest` pour la version stable, `beta` ou `0.3.0-beta.1` pour
> la préversion, avec l'app [SaveSync](https://github.com/Corrosive35/SaveSync) de même version.
> Cette page décrit la branche principale, qui prépare la V1 : la corbeille, l'historique complet, les
> notifications, le contrôle d'intégrité et l'export ne sont pas encore dans l'image publiée.

## Fonctionnalités

- **Stockage sans doublons** : chaque fichier est rangé une seule fois, quel que soit le nombre de versions ou
  d'appareils qui l'envoient.
- **Versions complètes et immuables** pour chaque jeu, numérotées par le serveur. Si deux appareils envoient des parties
  différentes, aucune n'est perdue : le jeu est marqué « À vérifier ».
- **Découverte automatique** : le serveur s'annonce sur le réseau local, l'app le trouve sans saisir d'adresse.
- **Appairage sécurisé** : chaque nouvel appareil affiche un code à 6 chiffres, à comparer puis autoriser dans
  l'interface web. Le code est lié au certificat du serveur, ce qui déjoue un faux serveur sur le réseau.
- **Invitation** : « Inviter un appareil » dans l'interface web donne un code de 10 caractères, facile à taper à la
  manette, et un lien `savesync://` à coller ou à ouvrir. L'appareil est relié sans autre validation. L'invitation ne
  sert qu'une fois, expire au bout de 24 h et se révoque à tout moment ; le serveur n'en garde qu'une empreinte, limite
  les essais et note chaque usage dans le journal. Le code est lié au certificat : tapé chez un faux serveur, il ne lui
  sert à rien.
- **HTTPS dès l'installation** : certificat auto-signé créé au premier démarrage (ou le vôtre).
- **Rétention par paliers** : les 20 dernières versions de chaque jeu, plus une par jour sur 7 jours et une par
  semaine sur 8 semaines (réglable). La version actuelle, les versions épinglées et les deux parties d'un jeu
  « À vérifier » ne sont jamais supprimées. Les dix dernières mises de côté de chaque appareil (fichiers trouvés
  avant une restauration) sont gardées un an, quel que soit ce réglage.
- **Appareils en ajout seul** : un appareil relié envoie des versions, les épingle et les étiquette, mais ne peut rien
  supprimer. Seule l'interface web supprime, et tout passe d'abord par une **corbeille de 30 jours**, restaurable.
  Un rançongiciel sur un PC ne peut donc pas effacer l'historique.
- **Interface web** en français : état et espace utilisé, appareils, historique de chaque jeu, **différences entre deux
  versions** (fichiers ajoutés, modifiés, supprimés), téléchargement en ZIP, renommer un jeu, **fusionner** deux jeux
  (un jeu non-Steam vu sous deux noms), corbeille, journal des actions, réglages.
- **Emplacements partagés** : les dossiers de sauvegarde trouvés par un appareil sont mémorisés par jeu sur le serveur
  et proposés aux autres appareils, qui comparent ainsi les mêmes fichiers. Le serveur refuse les emplacements trop
  larges ou sensibles (fichiers cachés du dossier personnel, démarrage automatique, clés SSH, profils de navigateurs,
  programmes). La fiche du jeu les liste ; vous pouvez en retirer un. Quand vous retirez un appareil, les
  emplacements qu'il était seul à confirmer redeviennent « à confirmer ».
- **Événements en direct** (`/api/v1/events`) : l'interface web et les apps sont prévenues d'une nouvelle version ou
  d'un nouvel appareil sans interroger le serveur en boucle.
- **Notifications** par ntfy, Discord ou Gotify : deux parties différentes, disque presque plein, appareil muet depuis
  longtemps, fichier abîmé. Bouton « Envoyer un test ».
- **Contrôle d'intégrité** planifié (chaque semaine par défaut) : chaque fichier est relu et son empreinte vérifiée.
- **Export** : un ZIP lisible sans SaveSync (dernière version de chaque jeu, rangée en dossiers) et une archive complète
  pour changer de serveur.
- **Registre Windows** : pour les jeux qui y rangent leur progression, l'app envoie chaque clé dans un fichier `.reg`
  (dossier `winRegistry` du ZIP), lisible et importable par l'Éditeur du Registre. Le serveur n'accepte que des clés
  sous `HKEY_CURRENT_USER\Software` et refuse celles qui lancent des programmes ou règlent Windows. Il annonce cette
  prise en charge : une app ne lui envoie le registre que s'il la propose.
- **Envoi reprenable** : un gros fichier (32 Mo et plus) part en morceaux. Après une coupure du Wi-Fi, une mise en
  veille ou un redémarrage de l'app, l'envoi reprend là où il s'était arrêté. Le fichier n'est gardé qu'une fois
  complet et son empreinte vérifiée ; un envoi abandonné depuis 24 heures est effacé.
- **Journal des actions** : connexions, appareils autorisés ou retirés, suppressions, restaurations, réglages.
- **Métriques Prometheus** (`/metrics`), désactivées par défaut.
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
docker compose up -d
docker compose logs savesync
```

Les dossiers montés doivent être accessibles en écriture par l'UID 99 / GID 100.

### Vérifier l'image

Les images publiées après la 0.2.0-beta.2 sont signées sans clé avec [cosign](https://docs.sigstore.dev/) : la
signature prouve qu'elles ont été construites par le workflow de publication de ce dépôt, à partir d'un tag de version.
Pour le vérifier (cosign 3.1 ou plus récent ; remplacez `latest` par le tag que vous utilisez) :

```bash
cosign verify ghcr.io/corrosive35/savesync-server:latest \
  --certificate-identity-regexp '^https://github\.com/Corrosive35/SaveSync-Server/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## Premier démarrage

1. Lisez la **clé d'administration** dans le journal du conteneur. Elle y est réaffichée à chaque démarrage tant que
   personne ne s'est connecté.
2. Ouvrez l'interface web : `https://<adresse du serveur>:7420/`. Le navigateur avertit que le certificat est
   auto-signé : c'est normal.
3. Connectez-vous avec la clé.
4. Pour relier un appareil, lancez SaveSync sur celui-ci : sa demande apparaît dans l'interface web avec un code.
   Vérifiez que c'est le même que sur l'appareil, puis cliquez sur **Autoriser**. Ou bien cliquez sur **Inviter un
   appareil** et, dans SaveSync, choisissez « J'ai une invitation » : tapez le code (serveur sur le même réseau) ou
   collez le lien.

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
- Rien n'est écrit sur le disque quand personne ne se sert du serveur : les disques peuvent se mettre en veille. Une
  app connectée au flux d'événements n'écrit rien non plus.
- Une suppression faite dans l'interface web passe par la corbeille (30 jours). Un appareil ne peut ni supprimer une
  version, ni réduire la rétention, ni désépingler une version épinglée par un autre. Un appareil retiré perd aussitôt
  son flux d'événements.
- Les adresses et jetons des notifications sont gardés en clair dans la base (et donc dans ses copies de
  `/data/backups`) : protégez l'accès à `/data` comme celui des sauvegardes elles-mêmes.
- Le contrôle d'intégrité met de côté un fichier abîmé (`/data/quarantine`) et le retire de l'index : le prochain
  envoi d'un appareil qui l'a encore le remplace. Le résultat s'affiche dans l'interface web et part en notification.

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
| `SAVESYNC_MAX_FILE_MB` | `16384` | Taille maximale d'un fichier envoyé (d'un bloc ou en morceaux) |
| `SAVESYNC_GC_INTERVAL_HOURS` | `24` | Intervalle du ménage et de la copie de la base |
| `SAVESYNC_GC_GRACE_HOURS` | `24` | Âge minimal d'un fichier inutilisé avant sa suppression |
| `SAVESYNC_METRICS_TOKEN` | — | Active `/metrics` (Prometheus), protégé par ce jeton (16 caractères au moins) |
| `SAVESYNC_ALLOW_UNMOUNTED` | `false` | Accepte des dossiers non montés (développement hors conteneur) |
| `SAVESYNC_LOG` | `info` | Niveau du journal : `warn`, `info` ou `debug` |

Commandes du binaire : `savesync-server [healthcheck | reset-admin-key | export <fichier.zip> | import <fichier.zip> |
version]`.

La rétention par paliers, les notifications et le contrôle d'intégrité se règlent dans l'interface web (onglet
« Réglages »).

## Notifications

Dans « Réglages », renseignez un ou plusieurs services, puis cliquez sur **Envoyer un test** :

- **ntfy** : l'adresse du sujet (`https://ntfy.sh/mon-sujet`, ou votre serveur ntfy), et un jeton d'accès si le sujet
  est protégé ;
- **Discord** : l'adresse du webhook du salon (Paramètres du salon > Intégrations > Webhooks) ;
- **Gotify** : l'adresse de votre serveur Gotify et le jeton d'une application.

Les adresses et jetons ne sont jamais réaffichés ni écrits dans le journal. Les envois abandonnent au bout de
10 secondes ; une même alerte n'est pas répétée avant 24 heures. Un service sur le réseau local en HTTPS doit avoir un
certificat reconnu (sinon, utilisez son adresse `http://`).

## Prometheus

Avec `SAVESYNC_METRICS_TOKEN` défini, `/metrics` donne le nombre de jeux, de versions, d'appareils, l'espace utilisé,
le résultat du dernier contrôle d'intégrité, etc. Exemple de configuration :

```yaml
scrape_configs:
  - job_name: savesync
    scheme: https
    tls_config: { insecure_skip_verify: true }   # certificat auto-signé
    authorization: { credentials: "<jeton>" }
    static_configs: [{ targets: ["tower:7420"] }]
```

## Changer de serveur

1. Sur l'ancien serveur : interface web > Réglages > Exporter > **Archive complète** (ou
   `docker exec savesync /usr/local/bin/savesync-server export /data/archive.zip`).
2. Installez le nouveau serveur, copiez l'archive dans son dossier de sauvegardes, puis, avant d'y relier le moindre
   appareil :

   ```bash
   docker exec savesync /usr/local/bin/savesync-server import /data/archive.zip
   ```

   Chaque fichier est vérifié par son empreinte SHA-256 ; une archive abîmée ou modifiée est refusée sans rien écrire
   dans la base. La corbeille et le journal ne sont pas repris.
3. Reliez à nouveau chaque appareil (le certificat du nouveau serveur est différent).

Le **ZIP lisible** (dernière version de chaque jeu) s'ouvre sans SaveSync : chaque jeu a son dossier, le premier
niveau indique l'emplacement d'origine (`winAppData` = `%APPDATA%`, etc., détaillé dans `LISEZMOI.txt`).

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
- Rétention : les N dernières versions de chaque jeu (20 par défaut), plus la plus récente de chaque jour (7 jours) et
  de chaque semaine (8 semaines, du lundi au dimanche, en UTC). La version actuelle, les versions épinglées et, tant
  que le jeu est « À vérifier », les deux parties en conflit ne sont jamais supprimées. Les dix dernières versions
  `pre_restore` de chaque appareil (fichiers mis de côté avant une restauration) sont gardées 365 jours, quelle que
  soit la règle. Une version de moins d'un jour écartée à la suite d'un envoi passe par la corbeille (une rafale
  d'envois ne peut pas effacer la journée) ; sinon, la rétention supprime directement.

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
construite et publiée sur `ghcr.io/corrosive35/savesync-server` (`X.Y.Z`, `X.Y` et `latest`) ; un tag de préversion
(`vX.Y.Z-beta.N`) publie `X.Y.Z-beta.N` et `beta`, sans toucher à `latest`. L'image est ensuite signée avec cosign
(identité du workflow, sans clé à garder).

## Licence

SaveSync-Server est distribué sous la licence [PolyForm Noncommercial 1.0.0](LICENSE.md) : vous pouvez
l'utiliser, le modifier et le partager pour un usage personnel ou non commercial. Toute utilisation commerciale
demande l'accord de l'auteur.
