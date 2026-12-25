use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

use crate::ids::DeviceId;
use crate::logical_path::{LogicalPath, PathError, RootToken};
use crate::time::UnixMillis;

pub const MAX_SAVE_PATTERN_LEN: usize = 512;
pub const MAX_SAVE_LOCATIONS: usize = 32;

/// Programmes, scripts et raccourcis : jamais déposés d'office sur un appareil.
pub const PROGRAM_EXTENSIONS: &[&str] = &[
    "exe", "dll", "com", "bat", "cmd", "ps1", "vbs", "js", "lnk", "scr", "msi", "so", "sh", "desktop", "asi", "pyd",
    "jar", "dylib", "cpl", "ocx", "asar", "psm1", "psd1", "ps1xml", "hta", "reg", "url", "py", "pyw", "pyc", "rpy",
    "rpyc", "x86_64", "x86", "appimage", "run", "wsf", "vbe", "jse", "pif", "msc", "service", "command",
];

pub const SECRET_EXTENSIONS: &[&str] = &[
    "kdbx", "key", "pem", "p12", "pfx", "ovpn", "wallet", "kwl", "ppk", "keystore", "jks",
];

/// Refusés à n'importe quelle profondeur, sous n'importe quelle racine.
pub const SENSITIVE_NAMES: &[&str] = &[
    "savesync",
    "autostart",
    "autostart-scripts",
    "startup",
    "start menu",
    ".ssh",
    ".gnupg",
    ".aws",
    "keyrings",
    "kwalletd",
    "kwallet",
    "keepassxc",
    "bitwarden",
    "1password",
    "systemd",
    "environment.d",
    "dbus-1",
    "plasma-workspace",
    "windowspowershell",
    "powershell",
    "mozilla",
    "thunderbird",
    "chromium",
    "google-chrome",
    "microsoft-edge",
    "bravesoftware",
    "vivaldi",
    "opera software",
    "discord",
    "discordcanary",
    "discordptb",
    "config.vdf",
    "loginusers.vdf",
    "localconfig.vdf",
];

/// Refusés comme premier dossier de `<xdgConfig>` ou sous `<home>/.config`.
pub const SENSITIVE_CONFIG_DIRS: &[&str] = &[
    "gh", "rclone", "git", "fish", "nvim", "i3", "sway", "hypr", "labwc", "openbox", "niri",
];

const SENSITIVE_SEQUENCES: &[&[&str]] = &[
    &["google", "chrome"],
    &["microsoft", "edge"],
    &["appdata", "roaming", "microsoft"],
    &["appdata", "local", "microsoft"],
    &["appdata", "locallow", "microsoft"],
];

/// Dossiers communs à beaucoup de jeux ou de programmes : ils ne suffisent pas à désigner un jeu.
pub const GENERIC_DIRS: &[&str] = &[
    "documents",
    "my documents",
    "desktop",
    "downloads",
    "pictures",
    "videos",
    "music",
    "my games",
    "saved games",
    "savedgames",
    "savegames",
    "saves",
    "save",
    "savedata",
    "data",
    "appdata",
    "local",
    "locallow",
    "roaming",
    ".local",
    "share",
    ".config",
    "config",
    "library",
    "application support",
    "preferences",
    "containers",
    "userdata",
    "steam",
    "steamapps",
    "compatdata",
    "common",
    "pfx",
    "drive_c",
    "users",
    "steamuser",
    "public",
    "programdata",
    "games",
    "remote",
    "default",
];

/// Motif d'emplacement de saves : un [`LogicalPath`] dont les composants admettent `*`, `?` et `**` (seul dans son
/// composant).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SavePattern(LogicalPath);

