//! Sprachen. Deutsch und Englisch stehen als Paar im Quelltext: `t("Verbinden", "Connect")` (Frameject), die weiteren kommen
//! aus `Language/*.tsv` (englischer Text, Tabulator, Übersetzung) und wandern beim Bauen in die exe. Für Aufzählungen aus
//! dem Modell gibt es `tk(key)`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// `Lang::En` heißt hier: nicht Deutsch. Welche Sprache gilt, sagt `current`.
pub use frameject::i18n::{lang, t, tf, Lang};

pub struct Language {
    /// So steht sie in den Einstellungen (`Language`)
    pub code: &'static str,
    /// Name in der Sprache selbst
    pub own: &'static str,
    /// Hauptsprache bei Windows, die unteren zehn Bit der LANGID
    windows: u16,
    /// Leer bei Deutsch und Englisch
    text: &'static str,
}

pub const ALL: [Language; 7] = [
    Language { code: "de-DE", own: "Deutsch", windows: 0x07, text: "" },
    Language { code: "en-US", own: "English", windows: 0x09, text: "" },
    Language { code: "es-ES", own: "Español", windows: 0x0a, text: include_str!("../Language/Spanish.tsv") },
    Language { code: "fr-FR", own: "Français", windows: 0x0c, text: include_str!("../Language/French.tsv") },
    Language { code: "it-IT", own: "Italiano", windows: 0x10, text: include_str!("../Language/Italian.tsv") },
    Language { code: "nl-NL", own: "Nederlands", windows: 0x13, text: include_str!("../Language/Dutch.tsv") },
    Language { code: "pt-PT", own: "Português", windows: 0x16, text: include_str!("../Language/Portuguese.tsv") },
];
const DE: usize = 0;
const EN: usize = 1;

type Table = HashMap<&'static str, &'static str>;

static CURRENT: AtomicUsize = AtomicUsize::new(DE);

/// Jede Sprache wird nur einmal zerlegt.
fn table(index: usize) -> &'static Table {
    static TABLES: [OnceLock<Table>; ALL.len()] = [const { OnceLock::new() }; ALL.len()];
    // Zeilenumbrüche stehen in den Dateien als `\n`, die wenigen Texte damit leben bis zum Ende des Programms
    let text = |s: &'static str| if s.contains("\\n") { &*s.replace("\\n", "\n").leak() } else { s };
    TABLES[index].get_or_init(|| ALL[index].text.lines().filter_map(|l| l.split_once('\t')).map(|(en, x)| (text(en), text(x))).collect())
}

/// Sprache zu einer LANGID von Windows, sonst Englisch.
fn for_windows(langid: u16) -> usize {
    ALL.iter().position(|l| l.windows == langid & 0x3ff).unwrap_or(EN)
}

fn windows_language() -> usize {
    // Tests laufen überall auf Deutsch
    if cfg!(test) {
        return DE;
    }
    #[cfg(windows)]
    // SAFETY: GetUserDefaultUILanguage hat keine Vorbedingungen.
    return for_windows(unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() });
    #[cfg(not(windows))]
    EN
}

/// Sprache nach der Einstellung ("de-DE", "en"), leer oder unbekannt heißt Sprache von Windows.
pub fn set(setting: &str) {
    let main = setting.get(..2).unwrap_or("").to_ascii_lowercase();
    let index = ALL.iter().position(|l| l.code[..2] == main).unwrap_or_else(windows_language);
    CURRENT.store(index, Ordering::Relaxed);
    frameject::i18n::set_translator(Some(translate));
    frameject::i18n::set_lang(if index == DE { Lang::De } else { Lang::En });
    transfer_core::i18n::set_language(ALL[index].code);
}

/// Nur für Tests: Deutsch oder Englisch
#[cfg(test)]
pub fn set_lang(l: Lang) {
    set(if l == Lang::De { "de-DE" } else { "en-US" });
}

pub fn current() -> &'static Language {
    &ALL[CURRENT.load(Ordering::Relaxed)]
}

/// Übersetzung eines englischen Texts, ohne eine bleibt es beim Englischen.
pub fn translate(en: &'static str) -> &'static str {
    table(CURRENT.load(Ordering::Relaxed)).get(en).copied().unwrap_or(en)
}

/// Beispieltext der Demo: nur Deutsch und Englisch, deshalb nicht in `Language\`.
pub fn sample(de: &'static str, en: &'static str) -> &'static str {
    if lang() == Lang::De { de } else { en }
}

/// Zahl mit Punkt in der Schreibweise der Sprache.
pub fn decimal(number: &str) -> String {
    if current().code == ALL[EN].code { number.to_string() } else { number.replace('.', ",") }
}

/// Schreibweise eines Datums für chrono.
pub fn date_format() -> &'static str {
    match &current().code[..2] {
        "de" => "%d.%m.%Y",
        "en" => "%Y-%m-%d",
        "nl" => "%d-%m-%Y",
        _ => "%d/%m/%Y",
    }
}

