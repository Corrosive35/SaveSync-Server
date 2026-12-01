use std::cmp::Ordering;
use std::fmt;

use thiserror::Error;

use crate::hash::Sha256;
use crate::logical_path::{LogicalPath, RootToken};

pub const HIVE: &str = "HKEY_CURRENT_USER";
pub const FILE_EXTENSION: &str = ".reg";
pub const HEADER: &str = "Windows Registry Editor Version 5.00";

pub const REG_NONE: u32 = 0;
pub const REG_SZ: u32 = 1;
pub const REG_EXPAND_SZ: u32 = 2;
pub const REG_BINARY: u32 = 3;
pub const REG_DWORD: u32 = 4;
pub const REG_MULTI_SZ: u32 = 7;
pub const REG_QWORD: u32 = 11;

const BOM: [u8; 2] = [0xFF, 0xFE];

/// Lancement de programmes, associations, politiques, certificats, réglages de Wine et de Steam : jamais restaurés.
const DENIED: &[&[&str]] = &[
    &["Software", "Classes"],
    &["Software", "Policies"],
    &["Software", "Wine"],
    &["Software", "Valve", "Steam"],
    &["Software", "Microsoft", "Windows"],
    &["Software", "Microsoft", "Windows NT"],
    &["Software", "Microsoft", "Command Processor"],
    &["Software", "Microsoft", "Office"],
    &["Software", "Microsoft", "Office test"],
    &["Software", "Microsoft", "Internet Explorer"],
    &["Software", "Microsoft", "Ctf"],
    &["Software", "Microsoft", "Windows Script"],
    &["Software", "Microsoft", "Windows Script Host"],
    &["Software", "Microsoft", "PowerShell"],
    &["Software", "Microsoft", ".NETFramework"],
    &["Software", "Microsoft", "Active Setup"],
    &["Software", "Microsoft", "SystemCertificates"],
];

/// Comparaison du registre : sans tenir compte de la casse, caractère par caractère (pas de « ß » → « SS »).
pub fn fold(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        })
        .collect()
}

pub fn same_name(a: &str, b: &str) -> bool {
    a == b || fold(a) == fold(b)
}

pub fn compare_names(a: &str, b: &str) -> Ordering {
    fold(a).cmp(&fold(b)).then_with(|| a.cmp(b))
}

fn compare_paths(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        match compare_names(x, y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    a.len().cmp(&b.len())
}

pub fn utf16_units(bytes: &[u8]) -> Option<Vec<u16>> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    rest.is_empty()
        .then(|| pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect())
}

pub fn is_valid_key_name(name: &str) -> bool {
    !name.trim_end_matches(['.', ' ']).is_empty() && !name.contains('\\') && !name.chars().any(char::is_control)
}

pub fn is_valid_value_name(name: &str) -> bool {
    !name.chars().any(char::is_control)
}

#[derive(Debug, Clone)]
pub struct RegistryKeyPath {
    components: Vec<String>,
    logical: LogicalPath,
}