impl SavePattern {
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        let path = LogicalPath::parse(text)?;
        if path.as_str().len() > MAX_SAVE_PATTERN_LEN {
            return Err(PatternError::TooLong(path.as_str().len()));
        }
        if *path.root() == RootToken::WinRegistry {
            return Err(PatternError::Registry);
        }
        for component in path.components() {
            if component.contains("**") && component != "**" {
                return Err(PatternError::RecursiveWildcard(component.into()));
            }
            // `:` ouvre un flux NTFS ; `[` et `{` élargiraient le motif dans un matcher qui les comprend.
            if let Some(ch) = component.chars().find(|c| matches!(c, ':' | '[' | '{')) {
                return Err(PatternError::ForbiddenChar(ch));
            }
            if is_short_name(component) {
                return Err(PatternError::ShortName(component.into()));
            }
        }
        if is_too_broad(path.root(), &path.components().collect::<Vec<_>>()) {
            return Err(PatternError::TooBroad);
        }
        Ok(Self(path))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn root(&self) -> &RootToken {
        self.0.root()
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.components()
    }

    /// Prudent : un joker placé avant le premier dossier propre au jeu ne doit pouvoir valoir aucun nom refusé ; après
    /// lui, seules les suites refusées et l'extension écrite comptent. Les fichiers trouvés restent à vérifier un par
    /// un avec [`is_sensitive_path`].
    pub fn is_sensitive(&self) -> bool {
        let components: Vec<&str> = self.0.components().collect();
        let anchor = anchor_index(self.0.root(), &components).unwrap_or(components.len());
        let account = steam_account_wildcard(self.0.root(), &components);
        let parts: Vec<Part> = components
            .iter()
            .enumerate()
            .map(|(index, c)| {
                let mut part = Part::new(c, true);
                part.free = part.wildcard && (index > anchor || (account && index == 1));
                part
            })
            .collect();
        is_sensitive_parts(self.0.root(), &parts)
    }
}

pub fn is_sensitive_path(path: &LogicalPath) -> bool {
    let parts: Vec<Part> = path.components().map(|c| Part::new(c, false)).collect();
    is_sensitive_parts(path.root(), &parts)
}

/// Comme Windows : NFKC (`ſ` devient `s`), casse ignorée, points et espaces finaux retirés.
pub fn normalize_component(component: &str) -> String {
    let folded: String = component.nfkc().collect::<String>().to_lowercase();
    folded.trim_end_matches(['.', ' ']).to_owned()
}

fn is_literal(component: &str) -> bool {
    !component.contains(['*', '?'])
}

/// `MICROS~1` : nom court 8.3 qui désigne un autre dossier.
fn is_short_name(component: &str) -> bool {
    let chars: Vec<char> = component.chars().collect();
    chars
        .windows(2)
        .any(|w| w[0] == '~' && (w[1].is_ascii_digit() || matches!(w[1], '*' | '?')))
}

/// Premier composant sans joker propre au jeu ; sous `<base>`, tout composant sans joker l'est.
fn anchor_index(root: &RootToken, components: &[&str]) -> Option<usize> {
    components.iter().position(|c| {
        is_literal(c) && (*root == RootToken::Base || !GENERIC_DIRS.contains(&normalize_component(c).as_str()))
    })
}

/// `<root>/userdata/*/620/…` : le joker ne désigne qu'un compte Steam, l'appid sert d'ancre.
fn steam_account_wildcard(root: &RootToken, components: &[&str]) -> bool {
    *root == RootToken::Root
        && components.len() > 3
        && normalize_component(components[0]) == "userdata"
        && components[1] != "**"
        && components[1].chars().all(|c| matches!(c, '*' | '?'))
        && components[2].chars().all(|c| c.is_ascii_digit())
}

/// `save*.dat` : extension écrite, sans joker.
fn has_written_extension(component: &str) -> bool {
    component
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty() && is_literal(ext))
}

fn is_too_broad(root: &RootToken, components: &[&str]) -> bool {
    let first_recursive = components.iter().position(|c| *c == "**");
    let end = first_recursive.unwrap_or(components.len());
    if anchor_index(root, components).is_some_and(|anchor| anchor < end) {
        return false;
    }
    !(*root == RootToken::Base
        && first_recursive.is_none()
        && components.last().is_some_and(|last| has_written_extension(last)))
}