/// Dasselbe mit Uhrzeit, `time` etwa "%H:%M".
pub fn date_time_format(time: &str) -> String {
    format!("{} {time}", date_format())
}

const KEYS: &[(&str, &str, &str)] = &[
    ("proto.rdp", "RDP Verbindung", "RDP connection"),
    ("proto.putty", "Terminal Verbindung", "Terminal connection"),
    ("proto.vnc", "VNC-Verbindung", "VNC connection"),
    ("proto.web", "Web Verbindung", "Web connection"),
    ("proto.extapp", "Externe Anwendung", "External application"),
    ("proto.sftp", "SFTP Verbindung", "SFTP connection"),
    ("proto.ftp", "FTP Verbindung", "FTP connection"),
    ("proto.webdav", "WebDAV Verbindung", "WebDAV connection"),
    ("rdp.disp.tab", "Tab", "Tab"),
    ("rdp.disp.window", "Fenster", "Window"),
    ("rdp.disp.windowmstsc", "Fenster (mstsc)", "Window (mstsc)"),
    ("rdp.disp.full", "Vollbild", "Full screen"),
    ("rdp.disp.fullmulti", "Vollbild (Mehrere Monitore)", "Full screen (multiple monitors)"),
    ("rdp.disp.fullall", "Vollbild (Über alle Monitore gespannt)", "Full screen (spanned across all monitors)"),
    ("rdp.disp.fullnative", "Vollbild (Nativ)", "Full screen (native)"),
    ("rdp.disp.tabres", "Tab (Auflösung beachten)", "Tab (keep resolution)"),
    ("plugin.adimport", "Active Directory Import", "Active Directory import"),
    ("plugin.adimport.desc", "ADImport", "ADImport"),
    ("plugin.extlink", "Externe Verknüpfungen", "External links"),
    ("plugin.msra", "Microsoft Remoteunterstützung", "Microsoft Remote Assistance"),
    ("plugin.portscan", "Port Scanner", "Port scanner"),
    ("plugin.rdpimport", "RDP Datei Import (*.rdp)", "RDP file import (*.rdp)"),
    ("plugin.rdpimport.desc", "RDP Import", "RDP import"),
    ("plugin.rdmimport", "Devolutions RDM Import (*.json)", "Devolutions RDM import (*.json)"),
    ("plugin.rdmimport.desc", "RDM Import", "RDM import"),
];

