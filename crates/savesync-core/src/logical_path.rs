use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

pub const MAX_LOGICAL_PATH_LEN: usize = 4096;
pub const MAX_ROOT_NAME_LEN: usize = 32;

pub const NON_ROOT_PLACEHOLDERS: &[&str] = &["game", "storeGameId", "storeUserId", "osUserName"];

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RootToken {
    Root,
    Base,
    Home,
    WinAppData,
    WinLocalAppData,
    WinLocalAppDataLow,
    WinDocuments,
    WinPublic,
    WinProgramData,
    WinDir,
    XdgData,
    XdgConfig,
    WinRegistry,
    /// Gardé tel quel : une app plus récente peut ajouter des jetons sans que le serveur les comprenne.
    Other(String),
}

impl RootToken {
    pub const KNOWN: &'static [RootToken] = &[
        RootToken::Root,
        RootToken::Base,
        RootToken::Home,
        RootToken::WinAppData,
        RootToken::WinLocalAppData,
        RootToken::WinLocalAppDataLow,
        RootToken::WinDocuments,
        RootToken::WinPublic,
        RootToken::WinProgramData,
        RootToken::WinDir,
        RootToken::XdgData,
        RootToken::XdgConfig,
        RootToken::WinRegistry,
    ];

    pub fn name(&self) -> &str {
        match self {
            Self::Root => "root",
            Self::Base => "base",
            Self::Home => "home",
            Self::WinAppData => "winAppData",
            Self::WinLocalAppData => "winLocalAppData",
            Self::WinLocalAppDataLow => "winLocalAppDataLow",
            Self::WinDocuments => "winDocuments",
            Self::WinPublic => "winPublic",
            Self::WinProgramData => "winProgramData",
            Self::WinDir => "winDir",
            Self::XdgData => "xdgData",
            Self::XdgConfig => "xdgConfig",
            Self::WinRegistry => "winRegistry",
            Self::Other(name) => name,
        }
    }

    pub fn from_name(name: &str) -> Result<Self, PathError> {
        if let Some(known) = Self::KNOWN.iter().find(|token| token.name() == name) {
            return Ok(known.clone());
        }
        if NON_ROOT_PLACEHOLDERS.contains(&name) {
            return Err(PathError::PlaceholderNotRoot(name.into()));
        }
        let mut chars = name.chars();
        let well_formed = name.len() <= MAX_ROOT_NAME_LEN
            && chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_alphanumeric());
        if well_formed {
            Ok(Self::Other(name.into()))
        } else {
            Err(PathError::InvalidRoot(
                name.chars().take(MAX_ROOT_NAME_LEN + 8).collect(),
            ))
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

impl fmt::Display for RootToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}>", self.name())
    }
}

/// L'ordre (octets UTF-8 de la forme texte) est celui des entrées d'un manifeste.
#[derive(Clone)]
pub struct LogicalPath {
    full: String,
    root: RootToken,
    root_len: usize,
}