#[derive(Clone, Copy)]
enum Tok {
    Char(char),
    One,
    Star,
}

#[derive(Clone, Copy)]
enum Want {
    Char(char),
    Any,
    Digit,
    DigitsOrDots,
    Trail,
}

impl Want {
    fn repeats(self) -> bool {
        matches!(self, Self::Any | Self::DigitsOrDots | Self::Trail)
    }

    fn accepts(self, tok: Tok) -> bool {
        let Tok::Char(c) = tok else { return true };
        match self {
            Self::Char(d) => c == d,
            Self::Any => true,
            Self::Digit => c.is_ascii_digit(),
            Self::DigitsOrDots => c.is_ascii_digit() || c == '.',
            Self::Trail => c == '.' || c == ' ',
        }
    }
}

/// Le joker peut-il produire au moins un nom accepté par `target` ?
fn can_match(glob: &[Tok], target: &[Want]) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![(0, 0)];
    while let Some((i, j)) = stack.pop() {
        if !seen.insert((i, j)) {
            continue;
        }
        if i == glob.len() && target[j..].iter().all(|w| w.repeats()) {
            return true;
        }
        if target.get(j).is_some_and(|w| w.repeats()) {
            stack.push((i, j + 1));
        }
        if matches!(glob.get(i), Some(Tok::Star)) {
            stack.push((i + 1, j));
        }
        if let (Some(&tok), Some(&want)) = (glob.get(i), target.get(j))
            && want.accepts(tok)
        {
            let next_i = if matches!(tok, Tok::Star) { i } else { i + 1 };
            let next_j = if want.repeats() { j } else { j + 1 };
            stack.push((next_i, next_j));
        }
    }
    false
}

fn literal(text: &str) -> impl Iterator<Item = Want> + '_ {
    text.chars().map(Want::Char)
}

struct Part {
    text: String,
    tokens: Vec<Tok>,
    recursive: bool,
    wildcard: bool,
    free: bool,
}

impl Part {
    fn new(component: &str, glob: bool) -> Self {
        let text = normalize_component(component);
        let wildcard = glob && !is_literal(&text);
        let tokens = text
            .chars()
            .map(|c| match c {
                '*' if wildcard => Tok::Star,
                '?' if wildcard => Tok::One,
                c => Tok::Char(c),
            })
            .collect();
        Self {
            recursive: wildcard && text == "**",
            text,
            tokens,
            wildcard,
            free: false,
        }
    }

    fn could_be(&self, name: &str) -> bool {
        !self.free && self.could_be_strict(name)
    }

    fn could_be_strict(&self, name: &str) -> bool {
        if self.recursive {
            return false;
        }
        let target: Vec<Want> = literal(name).chain([Want::Trail]).collect();
        can_match(&self.tokens, &target)
    }

    fn could_be_any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.could_be(name))
    }

    fn could_start_with(&self, prefix: &str) -> bool {
        if self.recursive || self.free {
            return false;
        }
        let target: Vec<Want> = literal(prefix).chain([Want::Any]).collect();
        can_match(&self.tokens, &target)
    }

    /// Pour un joker, seule l'extension écrite (après le dernier point) compte : `*`, `save*` ou `profile*.*` valent
    /// un dossier entier, que seul le contrôle par fichier peut trancher. `*.*` et `*.ex?` sont refusés.
    fn could_have_sensitive_extension(&self) -> bool {
        if self.recursive {
            return false;
        }
        let ext_target = |ext: &str| -> Vec<Want> { literal(ext).chain([Want::Trail]).collect() };
        if !self.wildcard {
            let library: Vec<Want> = [Want::Any]
                .into_iter()
                .chain(literal(".so."))
                .chain([Want::Digit, Want::DigitsOrDots, Want::Trail])
                .collect();
            let whole = |ext: &str| -> Vec<Want> {
                [Want::Any, Want::Char('.')]
                    .into_iter()
                    .chain(ext_target(ext))
                    .collect()
            };
            return can_match(&self.tokens, &library)
                || PROGRAM_EXTENSIONS
                    .iter()
                    .chain(SECRET_EXTENSIONS)
                    .any(|ext| can_match(&self.tokens, &whole(ext)));
        }
        let Some(dot) = self.text.rfind('.') else {
            return false;
        };
        let (stem, ext) = (&self.text[..dot], &self.text[dot + 1..]);
        let ext_tokens = &self.tokens[self.text[..dot + 1].chars().count()..];
        let digits = [Want::Digit, Want::DigitsOrDots, Want::Trail];
        if stem.ends_with(".so") && can_match(ext_tokens, &digits) {
            return true;
        }
        let pure = |text: &str| text.chars().all(|c| matches!(c, '*' | '?'));
        if pure(ext) && !pure(stem) {
            return false;
        }
        PROGRAM_EXTENSIONS
            .iter()
            .chain(SECRET_EXTENSIONS)
            .any(|e| can_match(ext_tokens, &ext_target(e)))
    }
}

