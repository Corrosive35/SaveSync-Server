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

let polling = null;
let openGame = null;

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
  if (response.status === 204) return null;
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
  for (const child of children) if (child) node.append(child);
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

function groupedCode(code) {
  return `${code.slice(0, 3)} ${code.slice(3)}`;
}

function gamePath(key) {
  return `/api/v1/games/${encodeURIComponent(key)}`;
}

function showLogin() {
  stopPolling();
  $("app").hidden = true;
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

function renderStatus(status) {
  const { server, storage } = status;
  $("server-name").textContent = `· ${server.name}`;
  document.title = `SaveSync · ${server.name}`;
  const stats = $("status");
  stats.replaceChildren(
    stat(status.game_count, status.game_count > 1 ? "jeux" : "jeu"),
    stat(status.snapshot_count, status.snapshot_count > 1 ? "versions" : "version"),
    stat(status.device_count, status.device_count > 1 ? "appareils" : "appareil"),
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
  const keep = $("keep-last");
  if (document.activeElement !== keep) keep.value = status.default_keep_last;
  keep.dataset.current = status.default_keep_last;
  const advanced = $("advanced");
  advanced.replaceChildren(
    ...pair("Version du serveur", server.server_version),
    ...pair("Identifiant du serveur", server.server_id),
    ...pair("Empreinte du certificat", server.tls_fingerprint),
    ...pair("Version de l'API", String(server.api_version)),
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
  refresh();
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
  refresh();
}

function renderGames(games) {
  $("games-empty").hidden = games.length > 0;
  $("games").replaceChildren(...games.map((game) => {
    const head = game.head;
    const last = head
      ? `Dernière sauvegarde ${ago(head.created_at_ms)}${head.device_name ? ` depuis ${head.device_name}` : ""}`
      : "Aucune version";
    const count = `${game.snapshot_count} version${game.snapshot_count > 1 ? "s" : ""}`;
    const item = el("li", { attrs: { "data-key": game.key } },
      el("button", {
        className: "game-toggle grow",
        attrs: { type: "button", "aria-expanded": String(openGame === game.key) },
        onClick: () => toggleGame(game, item),
      },
      el("div", { className: "name" }, game.name, " ", game.needs_review ? el("span", { className: "badge warn", text: "À vérifier" }) : null),
      el("div", { className: "muted small", text: `${last} · ${count}` })));
    if (game.needs_review) {
      item.append(el("div", { className: "actions" }, button("C'est vérifié", () => reviewed(game))));
    }
    if (openGame === game.key) loadVersions(game, item);
    return item;
  }));
}

async function reviewed(game) {
  try {
    await api("PATCH", gamePath(game.key), { needs_review: false });
  } catch (e) {
    fail(e);
  }
  refresh();
}

function toggleGame(game, item) {
  if (openGame === game.key) {
    openGame = null;
    const list = item.querySelector(".versions");
    if (list) list.remove();
    item.querySelector(".game-toggle").setAttribute("aria-expanded", "false");
    return;
  }
  openGame = game.key;
  for (const other of document.querySelectorAll("#games .versions")) other.remove();
  item.querySelector(".game-toggle").setAttribute("aria-expanded", "true");
  loadVersions(game, item);
}

async function loadVersions(game, item) {
  try {
    const { snapshots } = await api("GET", `${gamePath(game.key)}/snapshots?limit=50`);
    const old = item.querySelector(".versions");
    const list = el("ul", { className: "list versions" }, ...snapshots.map((s) => versionItem(game, s)));
    if (old) old.replaceWith(list); else item.append(list);
  } catch (e) {
    fail(e);
  }
}

function versionItem(game, snapshot) {
  const current = game.head && game.head.id === snapshot.id;
  const details = [
    REASONS[snapshot.reason] || "Autre",
    snapshot.device_name || "appareil retiré",
    `${snapshot.file_count} fichier${snapshot.file_count > 1 ? "s" : ""}`,
    bytes(snapshot.total_size),
  ].join(" · ");
  return el("li", {},
    el("span", { className: "seq", text: `n° ${snapshot.seq}` }),
    el("div", { className: "grow" },
      el("div", {}, dateTime(snapshot.created_at_ms), " ",
        current ? el("span", { className: "badge ok", text: "Actuelle" }) : null, " ",
        snapshot.pinned ? el("span", { className: "badge", text: "Épinglée" }) : null,
        snapshot.label ? el("span", { className: "muted", text: ` « ${snapshot.label} »` }) : null),
      el("div", { className: "muted small", text: details })),
    el("div", { className: "actions" },
      button(snapshot.pinned ? "Désépingler" : "Épingler", () => pin(game, snapshot)),
      el("a", {
        className: "button",
        text: "Télécharger",
        href: `${gamePath(game.key)}/snapshots/${snapshot.id}/zip`,
        title: "Archive ZIP de cette version",
      })));
}

async function pin(game, snapshot) {
  try {
    await api("PATCH", `${gamePath(game.key)}/snapshots/${snapshot.id}`, { pinned: !snapshot.pinned });
  } catch (e) {
    fail(e);
  }
  refresh();
}

async function saveSettings(event) {
  event.preventDefault();
  const input = $("keep-last");
  const value = Number(input.value);
  const current = Number(input.dataset.current || 0);
  if (value < current) {
    const ok = confirm(`Ne garder que ${value} version${value > 1 ? "s" : ""} par jeu ? Les versions plus anciennes ` +
      "seront supprimées (la version actuelle et les versions épinglées restent).");
    if (!ok) return;
  }
  const message = $("settings-message");
  try {
    const result = await api("PUT", "/admin/api/settings", { default_keep_last: value });
    message.className = "small ok";
    message.textContent = result.deleted_snapshots > 0
      ? `Enregistré. ${result.deleted_snapshots} version(s) supprimée(s).`
      : "Enregistré.";
    message.hidden = false;
  } catch (e) {
    fail(e);
  }
  refresh();
}

async function refresh() {
  try {
    const [status, requests, devices, games] = await Promise.all([
      api("GET", "/admin/api/status"),
      api("GET", "/api/v1/pairing-requests"),
      api("GET", "/api/v1/devices"),
      api("GET", "/api/v1/games"),
    ]);
    renderStatus(status);
    renderRequests(requests.requests);
    renderDevices(devices.devices);
    renderGames(games.games);
  } catch (e) {
    fail(e);
  }
}

async function pollRequests() {
  try {
    const requests = await api("GET", "/api/v1/pairing-requests");
    const before = $("requests").childElementCount;
    renderRequests(requests.requests);
    if (requests.requests.length !== before) refresh();
  } catch (_) {}
}

function stopPolling() {
  if (polling) clearInterval(polling);
  polling = null;
}

async function start() {
  try {
    await api("GET", "/admin/api/status");
  } catch (_) {
    return; // showLogin() déjà appelé si 401
  }
  $("login").hidden = true;
  $("app").hidden = false;
  $("logout").hidden = false;
  await refresh();
  stopPolling();
  polling = setInterval(pollRequests, 3000);
}

document.addEventListener("DOMContentLoaded", () => {
  $("login-form").addEventListener("submit", login);
  $("logout").addEventListener("click", logout);
  $("settings-form").addEventListener("submit", saveSettings);
  document.addEventListener("visibilitychange", () => { if (!document.hidden && !$("app").hidden) refresh(); });
  start();
});