impl RegistryKeyPath {
    pub fn new<I, S>(components: I) -> Result<Self, RegistryError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let components: Vec<String> = components.into_iter().map(|c| c.as_ref().to_owned()).collect();
        let shown = || format!("{HIVE}\\{}", components.join("\\"));
        if components.len() < 2 || fold(&components[0]) != fold("Software") {
            return Err(RegistryError::OutsideSoftware(shown()));
        }
        if let Some(bad) = components.iter().find(|c| !is_valid_key_name(c) || c.contains('/')) {
            return Err(RegistryError::InvalidName(bad.clone()));
        }
        if is_denied(&components) {
            return Err(RegistryError::Denied(shown()));
        }
        let mut parts = Vec::with_capacity(components.len() + 1);
        parts.push(HIVE.to_owned());
        parts.extend(components.iter().cloned());
        if let Some(last) = parts.last_mut() {
            last.push_str(FILE_EXTENSION);
        }
        let logical = LogicalPath::from_components(RootToken::WinRegistry, &parts)
            .map_err(|e| RegistryError::InvalidPath(format!("{} ({e})", shown())))?;
        let mut components: Vec<String> = logical.components().skip(1).map(str::to_owned).collect();
        if let Some(last) = components.last_mut() {
            last.truncate(last.len() - FILE_EXTENSION.len());
        }
        Ok(Self { components, logical })
    }

    /// Forme du manifeste Ludusavi : `HKEY_CURRENT_USER/Software/Éditeur/Jeu` (`\` accepté aussi).
    pub fn parse(text: &str) -> Result<Self, RegistryError> {
        let normalized = text.replace('\\', "/");
        let mut parts = normalized.split('/').filter(|p| !p.is_empty());
        match parts.next() {
            Some(hive) if fold(hive) == HIVE => Self::new(parts),
            _ => Err(RegistryError::OutsideSoftware(text.chars().take(200).collect())),
        }
    }

    pub fn from_logical(path: &LogicalPath) -> Result<Self, RegistryError> {
        let invalid = || RegistryError::InvalidPath(path.to_string());
        if *path.root() != RootToken::WinRegistry {
            return Err(invalid());
        }
        let mut components: Vec<&str> = path.components().collect();
        if components.first() != Some(&HIVE) {
            return Err(RegistryError::OutsideSoftware(path.to_string()));
        }
        components.remove(0);
        let last = components.pop().ok_or_else(invalid)?;
        let name = last.strip_suffix(FILE_EXTENSION).ok_or_else(invalid)?;
        components.push(name);
        let key = Self::new(components)?;
        if key.logical != *path {
            return Err(invalid());
        }
        Ok(key)
    }

    pub fn logical_path(&self) -> &LogicalPath {
        &self.logical
    }

    pub fn components(&self) -> &[String] {
        &self.components
    }

    pub fn subkey(&self) -> String {
        self.components.join("\\")
    }

    /// Vrai pour la clé elle-même et pour toutes ses sous-clés.
    pub fn contains(&self, components: &[String]) -> bool {
        components.len() >= self.components.len()
            && self.components.iter().zip(components).all(|(a, b)| same_name(a, b))
    }

    pub fn same_key(&self, other: &Self) -> bool {
        self.components.len() == other.components.len() && self.contains(&other.components)
    }
}

impl PartialEq for RegistryKeyPath {
    fn eq(&self, other: &Self) -> bool {
        self.components == other.components
    }
}

impl Eq for RegistryKeyPath {}

impl fmt::Display for RegistryKeyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{HIVE}\\{}", self.subkey())
    }
}

