// Aucun texte venu du serveur n'est inséré comme HTML : tout passe par textContent.
"use strict";

const $ = (id) => document.getElementById(id);

const REASONS = {
  auto: "Automatique",
  manual: "Manuelle",
  conflict: "Partie d'un autre appareil",
  pre_restore: "Avant une restauration",
};
const PLATFORMS = { windows: "Windows", linux: "Linux", steamos: "SteamOS", macos: "macOS" };
const ACTIONS = {
  admin_login: "Connexion à l'administration",
  admin_login_failed: "Connexion refusée (clé incorrecte)",
  pairing_approved: "Appareil autorisé",
  pairing_rejected: "Demande d'appairage refusée",
  device_revoked: "Appareil retiré",
  snapshot_trashed: "Version mise à la corbeille",
  game_trashed: "Jeu mis à la corbeille",
  snapshot_restored: "Version restaurée depuis la corbeille",
  game_restored: "Jeu restauré depuis la corbeille",
  trash_purged: "Supprimé définitivement",
  trash_expired: "Corbeille vidée après 30 jours",
  settings_changed: "Réglages modifiés",
  notifications_changed: "Notifications modifiées",
  game_renamed: "Jeu renommé",
  game_retention: "Rétention d'un jeu modifiée",
  game_locations: "Emplacements de sauvegarde modifiés",
  games_merged: "Jeux fusionnés",
  snapshot_unpinned: "Version désépinglée",
  integrity_check: "Contrôle d'intégrité",
  export: "Export",
  import: "Import",
  invitation_created: "Invitation créée",
  invitation_revoked: "Invitation révoquée",
  invitation_used: "Appareil relié par invitation",
  invitation_failed: "Essai d'invitation refusé",
};
const LOCATION_KINDS = {
  save: "Sauvegarde",
  device_local: "Propre à chaque appareil",
  ignore: "Ignoré",
};
const LOCATION_SOURCES = {
  manifest: "base de jeux",
  steam_cloud: "Steam Cloud",
  user: "choisi sur un appareil",
  learned: "appris",
};
const CHANGES = { added: "Ajouté", modified: "Modifié", removed: "Supprimé" };
const PROBLEMS = {
  missing: "absent",
  damaged: "abîmé, mis de côté",
  unreadable: "illisible (erreur du disque)",
};
const SERVICES = { ntfy: "ntfy", discord: "Discord", gotify: "Gotify" };

let events = null;
let refreshTimer = null;
let status = null;
let gamesCache = [];
let current = null;
let versions = [];
let notificationsLoaded = false;
let openInvitation = null;

class HttpError extends Error {
  constructor(status, body) {
    super((body && body.message) || `erreur ${status}`);
    this.status = status;
    this.code = body && body.code;
  }
}

async function api(method, path, body) {
  const options = { method, credentials: "same-origin", headers: {} };
  if (method !== "GET") options.headers["X-SaveSync-Admin"] = "1";
  if (body !== undefined) {
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }
  const response = await fetch(path, options);
  if (response.status === 401) {
    showLogin();
    throw new HttpError(401, null);
  }
  if (!response.ok) {
    let detail = null;
    try { detail = await response.json(); } catch (_) {}
    throw new HttpError(response.status, detail);
  }
  if (response.status === 204 || response.status === 202) return null;
  return response.json();
}

function el(tag, options = {}, ...children) {
  const node = document.createElement(tag);
  if (options.className) node.className = options.className;
  if (options.text !== undefined) node.textContent = options.text;
  if (options.title) node.title = options.title;
  if (options.href) node.href = options.href;
  if (options.onClick) node.addEventListener("click", options.onClick);
  if (options.attrs) for (const [k, v] of Object.entries(options.attrs)) node.setAttribute(k, v);
  for (const child of children) if (child !== null && child !== undefined && child !== false) node.append(child);
  return node;
}

function button(text, onClick, className) {
  return el("button", { text, className, onClick, attrs: { type: "button" } });
}

function toast(text) {
  const box = $("toast");
  box.textContent = text;
  box.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { box.hidden = true; }, 4000);
}

function fail(error) {
  if (error instanceof HttpError && error.status === 401) return;
  toast(`Impossible : ${error.message}`);
}

function plural(n, one, many) {
  return `${n.toLocaleString("fr-FR")} ${n > 1 ? many : one}`;
}

function bytes(n) {
  if (n === null || n === undefined) return "?";
  const units = ["octets", "Ko", "Mo", "Go", "To"];
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
  const digits = unit === 0 || value >= 100 ? 0 : 1;
  return `${value.toLocaleString("fr-FR", { maximumFractionDigits: digits })} ${units[unit]}`;
}

function ago(ms) {
  if (!ms) return "jamais";
  const seconds = Math.round((Date.now() - ms) / 1000);
  if (seconds < 45) return "à l'instant";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `il y a ${minutes} min`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `il y a ${hours} h`;
  const days = Math.round(hours / 24);
  if (days < 7) return days === 1 ? "hier" : `il y a ${days} jours`;
  return new Date(ms).toLocaleDateString("fr-FR", { day: "numeric", month: "long", year: "numeric" });
}

function dateTime(ms) {
  return new Date(ms).toLocaleString("fr-FR", { dateStyle: "medium", timeStyle: "short" });
}

function shortDate(ms) {
  return new Date(ms).toLocaleDateString("fr-FR", { day: "numeric", month: "long" });
}

function groupedCode(code) {
  return `${code.slice(0, 3)} ${code.slice(3)}`;
}

function gamePath(key) {
  return `/api/v1/games/${encodeURIComponent(key)}`;
}

function adminGamePath(key) {
  return `/admin/api/games/${encodeURIComponent(key)}`;
}

