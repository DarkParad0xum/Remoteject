//! Deutsch und Englisch stehen als Paar im Quelltext: `t("Läuft", "Running")`, mit Werten `tf("{} Konten", "{} accounts", ..)`.
//! Eingestellt wird die Sprache mit `REMOTEJECT_LANG` (`de` oder `en`).

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(crate::edition::ENGLISH && !cfg!(test));

pub fn set_english(on: bool) {
    ENGLISH.store(on, Ordering::Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Sprache nach `REMOTEJECT_LANG`, Unbekanntes und Leeres lässt sie, wie sie ist.
pub fn set_from_env() {
    match crate::var("REMOTEJECT_LANG").unwrap_or_default().trim().to_ascii_lowercase().get(..2) {
        Some("de") => set_english(false),
        Some("en") => set_english(true),
        _ => {}
    }
}

pub fn t(de: &'static str, en: &'static str) -> &'static str {
    if english() { en } else { de }
}

/// Setzt `args` der Reihe nach für jedes `{}` ein. Ein "{}" in einem Wert ist keine Lücke.
pub fn tf(de: &'static str, en: &'static str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = t(de, en);
    for a in args {
        let Some((before, after)) = rest.split_once("{}") else { break };
        out.push_str(before);
        out.push_str(a);
        rest = after;
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_with_braces_stay() {
        assert_eq!(tf("{} und {}", "", &["a {}", "b"]), "a {} und b");
        assert_eq!(tf("ohne", "", &["a"]), "ohne");
    }

    /// Text mit Umlaut oder ß, der kein Satz für Menschen ist, nach seinem Anfang
    const NOT_SHOWN: [&str; 4] = [
        // die deutschen Hälften von `Home::template`
        "# Einstellungen des Remoteject-Server",
        "# Adresse und Port",
        // steht so in der Datenbank (`STATE_ACTIONS`)
        "Benutzer geändert",
        // Text eines `expect`
        "eben geprüft",
    ];

    /// Zeichenketten in `src` mit Umlaut oder ß, die nicht unmittelbar in einem `t(..)` oder `tf(..)` stehen: Zeile und Text.
    fn unpaired(src: &str) -> Vec<(usize, String)> {
        let c: Vec<char> = src.chars().collect();
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let (mut out, mut open, mut line, mut i) = (vec![], vec![], 1, 0);
        while i < c.len() {
            let from = i;
            match c[i] {
                '/' if c.get(i + 1) == Some(&'/') => i += c[i..].iter().position(|x| *x == '\n').unwrap_or(c.len() - i),
                // Zeichen wie '"' und '\n'; eine Lifetime ('a) hat kein zweites Hochkomma
                '\'' if c.get(i + 1) == Some(&'\\') => i += 3 + c[i + 3..].iter().position(|x| *x == '\'').unwrap_or(0) + 1,
                '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
                '(' => {
                    let name: String = c[..i].iter().rev().take_while(|x| word(**x)).collect();
                    open.push(name == "t" || name == "ft");
                    i += 1;
                }
                ')' => {
                    open.pop();
                    i += 1;
                }
                '"' => {
                    let hashes = c[..i].iter().rev().take_while(|x| **x == '#').count();
                    let raw = c[..i - hashes].last() == Some(&'r') && !c[..i - hashes - 1].last().is_some_and(|x| word(*x) && *x != 'b');
                    i += 1;
                    while i < c.len() && !(c[i] == '"' && (!raw || c[i + 1..].iter().take(hashes).filter(|x| **x == '#').count() == hashes)) {
                        i += if c[i] == '\\' && !raw { 2 } else { 1 };
                    }
                    let text: String = c[from + 1..i.min(c.len())].iter().collect();
                    i += 1;
                    if text.contains(['ä', 'ö', 'ü', 'Ä', 'Ö', 'Ü', 'ß']) && open.last() != Some(&true) {
                        out.push((line, text));
                    }
                }
                _ => i += 1,
            }
            line += c[from..i.min(c.len())].iter().filter(|x| **x == '\n').count();
        }
        out
    }

    #[test]
    fn unpaired_finds() {
        let found = |src: &str| unpaired(src).into_iter().map(|(l, s)| format!("{l} {s}")).collect::<Vec<_>>();
        assert_eq!(found("say(\"für\");\n// \"für\"\nlet q = '\"';\nsay(&f(\"a\\\"ß\"))"), ["1 für", "4 a\\\"ß"]);
        assert_eq!(found("t(\"für\", \"for\"); i18n::tf(\"{} für\", \"\", &[x(\"ü\")]); let r = r#\"\"ä\"\"#;"), ["1 ü", "1 \"ä\""]);
        assert_eq!(found("fn a<'a>(x: &'a str) { get(\"ö\") }"), ["1 ö"]);
    }

    /// Was jemand zu lesen bekommt, steht als Paar im Quelltext.
    #[test]
    fn german_text_has_its_english() {
        let files = [
            ("client.rs", include_str!("client.rs")),
            ("conf.rs", include_str!("conf.rs")),
            ("files.rs", include_str!("files.rs")),
            ("i18n.rs", include_str!("i18n.rs")),
            ("home.rs", include_str!("home.rs")),
            ("instance.rs", include_str!("instance.rs")),
            ("lib.rs", include_str!("lib.rs")),
            ("main.rs", include_str!("main.rs")),
            ("otp.rs", include_str!("otp.rs")),
            ("owner.rs", include_str!("owner.rs")),
            ("tls.rs", include_str!("tls.rs")),
            ("verify.rs", include_str!("verify.rs")),
            ("versions.rs", include_str!("versions.rs")),
        ];
        let mut missing = vec![];
        for (file, src) in files {
            let code = src.split("mod tests {").next().unwrap_or("");
            missing.extend(unpaired(code).into_iter().filter(|(_, s)| !NOT_SHOWN.iter().any(|x| s.starts_with(x))).map(|(line, s)| format!("{file}:{line}: {s:.80}")));
        }
        assert!(missing.is_empty(), "ohne Englisch:\n{}", missing.join("\n"));
    }
}
