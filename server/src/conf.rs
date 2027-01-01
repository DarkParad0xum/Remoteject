//! Einstellungsdatei des Servers unter Windows (`remoteject-server.conf`, wo sie liegt: `home`): NAME=Wert je Zeile. Editoren und
//! PowerShell speichern sie je nach Fassung als UTF-8, UTF-16 oder ANSI. Alles davon wird gelesen;
//! was sich nicht lesen lässt, ist ein Fehler. Sonst liefe der Dienst still mit Standardwerten.

use crate::i18n::t;

/// Windows-1252 von 0x80 bis 0x9F, sonst gleich Latin-1. `\0`: nicht belegt.
const ANSI: [char; 32] = [
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0', '‘', '’', '“', '”', '•', '\u{2013}', '\u{2014}', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

/// Text der Datei: UTF-16 und UTF-8 mit BOM, UTF-8 ohne, sonst Windows-1252.
pub fn decode(bytes: &[u8]) -> Result<String, String> {
    let utf16 = |b: &[u8], unit: fn([u8; 2]) -> u16| {
        let units = b.chunks_exact(2);
        if !units.remainder().is_empty() {
            return Err(t("UTF-16 mit ungerader Länge", "UTF-16 with an odd length").to_string());
        }
        String::from_utf16(&units.map(|c| unit([c[0], c[1]])).collect::<Vec<_>>()).map_err(|_| t("ungültiges UTF-16", "invalid UTF-16").to_string())
    };
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes)?,
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes)?,
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).map_err(|_| t("ungültiges UTF-8", "invalid UTF-8").to_string())?,
        _ => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => bytes.iter().map(|b| if (0x80..0xA0).contains(b) { ANSI[(b - 0x80) as usize] } else { char::from(*b) }).collect(),
        },
    };
    if text.contains('\0') {
        return Err(t("unbekannte Zeichenkodierung", "unknown character encoding").into());
    }
    Ok(text)
}

/// Einstellungen und die Nummern der Zeilen, die weder Kommentar noch Einstellung sind. Es zählen
/// nur Namen mit REMOTEJECT_ (oder dem früheren Anfang), # leitet Kommentare ein.
pub fn parse(text: &str) -> (Vec<(String, String)>, Vec<usize>) {
    let (mut vars, mut ignored) = (vec![], vec![]);
    for (i, l) in text.lines().map(str::trim).enumerate() {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        match l.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            Some((k, v)) if k.starts_with(crate::PREFIX) || crate::edition::FORMER_PREFIX.is_some_and(|p| k.starts_with(p)) => vars.push((k.to_string(), v.to_string())),
            _ => ignored.push(i + 1),
        }
    }
    (vars, ignored)
}

/// Heutiger Name einer Einstellung.
pub fn current(name: &str) -> String {
    match crate::edition::FORMER_PREFIX.and_then(|p| name.strip_prefix(p)) {
        Some(rest) => format!("{}{rest}", crate::PREFIX),
        None => name.into(),
    }
}

/// Eine Änderung an der Datei. `value` leer: wieder abgeschaltet, in der Zeile steht dann `example`.
pub struct Change<'a> {
    pub name: &'a str,
    pub value: &'a str,
    pub example: &'a str,
}

