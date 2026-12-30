//! Texte des Kerns: Englisch ist der Quelltext, die übrigen Sprachen kommen aus `Language/*.dlf` (nur was hier
//! vorkommt). Schlüssel = CRC32 des englischen Texts, `;` leitet einen Kommentar ein.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Sprachen außer Englisch, `CURRENT` zählt ab 1.
const BUILTIN: [(&str, &str); 6] = [
    ("de", include_str!("../Language/German.dlf")),
    ("es", include_str!("../Language/Spanish.dlf")),
    ("fr", include_str!("../Language/French.dlf")),
    ("it", include_str!("../Language/Italian.dlf")),
    ("nl", include_str!("../Language/Dutch.dlf")),
    ("pt", include_str!("../Language/Portuguese.dlf")),
];
static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn key_of(english: &str) -> u32 {
    crc32fast::hash(english.as_bytes())
}

fn parse(text: &str) -> HashMap<u32, String> {
    text.lines()
        .filter(|l| !l.starts_with(';'))
        .filter_map(|l| {
            let (k, v) = l.trim_end_matches('\r').split_once('=')?;
            Some((u32::from_str_radix(k.trim(), 16).ok()?, v.replace("\\n", "\n")))
        })
        .collect()
}

/// Sprache der Meldungen ("de-DE", "fr"), Unbekanntes ist Englisch.
pub fn set_language(code: &str) {
    CURRENT.store(BUILTIN.iter().position(|(c, _)| code.starts_with(c)).map_or(0, |i| i + 1), Ordering::Relaxed);
}

fn is_english() -> bool {
    CURRENT.load(Ordering::Relaxed) == 0
}

/// Zahlen- und Datumsformat nach der Programmsprache.
#[derive(Clone, Debug)]
pub struct Region {
    pub comma: bool,
    /// chrono-Muster für das kurze Datum, z. B. "%d.%m.%Y".
    pub date: String,
}

impl Region {
    pub fn from_parts(decimal: &str, short_date: &str) -> Region {
        Region { comma: decimal.trim() == ",", date: chrono_date(short_date) }
    }
}

/// Windows-Muster ("dd.MM.yyyy") in ein chrono-Muster ("%d.%m.%Y"). Tag und Monat immer
/// zweistellig, damit die Spalte in der Dateiliste bündig bleibt.
pub fn chrono_date(pattern: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut n = 1;
        while i + n < chars.len() && chars[i + n] == c {
            n += 1;
        }
        match c {
            'y' => out.push_str(if n >= 3 { "%Y" } else { "%y" }),
            'M' if n >= 3 => out.push_str("%b"),
            'M' => out.push_str("%m"),
            'd' if n >= 3 => out.push_str("%a"),
            'd' => out.push_str("%d"),
            '\'' => {
                // Text in Hochkommas wörtlich übernehmen.
                let end = chars[i + 1..].iter().position(|&x| x == '\'').map(|p| i + 1 + p).unwrap_or(chars.len());
                out.extend(chars[i + 1..end].iter());
                i = end + 1;
                continue;
            }
            '%' => out.push_str(&"%%".repeat(n)),
            _ => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

pub fn region() -> Region {
    let code = CURRENT.load(Ordering::Relaxed).checked_sub(1).map_or("en", |i| BUILTIN[i].0);
    match code {
        "en" => Region::from_parts(".", "yyyy-MM-dd"),
        "de" => Region::from_parts(",", "dd.MM.yyyy"),
        "nl" => Region::from_parts(",", "dd-MM-yyyy"),
        _ => Region::from_parts(",", "dd/MM/yyyy"),
    }
}

/// Dezimalkomma (Größen wie "4,10 MB").
pub fn decimal_comma() -> bool {
    region().comma
}

/// Übersetzung von `english`, ohne Kennzeichen für Tastenkürzel (`&x`).
pub fn tr(english: &str) -> String {
    static TABLES: [OnceLock<HashMap<u32, String>>; BUILTIN.len()] = [const { OnceLock::new() }; BUILTIN.len()];
    let index = CURRENT.load(Ordering::Relaxed).checked_sub(1);
    let found = index.and_then(|i| TABLES[i].get_or_init(|| parse(BUILTIN[i].1)).get(&key_of(english)));
    strip_amp(found.map_or(english, String::as_str))
}

/// Translate a template and fill `%s` / `%d` placeholders in order.
pub fn trf(english: &str, args: &[&str]) -> String {
    fill(&tr(english), args)
}

pub fn fill(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut it = args.iter();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.peek() {
                Some('s') | Some('d') => {
                    chars.next();
                    out.push_str(it.next().copied().unwrap_or(""));
                    continue;
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

pub fn strip_amp(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Jeder Text aus `tr("...")` und `trf("...")` hat eine Übersetzung.
    #[test]
    fn every_text_is_translated() {
        let tables = BUILTIN.map(|(code, text)| (code, parse(text)));
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut missing = std::collections::BTreeSet::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "rs")) {
            let src = std::fs::read_to_string(e.path()).unwrap();
            let code = src.split("mod tests {").next().unwrap_or("");
            for (start, _) in code.match_indices("tr(\"").chain(code.match_indices("trf(\"")) {
                // nicht push_str("...") und Ähnliches
                if code[..start].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = &code[start..];
                let text = rest.split('"').nth(1).unwrap_or("");
                for (code, _) in tables.iter().filter(|(_, t)| !t.contains_key(&key_of(text))) {
                    missing.insert(format!("{code}: {text}"));
                }
            }
        }
        missing.retain(|t| t[4..].chars().any(char::is_alphabetic));
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn german_on_request() {
        assert_eq!(tr("SFTP Connection Ready"), "SFTP Connection Ready");
        assert_eq!(fill("%s zu %d", &["a", "1"]), "a zu 1");
        assert_eq!(strip_amp("&Ja && nein"), "Ja & nein");
        assert_eq!(chrono_date("dd.MM.yyyy"), "%d.%m.%Y");
    }
}