fn is_sensitive_parts(root: &RootToken, parts: &[Part]) -> bool {
    if *root == RootToken::WinDir {
        return true;
    }
    if parts.iter().any(|part| part.could_be_any(SENSITIVE_NAMES)) {
        return true;
    }
    if SENSITIVE_SEQUENCES.iter().any(|sequence| {
        parts.windows(sequence.len()).any(|window| {
            window
                .iter()
                .zip(sequence.iter())
                .all(|(part, name)| part.could_be_strict(name))
        })
    }) {
        return true;
    }
    let at = |index: usize| parts.get(index);
    let sensitive_root = match root {
        RootToken::WinAppData
        | RootToken::WinLocalAppData
        | RootToken::WinLocalAppDataLow
        | RootToken::WinProgramData => at(0).is_some_and(|p| p.could_be("microsoft")),
        RootToken::XdgConfig => at(0).is_some_and(|p| p.could_be_any(SENSITIVE_CONFIG_DIRS)),
        RootToken::Root => {
            at(0).is_some_and(|p| p.could_be("config"))
                || (at(0).is_some_and(|p| p.could_be("userdata")) && at(2).is_some_and(|p| p.could_be("config")))
                || parts.iter().any(|p| p.could_start_with("ssfn"))
        }
        RootToken::Home => {
            has_hidden_component(parts)
                || (at(0).is_some_and(|p| p.text == ".config")
                    && at(1).is_some_and(|p| p.could_be_any(SENSITIVE_CONFIG_DIRS)))
        }
        _ => false,
    };
    sensitive_root || parts.last().is_some_and(Part::could_have_sensitive_extension)
}

fn has_hidden_component(parts: &[Part]) -> bool {
    let allowed_dir = |part: Option<&Part>| part.is_some_and(|x| !x.wildcard && !x.text.starts_with('.'));
    let exempt_first = parts.first().is_some_and(|first| !first.wildcard)
        && match parts.first().map(|p| p.text.as_str()) {
            Some(".config") => allowed_dir(parts.get(1)),
            Some(".local") => parts.get(1).is_some_and(|p| p.text == "share") && allowed_dir(parts.get(2)),
            _ => false,
        };
    parts
        .iter()
        .enumerate()
        .filter(|(index, _)| !(*index == 0 && exempt_first))
        .any(|(_, part)| part.could_start_with("."))
}

impl fmt::Display for SavePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for SavePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SavePattern({:?})", self.as_str())
    }
}