/// Ändert nur die Zeilen dieser Einstellungen, alles andere bleibt, wie es ist. Ein neuer Wert kommt dorthin, wo die Einstellung
/// steht, sonst an die Stelle ihres Beispiels (`#NAME=...`), sonst ans Ende.
pub fn edit(text: &str, changes: &[Change]) -> String {
    let end = if text.contains("\r\n") || text.is_empty() { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    for c in changes {
        let name_of = |l: &str| l.split_once('=').map(|(k, _)| current(k.trim()));
        let active = |l: &String| name_of(l).is_some_and(|n| n == c.name);
        let sample = |l: &String| l.trim_start().strip_prefix('#').and_then(name_of).is_some_and(|n| n == c.name);
        let at = lines.iter().rposition(active).or_else(|| lines.iter().position(sample));
        let line = if c.value.is_empty() { format!("#{}={}", c.name, c.example) } else { format!("{}={}", c.name, c.value) };
        match at {
            Some(i) => lines[i] = line,
            None if c.value.is_empty() => continue,
            None => lines.push(line),
        }
        // Weitere Zeilen derselben Einstellung überstimmten sie sonst oder verwirrten nur
        let kept = at.unwrap_or(lines.len() - 1);
        let mut i = 0;
        lines.retain(|l| {
            i += 1;
            i - 1 == kept || !active(l)
        });
    }
    lines.iter().map(|l| format!("{l}{end}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_own_settings() {
        let (c, ignored) = parse("# Kommentar\r\n\r\n REMOTEJECT_LISTEN = 0.0.0.0:9000 \r\n#REMOTEJECT_TLS=off\r\nPATH=C:\\boese\r\nANDERE_KEEP=3\r\nREMOTEJECT_KEEP=7\r\nkaputt\r\n");
        assert_eq!(c, vec![("REMOTEJECT_LISTEN".to_string(), "0.0.0.0:9000".to_string()), ("REMOTEJECT_KEEP".to_string(), "7".to_string())]);
        assert_eq!(ignored, [5, 6, 8]);
    }

    /// Jede Kodierung, die Editor, ISE und PowerShell schreiben, auch mit der Einstellung in der
    /// ersten Zeile (dort steht der BOM).
    #[test]
    fn reads_common_encodings() {
        let text = "REMOTEJECT_DATA=D:\\Büro „neu“\r\nREMOTEJECT_KEEP=7\r\n";
        let bom = |b: &[u8], rest: Vec<u8>| [b.to_vec(), rest].concat();
        let ansi = b"REMOTEJECT_DATA=D:\\B\xFCro \x84neu\x93\r\nREMOTEJECT_KEEP=7\r\n".to_vec();
        for (what, bytes) in [
            ("UTF-8", text.as_bytes().to_vec()),
            ("UTF-8 mit BOM", bom(&[0xEF, 0xBB, 0xBF], text.as_bytes().to_vec())),
            ("UTF-16 LE", bom(&[0xFF, 0xFE], text.encode_utf16().flat_map(u16::to_le_bytes).collect())),
            ("UTF-16 BE", bom(&[0xFE, 0xFF], text.encode_utf16().flat_map(u16::to_be_bytes).collect())),
            ("ANSI", ansi),
        ] {
            assert_eq!(decode(&bytes).as_deref(), Ok(text), "{what}");
        }
        assert_eq!(decode(b"").as_deref(), Ok(""));
    }

    #[test]
    fn unreadable_is_an_error() {
        let no_bom: Vec<u8> = "REMOTEJECT_KEEP=7".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for (what, bytes) in [("UTF-16 ohne BOM", no_bom.as_slice()), ("halbes Zeichen", b"\xFF\xFER"), ("kaputtes UTF-8", b"\xEF\xBB\xBFa\xFF"), ("unbelegt", b"a\x81")] {
            assert!(decode(bytes).is_err(), "{what}");
        }
    }

    fn set<'a>(name: &'a str, value: &'a str) -> Change<'a> {
        Change { name, value, example: "50" }
    }

    #[test]
    fn edit_touches_only_its_lines() {
        let text = "# Kopf\r\n\r\n# Fassungen\r\n#REMOTEJECT_KEEP=50\r\n  REMOTEJECT_TLS = auto  \r\nkaputt\r\n";
        assert_eq!(edit(text, &[]), text);
        let on = edit(text, &[set("REMOTEJECT_KEEP", "7")]);
        assert_eq!(on, text.replace("#REMOTEJECT_KEEP=50", "REMOTEJECT_KEEP=7"));
        assert_eq!(edit(&on, &[set("REMOTEJECT_KEEP", "")]), text, "wieder abgeschaltet");
        assert_eq!(edit(text, &[set("REMOTEJECT_PER_IP", "")]), text, "nichts abzuschalten");
        assert_eq!(edit(text, &[set("REMOTEJECT_PER_IP", "9")]), format!("{text}REMOTEJECT_PER_IP=9\r\n"));
        assert_eq!(edit("A=1\n#x", &[set("REMOTEJECT_KEEP", "2")]), "A=1\n#x\nREMOTEJECT_KEEP=2\n");
        assert_eq!(edit("", &[set("REMOTEJECT_KEEP", "2")]), "REMOTEJECT_KEEP=2\r\n");
    }

    /// Mehrfach gesetzt zählt beim Start die letzte Zeile: die wird geändert, die anderen fallen weg.
    #[test]
    fn edit_leaves_one_line() {
        let out = edit("REMOTEJECT_KEEP=1\n#REMOTEJECT_KEEP=50\nREMOTEJECT_KEEP=2\nREMOTEJECT_TLS=off\n", &[set("REMOTEJECT_KEEP", "3"), set("REMOTEJECT_TLS", "auto")]);
        assert_eq!(out, "#REMOTEJECT_KEEP=50\nREMOTEJECT_KEEP=3\nREMOTEJECT_TLS=auto\n");
        if let Some(p) = crate::edition::FORMER_PREFIX {
            let out = edit(&format!("{p}KEEP=1\nREMOTEJECT_TLS=off\n"), &[set("REMOTEJECT_KEEP", "3")]);
            assert_eq!(out, "REMOTEJECT_KEEP=3\nREMOTEJECT_TLS=off\n", "unter dem früheren Namen");
        }
    }
}