impl LogicalPath {
    pub fn parse(text: &str) -> Result<Self, PathError> {
        if text.len() > MAX_LOGICAL_PATH_LEN * 4 {
            return Err(PathError::TooLong(text.len()));
        }
        let normalized: String = text.replace('\\', "/").nfc().collect();
        let rest = normalized.strip_prefix('<').ok_or(PathError::MissingRoot)?;
        let close = rest.find('>').ok_or(PathError::MissingRoot)?;
        let root = RootToken::from_name(&rest[..close])?;
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Err(PathError::NoComponents);
        }
        let rel = after.strip_prefix('/').ok_or(PathError::ExpectedSeparator)?;
        Self::build(root, rel)
    }

    pub fn new(root: RootToken, rel: &str) -> Result<Self, PathError> {
        if rel.len() > MAX_LOGICAL_PATH_LEN * 4 {
            return Err(PathError::TooLong(rel.len()));
        }
        let normalized: String = rel.replace('\\', "/").nfc().collect();
        Self::build(root, &normalized)
    }

    /// Un composant contenant `/` ou `\` est refusé, pas découpé : `a\b` ne serait pas restaurable ailleurs.
    pub fn from_components<I, S>(root: RootToken, components: I) -> Result<Self, PathError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut rel = String::new();
        for (index, component) in components.into_iter().enumerate() {
            let component = component.as_ref();
            if component.contains(['/', '\\']) {
                return Err(PathError::SeparatorInComponent(component.into()));
            }
            if index > 0 {
                rel.push('/');
            }
            rel.push_str(component);
            if rel.len() > MAX_LOGICAL_PATH_LEN * 4 {
                return Err(PathError::TooLong(rel.len()));
            }
        }
        let normalized: String = rel.nfc().collect();
        Self::build(root, &normalized)
    }

    fn build(root: RootToken, rel: &str) -> Result<Self, PathError> {
        if rel.is_empty() {
            return Err(PathError::NoComponents);
        }
        if rel.starts_with('/') || has_drive_prefix(rel) {
            return Err(PathError::Absolute(rel.chars().take(64).collect()));
        }
        for component in rel.split('/') {
            validate_component(component)?;
        }
        let root_text = root.to_string();
        let full = format!("{root_text}/{rel}");
        if full.len() > MAX_LOGICAL_PATH_LEN {
            return Err(PathError::TooLong(full.len()));
        }
        Ok(Self {
            root_len: root_text.len(),
            full,
            root,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.full
    }

    pub fn root(&self) -> &RootToken {
        &self.root
    }

    pub fn rel(&self) -> &str {
        &self.full[self.root_len + 1..]
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.rel().split('/')
    }

    pub fn file_name(&self) -> &str {
        self.rel().rsplit('/').next().unwrap_or_default()
    }

    pub fn parent_dirs(&self) -> impl Iterator<Item = &str> {
        let full = self.full.as_str();
        full.match_indices('/').skip(1).map(move |(index, _)| &full[..index])
    }

    pub fn case_fold_key(&self) -> String {
        self.full.to_lowercase()
    }

    /// Signalé, pas refusé : une save Linux native peut porter ces noms ; l'agent Windows ne les restaure pas.
    pub fn windows_issues(&self) -> Vec<WindowsIssue> {
        let mut issues = Vec::new();
        for component in self.components() {
            if is_windows_reserved_name(component) {
                issues.push(WindowsIssue::ReservedName(component.into()));
            }
            if let Some(ch) = component.chars().find(|c| WINDOWS_FORBIDDEN_CHARS.contains(c)) {
                issues.push(WindowsIssue::ForbiddenChar {
                    component: component.into(),
                    ch,
                });
            }
            if component.ends_with(['.', ' ']) {
                issues.push(WindowsIssue::TrailingDotOrSpace(component.into()));
            }
        }
        issues
    }

    pub fn is_windows_portable(&self) -> bool {
        self.windows_issues().is_empty()
    }
}

impl PartialEq for LogicalPath {
    fn eq(&self, other: &Self) -> bool {
        self.full == other.full
    }
}

impl Eq for LogicalPath {}

impl Hash for LogicalPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.full.hash(state);
    }
}

impl PartialOrd for LogicalPath {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LogicalPath {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.full.cmp(&other.full)
    }
}

impl fmt::Display for LogicalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.full)
    }
}

impl fmt::Debug for LogicalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LogicalPath({:?})", self.full)
    }
}

