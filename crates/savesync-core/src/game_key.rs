use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::hash::Sha256;

pub const MAX_SLUG_LEN: usize = 128;
pub const MAX_EPIC_ID_LEN: usize = 128;
pub const MAX_GAME_KEY_LEN: usize = 160;
/// Appid de raccourci non-Steam : calculé d'après le chemin du lanceur, il change d'une machine à l'autre.
pub const STEAM_SHORTCUT_FLAG: u32 = 0x8000_0000;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GameKey {
    Steam(SteamAppId),
    NonSteam(Slug),
    Gog(NonZeroU64),
    Epic(EpicId),
    Custom(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameKeyKind {
    Steam,
    NonSteam,
    Gog,
    Epic,
    Custom,
}

impl GameKeyKind {
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::NonSteam => "nonsteam",
            Self::Gog => "gog",
            Self::Epic => "epic",
            Self::Custom => "custom",
        }
    }
}

impl GameKey {
    pub fn steam(appid: u32) -> Result<Self, GameKeyError> {
        SteamAppId::new(appid).map(Self::Steam)
    }

    pub fn non_steam_from_name(name: &str) -> Self {
        Self::NonSteam(Slug::from_name(name))
    }

    pub fn new_custom() -> Self {
        Self::Custom(Uuid::new_v4())
    }

    pub const fn kind(&self) -> GameKeyKind {
        match self {
            Self::Steam(_) => GameKeyKind::Steam,
            Self::NonSteam(_) => GameKeyKind::NonSteam,
            Self::Gog(_) => GameKeyKind::Gog,
            Self::Epic(_) => GameKeyKind::Epic,
            Self::Custom(_) => GameKeyKind::Custom,
        }
    }
}

impl fmt::Display for GameKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = self.kind().prefix();
        match self {
            Self::Steam(appid) => write!(f, "{prefix}:{}", appid.get()),
            Self::NonSteam(slug) => write!(f, "{prefix}:{}", slug.as_str()),
            Self::Gog(id) => write!(f, "{prefix}:{id}"),
            Self::Epic(id) => write!(f, "{prefix}:{}", id.as_str()),
            Self::Custom(uuid) => write!(f, "{prefix}:{}", uuid.hyphenated()),
        }
    }
}

impl FromStr for GameKey {
    type Err = GameKeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() > MAX_GAME_KEY_LEN {
            return Err(GameKeyError::TooLong(text.len()));
        }
        let (kind, value) = text
            .split_once(':')
            .ok_or_else(|| GameKeyError::MissingKind(text.into()))?;
        let key = match kind {
            "steam" => {
                let appid = parse_decimal::<u32>(value).ok_or_else(|| GameKeyError::InvalidSteamAppId(value.into()))?;
                Self::steam(appid)?
            }
            "nonsteam" => Self::NonSteam(Slug::new(value)?),
            "gog" => Self::Gog(
                parse_decimal::<u64>(value)
                    .and_then(NonZeroU64::new)
                    .ok_or_else(|| GameKeyError::InvalidGogId(value.into()))?,
            ),
            "epic" => Self::Epic(EpicId::new(value)?),
            "custom" => Self::Custom(Uuid::try_parse(value).map_err(|_| GameKeyError::InvalidUuid(value.into()))?),
            other => return Err(GameKeyError::UnknownKind(other.into())),
        };
        if key.to_string() != text {
            return Err(GameKeyError::NotCanonical(text.into()));
        }
        Ok(key)
    }
}

serde_via_str!(GameKey);