fn is_denied(components: &[String]) -> bool {
    let key: Vec<String> = components.iter().map(|c| fold(c)).collect();
    let software = fold("Software");
    let wow = fold("Wow6432Node");
    DENIED.iter().any(|rule| {
        let rule: Vec<String> = rule.iter().map(|c| fold(c)).collect();
        let mut under_wow = vec![software.clone(), wow.clone()];
        under_wow.extend(rule[1..].iter().cloned());
        [rule, under_wow].iter().any(|rule| {
            let shared = rule.len().min(key.len());
            key[..shared] == rule[..shared]
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegValue {
    pub name: String,
    pub kind: u32,
    pub data: Vec<u8>,
}

impl RegValue {
    pub fn string(name: &str, text: &str) -> Self {
        Self::text(name, REG_SZ, text)
    }

    pub fn text(name: &str, kind: u32, text: &str) -> Self {
        let mut data: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        data.extend([0, 0]);
        Self {
            name: name.into(),
            kind,
            data,
        }
    }

    pub fn dword(name: &str, value: u32) -> Self {
        Self {
            name: name.into(),
            kind: REG_DWORD,
            data: value.to_le_bytes().to_vec(),
        }
    }

    pub fn binary(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.into(),
            kind: REG_BINARY,
            data: data.to_vec(),
        }
    }

    /// Chaîne terminée par un seul zéro, sans caractère de contrôle : écrite entre guillemets.
    pub fn as_clean_text(&self) -> Option<String> {
        let units = utf16_units(&self.data)?;
        let (last, body) = units.split_last()?;
        if *last != 0 || body.contains(&0) {
            return None;
        }
        let text = String::from_utf16(body).ok()?;
        (!text.chars().any(char::is_control)).then_some(text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegKey {
    /// Relatif à la clé exportée : vide pour la clé elle-même.
    pub path: Vec<String>,
    pub values: Vec<RegValue>,
}

/// Une clé et ses sous-clés, sous forme canonique : même état, mêmes octets, même empreinte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryExport {
    root: RegistryKeyPath,
    keys: Vec<RegKey>,
}

impl RegistryExport {
    /// Trie, ajoute la clé exportée et les clés intermédiaires, refuse doublons et noms non représentables.
    pub fn new(root: RegistryKeyPath, keys: Vec<RegKey>) -> Result<Self, RegistryError> {
        let mut all: Vec<RegKey> = Vec::with_capacity(keys.len() + 1);
        for mut key in keys {
            if let Some(bad) = key.path.iter().find(|c| !is_valid_key_name(c)) {
                return Err(RegistryError::InvalidName(bad.clone()));
            }
            if let Some(bad) = key.values.iter().find(|v| !is_valid_value_name(&v.name)) {
                return Err(RegistryError::InvalidName(bad.name.clone()));
            }
            key.values.sort_by(|a, b| compare_names(&a.name, &b.name));
            if let Some(pair) = key
                .values
                .windows(2)
                .find(|pair| same_name(&pair[0].name, &pair[1].name))
            {
                return Err(RegistryError::Duplicate(format!("valeur « {} »", pair[1].name)));
            }
            all.push(key);
        }
        let mut implied = Vec::new();
        for key in &all {
            for depth in 0..key.path.len() {
                implied.push(key.path[..depth].to_vec());
            }
        }
        if all.is_empty() {
            implied.push(Vec::new());
        }
        for path in implied {
            if !all.iter().any(|k| same_path(&k.path, &path)) {
                all.push(RegKey {
                    path,
                    values: Vec::new(),
                });
            }
        }
        all.sort_by(|a, b| compare_paths(&a.path, &b.path));
        if let Some(pair) = all.windows(2).find(|pair| same_path(&pair[0].path, &pair[1].path)) {
            return Err(RegistryError::Duplicate(format!("clé « {} »", pair[1].path.join("\\"))));
        }
        Ok(Self { root, keys: all })
    }

    pub fn empty(root: RegistryKeyPath) -> Self {
        Self {
            root,
            keys: vec![RegKey {
                path: Vec::new(),
                values: Vec::new(),
            }],
        }
    }

    pub fn root(&self) -> &RegistryKeyPath {
        &self.root
    }

    pub fn keys(&self) -> &[RegKey] {
        &self.keys
    }

    pub fn value_count(&self) -> usize {
        self.keys.iter().map(|k| k.values.len()).sum()
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(HEADER);
        out.push_str("\r\n\r\n");
        let root = self.root.to_string();
        for key in &self.keys {
            out.push('[');
            out.push_str(&root);
            for component in &key.path {
                out.push('\\');
                out.push_str(component);
            }
            out.push_str("]\r\n");
            for value in &key.values {
                write_value(&mut out, value);
                out.push_str("\r\n");
            }
            out.push_str("\r\n");
        }
        out
    }

    /// Comme un export de `regedit` : UTF-16LE avec BOM.
    pub fn to_bytes(&self) -> Vec<u8> {
        let text = self.to_text();
        let mut bytes = Vec::with_capacity(2 + text.len() * 2);
        bytes.extend(BOM);
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    }

    pub fn sha256(&self) -> Sha256 {
        Sha256::digest(self.to_bytes())
    }

    /// Seule la forme canonique est acceptée.
    pub fn parse(bytes: &[u8]) -> Result<Self, RegistryError> {
        let body = bytes.strip_prefix(&BOM).ok_or(RegistryError::NotCanonical)?;
        let units = utf16_units(body).ok_or(RegistryError::NotCanonical)?;
        let text = String::from_utf16(&units).map_err(|_| RegistryError::NotCanonical)?;
        let export = parse_text(&text)?;
        if export.to_bytes() != bytes {
            return Err(RegistryError::NotCanonical);
        }
        Ok(export)
    }
}

fn same_path(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_name(x, y))
}

fn write_quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
}

fn write_value(out: &mut String, value: &RegValue) {
    if value.name.is_empty() {
        out.push('@');
    } else {
        write_quoted(out, &value.name);
    }
    out.push('=');
    match value.kind {
        REG_SZ => {
            if let Some(text) = value.as_clean_text() {
                write_quoted(out, &text);
                return;
            }
        }
        REG_DWORD if value.data.len() == 4 => {
            let number = u32::from_le_bytes([value.data[0], value.data[1], value.data[2], value.data[3]]);
            out.push_str(&format!("dword:{number:08x}"));
            return;
        }
        _ => {}
    }
    if value.kind == REG_BINARY {
        out.push_str("hex:");
    } else {
        out.push_str(&format!("hex({:x}):", value.kind));
    }
    let hex: Vec<String> = value.data.iter().map(|b| format!("{b:02x}")).collect();
    out.push_str(&hex.join(","));
}

fn parse_text(text: &str) -> Result<RegistryExport, RegistryError> {
    let malformed = |what: &str| RegistryError::Malformed(what.into());
    let mut lines = text.split("\r\n");
    if lines.next() != Some(HEADER) || lines.next() != Some("") {
        return Err(malformed("en-tête attendu"));
    }
    let mut root: Option<(RegistryKeyPath, String)> = None;
    let mut keys: Vec<RegKey> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let path = match &root {
                None => {
                    let key = RegistryKeyPath::parse(inner)?;
                    let shown = key.to_string();
                    root = Some((key, shown));
                    Vec::new()
                }
                Some((_, shown)) => {
                    let rest = inner
                        .strip_prefix(shown.as_str())
                        .and_then(|r| r.strip_prefix('\\'))
                        .ok_or_else(|| malformed("clé hors de la clé exportée"))?;
                    rest.split('\\').map(str::to_owned).collect()
                }
            };
            keys.push(RegKey {
                path,
                values: Vec::new(),
            });
            continue;
        }
        let key = keys.last_mut().ok_or_else(|| malformed("valeur hors d'une clé"))?;
        key.values.push(parse_value(line)?);
    }
    let (root, _) = root.ok_or_else(|| malformed("aucune clé"))?;
    RegistryExport::new(root, keys)
}

fn parse_quoted(text: &str) -> Result<(String, &str), RegistryError> {
    let malformed = || RegistryError::Malformed("chaîne entre guillemets".into());
    let mut chars = text.strip_prefix('"').ok_or_else(malformed)?.char_indices();
    let mut out = String::new();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &text[index + 2..])),
            '\\' => match chars.next() {
                Some((_, escaped @ ('"' | '\\'))) => out.push(escaped),
                _ => return Err(malformed()),
            },
            other => out.push(other),
        }
    }
    Err(malformed())
}