impl FromStr for LogicalPath {
    type Err = PathError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

serde_via_str!(LogicalPath);

fn has_drive_prefix(rel: &str) -> bool {
    let bytes = rel.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn validate_component(component: &str) -> Result<(), PathError> {
    if component.is_empty() {
        return Err(PathError::EmptyComponent);
    }
    // Windows retire points et espaces finaux : « ... » ou « .. » suivi d'un espace remonteraient d'un cran.
    if component.trim_end_matches(['.', ' ']).is_empty() {
        return Err(PathError::DotComponent(component.into()));
    }
    if component.chars().any(char::is_control) {
        return Err(PathError::ControlChar);
    }
    if contains_placeholder(component) {
        return Err(PathError::UnresolvedPlaceholder(component.chars().take(64).collect()));
    }
    Ok(())
}

fn contains_placeholder(component: &str) -> bool {
    component.match_indices('<').any(|(start, _)| {
        let rest = &component.as_bytes()[start + 1..];
        let word = rest.iter().take_while(|b| b.is_ascii_alphanumeric()).count();
        word > 0 && rest[0].is_ascii_alphabetic() && rest.get(word) == Some(&b'>')
    })
}

pub const WINDOWS_FORBIDDEN_CHARS: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// Quelle que soit la casse et même avec une extension : `aux.sav` ouvrirait un périphérique.
pub fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or_default().trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    if upper.starts_with("COM") || upper.starts_with("LPT") {
        let tail = &upper[3..];
        return (tail.len() == 1 && tail.as_bytes()[0].is_ascii_digit()) || matches!(tail, "¹" | "²" | "³");
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsIssue {
    ReservedName(String),
    ForbiddenChar { component: String, ch: char },
    TrailingDotOrSpace(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseCollision {
    pub first: LogicalPath,
    pub second: LogicalPath,
}

pub fn case_collisions<'a>(paths: impl IntoIterator<Item = &'a LogicalPath>) -> Vec<CaseCollision> {
    let paths: Vec<&LogicalPath> = paths.into_iter().collect();
    let mut files: BTreeMap<String, &LogicalPath> = BTreeMap::new();
    let mut collisions = Vec::new();
    for path in &paths {
        let key = path.case_fold_key();
        match files.get(&key) {
            Some(previous) if previous.as_str() != path.as_str() => {
                collisions.push(CaseCollision {
                    first: (*previous).clone(),
                    second: (*path).clone(),
                });
            }
            Some(_) => {}
            None => {
                files.insert(key, path);
            }
        }
    }
    for path in &paths {
        let key = path.case_fold_key();
        for (index, _) in key.match_indices('/').skip(1) {
            if let Some(file) = files.get(&key[..index]) {
                collisions.push(CaseCollision {
                    first: (*file).clone(),
                    second: (*path).clone(),
                });
            }
        }
    }
    collisions
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PathError {
    #[error("chemin logique trop long ({0} octets)")]
    TooLong(usize),
    #[error("chemin logique : racine « <jeton> » attendue au début")]
    MissingRoot,
    #[error("chemin logique : jeton de racine « {0} » invalide")]
    InvalidRoot(String),
    #[error("chemin logique : « <{0}> » ne peut pas servir de racine (jeton à résoudre par l'agent)")]
    PlaceholderNotRoot(String),
    #[error("chemin logique : « / » attendu après la racine")]
    ExpectedSeparator,
    #[error("chemin logique : aucun fichier après la racine")]
    NoComponents,
    #[error("chemin absolu refusé : « {0} »")]
    Absolute(String),
    #[error("chemin logique : composant vide (« // » ou « / » final)")]
    EmptyComponent,
    #[error("chemin logique : composant « {0} » refusé (., .. ou équivalent)")]
    DotComponent(String),
    #[error("chemin logique : caractère de contrôle refusé")]
    ControlChar,
    #[error("chemin logique : jeton non résolu dans « {0} »")]
    UnresolvedPlaceholder(String),
    #[error("nom de fichier « {0} » : contient un séparateur")]
    SeparatorInComponent(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> LogicalPath {
        LogicalPath::parse(text).unwrap_or_else(|e| panic!("{text} : {e}"))
    }

    #[test]
    fn parses_ludusavi_style_paths() {
        let p = path("<winAppData>/Celeste/0.celeste");
        assert_eq!(p.root(), &RootToken::WinAppData);
        assert_eq!(p.rel(), "Celeste/0.celeste");
        assert_eq!(p.file_name(), "0.celeste");
        assert_eq!(p.components().collect::<Vec<_>>(), ["Celeste", "0.celeste"]);
        assert_eq!(p.to_string(), "<winAppData>/Celeste/0.celeste");
        for token in RootToken::KNOWN {
            let text = format!("{token}/x.sav");
            assert_eq!(path(&text).root(), token);
        }
    }

    #[test]
    fn normalizes_separators_and_unicode() {
        assert_eq!(
            path("<winAppData>\\Celeste\\0.celeste"),
            path("<winAppData>/Celeste/0.celeste")
        );
        let decomposed = path("<home>/Pok\u{65}\u{301}mon/save");
        assert_eq!(decomposed.as_str(), "<home>/Pok\u{e9}mon/save");
        let built = LogicalPath::new(RootToken::WinDocuments, "My Games\\Hades\\Profile1.sav").unwrap();
        assert_eq!(built.as_str(), "<winDocuments>/My Games/Hades/Profile1.sav");
        let from_parts = LogicalPath::from_components(RootToken::XdgData, ["東方", "セーブ.dat"]).unwrap();
        assert_eq!(from_parts.as_str(), "<xdgData>/東方/セーブ.dat");
    }

    #[test]
    fn refuses_traversal_and_absolute_paths() {
        use PathError::*;
        let cases: &[(&str, PathError)] = &[
            ("<home>/../etc/passwd", DotComponent("..".into())),
            ("<home>/a/../b", DotComponent("..".into())),
            ("<home>/./a", DotComponent(".".into())),
            ("<home>/.../a", DotComponent("...".into())),
            ("<home>/.. /a", DotComponent(".. ".into())),
            ("<home>\\..\\a", DotComponent("..".into())),
            ("/etc/passwd", MissingRoot),
            ("C:\\Users\\x", MissingRoot),
            ("<home>//etc", Absolute("/etc".into())),
            ("<home>/C:/Windows", Absolute("C:/Windows".into())),
            ("<home>/c:foo", Absolute("c:foo".into())),
            ("<home>/a//b", EmptyComponent),
            ("<home>/a/", EmptyComponent),
            ("<home>", NoComponents),
            ("<home>/", NoComponents),
            ("<home>x", ExpectedSeparator),
            ("<home/x", MissingRoot),
            ("<Home>/x", InvalidRoot("Home".into())),
            ("<win app>/x", InvalidRoot("win app".into())),
            ("<storeUserId>/x", PlaceholderNotRoot("storeUserId".into())),
            (
                "<root>/userdata/<storeUserId>/620",
                UnresolvedPlaceholder("<storeUserId>".into()),
            ),
            ("<home>/a\nb", ControlChar),
            ("<home>/a\0b", ControlChar),
        ];
        for (text, expected) in cases {
            assert_eq!(LogicalPath::parse(text).as_ref(), Err(expected), "{text:?}");
        }
        assert_eq!(
            LogicalPath::from_components(RootToken::Home, ["a\\b"]),
            Err(SeparatorInComponent("a\\b".into()))
        );
        assert_eq!(
            LogicalPath::from_components(RootToken::Home, ["a", "", "b"]),
            Err(EmptyComponent)
        );
        assert_eq!(
            LogicalPath::from_components(RootToken::Home, Vec::<&str>::new()),
            Err(NoComponents)
        );
        let long = format!("<home>/{}a", "a/".repeat(2100));
        assert!(matches!(LogicalPath::parse(&long), Err(TooLong(_))));
    }

    #[test]
    fn accepts_unusual_but_valid_names() {
        path("<home>/.hidden/.config");
        assert_eq!(
            LogicalPath::parse("<home>/a<b>/x"),
            Err(PathError::UnresolvedPlaceholder("a<b>".into()))
        );
        path("<home>/a<1>/x");
        path("<home>/<>/x");
        path("<home>/ espace devant");
        let future = path("<steamCloudRoot>/x");
        assert_eq!(future.root(), &RootToken::Other("steamCloudRoot".into()));
        assert!(!future.root().is_known());
    }

    #[test]
    fn placeholder_detection_is_precise() {
        assert!(contains_placeholder("<b>"));
        assert!(contains_placeholder("x<storeUserId>y"));
        assert!(!contains_placeholder("<1>"));
        assert!(!contains_placeholder("<>"));
        assert!(!contains_placeholder("a<b"));
        assert!(!contains_placeholder("<<"));
    }

    #[test]
    fn windows_reserved_names() {
        for name in [
            "aux", "AUX", "aux.sav", "Con.txt", "nul", "com1", "COM9.log", "lpt0", "COM¹", "lpt³.x",
        ] {
            assert!(is_windows_reserved_name(name), "{name}");
        }
        for name in [
            "auxiliary.sav",
            "console",
            "com10",
            "lpt",
            "com",
            "x.aux",
            "nul_save",
            "COMa",
            ".con",
        ] {
            assert!(!is_windows_reserved_name(name), "{name}");
        }
        assert!(is_windows_reserved_name("CON .txt"));
    }

    #[test]
    fn windows_issues_are_reported_not_refused() {
        let p = path("<home>/saves./aux.sav");
        assert_eq!(
            p.windows_issues(),
            [
                WindowsIssue::TrailingDotOrSpace("saves.".into()),
                WindowsIssue::ReservedName("aux.sav".into())
            ]
        );
        let p = path("<xdgData>/jeu/partie 12:30?.sav");
        assert_eq!(
            p.windows_issues(),
            [WindowsIssue::ForbiddenChar {
                component: "partie 12:30?.sav".into(),
                ch: ':'
            }]
        );
        assert!(path("<winAppData>/Celeste/0.celeste").is_windows_portable());
    }

    #[test]
    fn detects_case_collisions() {
        let paths = [
            path("<home>/Save.dat"),
            path("<home>/save.dat"),
            path("<home>/É/x"),
            path("<home>/é"),
            path("<home>/Data"),
            path("<home>/data/slot1"),
            path("<home>/other"),
        ];
        let found = case_collisions(&paths);
        let pairs: Vec<(&str, &str)> = found.iter().map(|c| (c.first.as_str(), c.second.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("<home>/Save.dat", "<home>/save.dat"),
                ("<home>/é", "<home>/É/x"),
                ("<home>/Data", "<home>/data/slot1"),
            ]
        );
        assert!(case_collisions(&[path("<home>/a"), path("<home>/b")]).is_empty());
        assert!(case_collisions(&[path("<home>/a"), path("<base>/A")]).is_empty());
    }

    #[test]
    fn parent_dirs_and_ordering() {
        let p = path("<home>/a/b/c");
        assert_eq!(p.parent_dirs().collect::<Vec<_>>(), ["<home>/a", "<home>/a/b"]);
        assert_eq!(path("<home>/x").parent_dirs().count(), 0);
        let mut paths = [
            path("<home>/b"),
            path("<home>/a/z"),
            path("<home>/a-b"),
            path("<base>/z"),
        ];
        paths.sort();
        let sorted: Vec<&str> = paths.iter().map(LogicalPath::as_str).collect();
        assert_eq!(sorted, ["<base>/z", "<home>/a-b", "<home>/a/z", "<home>/b"]);
    }

    #[test]
    fn serde_uses_the_text_form() {
        let p = path("<winLocalAppDataLow>/Team Cherry/Hollow Knight/user1.dat");
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(json, "\"<winLocalAppDataLow>/Team Cherry/Hollow Knight/user1.dat\"");
        assert_eq!(serde_json::from_str::<LogicalPath>(&json).unwrap(), p);
        assert!(serde_json::from_str::<LogicalPath>("\"<home>/../x\"").is_err());
    }
}