impl FromStr for SavePattern {
    type Err = PatternError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

serde_via_str!(SavePattern);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatternError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("motif d'emplacement trop long ({0} octets, {MAX_SAVE_PATTERN_LEN} au plus)")]
    TooLong(usize),
    #[error("motif d'emplacement : le registre Windows n'est pas accepté")]
    Registry,
    #[error("motif d'emplacement : « ** » doit être seul dans son composant (« {0} »)")]
    RecursiveWildcard(String),
    #[error("motif d'emplacement : caractère « {0} » refusé")]
    ForbiddenChar(char),
    #[error("motif d'emplacement : nom court Windows refusé (« {0} »)")]
    ShortName(String),
    #[error("motif d'emplacement trop large : il faut un dossier ou un fichier propre au jeu, sans joker")]
    TooBroad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveLocationKind {
    Save,
    DeviceLocal,
    Ignore,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationSource {
    Manifest,
    SteamCloud,
    User,
    Learned,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveLocation {
    pub pattern: SavePattern,
    pub kind: SaveLocationKind,
    pub source: LocationSource,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<DeviceId>,
    pub added_at_ms: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSaveLocation {
    pub pattern: SavePattern,
    pub kind: SaveLocationKind,
    pub source: LocationSource,
    #[serde(default)]
    pub confirmed: bool,
}

/// Un emplacement illisible (motif qu'une version plus récente accepte) est écarté, pas toute la liste.
pub fn lenient_locations<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<SaveLocation>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item {
        Known(SaveLocation),
        Other(serde::de::IgnoredAny),
    }
    let items = Option::<Vec<Item>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| match item {
            Item::Known(location) => Some(location),
            Item::Other(_) => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> SavePattern {
        SavePattern::parse(text).unwrap_or_else(|e| panic!("{text} : {e}"))
    }

    #[test]
    fn reference_vector() {
        let location = SaveLocation {
            pattern: pattern("<winAppData>/Geoplanetical/saves/*.gsav"),
            kind: SaveLocationKind::Save,
            source: LocationSource::SteamCloud,
            confirmed: true,
            added_by: Some("6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap()),
            added_at_ms: UnixMillis(1_766_361_600_000),
        };
        let expected = r#"{"pattern":"<winAppData>/Geoplanetical/saves/*.gsav","kind":"save","source":"steam_cloud","confirmed":true,"added_by":"6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11","added_at_ms":1766361600000}"#;
        assert_eq!(serde_json::to_string(&location).unwrap(), expected);
        assert_eq!(serde_json::from_str::<SaveLocation>(expected).unwrap(), location);
        assert!(!location.pattern.is_sensitive());

        let new = NewSaveLocation {
            pattern: location.pattern.clone(),
            kind: SaveLocationKind::DeviceLocal,
            source: LocationSource::User,
            confirmed: false,
        };
        assert_eq!(
            serde_json::to_string(&new).unwrap(),
            r#"{"pattern":"<winAppData>/Geoplanetical/saves/*.gsav","kind":"device_local","source":"user","confirmed":false}"#
        );
    }

    #[test]
    fn accepted_patterns() {
        for text in [
            "<winAppData>/Geoplanetical/saves/*.gsav",
            "<winDocuments>/My Games/Hades/Saves/**",
            "<winDocuments>/My Games/Hades/*/slot?.sav",
            "<home>/.local/share/Celeste/Saves/?.celeste",
            "<home>/.config/unity3d/Team/Jeu/prefs",
            "<home>/Documents/Celeste/**",
            "<xdgData>/Jeu/**/slot*.sav",
            "<winAppData>/Jeu/saves/*",
            "<base>/game/saves/*.save",
            "<base>/Saves/**",
            "<base>/save1.dat",
            "<root>/userdata/12345678/620/remote/*",
            "<root>/userdata/*/620/remote/**",
            "<root>/userdata/?*/1145360/remote/*.sav",
            "<winAppData>/Jeu/save*",
            "<winAppData>/Jeu/s*",
            "<winAppData>/Jeu/*.sav*",
            "<winAppData>/Jeu/profile*.*",
            "<winAppData>/Jeu/x.*",
            "<winAppData>/Jeu/*/x.sav",
            "<base>/*.sav",
            "<base>/save*.dat",
            "<steamCloudRoot>/Jeu/x",
        ] {
            let parsed = pattern(text);
            assert_eq!(parsed.as_str(), text);
            assert!(!parsed.is_sensitive(), "{text}");
        }
        assert_eq!(pattern("<winAppData>\\Jeu\\*.sav").as_str(), "<winAppData>/Jeu/*.sav");
    }

    #[test]
    fn refused_patterns() {
        use PatternError::*;
        let cases: &[(&str, PatternError)] = &[
            ("<home>/**", TooBroad),
            ("<winDocuments>/*", TooBroad),
            ("<home>/*/*.sav", TooBroad),
            ("<winDocuments>/*.kdbx", TooBroad),
            ("<home>/Documents/**", TooBroad),
            ("<home>/Documents", TooBroad),
            ("<winDocuments>/My Games/**", TooBroad),
            ("<winDocuments>/My Games/*/Saves/**", TooBroad),
            ("<root>/userdata/**", TooBroad),
            ("<home>/**/Celeste/x", TooBroad),
            ("<base>/**", TooBroad),
            ("<base>/*", TooBroad),
            ("<base>/*.*", TooBroad),
            ("<base>/*/**", TooBroad),
            ("<base>/**/x.sav", TooBroad),
            ("<winAppData>/Jeu/a**", RecursiveWildcard("a**".into())),
            ("<winAppData>/Jeu/***", RecursiveWildcard("***".into())),
            ("<winRegistry>/HKEY_CURRENT_USER/Software/Jeu.reg", Registry),
            ("<winAppData>/Jeu/x.exe::$DATA", ForbiddenChar(':')),
            ("<winAppData>/Jeu/x.sav:flux", ForbiddenChar(':')),
            ("<home>/[.]ssh/x", ForbiddenChar('[')),
            ("<home>/Jeu/{a,b}", ForbiddenChar('{')),
            ("<winAppData>/MICROS~1/Credentials/x", ShortName("MICROS~1".into())),
            ("<winAppData>/JEU~?/x", ShortName("JEU~?".into())),
            ("<home>/../x", Path(PathError::DotComponent("..".into()))),
            ("<home>/a//b", Path(PathError::EmptyComponent)),
            ("/etc/passwd", Path(PathError::MissingRoot)),
            (
                "<home>/<game>/x",
                Path(PathError::UnresolvedPlaceholder("<game>".into())),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(SavePattern::parse(text).as_ref(), Err(expected), "{text:?}");
        }
        let long = format!("<home>/Jeu/{}", "a".repeat(MAX_SAVE_PATTERN_LEN));
        assert!(matches!(SavePattern::parse(&long), Err(TooLong(_))));
        assert!(serde_json::from_str::<SavePattern>("\"<home>/**\"").is_err());
        pattern("<home>/Jeu~/x");
    }

    #[test]
    fn sensitive_patterns() {
        for text in [
            "<home>/.bashrc",
            "<home>/.profile",
            "<home>/.config/autostart/x.desktop",
            "<home>/.config/autostart/x",
            "<winDocuments>/Coffre/*.kdbx",
            "<winDocuments>/Coffre/*.KDBX",
            "<winDocuments>/Coffre/x.k?bx",
            "<winAppData>/Jeu/*.ex?",
            "<winAppData>/Jeu/*.*",
            "<home>/Jeu/lib*.so.?",
            "<winLocalAppData>/Google/*/User Data/**",
            "<home>/AppData/Local/Microsoft/*/x",
            "<winAppData>/Jeu/*.KEY",
            "<home>/.ssh/id_ed25519",
            "<home>/.local/share/keyrings/login.keyring",
            "<home>/.local/state/Jeu/x",
            "<home>/.local/bin/jeu",
            "<home>/.local/share/savesync/agent.sqlite",
            "<home>/.local/share/*/x.sav",
            "<home>/.config/SaveSync/config.toml",
            "<home>/.config/.hidden/x",
            "<home>/.config/systemd/user/jeu.service",
            "<home>/.config/fish/config.fish",
            "<home>/.config/git/config",
            "<home>/.steam/x",
            "<home>/Jeu/.cache/x",
            "<home>/*/x.sav",
            "<home>/.mozilla/firefox/x",
            "<winAppData>/Mozilla/Firefox/Profiles/x",
            "<winLocalAppData>/Google/Chrome/User Data/x",
            "<winLocalAppData>/Microsoft/Edge/User Data/x",
            "<winLocalAppData>/BraveSoftware/x",
            "<winAppData>/Microsoft/Windows/Start Menu/Programs/Startup/x.lnk",
            "<winAppData>/Microsoft/Credentials/x",
            "<home>/AppData/Roaming/Microsoft/x",
            "<xdgConfig>/autostart/x",
            "<xdgConfig>/savesync/config.toml",
            "<xdgData>/savesync/x",
            "<xdgData>/dbus-1/services/x",
            "<xdgData>/applications/x.desktop",
            "<winAppData>/Jeu/plugin.dll",
            "<home>/Jeu/libjeu.so.1",
            "<winAppData>/Jeu/vpn.ovpn",
            "<winAppData>/Jeu/*.exe",
            "<root>/ssfn1234567890",
            "<root>/userdata/12345678/config/x",
            "<winDocuments>/PowerShell/profile.txt",
            "<winProgramData>/Microsoft/x",
            "<winDir>/System32/drivers/etc/hosts",
            "<winAppData>/Jeu/Savesync/x",
        ] {
            assert!(pattern(text).is_sensitive(), "{text}");
        }
        let file = LogicalPath::parse("<home>/.config/autostart/x.desktop").unwrap();
        assert!(is_sensitive_path(&file));
        let save = LogicalPath::parse("<winAppData>/Geoplanetical/saves/1.gsav").unwrap();
        assert!(!is_sensitive_path(&save));
        let odd = LogicalPath::parse("<winAppData>/Jeu/*.sav").unwrap();
        assert!(!is_sensitive_path(&odd), "dans un chemin réel, `*` est un caractère");
        let not_a_library = LogicalPath::parse("<winAppData>/Jeu/x.so.sav").unwrap();
        assert!(!is_sensitive_path(&not_a_library));
    }

    #[test]
    fn wildcards_are_checked_against_the_lists() {
        let tokens = |text: &str| Part::new(text, true).tokens;
        let name = |n: &str| literal(n).chain([Want::Trail]).collect::<Vec<_>>();
        assert!(can_match(&tokens("micro*"), &name("microsoft")));
        assert!(can_match(&tokens("microsoft?"), &name("microsoft")));
        assert!(can_match(&tokens("*"), &name("savesync")));
        assert!(!can_match(&tokens("micro?"), &name("microsoft")));
        assert!(!can_match(&tokens("*.sav"), &name("savesync")));
        for name in SENSITIVE_NAMES {
            let first = name.chars().next().unwrap();
            let glob = format!("{first}*");
            assert!(Part::new(&glob, true).could_be(name), "{glob} / {name}");
        }
        for ext in PROGRAM_EXTENSIONS.iter().chain(SECRET_EXTENSIONS) {
            let file = pattern(&format!("<winAppData>/Jeu/x.{ext}"));
            assert!(file.is_sensitive(), "{ext}");
            let glob = pattern(&format!("<winAppData>/Jeu/*.{}?", &ext[..ext.len() - 1]));
            assert!(glob.is_sensitive(), "{glob}");
        }
    }

    #[test]
    fn unknown_values_are_tolerated() {
        let json = r#"{"pattern":"<home>/Jeu/x","kind":"cloud_only","source":"ai","added_at_ms":1}"#;
        let location: SaveLocation = serde_json::from_str(json).unwrap();
        assert_eq!(location.kind, SaveLocationKind::Unknown);
        assert_eq!(location.source, LocationSource::Unknown);
        assert!(!location.confirmed);
        assert_eq!(location.added_by, None);
        let back = serde_json::to_value(&location).unwrap();
        assert!(back.get("added_by").is_none());
    }
}