pub fn tk(key: &str) -> &'static str {
    for (k, de, en) in KEYS {
        if *k == key {
            return t(de, en);
        }
    }
    "?"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                sources(&e.path(), out);
            } else if e.path().extension().is_some_and(|x| x == "rs") {
                out.push(e.path());
            }
        }
    }

    /// Liest eine Zeichenkette ab dem Anführungszeichen, gibt sie und den Rest dahinter zurück.
    fn literal(code: &str) -> Option<(String, &str)> {
        let inner = code.trim_start().strip_prefix('"')?;
        let (mut s, mut chars) = (String::new(), inner.char_indices().peekable());
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Some((s, &inner[i + 1..])),
                '\\' => match chars.next()?.1 {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    // Zeilenende: der Einzug der nächsten Zeile zählt nicht
                    '\n' => while chars.next_if(|x| x.1.is_whitespace()).is_some() {},
                    x => s.push(x),
                },
                _ => s.push(c),
            }
        }
        None
    }

    /// Alle Zeichenketten einer Zeile
    fn literals(line: &str) -> Vec<String> {
        let (mut v, mut rest) = (Vec::new(), line);
        while let Some((s, r)) = rest.find('"').and_then(|i| literal(&rest[i..])) {
            v.push(s);
            rest = r;
        }
        v
    }

    /// Tabellen mit Texten, die nicht in `t(` stehen: Datei, Anfang und Ende. Je Zeile zählt die letzte Zeichenkette.
    const TABLES: [(&str, &str, &str); 9] = [
        ("i18n.rs", "const KEYS", "\n];"),
        ("dialogs/options.rs", "const PAGES", "\n];"),
        ("dialogs/dbsettings.rs", "const PAGES", "\n];"),
        ("mainui.rs", "const SECTION_MENUS", "\n];"),
        ("server/answer.rs", "const KNOWN", "\n];"),
        ("tabs/ssh_keys.rs", "const MODULE_TEXTS", "\n];"),
        ("tabs/ssh_keys.rs", "const MODULE_PARTS", "\n];"),
        ("tabs/audit.rs", "fn action_english", "\n}"),
        ("dbfile/audit.rs", "fn label_of", "\n    };"),
    ];

    /// Englische Texte der Oberfläche: das zweite Stück aus `t("..", "..")`, `tf(` und den kleinen Helfern der Kurzanleitung
    /// (`h(`, `p(`, dazu das dritte aus `i(`), und die Tabellen.
    fn ui_texts() -> BTreeSet<String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["src", "vendor/frameject/src"] {
            sources(&root.join(dir), &mut files);
        }
        let mut set = BTreeSet::new();
        for f in files.iter().filter(|f| !["i18n.rs", "edition.rs"].iter().any(|own| f.ends_with(own))) {
            let source = std::fs::read_to_string(f).unwrap().replace("\r\n", "\n");
            let code = source.split("mod tests {").next().unwrap();
            for (i, _) in code.match_indices('(') {
                let word: String = code[..i].chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                // rückwärts gelesen, also auch `tf(`
                let nth = match word.as_str() {
                    "t" | "ft" => 1,
                    "h" | "p" if f.ends_with("dialogs/about.rs") => 1,
                    "i" if f.ends_with("dialogs/about.rs") => 2,
                    _ => continue,
                };
                let (mut rest, mut last) = (&code[i + 1..], None);
                for n in 0..=nth {
                    let Some((s, r)) = literal(rest) else { break };
                    rest = r.trim_start().trim_start_matches(',');
                    last = (n == nth).then_some(s);
                }
                set.extend(last);
            }
        }
        for (file, from, to) in TABLES {
            let source = std::fs::read_to_string(root.join("src").join(file)).unwrap().replace("\r\n", "\n");
            let part = source.split(from).nth(1).and_then(|s| s.split(to).next()).unwrap();
            let part: String = part.lines().filter(|l| !l.trim_start().starts_with("//")).map(|l| format!("{l}\n")).collect();
            // dort stehen lange Aufrufe über mehrere Zeilen
            let part = if file == "server/answer.rs" { part.replace(",\n        \"", ", \"") } else { part };
            set.extend(part.lines().skip(1).filter_map(|l| Some(literals(l)).filter(|v| v.len() > 1)?.pop()));
        }
        set.retain(|s| s.chars().any(char::is_alphabetic));
        set
    }

    /// Zeilenumbrüche stehen in den Dateien als `\n`
    fn escape(s: &str) -> String {
        s.replace('\n', "\\n")
    }

    #[test]
    fn every_text_is_translated_and_nothing_is_left_over() {
        let texts: BTreeSet<String> = ui_texts();
        assert!(texts.len() > 2000 && texts.contains("Emergency key confirmed") && texts.contains("Undo delete"), "{}", texts.len());
        if let Some(out) = std::env::var_os("REMOTEJECT_TEXTS") {
            std::fs::write(out, texts.iter().map(|t| format!("{}\n", escape(t))).collect::<String>()).unwrap();
        }
        assert!(texts.iter().all(|t| !t.contains('\t')), "Tabulator im Text");
        for (i, l) in ALL.iter().enumerate().filter(|(_, l)| !l.text.is_empty()) {
            let have: BTreeSet<String> = table(i).keys().map(|k| k.to_string()).collect();
            assert_eq!(texts.difference(&have).collect::<Vec<_>>(), Vec::<&String>::new(), "{}: fehlt", l.own);
            assert_eq!(have.difference(&texts).collect::<Vec<_>>(), Vec::<&String>::new(), "{}: unbenutzt", l.own);
            assert_eq!(l.text.lines().count(), have.len(), "{}: doppelt oder ohne Tabulator", l.own);
        }
    }

    /// Fehlt ein `{}` oder `{name}`, kommt ein Wert nicht an.
    #[test]
    fn translations_keep_placeholders_and_dots() {
        let holes = |s: &str| {
            let mut v: Vec<String> = s.split('{').skip(1).filter_map(|p| p.split_once('}')).map(|p| p.0.to_string()).collect();
            v.sort();
            v
        };
        for (i, l) in ALL.iter().enumerate() {
            for (en, text) in table(i) {
                assert_eq!(holes(text), holes(en), "{}: {en} = {text}", l.own);
                assert_eq!(text.ends_with("..."), en.ends_with("..."), "{}: {en} = {text}", l.own);
                assert_eq!(text.matches('\n').count(), en.matches('\n').count(), "{}: {en}", l.own);
                assert!(!text.trim().is_empty() && !text.contains(['\u{2014}', '\u{2013}']), "{}: {en}", l.own);
                assert_eq!((text.starts_with(' '), text.ends_with(' ')), (en.starts_with(' '), en.ends_with(' ')), "{}: {en}", l.own);
            }
        }
    }

    #[test]
    fn windows_language_picks_the_builtin_one() {
        for (id, code) in [(0x0407, "de-DE"), (0x0c07, "de-DE"), (0x040c, "fr-FR"), (0x0813, "nl-NL"), (0x0416, "pt-PT"), (0x080a, "es-ES"), (0x0410, "it-IT"), (0x0809, "en-US"), (0x0415, "en-US")] {
            assert_eq!(ALL[for_windows(id)].code, code, "{id:04x}");
        }
    }
}