function showLogin() {
  stopEvents();
  notificationsLoaded = false;
  closeInvitation();
  $("app").hidden = true;
  $("tabs").hidden = true;
  $("logout").hidden = true;
  $("login").hidden = false;
  $("key").focus();
}

async function login(event) {
  event.preventDefault();
  const error = $("login-error");
  error.hidden = true;
  try {
    const response = await fetch("/admin/login", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key: $("key").value }),
    });
    if (!response.ok) {
      error.textContent = response.status === 429
        ? "Trop d'essais. Réessayez dans quelques minutes."
        : "Clé incorrecte.";
      error.hidden = false;
      return;
    }
    $("key").value = "";
    await start();
  } catch (e) {
    error.textContent = `Serveur injoignable (${e.message}).`;
    error.hidden = false;
  }
}

async function logout() {
  try { await api("POST", "/admin/logout"); } catch (_) {}
  showLogin();
}

function route() {
  const hash = decodeURIComponent(location.hash.slice(1));
  if (hash.startsWith("jeu=")) return { view: "jeux", game: hash.slice(4) };
  const view = ["accueil", "jeux", "corbeille", "journal", "reglages"].includes(hash) ? hash : "accueil";
  return { view, game: null };
}

function showView() {
  const { view, game } = route();
  for (const node of document.querySelectorAll(".view")) node.hidden = node.id !== `view-${view}`;
  for (const link of document.querySelectorAll("#tabs a")) {
    if (link.dataset.view === view) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  $("games-card").hidden = Boolean(game);
  $("game").hidden = !game;
  loadView(view, game);
}

async function loadView(view, game) {
  try {
    if (view === "accueil") await refreshHome();
    if (view === "jeux") {
      if (game) await openGame(game);
      else await refreshGames();
    }
    if (view === "corbeille") await refreshTrash();
    if (view === "journal") await refreshAudit(false);
    if (view === "reglages") await refreshSettings();
  } catch (e) {
    fail(e);
  }
}

async function refreshStatus() {
  status = await api("GET", "/admin/api/status");
  const { server, storage } = status;
  $("server-name").textContent = `· ${server.name}`;
  document.title = `SaveSync · ${server.name}`;
  const trash = status.trash.games + status.trash.snapshots;
  $("trash-count").hidden = trash === 0;
  $("trash-count").textContent = String(trash);
  return status;
}

async function refreshHome() {
  const [, requests, devices, invitations] = await Promise.all([
    refreshStatus(),
    api("GET", "/api/v1/pairing-requests"),
    api("GET", "/api/v1/devices"),
    api("GET", "/admin/api/invitations"),
  ]);
  renderStatus(status);
  renderRequests(requests.requests);
  renderDevices(devices.devices);
  renderInvitations(invitations.invitations);
}

function until(ms) {
  return new Date(ms).toLocaleString("fr-FR", { weekday: "long", day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });
}

async function createInvitation() {
  try {
    const created = await api("POST", "/admin/api/invitations");
    openInvitation = created.id;
    $("invite-code").textContent = created.code;
    $("invite-link").value = created.link;
    $("invite-open-link").href = created.link;
    $("invite-expiry").textContent = `Valable une seule fois, jusqu'à ${until(created.expires_at_ms)}. Le code ne sera ` +
      "plus affiché : copiez-le maintenant si besoin. Vous pouvez révoquer l'invitation à tout moment.";
    $("invite-body").hidden = false;
    $("invite-done").hidden = true;
    $("invite-panel").hidden = false;
    $("invite-open").hidden = true;
    $("invite-copy-code").focus();
    refreshHome().catch(fail);
  } catch (e) {
    if (e instanceof HttpError && e.code === "rate_limited") {
      toast("Trop d'invitations en cours : révoquez-en une avant d'en créer une autre.");
    } else {
      fail(e);
    }
  }
}

function closeInvitation() {
  openInvitation = null;
  $("invite-panel").hidden = true;
  $("invite-open").hidden = false;
  $("invite-code").textContent = "";
  $("invite-link").value = "";
}

async function copy(text, done) {
  try {
    await navigator.clipboard.writeText(text);
  } catch (_) {
    const field = $("invite-link");
    const before = field.value;
    field.value = text;
    field.select();
    document.execCommand("copy");
    field.value = before;
  }
  toast(done);
}

function renderInvitations(invitations) {
  const open = invitations.find((invitation) => invitation.id === openInvitation);
  if (open && open.status === "used") {
    $("invite-body").hidden = true;
    $("invite-done").textContent = `« ${open.device_name} » est relié grâce à l'invitation.`;
    $("invite-done").hidden = false;
  }
  $("invitations-block").hidden = invitations.length === 0;
  $("invitations").replaceChildren(...invitations.map((invitation) => {
    const used = invitation.status === "used";
    const line = used
      ? `Utilisée par « ${invitation.device_name} » ${ago(invitation.used_at_ms)}`
      : `Créée ${ago(invitation.created_at_ms)} · valable jusqu'à ${until(invitation.expires_at_ms)}`;
    return el("li", {},
      el("div", { className: "grow" },
        el("span", { className: used ? "ok" : "", text: used ? "✓ " : "" }),
        el("span", { text: line })),
      used ? null : el("div", { className: "actions" },
        button("Révoquer", () => revokeInvitation(invitation), "danger")));
  }));
}

async function revokeInvitation(invitation) {
  try {
    await api("DELETE", `/admin/api/invitations/${invitation.id}`);
    if (invitation.id === openInvitation) closeInvitation();
    toast("Invitation révoquée : elle ne peut plus servir.");
  } catch (e) {
    fail(e);
  }
  refreshHome().catch(fail);
}

function renderStatus(status) {
  const { storage } = status;
  $("status").replaceChildren(
    stat(status.game_count.toLocaleString("fr-FR"), status.game_count > 1 ? "jeux" : "jeu"),
    stat(status.snapshot_count.toLocaleString("fr-FR"), status.snapshot_count > 1 ? "versions" : "version"),
    stat(status.device_count.toLocaleString("fr-FR"), status.device_count > 1 ? "appareils" : "appareil"),
    stat(bytes(storage.stored_bytes), "utilisés"),
  );
  if (storage.total_bytes) {
    $("space").hidden = false;
    const used = storage.total_bytes - (storage.free_bytes || 0);
    $("space-used").style.width = `${Math.min(100, (100 * used) / storage.total_bytes).toFixed(1)}%`;
    $("space-text").textContent =
      `Sauvegardes : ${bytes(storage.stored_bytes)} sur le disque (${bytes(storage.content_bytes)} avant ` +
      `compression). Espace libre : ${bytes(storage.free_bytes)} sur ${bytes(storage.total_bytes)}.`;
  }
  const integrity = status.integrity;
  const summary = $("integrity-summary");
  const alerts = $("alerts");
  alerts.hidden = true;
  if (integrity.running) {
    summary.className = "small muted";
    summary.textContent = `Contrôle d'intégrité en cours : ${progressText(integrity.running)}.`;
  } else if (integrity.last && integrity.last.problem_count > 0) {
    summary.textContent = "";
    alerts.hidden = false;
    alerts.replaceChildren(
      el("h2", { text: "Fichiers abîmés sur le serveur" }),
      el("p", {
        text: `Le contrôle du ${dateTime(integrity.last.started_at_ms)} a trouvé ` +
          `${plural(integrity.last.problem_count, "fichier absent ou abîmé", "fichiers absents ou abîmés")}. ` +
          "Ils seront redemandés au prochain envoi d'un appareil qui les a encore.",
      }),
      el("a", { href: "#reglages", text: "Voir le détail" }),
    );
  } else if (integrity.last) {
    summary.className = "small muted";
    summary.textContent = `Dernier contrôle d'intégrité ${ago(integrity.last.started_at_ms)} : ` +
      `${plural(integrity.last.checked_blobs, "fichier vérifié", "fichiers vérifiés")}, aucun problème.`;
  } else {
    summary.className = "small muted";
    summary.textContent = integrity.schedule === "off"
      ? "Contrôle d'intégrité désactivé."
      : "Pas encore de contrôle d'intégrité.";
  }
  $("advanced").replaceChildren(
    ...pair("Version du serveur", status.server.server_version),
    ...pair("Identifiant du serveur", status.server.server_id),
    ...pair("Empreinte du certificat", status.server.tls_fingerprint),
    ...pair("Version de l'API", String(status.server.api_version)),
    ...pair("Fichiers distincts", storage.blob_count.toLocaleString("fr-FR")),
    ...pair("Métriques Prometheus", status.metrics_enabled ? "/metrics (jeton SAVESYNC_METRICS_TOKEN)" : "désactivées"),
    ...pair("Clients du flux d'événements", String(status.event_clients)),
  );
}

function stat(value, label) {
  return el("div", { className: "stat" }, el("strong", { text: String(value) }), el("span", { className: "muted", text: label }));
}

function pair(label, value) {
  return [el("dt", { text: label }), el("dd", { text: value })];
}

function renderRequests(requests) {
  $("requests-card").hidden = requests.length === 0;
  $("requests").replaceChildren(...requests.map((request) => {
    const platform = PLATFORMS[request.platform] || "Autre système";
    return el("li", {},
      el("div", { className: "grow" },
        el("div", { className: "name", text: request.device_name }),
        el("div", { className: "muted small", text: `${platform} · demande ${ago(request.created_at_ms)}` })),
      el("span", { className: "code", text: groupedCode(request.verification_code), title: "Code de vérification" }),
      el("div", { className: "actions" },
        button("Autoriser", () => decide(request, "approve"), "primary"),
        button("Refuser", () => decide(request, "reject"), "danger")));
  }));
}

async function decide(request, action) {
  try {
    await api("POST", `/api/v1/pairing-requests/${request.id}/${action}`);
    toast(action === "approve" ? `« ${request.device_name} » est relié.` : "Demande refusée.");
  } catch (e) {
    fail(e);
  }
  refreshHome().catch(fail);
}

function renderDevices(devices) {
  $("devices-empty").hidden = devices.length > 0;
  $("devices").replaceChildren(...devices.map((device) => {
    const platform = PLATFORMS[device.platform] || "Autre système";
    const seen = device.last_seen_at_ms ? `vu ${ago(device.last_seen_at_ms)}` : "jamais vu depuis";
    return el("li", {},
      el("div", { className: "grow" },
        el("div", { className: "name", text: device.name }),
        el("div", { className: "muted small", text: `${platform} · relié ${ago(device.paired_at_ms)} · ${seen}` })),
      el("div", { className: "actions" },
        button("Retirer", () => removeDevice(device), "danger")));
  }));
}

async function removeDevice(device) {
  const ok = confirm(`Retirer « ${device.name} » ? Il ne pourra plus envoyer de sauvegardes tant qu'il n'est pas ` +
    "relié à nouveau. Ses versions déjà envoyées restent sur le serveur.");
  if (!ok) return;
  try {
    await api("DELETE", `/api/v1/devices/${device.id}`);
    toast(`« ${device.name} » est retiré.`);
  } catch (e) {
    fail(e);
  }
  refreshHome().catch(fail);
}

async function refreshGames() {
  const { games } = await api("GET", "/api/v1/games");
  gamesCache = games;
  renderGames();
}

function renderGames() {
  const filter = $("games-filter").value.trim().toLowerCase();
  const games = gamesCache.filter((game) => !filter || game.name.toLowerCase().includes(filter) ||
    game.key.includes(filter) || game.aliases.some((alias) => alias.includes(filter)));
  $("games-empty").hidden = gamesCache.length > 0;
  $("games").replaceChildren(...games.map((game) => {
    const head = game.head;
    const last = head
      ? `Dernière sauvegarde ${ago(head.created_at_ms)}${head.device_name ? ` depuis ${head.device_name}` : ""}`
      : "Aucune version";
    return el("li", {},
      el("a", { className: "game-link grow", href: `#jeu=${encodeURIComponent(game.key)}` },
        el("div", { className: "name" }, game.name, " ",
          game.needs_review ? el("span", { className: "badge warn", text: "À vérifier" }) : null),
        el("div", { className: "muted small", text: `${last} · ${plural(game.snapshot_count, "version", "versions")}` })),
      el("span", { className: "chevron", text: "›", attrs: { "aria-hidden": "true" } }));
  }));
}

async function openGame(key, keepDiff) {
  const [game, list, stored] = await Promise.all([
    api("GET", gamePath(key)),
    api("GET", `${gamePath(key)}/snapshots?limit=50`),
    api("GET", `${adminGamePath(key)}/locations`),
  ]);
  if (current && current.key !== game.key) keepDiff = false;
  current = game;
  versions = list.snapshots;
  $("game-name").textContent = game.name;
  $("game-review").hidden = !game.needs_review;
  $("game-reviewed").hidden = !game.needs_review;
  const others = game.aliases.length ? ` · autres noms : ${game.aliases.join(", ")}` : "";
  $("game-meta").textContent = `${game.key}${others} · ${plural(game.snapshot_count, "version", "versions")} · ` +
    `${game.keep_last} dernières gardées`;
  $("rename-form").hidden = true;
  $("merge-form").hidden = true;
  if (!keepDiff) $("diff").hidden = true;
  renderLocations(game, stored.locations);
  renderVersions(false);
  fillCompare();
}

const LOCATION_HIDDEN = {
  sensitive: "refusé (fichiers sensibles), jamais envoyé aux appareils",
  invalid: "illisible par ce serveur, jamais envoyé aux appareils",
  unknown: "type inconnu de ce serveur, jamais envoyé aux appareils",
};

function renderLocations(game, locations) {
  $("locations-block").hidden = locations.length === 0;
  $("locations").replaceChildren(...locations.map((location) => {
    const details = [
      LOCATION_KINDS[location.kind] || "Autre",
      LOCATION_SOURCES[location.source] || "origine inconnue",
      location.hidden ? LOCATION_HIDDEN[location.hidden] : null,
      location.confirmed || location.hidden ? null : "à confirmer",
      `ajouté ${ago(location.added_at_ms)}`,
    ].filter(Boolean).join(" · ");
    return el("li", {},
      el("div", { className: "grow" },
        el("code", { text: location.pattern }),
        el("div", { className: "muted small", text: details })),
      button("Retirer", () => removeLocation(game, location)));
  }));
}

async function removeLocation(game, location) {
  if (!confirm(`Retirer l'emplacement ${location.pattern} de « ${game.name} » ? Les versions déjà gardées ne ` +
    "changent pas.")) return;
  try {
    await api("PATCH", gamePath(game.key), { remove_save_locations: [location.pattern] });
    toast("Emplacement retiré.");
  } catch (e) {
    fail(e);
  }
  openGame(game.key, true).catch(fail);
}

function renderVersions(append) {
  const items = versions.map((snapshot) => versionItem(current, snapshot));
  if (append) $("versions").append(...items.slice($("versions").childElementCount));
  else $("versions").replaceChildren(...items);
  $("versions-more").hidden = versions.length >= current.snapshot_count || versions.length % 50 !== 0;
}

async function moreVersions() {
  const last = versions[versions.length - 1];
  try {
    const { snapshots } = await api("GET", `${gamePath(current.key)}/snapshots?limit=50&before_seq=${last.seq}`);
    versions = versions.concat(snapshots);
    renderVersions(true);
    fillCompare();
  } catch (e) {
    fail(e);
  }
}

function versionLabel(snapshot) {
  const label = snapshot.label && snapshot.label.length > 24 ? `${snapshot.label.slice(0, 23)}…` : snapshot.label;
  return `n° ${snapshot.seq} · ${dateTime(snapshot.created_at_ms)}${label ? ` · « ${label} »` : ""}`;
}

function fillCompare() {
  const options = (selected) => versions.map((snapshot) => {
    const option = el("option", { text: versionLabel(snapshot), attrs: { value: snapshot.id } });
    if (snapshot.id === selected) option.selected = true;
    return option;
  });
  const target = $("compare-target").value || (versions[0] && versions[0].id);
  const base = $("compare-base").value || (versions[1] && versions[1].id) || target;
  const keep = (value) => versions.some((s) => s.id === value);
  $("compare-target").replaceChildren(...options(keep(target) ? target : versions[0] && versions[0].id));
  $("compare-base").replaceChildren(...options(keep(base) ? base : versions[1] && versions[1].id));
  $("compare-form").hidden = versions.length < 2;
}

function versionItem(game, snapshot) {
  const isHead = game.head && game.head.id === snapshot.id;
  const details = [
    REASONS[snapshot.reason] || "Autre",
    snapshot.device_name || "appareil retiré",
    plural(snapshot.file_count, "fichier", "fichiers"),
    bytes(snapshot.total_size),
  ].join(" · ");
  return el("li", { className: "version" },
    el("div", { className: "grow" },
      el("div", { className: "version-line" },
        el("span", { className: "seq", text: `n° ${snapshot.seq}` }),
        el("span", { text: dateTime(snapshot.created_at_ms) }),
        isHead ? el("span", { className: "badge ok", text: "Actuelle" }) : null,
        snapshot.pinned ? el("span", { className: "badge", text: "Épinglée" }) : null),
      snapshot.label ? el("div", { className: "version-label", text: `« ${snapshot.label} »` }) : null,
      el("div", { className: "muted small", text: details })),
    el("div", { className: "actions wrap version-actions" },
      button(snapshot.pinned ? "Désépingler" : "Épingler", () => pin(game, snapshot)),
      button("Étiqueter", () => label(game, snapshot)),
      button("Différences", () => showDiff(snapshot.id, null)),
      el("a", {
        className: "button",
        text: "Télécharger",
        href: `${gamePath(game.key)}/snapshots/${snapshot.id}/zip`,
        title: "Archive ZIP de cette version",
      }),
      isHead ? null : button("Supprimer", () => trashVersion(game, snapshot), "danger")));
}

async function pin(game, snapshot) {
  try {
    await api("PATCH", `${gamePath(game.key)}/snapshots/${snapshot.id}`, { pinned: !snapshot.pinned });
  } catch (e) {
    fail(e);
  }
  openGame(game.key, true).catch(fail);
}

async function label(game, snapshot) {
  const text = prompt("Étiquette de cette version (vide pour la retirer) :", snapshot.label || "");
  if (text === null) return;
  try {
    await api("PATCH", `${gamePath(game.key)}/snapshots/${snapshot.id}`, { label: text });
  } catch (e) {
    fail(e);
  }
  openGame(game.key, true).catch(fail);
}

async function trashVersion(game, snapshot) {
  const pinned = snapshot.pinned ? " Elle est épinglée." : "";
  if (!confirm(`Mettre la version n° ${snapshot.seq} de « ${game.name} » à la corbeille ?${pinned} ` +
    "Elle y reste 30 jours, restaurable.")) return;
  try {
    await api("DELETE", `${adminGamePath(game.key)}/snapshots/${snapshot.id}`);
    toast(`Version n° ${snapshot.seq} mise à la corbeille.`);
  } catch (e) {
    fail(e);
  }
  refreshStatus().catch(() => {});
  openGame(game.key).catch(fail);
}

async function showDiff(targetId, baseId) {
  const query = baseId ? `?base=${baseId}` : "";
  try {
    const diff = await api("GET", `${gamePath(current.key)}/snapshots/${targetId}/diff${query}`);
    renderDiff(diff);
  } catch (e) {
    fail(e);
  }
}

function renderDiff(diff) {
  const box = $("diff");
  const find = (id) => versions.find((snapshot) => snapshot.id === id);
  const target = find(diff.target);
  const base = diff.base ? find(diff.base) : null;
  const title = base
    ? `De la version n° ${base.seq} à la n° ${target ? target.seq : "?"}`
    : `Version n° ${target ? target.seq : "?"} (première version : tout est nouveau)`;
  const counts = { added: 0, modified: 0, removed: 0 };
  for (const change of diff.changes) counts[change.kind] = (counts[change.kind] || 0) + 1;
  const summary = [
    counts.added ? plural(counts.added, "ajouté", "ajoutés") : null,
    counts.modified ? plural(counts.modified, "modifié", "modifiés") : null,
    counts.removed ? plural(counts.removed, "supprimé", "supprimés") : null,
    diff.unchanged ? plural(diff.unchanged, "inchangé", "inchangés") : null,
  ].filter(Boolean).join(", ");
  const rows = diff.changes.map((change) => {
    const before = change.before ? bytes(change.before.size) : "—";
    const after = change.after ? bytes(change.after.size) : "—";
    return el("tr", { className: change.kind },
      el("td", { className: "path", text: change.path }),
      el("td", {}, el("span", { className: `kind ${change.kind}`, text: CHANGES[change.kind] || "Autre" })),
      el("td", { className: "num", text: before, attrs: { "data-label": "Avant" } }),
      el("td", { className: "num", text: after, attrs: { "data-label": "Après" } }));
  });
  box.replaceChildren(
    el("div", { className: "diff-head" },
      el("strong", { text: title }),
      button("Fermer", () => { box.hidden = true; }, "link")),
    el("p", { className: "muted small", text: summary ? `Fichiers : ${summary}.` : "Aucun fichier." }),
    diff.changes.length === 0
      ? el("p", { text: "Les deux versions ont exactement le même contenu." })
      : el("div", { className: "table-wrap" },
        el("table", {},
          el("thead", {}, el("tr", {},
            el("th", { text: "Fichier" }), el("th", { text: "Changement" }),
            el("th", { className: "num", text: "Avant" }), el("th", { className: "num", text: "Après" }))),
          el("tbody", {}, ...rows))));
  box.hidden = false;
  box.scrollIntoView({ behavior: "smooth", block: "nearest" });
}

function compare(event) {
  event.preventDefault();
  const base = $("compare-base").value;
  const target = $("compare-target").value;
  if (base === target) {
    toast("Choisissez deux versions différentes.");
    return;
  }
  showDiff(target, base);
}

async function markReviewed() {
  try {
    await api("PATCH", gamePath(current.key), { needs_review: false });
  } catch (e) {
    fail(e);
  }
  openGame(current.key, true).catch(fail);
}

function toggleForm(id) {
  const form = $(id);
  const open = form.hidden;
  $("rename-form").hidden = true;
  $("merge-form").hidden = true;
  form.hidden = !open;
  return open;
}

function startRename() {
  if (!toggleForm("rename-form")) return;
  $("rename-input").value = current.name;
  $("rename-input").focus();
}

async function rename(event) {
  event.preventDefault();
  try {
    await api("PATCH", gamePath(current.key), { name: $("rename-input").value });
    toast("Jeu renommé.");
  } catch (e) {
    fail(e);
  }
  openGame(current.key).catch(fail);
}

async function startMerge() {
  if (!toggleForm("merge-form")) return;
  try {
    const { games } = await api("GET", "/api/v1/games");
    const others = games.filter((game) => game.key !== current.key);
    $("merge-target").replaceChildren(...others.map((game) =>
      el("option", { text: `${game.name} (${game.key})`, attrs: { value: game.key } })));
    if (others.length === 0) {
      $("merge-form").hidden = true;
      toast("Aucun autre jeu sur le serveur.");
    }
  } catch (e) {
    fail(e);
  }
}

async function merge(event) {
  event.preventDefault();
  const into = $("merge-target").value;
  const target = $("merge-target").selectedOptions[0].textContent;
  if (!confirm(`Rattacher toutes les versions de « ${current.name} » à ${target} ? ` +
    "Les deux jeux n'en feront plus qu'un.")) return;
  try {
    const merged = await api("POST", `${adminGamePath(current.key)}/merge`, { into });
    toast("Jeux fusionnés.");
    location.hash = `jeu=${encodeURIComponent(merged.key)}`;
  } catch (e) {
    fail(e);
  }
}

async function deleteGame() {
  if (!confirm(`Mettre « ${current.name} » et ses ${plural(current.snapshot_count, "version", "versions")} à la ` +
    "corbeille ? Le jeu y reste 30 jours, restaurable. Un appareil qui le sauvegarde encore créera un nouveau jeu.")) {
    return;
  }
  try {
    await api("DELETE", adminGamePath(current.key));
    toast(`« ${current.name} » est dans la corbeille.`);
    location.hash = "jeux";
  } catch (e) {
    fail(e);
  }
}

async function refreshTrash() {
  const trash = await api("GET", "/admin/api/trash");
  refreshStatus().catch(() => {});
  $("trash-intro").textContent = `Ce qui est supprimé depuis cette interface reste ici ${trash.days} jours, ` +
    "restaurable, puis le ménage l'efface. Les appareils, eux, ne peuvent rien supprimer : une version de moins " +
    "d'un jour écartée par la rétention après un envoi arrive aussi ici.";
  const empty = trash.games.length === 0 && trash.snapshots.length === 0;
  $("trash-empty").hidden = !empty;
  $("trash-games-title").hidden = trash.games.length === 0;
  $("trash-versions-title").hidden = trash.snapshots.length === 0;
  $("trash-games").replaceChildren(...trash.games.map((game) => el("li", {},
    el("div", { className: "grow" },
      el("div", { className: "name", text: game.name }),
      el("div", { className: "muted small", text: `${game.key} · ${plural(game.snapshot_count, "version", "versions")}` +
        ` · ${bytes(game.total_size)} · supprimé ${ago(game.deleted_at_ms)}, effacé le ${shortDate(game.expires_at_ms)}` })),
    el("div", { className: "actions" },
      button("Restaurer", () => restoreGame(game), "primary"),
      button("Supprimer définitivement", () => purgeGame(game), "danger")))));
  $("trash-versions").replaceChildren(...trash.snapshots.map((snapshot) => el("li", {},
    el("div", { className: "grow" },
      el("div", { className: "name", text: `${snapshot.game_name} · version n° ${snapshot.seq}` }),
      el("div", { className: "muted small", text: `${dateTime(snapshot.created_at_ms)} · ` +
        `${snapshot.device_name || "appareil retiré"} · ${bytes(snapshot.total_size)} · supprimée ` +
        `${ago(snapshot.deleted_at_ms)}, effacée le ${shortDate(snapshot.expires_at_ms)}` })),
    el("div", { className: "actions" },
      button("Restaurer", () => restoreVersion(snapshot), "primary"),
      button("Supprimer définitivement", () => purgeVersion(snapshot), "danger")))));
}

async function restoreGame(game) {
  try {
    const restored = await api("POST", `/admin/api/trash/games/${game.id}/restore`);
    toast(restored.merged
      ? `« ${game.name} » restauré : ses versions ont rejoint le jeu créé entre-temps.`
      : `« ${game.name} » restauré.`);
  } catch (e) {
    fail(e);
  }
  refreshTrash().catch(fail);
}

async function purgeGame(game) {
  if (!confirm(`Supprimer définitivement « ${game.name} » et ses versions ? Ce n'est pas réversible.`)) return;
  try {
    await api("DELETE", `/admin/api/trash/games/${game.id}`);
    toast("Supprimé définitivement.");
  } catch (e) {
    fail(e);
  }
  refreshTrash().catch(fail);
}

async function restoreVersion(snapshot) {
  try {
    await api("POST", `/admin/api/trash/snapshots/${snapshot.id}/restore`);
    toast(`Version n° ${snapshot.seq} restaurée et épinglée.`);
  } catch (e) {
    fail(e);
  }
  refreshTrash().catch(fail);
}

async function purgeVersion(snapshot) {
  if (!confirm(`Supprimer définitivement la version n° ${snapshot.seq} de « ${snapshot.game_name} » ? ` +
    "Ce n'est pas réversible.")) return;
  try {
    await api("DELETE", `/admin/api/trash/snapshots/${snapshot.id}`);
    toast("Supprimée définitivement.");
  } catch (e) {
    fail(e);
  }
  refreshTrash().catch(fail);
}

let auditEntries = [];

async function refreshAudit(more) {
  const before = more && auditEntries.length ? `&before=${auditEntries[auditEntries.length - 1].id}` : "";
  const { entries } = await api("GET", `/admin/api/audit?limit=100${before}`);
  auditEntries = more ? auditEntries.concat(entries) : entries;
  $("audit-more").hidden = entries.length < 100;
  $("audit").replaceChildren(...auditEntries.map((entry) => {
    const who = entry.actor === "admin" ? "Administration"
      : entry.actor === "system" ? "Serveur"
        : entry.device_name || "Appareil retiré";
    const what = [entry.target, entry.detail].filter(Boolean).join(" · ");
    const failed = entry.action === "admin_login_failed" || entry.action === "trash_purged";
    return el("li", {},
      el("time", { className: "when muted small", text: dateTime(entry.at_ms), attrs: { datetime: new Date(entry.at_ms).toISOString() } }),
      el("div", { className: "grow" },
        el("div", { className: failed ? "name warn-text" : "name", text: ACTIONS[entry.action] || entry.action }),
        what ? el("div", { className: "muted small", text: what }) : null),
      el("span", { className: "who small", text: who }));
  }));
}

async function refreshSettings() {
  const [, notifications] = await Promise.all([refreshStatus(), api("GET", "/admin/api/notifications")]);
  const retention = status.retention;
  for (const [id, value] of [["keep-last", retention.keep_last], ["keep-daily", retention.keep_daily],
    ["keep-weekly", retention.keep_weekly]]) {
    const input = $(id);
    if (document.activeElement !== input) input.value = value;
    input.dataset.current = value;
  }
  renderIntegrity(status.integrity);
  renderNotifications(notifications);
  renderStatus(status);
}

async function saveRetention(event) {
  event.preventDefault();
  const values = {
    default_keep_last: Number($("keep-last").value),
    keep_daily: Number($("keep-daily").value),
    keep_weekly: Number($("keep-weekly").value),
  };
  const lower = values.default_keep_last < Number($("keep-last").dataset.current) ||
    values.keep_daily < Number($("keep-daily").dataset.current) ||
    values.keep_weekly < Number($("keep-weekly").dataset.current);
  if (lower && !confirm("Garder moins de versions ? Les versions en trop seront supprimées tout de suite, sans " +
    "passer par la corbeille (la version actuelle, les versions épinglées et les jeux « À vérifier » sont épargnés).")) {
    return;
  }
  const message = $("retention-message");
  try {
    const result = await api("PUT", "/admin/api/settings", values);
    message.className = "small ok";
    message.textContent = result.deleted_snapshots > 0
      ? `Enregistré. ${plural(result.deleted_snapshots, "version supprimée", "versions supprimées")}.`
      : "Enregistré.";
    message.hidden = false;
  } catch (e) {
    fail(e);
  }
  refreshSettings().catch(fail);
}

function progressText(report) {
  if (!report.total_blobs) return "préparation";
  const percent = Math.floor((100 * report.checked_blobs) / report.total_blobs);
  return `${percent} % (${report.checked_blobs.toLocaleString("fr-FR")} sur ${report.total_blobs.toLocaleString("fr-FR")} fichiers)`;
}

function renderIntegrity(integrity) {
  $("integrity-schedule").value = integrity.schedule;
  const running = integrity.running;
  $("integrity-progress").hidden = !running;
  $("integrity-run").disabled = Boolean(running);
  const last = $("integrity-last");
  const problems = $("integrity-problems");
  problems.replaceChildren();
  if (running) {
    const percent = running.total_blobs ? (100 * running.checked_blobs) / running.total_blobs : 0;
    $("integrity-bar").style.width = `${percent.toFixed(1)}%`;
    last.className = "small muted";
    last.textContent = `Contrôle en cours : ${progressText(running)}.`;
    clearTimeout(renderIntegrity.timer);
    renderIntegrity.timer = setTimeout(() => {
      if (route().view === "reglages") refreshSettings().catch(() => {});
    }, 1500);
    return;
  }
  const report = integrity.last;
  if (!report) {
    last.className = "small muted";
    last.textContent = "Aucun contrôle pour l'instant.";
    return;
  }
  const when = `${dateTime(report.started_at_ms)}, ${plural(report.checked_blobs, "fichier vérifié", "fichiers vérifiés")} ` +
    `(${bytes(report.checked_bytes)})`;
  if (report.interrupted) {
    last.className = "small warn-text";
    last.textContent = `Dernier contrôle interrompu par un arrêt du serveur : ${when}.`;
  } else if (report.problem_count === 0) {
    last.className = "small ok";
    last.textContent = `Dernier contrôle le ${when} : aucun problème.`;
  } else {
    last.className = "small error";
    last.textContent = `Dernier contrôle le ${when} : ` +
      `${plural(report.problem_count, "fichier en défaut", "fichiers en défaut")}.`;
    problems.replaceChildren(...report.problems.map((problem) => el("li", {},
      el("code", { className: "hash", text: problem.sha256.slice(0, 16), title: problem.sha256 }),
      el("span", { className: "grow", text: `${PROBLEMS[problem.kind] || problem.kind}` +
        (problem.affected.length ? ` · ${problem.affected.join(", ")}` : "") }))));
  }
}

async function saveSchedule() {
  try {
    await api("PUT", "/admin/api/settings", { integrity_schedule: $("integrity-schedule").value });
    toast("Enregistré.");
  } catch (e) {
    fail(e);
  }
  refreshSettings().catch(fail);
}

async function runIntegrity() {
  try {
    await api("POST", "/admin/api/integrity");
    toast("Contrôle lancé.");
  } catch (e) {
    fail(e);
  }
  setTimeout(() => refreshSettings().catch(fail), 300);
}

function serviceFields(service) {
  const box = document.querySelector(`fieldset[data-service="${service}"]`);
  const field = (name) => box.querySelector(`[data-field="${name}"]`);
  return { box, field };
}

function renderNotifications(view) {
  for (const service of Object.keys(SERVICES)) {
    const { field } = serviceFields(service);
    const state = view[service];
    field("enabled").checked = state.enabled;
    field("address").textContent = state.configured ? `(enregistrée : ${state.address})` : "";
    field("url").value = "";
    field("url").required = false;
    const token = field("token-state");
    if (token) token.textContent = state.token_set ? "(enregistré)" : "";
    if (field("token")) field("token").value = "";
    field("remove").hidden = !state.configured;
  }
  $("on-conflict").checked = view.on_conflict;
  $("on-disk-low").checked = view.on_disk_low;
  $("on-integrity").checked = view.on_integrity_error;
  $("on-silent").checked = view.on_device_silent && view.device_silent_days > 0;
  $("silent-days").value = view.device_silent_days || 30;
  notificationsLoaded = true;
}

function notificationUpdate() {
  const update = {
    on_conflict: $("on-conflict").checked,
    on_disk_low: $("on-disk-low").checked,
    on_integrity_error: $("on-integrity").checked,
    on_device_silent: $("on-silent").checked,
    device_silent_days: Number($("silent-days").value) || 30,
  };
  for (const service of Object.keys(SERVICES)) {
    const { field } = serviceFields(service);
    const change = { enabled: field("enabled").checked };
    const url = field("url").value.trim();
    if (url) change.url = url;
    const token = field("token");
    if (token && token.value.trim()) change.token = token.value.trim();
    update[service] = change;
  }
  return update;
}

async function saveNotifications(event) {
  if (event) event.preventDefault();
  if (!notificationsLoaded) return false;
  try {
    const view = await api("PUT", "/admin/api/notifications", notificationUpdate());
    renderNotifications(view);
    toast("Notifications enregistrées.");
    return true;
  } catch (e) {
    fail(e);
    return false;
  }
}

async function removeService(service) {
  if (!confirm(`Retirer ${SERVICES[service]} ? Son adresse et son jeton seront effacés.`)) return;
  try {
    renderNotifications(await api("PUT", "/admin/api/notifications", { [service]: { remove: true } }));
  } catch (e) {
    fail(e);
  }
}

async function testNotifications() {
  const results = $("notify-results");
  results.replaceChildren(el("li", { className: "muted small", text: "Envoi en cours…" }));
  if (!(await saveNotifications())) {
    results.replaceChildren();
    return;
  }
  try {
    const { deliveries } = await api("POST", "/admin/api/notifications/test");
    results.replaceChildren(...deliveries.map((delivery) => el("li", {},
      el("span", { className: "name", text: SERVICES[delivery.service] || delivery.service }),
      el("span", {
        className: delivery.ok ? "ok" : "error",
        text: delivery.ok ? "envoyée" : `échec : ${delivery.error}`,
      }))));
  } catch (e) {
    results.replaceChildren();
    fail(e);
  }
}

function scheduleRefresh() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => {
    const { view, game } = route();
    if (view === "jeux" && game) openGame(game, true).catch(() => {});
    else if (view === "accueil" || view === "jeux" || view === "corbeille") loadView(view, game);
    else refreshStatus().catch(() => {});
  }, 400);
}