fn parse_value(line: &str) -> Result<RegValue, RegistryError> {
    let malformed = |what: &str| RegistryError::Malformed(what.into());
    let (name, rest) = match line.strip_prefix("@=") {
        Some(rest) => (String::new(), rest),
        None => {
            let (name, rest) = parse_quoted(line)?;
            (name, rest.strip_prefix('=').ok_or_else(|| malformed("« = » attendu"))?)
        }
    };
    if rest.starts_with('"') {
        let (text, after) = parse_quoted(rest)?;
        if !after.is_empty() {
            return Err(malformed("texte après la chaîne"));
        }
        return Ok(RegValue::string(&name, &text));
    }
    if let Some(hex) = rest.strip_prefix("dword:") {
        if hex.len() != 8 {
            return Err(malformed("dword"));
        }
        let number = u32::from_str_radix(hex, 16).map_err(|_| malformed("dword"))?;
        return Ok(RegValue::dword(&name, number));
    }
    let (kind, bytes) = if let Some(bytes) = rest.strip_prefix("hex:") {
        (REG_BINARY, bytes)
    } else {
        let inner = rest.strip_prefix("hex(").ok_or_else(|| malformed("type de valeur"))?;
        let (kind, bytes) = inner.split_once("):").ok_or_else(|| malformed("type de valeur"))?;
        (
            u32::from_str_radix(kind, 16).map_err(|_| malformed("type de valeur"))?,
            bytes,
        )
    };
    let data = if bytes.is_empty() {
        Vec::new()
    } else {
        bytes
            .split(',')
            .map(|b| {
                if b.len() == 2 {
                    u8::from_str_radix(b, 16).map_err(|_| malformed("octet"))
                } else {
                    Err(malformed("octet"))
                }
            })
            .collect::<Result<_, _>>()?
    };
    Ok(RegValue { name, kind, data })
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RegistryError {
    #[error("registre : seule la branche HKEY_CURRENT_USER\\Software est prise en charge ({0})")]
    OutsideSoftware(String),
    #[error("registre : clé refusée par sécurité ({0})")]
    Denied(String),
    #[error("registre : nom « {0} » non pris en charge")]
    InvalidName(String),
    #[error("registre : chemin « {0} » invalide")]
    InvalidPath(String),
    #[error("registre : {0} en double")]
    Duplicate(String),
    #[error("export de registre illisible : {0}")]
    Malformed(String),
    #[error("export de registre non canonique")]
    NotCanonical,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> RegistryKeyPath {
        RegistryKeyPath::parse(text).unwrap_or_else(|e| panic!("{text} : {e}"))
    }

    fn sample() -> RegistryExport {
        RegistryExport::new(
            key("HKEY_CURRENT_USER/Software/Éditeur/Jeu"),
            vec![
                RegKey {
                    path: vec!["Profils".into(), "Slot 1".into()],
                    values: vec![
                        RegValue::binary("Données", &[0, 1, 0xfe, 0xff]),
                        RegValue::dword("Niveau", 42),
                    ],
                },
                RegKey {
                    path: Vec::new(),
                    values: vec![
                        RegValue::string("Nom", "Ana \"la\" C:\\Jeux"),
                        RegValue::string("", "défaut"),
                        RegValue::text("Chemin", REG_EXPAND_SZ, "%APPDATA%"),
                        RegValue {
                            name: "Grand".into(),
                            kind: REG_QWORD,
                            data: 7u64.to_le_bytes().to_vec(),
                        },
                        RegValue::text("Liste", REG_MULTI_SZ, "a\0b\0"),
                        RegValue {
                            name: "Sans fin".into(),
                            kind: REG_SZ,
                            data: vec![b'x', 0],
                        },
                        RegValue::string("Vide", ""),
                    ],
                },
            ],
        )
        .unwrap()
    }

    /// Vecteur de référence : si ce test casse, le format stocké a changé.
    const GOLDEN: &str = concat!(
        "Windows Registry Editor Version 5.00\r\n\r\n",
        "[HKEY_CURRENT_USER\\Software\\Éditeur\\Jeu]\r\n",
        "@=\"défaut\"\r\n",
        "\"Chemin\"=hex(2):25,00,41,00,50,00,50,00,44,00,41,00,54,00,41,00,25,00,00,00\r\n",
        "\"Grand\"=hex(b):07,00,00,00,00,00,00,00\r\n",
        "\"Liste\"=hex(7):61,00,00,00,62,00,00,00,00,00\r\n",
        "\"Nom\"=\"Ana \\\"la\\\" C:\\\\Jeux\"\r\n",
        "\"Sans fin\"=hex(1):78,00\r\n",
        "\"Vide\"=\"\"\r\n",
        "\r\n",
        "[HKEY_CURRENT_USER\\Software\\Éditeur\\Jeu\\Profils]\r\n",
        "\r\n",
        "[HKEY_CURRENT_USER\\Software\\Éditeur\\Jeu\\Profils\\Slot 1]\r\n",
        "\"Données\"=hex:00,01,fe,ff\r\n",
        "\"Niveau\"=dword:0000002a\r\n",
        "\r\n",
    );
    const GOLDEN_HASH: &str = "d81c7475c340d680d915a46d661a262c0cb7f1fcf2467e9cbc52272b3498464d";

    #[test]
    fn canonical_text_is_stable() {
        let export = sample();
        assert_eq!(export.to_text(), GOLDEN);
        let bytes = export.to_bytes();
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        assert_eq!(bytes.len(), 2 + GOLDEN.encode_utf16().count() * 2);
        assert_eq!(export.sha256().to_hex(), GOLDEN_HASH);
        assert_eq!(RegistryExport::parse(&bytes).unwrap(), export);
    }

    #[test]
    fn order_and_case_do_not_depend_on_the_source() {
        let a = sample();
        let mut keys = a.keys().to_vec();
        keys.reverse();
        for key in &mut keys {
            key.values.reverse();
        }
        let b = RegistryExport::new(a.root().clone(), keys).unwrap();
        assert_eq!(a.to_bytes(), b.to_bytes());

        let sorted = RegistryExport::new(
            key("HKEY_CURRENT_USER/Software/X"),
            vec![
                RegKey {
                    path: vec!["b".into()],
                    values: Vec::new(),
                },
                RegKey {
                    path: vec!["A_".into()],
                    values: Vec::new(),
                },
                RegKey {
                    path: vec!["a".into()],
                    values: vec![RegValue::dword("z", 1), RegValue::dword("Y", 2)],
                },
            ],
        )
        .unwrap();
        let names: Vec<String> = sorted.keys().iter().map(|k| k.path.join("\\")).collect();
        assert_eq!(names, ["", "a", "A_", "b"]);
        assert_eq!(sorted.keys()[1].values[0].name, "Y");
    }

    #[test]
    fn refuses_duplicates_and_unrepresentable_names() {
        let root = key("HKEY_CURRENT_USER/Software/X");
        let twice = RegistryExport::new(
            root.clone(),
            vec![RegKey {
                path: Vec::new(),
                values: vec![RegValue::dword("Score", 1), RegValue::dword("SCORE", 2)],
            }],
        );
        assert!(matches!(twice, Err(RegistryError::Duplicate(_))));
        let keys = RegistryExport::new(
            root.clone(),
            vec![
                RegKey {
                    path: vec!["Sub".into()],
                    values: Vec::new(),
                },
                RegKey {
                    path: vec!["sub".into()],
                    values: Vec::new(),
                },
            ],
        );
        assert!(matches!(keys, Err(RegistryError::Duplicate(_))));
        let control = RegistryExport::new(
            root.clone(),
            vec![RegKey {
                path: Vec::new(),
                values: vec![RegValue::dword("a\nb", 1)],
            }],
        );
        assert!(matches!(control, Err(RegistryError::InvalidName(_))));
        let slash = RegistryExport::new(
            root,
            vec![RegKey {
                path: vec!["a\\b".into()],
                values: Vec::new(),
            }],
        );
        assert!(matches!(slash, Err(RegistryError::InvalidName(_))));
    }

    #[test]
    fn only_the_canonical_form_is_read() {
        let bytes = sample().to_bytes();
        let text = String::from_utf16(&utf16_units(&bytes[2..]).unwrap()).unwrap();
        let encode = |text: &str| -> Vec<u8> {
            let mut out = vec![0xFF, 0xFE];
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            out
        };
        assert_eq!(RegistryExport::parse(&encode(&text)).unwrap(), sample());
        for tampered in [
            text.replace("\r\n", "\n"),
            text.replace("dword:0000002a", "dword:0000002A"),
            text.replace(
                "@=\"défaut\"\r\n\"Chemin\"",
                "\"Chemin\"=hex(2):00,00\r\n@=\"défaut\"\r\n\"Chemin\"",
            ),
            text.replace("Windows Registry Editor Version 5.00", "REGEDIT4"),
            text.replace("hex:00,01,fe,ff", "hex:00,01,fe,ff,"),
            text.replace("Software\\Éditeur\\Jeu\\Profils]", "Software\\Autre]"),
        ] {
            assert!(RegistryExport::parse(&encode(&tampered)).is_err(), "{tampered}");
        }
        assert_eq!(RegistryExport::parse(text.as_bytes()), Err(RegistryError::NotCanonical));
        assert!(RegistryExport::parse(&[0xFF, 0xFE, 0x41]).is_err());
    }

    /// Contenu d'une version venu du réseau : jamais de panique, et seule la forme canonique passe.
    #[test]
    fn random_bytes_are_refused_without_panic() {
        let mut seed: u64 = 0x5a7e_0000_dead_beef;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let good = sample().to_bytes();
        for round in 0..500 {
            let mut bytes = good.clone();
            if round % 2 == 0 {
                for _ in 0..1 + next() % 6 {
                    let at = (next() as usize) % bytes.len();
                    bytes[at] = next() as u8;
                }
            } else {
                bytes.truncate(2 + (next() as usize) % (good.len() - 2));
                bytes.extend((0..next() % 64).map(|_| next() as u8));
            }
            if let Ok(export) = RegistryExport::parse(&bytes) {
                assert_eq!(export.to_bytes(), bytes);
            }
        }
    }

    #[test]
    fn clean_strings_only_between_quotes() {
        assert_eq!(RegValue::string("x", "abc").as_clean_text().as_deref(), Some("abc"));
        let cases: [Vec<u8>; 5] = [
            vec![],
            vec![b'a', 0],
            vec![b'a', 0, 0],
            vec![b'a', 0, 0, 0, 0, 0],
            vec![b'\n', 0, 0, 0],
        ];
        for data in cases {
            let value = RegValue {
                name: "x".into(),
                kind: REG_SZ,
                data: data.clone(),
            };
            assert_eq!(value.as_clean_text(), None, "{data:?}");
        }
        let lone_surrogate = RegValue {
            name: "x".into(),
            kind: REG_SZ,
            data: vec![0x00, 0xd8, 0, 0],
        };
        assert_eq!(lone_surrogate.as_clean_text(), None);
    }

    #[test]
    fn key_paths_and_logical_paths() {
        let k = key("HKEY_CURRENT_USER/Software/Éditeur/Jeu");
        assert_eq!(k.to_string(), "HKEY_CURRENT_USER\\Software\\Éditeur\\Jeu");
        assert_eq!(k.subkey(), "Software\\Éditeur\\Jeu");
        assert_eq!(
            k.logical_path().as_str(),
            "<winRegistry>/HKEY_CURRENT_USER/Software/Éditeur/Jeu.reg"
        );
        assert_eq!(*k.logical_path().root(), RootToken::WinRegistry);
        assert_eq!(RegistryKeyPath::from_logical(k.logical_path()).unwrap(), k);
        assert_eq!(key("hkey_current_user\\Software\\Éditeur\\Jeu"), k);
        assert!(k.same_key(&key("HKEY_CURRENT_USER/software/ÉDITEUR/jeu")));
        assert!(k.contains(&["Software".into(), "éditeur".into(), "JEU".into(), "Slot".into()]));
        assert!(!k.contains(&["Software".into(), "Éditeur".into()]));
        let dotted = key("HKEY_CURRENT_USER/Software/Jeu.reg");
        assert_eq!(dotted.logical_path().file_name(), "Jeu.reg.reg");
        assert_eq!(RegistryKeyPath::from_logical(dotted.logical_path()).unwrap(), dotted);

        for bad in [
            "<winRegistry>/HKEY_CURRENT_USER/Software/Jeu",
            "<winRegistry>/HKEY_LOCAL_MACHINE/Software/Jeu.reg",
            "<winRegistry>/hkey_current_user/Software/Jeu.reg",
            "<winRegistry>/HKEY_CURRENT_USER/Jeu.reg",
            "<winAppData>/HKEY_CURRENT_USER/Software/Jeu.reg",
            "<winRegistry>/HKEY_CURRENT_USER/Software/Microsoft/Windows/CurrentVersion/Run.reg",
        ] {
            let path = LogicalPath::parse(bad).unwrap();
            assert!(RegistryKeyPath::from_logical(&path).is_err(), "{bad}");
        }
    }

    #[test]
    fn dangerous_keys_are_refused() {
        for denied in [
            "HKEY_CURRENT_USER/Software/Microsoft/Windows/CurrentVersion/Run",
            "HKEY_CURRENT_USER/Software/Microsoft/Windows/CurrentVersion/RunOnce",
            "HKEY_CURRENT_USER/SOFTWARE/microsoft/windows/currentversion/policies/Explorer",
            "HKEY_CURRENT_USER/Software/Microsoft/Windows NT/CurrentVersion/Winlogon",
            "HKEY_CURRENT_USER/Software/Classes/exefile/shell/open/command",
            "HKEY_CURRENT_USER/Software/Policies/Microsoft",
            "HKEY_CURRENT_USER/Software/Microsoft/Command Processor",
            "HKEY_CURRENT_USER/Software/Wine/DllOverrides",
            "HKEY_CURRENT_USER/Software/Microsoft/Office test/Special/Perf",
            "HKEY_CURRENT_USER/Software/Microsoft/Windows Script/Settings",
            "HKEY_CURRENT_USER/Software/Microsoft/SystemCertificates/Root/Certificates",
            "HKEY_CURRENT_USER/Software/Valve/Steam",
            "HKEY_CURRENT_USER/Software/Valve",
            "HKEY_CURRENT_USER/Software/Wow6432Node/Microsoft/SystemCertificates/CA",
            "HKEY_CURRENT_USER/Software/Wow6432Node/Microsoft/Windows/CurrentVersion/Run",
            "HKEY_CURRENT_USER/Software/Wow6432Node",
            "HKEY_CURRENT_USER/Software/Microsoft",
            "HKEY_CURRENT_USER/Software",
        ] {
            assert!(RegistryKeyPath::parse(denied).is_err(), "{denied}");
        }
        assert!(matches!(
            RegistryKeyPath::parse("HKEY_LOCAL_MACHINE/Software/Studio/Jeu"),
            Err(RegistryError::OutsideSoftware(_))
        ));
        assert!(matches!(
            RegistryKeyPath::parse("HKEY_CURRENT_USER/Environment"),
            Err(RegistryError::OutsideSoftware(_))
        ));
        for allowed in [
            "HKEY_CURRENT_USER/Software/Microsoft/Microsoft Games/Freecell",
            "HKEY_CURRENT_USER/Software/Valve/Half-Life/Settings",
            "HKEY_CURRENT_USER/Software/Unity/UnityEditor",
            "HKEY_CURRENT_USER/Software/Studio/Jeu: édition spéciale",
        ] {
            assert!(RegistryKeyPath::parse(allowed).is_ok(), "{allowed}");
        }
        for unrepresentable in [
            "HKEY_CURRENT_USER/Software/Studio/..",
            "HKEY_CURRENT_USER/Software/Studio/<game>",
            "HKEY_CURRENT_USER/Software/Studio/a\tb",
        ] {
            assert!(RegistryKeyPath::parse(unrepresentable).is_err(), "{unrepresentable}");
        }
    }
}