fn parse_decimal<T: FromStr>(text: &str) -> Option<T> {
    let canonical =
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && !(text.len() > 1 && text.starts_with('0'));
    if canonical { text.parse().ok() } else { None }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SteamAppId(u32);

impl SteamAppId {
    pub fn new(appid: u32) -> Result<Self, GameKeyError> {
        if appid == 0 {
            Err(GameKeyError::InvalidSteamAppId(appid.to_string()))
        } else if appid & STEAM_SHORTCUT_FLAG != 0 {
            Err(GameKeyError::ShortcutAppId(appid))
        } else {
            Ok(Self(appid))
        }
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Slug(String);

impl Slug {
    pub fn new(text: &str) -> Result<Self, GameKeyError> {
        if !text.is_empty() && slugify(text) == text {
            Ok(Self(text.to_owned()))
        } else {
            Err(GameKeyError::InvalidSlug(text.into()))
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self(slugify(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EpicId(String);

impl EpicId {
    pub fn new(text: &str) -> Result<Self, GameKeyError> {
        let valid = !text.is_empty()
            && text.len() <= MAX_EPIC_ID_LEN
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(GameKeyError::InvalidEpicId(text.into()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Algorithme du prototype pour les noms latins ; les autres écritures sont gardées au lieu d'être perdues.
pub fn slugify(name: &str) -> String {
    let mut current = slugify_once(name);
    // Certains cas Unicode demandent un second passage ; on garantit un point fixe.
    for _ in 0..4 {
        let next = slugify_once(&current);
        if next == current {
            return current;
        }
        current = next;
    }
    hash_slug(name)
}

fn slugify_once(name: &str) -> String {
    let unicode = name.nfkd().any(|c| !c.is_ascii() && c.is_alphanumeric());
    let slug = if unicode {
        let lowered = join_runs(name.nfkc().flat_map(char::to_lowercase), char::is_alphanumeric);
        lowered.nfc().collect()
    } else {
        join_runs(
            name.nfkd().filter(char::is_ascii).map(|c| c.to_ascii_lowercase()),
            |c| c.is_ascii_alphanumeric(),
        )
    };
    if slug.is_empty() {
        hash_slug(name)
    } else {
        truncate_slug(slug)
    }
}

fn join_runs(chars: impl Iterator<Item = char>, keep: impl Fn(char) -> bool) -> String {
    let mut out = String::new();
    let mut separator = false;
    for c in chars {
        if keep(c) {
            if separator && !out.is_empty() {
                out.push('-');
            }
            separator = false;
            out.push(c);
        } else {
            separator = true;
        }
    }
    out
}

fn truncate_slug(mut slug: String) -> String {
    if slug.len() > MAX_SLUG_LEN {
        let mut end = MAX_SLUG_LEN;
        while !slug.is_char_boundary(end) {
            end -= 1;
        }
        slug.truncate(end);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    slug
}

fn hash_slug(name: &str) -> String {
    let normalized: String = name.nfc().collect();
    format!("h-{}", &Sha256::digest(normalized.as_bytes()).to_hex()[..16])
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GameKeyError {
    #[error("clé de jeu « {0} » : préfixe attendu (steam:, nonsteam:, gog:, epic: ou custom:)")]
    MissingKind(String),
    #[error("clé de jeu : type « {0} » inconnu")]
    UnknownKind(String),
    #[error("appid Steam invalide : « {0} »")]
    InvalidSteamAppId(String),
    #[error("appid {0} : raccourci non-Steam, à identifier par nonsteam:<nom>")]
    ShortcutAppId(u32),
    #[error("identifiant GOG invalide : « {0} »")]
    InvalidGogId(String),
    #[error("nom simplifié invalide : « {0} »")]
    InvalidSlug(String),
    #[error("identifiant Epic invalide : « {0} »")]
    InvalidEpicId(String),
    #[error("UUID invalide : « {0} »")]
    InvalidUuid(String),
    #[error("clé de jeu non canonique : « {0} »")]
    NotCanonical(String),
    #[error("clé de jeu trop longue ({0} octets)")]
    TooLong(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(text: &str) -> GameKey {
        let key: GameKey = text.parse().unwrap_or_else(|e| panic!("{text} : {e}"));
        assert_eq!(key.to_string(), text);
        key
    }

    #[test]
    fn canonical_keys_round_trip() {
        assert_eq!(round_trip("steam:620"), GameKey::steam(620).unwrap());
        assert_eq!(round_trip("nonsteam:celeste"), GameKey::non_steam_from_name("Celeste"));
        assert_eq!(round_trip("gog:1207658924").kind(), GameKeyKind::Gog);
        assert_eq!(round_trip("epic:Fortnite").kind(), GameKeyKind::Epic);
        assert_eq!(
            round_trip("custom:6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11").kind(),
            GameKeyKind::Custom
        );
        assert_eq!(round_trip("nonsteam:ведьмак-3").kind(), GameKeyKind::NonSteam);
        let custom = GameKey::new_custom();
        assert_eq!(round_trip(&custom.to_string()), custom);
    }

    #[test]
    fn non_canonical_or_invalid_keys_are_refused() {
        use GameKeyError::*;
        let cases: &[(&str, GameKeyError)] = &[
            ("620", MissingKind("620".into())),
            ("Steam:620", UnknownKind("Steam".into())),
            ("steam:0", InvalidSteamAppId("0".into())),
            ("steam:0620", InvalidSteamAppId("0620".into())),
            ("steam:+620", InvalidSteamAppId("+620".into())),
            ("steam:", InvalidSteamAppId(String::new())),
            ("steam:99999999999", InvalidSteamAppId("99999999999".into())),
            ("steam:3000000000", ShortcutAppId(3_000_000_000)),
            ("gog:0", InvalidGogId("0".into())),
            ("nonsteam:Celeste", InvalidSlug("Celeste".into())),
            ("nonsteam:", InvalidSlug(String::new())),
            ("nonsteam:a--b", InvalidSlug("a--b".into())),
            ("nonsteam:-a", InvalidSlug("-a".into())),
            ("nonsteam:a b", InvalidSlug("a b".into())),
            ("epic:a/b", InvalidEpicId("a/b".into())),
            ("custom:nope", InvalidUuid("nope".into())),
            (
                "custom:6F1C3C4E-1F43-4A6B-9A54-1F0B8A2F6C11",
                NotCanonical("custom:6F1C3C4E-1F43-4A6B-9A54-1F0B8A2F6C11".into()),
            ),
            (
                "custom:6f1c3c4e1f434a6b9a541f0b8a2f6c11",
                NotCanonical("custom:6f1c3c4e1f434a6b9a541f0b8a2f6c11".into()),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(text.parse::<GameKey>().as_ref(), Err(expected), "{text}");
        }
        let long = format!("nonsteam:{}", "a".repeat(200));
        assert_eq!(long.parse::<GameKey>(), Err(TooLong(long.len())));
    }

    #[test]
    fn slugify_ports_the_prototype() {
        let cases = [
            ("Celeste", "celeste"),
            ("Hollow Knight: Silksong", "hollow-knight-silksong"),
            ("Pokémon Légendes Arceus", "pokemon-legendes-arceus"),
            ("  --Hades--  ", "hades"),
            ("Ōkami HD", "okami-hd"),
            ("İstanbul Kebab", "istanbul-kebab"),
            ("Ｆｕｌｌｗｉｄｔｈ", "fullwidth"),
            ("Assassin’s Creed", "assassins-creed"), // ’ disparaît sans séparer, comme dans le prototype
            ("prefix-0", "prefix-0"),
        ];
        for (name, slug) in cases {
            assert_eq!(slugify(name), slug, "{name}");
        }
    }

    #[test]
    fn slugify_keeps_non_latin_names() {
        assert_eq!(slugify("Ведьмак 3"), "ведьмак-3");
        assert_eq!(slugify("東方Project"), "東方project");
        assert_eq!(slugify("Straße"), "straße");
        assert_eq!(slugify("ΕΛΛΗΝΙΚΆ"), "ελληνικά");
    }

    #[test]
    fn slugify_falls_back_to_a_hash() {
        assert_eq!(slugify(""), "h-e3b0c44298fc1c14");
        let symbols = slugify("!!! ???");
        assert!(symbols.starts_with("h-") && symbols.len() == 18, "{symbols}");
        assert_eq!(slugify("!!! ???"), symbols);
    }

    #[test]
    fn slugify_output_is_always_a_valid_slug() {
        let long = "Très long nom ".repeat(30);
        let long_cjk = "日本語のゲーム名".repeat(20);
        let names = [
            "Celeste",
            "東方Project",
            "Ведьмак 3",
            "",
            "!!!",
            long.as_str(),
            long_cjk.as_str(),
            "ǅemal İ ß ﬁ Ⅻ ①",
            "a\u{301}\u{302}\u{303}",
        ];
        for name in names {
            let slug = slugify(name);
            assert!(slug.len() <= MAX_SLUG_LEN, "{name}");
            assert_eq!(slugify(&slug), slug, "point fixe pour {name}");
            assert!(Slug::new(&slug).is_ok(), "{slug}");
            assert!(
                !slug.starts_with('-') && !slug.ends_with('-') && !slug.contains("--"),
                "{slug}"
            );
        }
    }

    #[test]
    fn serde_uses_the_text_form() {
        let key = GameKey::steam(620).unwrap();
        assert_eq!(serde_json::to_string(&key).unwrap(), "\"steam:620\"");
        assert_eq!(
            serde_json::from_str::<GameKey>("\"nonsteam:celeste\"").unwrap().kind(),
            GameKeyKind::NonSteam
        );
        assert!(serde_json::from_str::<GameKey>("\"steam:0\"").is_err());
    }
}