function startEvents() {
  stopEvents();
  if (!window.EventSource) return;
  events = new EventSource("/api/v1/events");
  for (const name of ["snapshot_created", "head_changed", "needs_review", "games_changed", "resync"]) {
    events.addEventListener(name, scheduleRefresh);
  }
  events.addEventListener("devices_changed", () => {
    if (route().view === "accueil") refreshHome().catch(() => {});
  });
  events.addEventListener("pairing_requested", () => {
    toast("Un nouvel appareil demande à être relié.");
    if (route().view === "accueil") refreshHome().catch(() => {});
    else location.hash = "accueil";
  });
}

function stopEvents() {
  if (events) events.close();
  events = null;
}

async function start() {
  try {
    await refreshStatus();
  } catch (_) {
    return; // showLogin() déjà appelé si 401
  }
  $("login").hidden = true;
  $("app").hidden = false;
  $("tabs").hidden = false;
  $("logout").hidden = false;
  showView();
  startEvents();
}

document.addEventListener("DOMContentLoaded", () => {
  $("login-form").addEventListener("submit", login);
  $("logout").addEventListener("click", logout);
  $("games-filter").addEventListener("input", renderGames);
  $("game-reviewed").addEventListener("click", markReviewed);
  $("game-rename").addEventListener("click", startRename);
  $("game-merge").addEventListener("click", startMerge);
  $("game-delete").addEventListener("click", deleteGame);
  $("rename-form").addEventListener("submit", rename);
  $("merge-form").addEventListener("submit", merge);
  for (const close of document.querySelectorAll("[data-close]")) {
    close.addEventListener("click", () => { close.closest("form").hidden = true; });
  }
  $("compare-form").addEventListener("submit", compare);
  $("versions-more").addEventListener("click", moreVersions);
  $("audit-more").addEventListener("click", () => refreshAudit(true).catch(fail));
  $("retention-form").addEventListener("submit", saveRetention);
  $("integrity-schedule").addEventListener("change", saveSchedule);
  $("integrity-run").addEventListener("click", runIntegrity);
  $("notify-form").addEventListener("submit", saveNotifications);
  $("notify-test").addEventListener("click", testNotifications);
  $("invite-open").addEventListener("click", createInvitation);
  $("invite-close").addEventListener("click", closeInvitation);
  $("invite-copy-code").addEventListener("click", () => copy($("invite-code").textContent, "Code copié."));
  $("invite-copy-link").addEventListener("click", () => copy($("invite-link").value, "Lien copié."));
  for (const service of Object.keys(SERVICES)) {
    serviceFields(service).field("remove").addEventListener("click", () => removeService(service));
  }
  window.addEventListener("hashchange", () => { if (!$("app").hidden) showView(); });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && !$("app").hidden) scheduleRefresh();
  });
  start();
});
