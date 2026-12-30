//! Textdateien für den Editor im Dateitransfer: Kodierung und Zeilenenden erkennen und genau so wieder
//! schreiben, dazu Suchen, Ersetzen und Zeilen. Alle Positionen sind Zeichen, nicht Bytes, wie im Textfeld von egui.

use transfer_core::charset::{self, Charset};

/// Größere Dateien öffnet das Windows-Programm, ein Textfeld wäre damit überfordert
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Ab hier zeigt der Editor erst nur die sichtbaren Zeilen: das Textfeld legt in jedem Bild den ganzen
/// Text an, gemessen etwa 0,12 ms je KB
pub const BIG_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enc {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Ansi,
}

impl Enc {
    pub const ALL: [Enc; 5] = [Enc::Utf8, Enc::Utf8Bom, Enc::Utf16Le, Enc::Utf16Be, Enc::Ansi];

    pub fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 (BOM)",
            Enc::Utf16Le => "UTF-16 LE",
            Enc::Utf16Be => "UTF-16 BE",
            Enc::Ansi => "Windows-1252",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Eol {
    Lf,
    Crlf,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Doc {
    /// Zeilenenden immer `\n`
    pub text: String,
    pub enc: Enc,
    pub eol: Eol,
    /// Die Datei mischt beide Zeilenenden, gespeichert wird einheitlich `eol`
    pub mixed: bool,
}

/// Datei als Text. `None`: kein Text, oder er käme beim Speichern verändert heraus. `eol` gilt für
/// Dateien ohne Zeilenumbruch.
pub fn decode(bytes: &[u8], eol: Eol) -> Option<Doc> {
    let (raw, enc) = if let Some(b) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (utf16(b, u16::from_le_bytes)?, Enc::Utf16Le)
    } else if let Some(b) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (utf16(b, u16::from_be_bytes)?, Enc::Utf16Be)
    } else if bytes.contains(&0) || bytes.starts_with(b"%PDF-") || bytes.starts_with(b"{\\rtf") {
        return None;
    } else if let Some(b) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (std::str::from_utf8(b).ok()?.to_string(), Enc::Utf8Bom)
    } else if let Ok(s) = std::str::from_utf8(bytes) {
        (s.to_string(), Enc::Utf8)
    } else {
        // Kein UTF-8: entweder altes Windows oder gar kein Text, dann stehen Steuerzeichen darin
        if bytes.iter().any(|b| *b < 0x20 && !b"\t\n\r\x0c\x1b".contains(b)) {
            return None;
        }
        let s = charset::decode(bytes, Charset::Win1252, true);
        if charset::encode(&s, Charset::Win1252) != bytes {
            return None;
        }
        (s, Enc::Ansi)
    };
    let (crlf, all) = (raw.matches("\r\n").count(), raw.matches('\n').count());
    let eol = match (crlf, all) {
        (_, 0) => eol,
        (c, a) if c * 2 > a => Eol::Crlf,
        _ => Eol::Lf,
    };
    Some(Doc { text: raw.replace("\r\n", "\n"), enc, eol, mixed: crlf > 0 && crlf < all })
}

fn utf16(bytes: &[u8], word: fn([u8; 2]) -> u16) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let words: Vec<u16> = bytes.chunks_exact(2).map(|b| word([b[0], b[1]])).collect();
    String::from_utf16(&words).ok().filter(|s| !s.contains('\0'))
}

/// Bytes zum Speichern. `Err`: dieses Zeichen gibt es in der Kodierung nicht.
pub fn encode(text: &str, enc: Enc, eol: Eol) -> Result<Vec<u8>, char> {
    // Eingefügtes bringt Windows-Zeilenenden mit
    let mut t = text.replace("\r\n", "\n");
    if eol == Eol::Crlf {
        t = t.replace('\n', "\r\n");
    }
    let wide = |bom: [u8; 2], bytes: fn(u16) -> [u8; 2]| bom.into_iter().chain(t.encode_utf16().flat_map(bytes)).collect();
    Ok(match enc {
        Enc::Utf8 => t.into_bytes(),
        Enc::Utf8Bom => [&[0xEF, 0xBB, 0xBF], t.as_bytes()].concat(),
        Enc::Utf16Le => wide([0xFF, 0xFE], u16::to_le_bytes),
        Enc::Utf16Be => wide([0xFE, 0xFF], u16::to_be_bytes),
        Enc::Ansi => {
            let mut buf = [0; 4];
            if let Some(c) = t.chars().find(|c| !c.is_ascii() && charset::encode(c.encode_utf8(&mut buf), Charset::Win1252) == b"?") {
                return Err(c);
            }
            charset::encode(&t, Charset::Win1252)
        }
    })
}

fn folded(t: &str, case: bool) -> Vec<char> {
    if case { t.chars().collect() } else { t.chars().flat_map(char::to_lowercase).collect() }
}

/// Text und Suchbegriff zum Vergleichen. Kleinschreibung darf die Länge nicht ändern, sonst passen die
/// Positionen nicht: dann zählt Groß und Klein.
fn compared(text: &str, needle: &str, case: bool) -> (Vec<char>, Vec<char>) {
    let case = case || !text.chars().all(|c| c.to_lowercase().count() == 1);
    (folded(text, case), folded(needle, case))
}

/// Fundstelle als Zeichenbereich. Vorwärts ab `from`, rückwärts die letzte, die vor `from` beginnt.
pub fn find(text: &str, needle: &str, from: usize, forward: bool, case: bool) -> Option<(usize, usize)> {
    let (h, n) = compared(text, needle, case);
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    let last = h.len() - n.len();
    let hit = |i: &usize| h[*i..*i + n.len()] == n[..];
    let at = if forward { (from..=last).find(hit) } else { (0..from.min(last + 1)).rev().find(hit) };
    at.map(|i| (i, i + n.len()))
}

/// Alle ersetzen; liefert Text und Anzahl.
pub fn replace_all(text: &str, needle: &str, with: &str, case: bool) -> (String, usize) {
    let (h, n) = compared(text, needle, case);
    if n.is_empty() {
        return (text.to_string(), 0);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut count) = (0, 0);
    while i < chars.len() {
        if h[i..].starts_with(&n) {
            out.push_str(with);
            i += n.len();
            count += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    (out, count)
}

/// Zeile und Spalte (ab 1) zur Zeichenposition.
pub fn line_col(text: &str, at: usize) -> (usize, usize) {
    text.chars().take(at).fold((1, 1), |(l, c), x| if x == '\n' { (l + 1, 1) } else { (l, c + 1) })
}

/// Zeichenposition am Anfang der Zeile (ab 1); hinter dem Ende: Textende.
pub fn line_start(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    text.chars().enumerate().filter(|(_, c)| *c == '\n').nth(line - 2).map_or_else(|| text.chars().count(), |(i, _)| i + 1)
}

/// Zeilenanfänge eines großen Textes in Bytes (zum Zeichnen) und Zeichen (Auswahl, Suche).
pub struct Index {
    bytes: Vec<usize>,
    chars: Vec<usize>,
    total: usize,
}

impl Index {
    pub fn new(text: &str) -> Index {
        let (mut bytes, mut chars, mut n) = (vec![0], vec![0], 0);
        for (b, c) in text.char_indices() {
            n += 1;
            if c == '\n' {
                bytes.push(b + 1);
                chars.push(n);
            }
        }
        Index { bytes, chars, total: n }
    }

    pub fn lines(&self) -> usize {
        self.bytes.len()
    }

    pub fn line<'a>(&self, text: &'a str, i: usize) -> &'a str {
        let end = self.bytes.get(i + 1).map_or(text.len(), |e| e - 1);
        &text[self.bytes[i]..end]
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.chars.partition_point(|s| *s <= at).saturating_sub(1)
    }

    /// Zeichen der Zeilen `a` bis `b` (einschließlich), ohne den Umbruch danach.
    pub fn range(&self, a: usize, b: usize) -> (usize, usize) {
        (self.chars[a], self.chars.get(b + 1).map_or(self.total, |e| e - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unverändert gespeichert kommt genau dieselbe Datei heraus
    #[test]
    fn unchanged_files_stay_identical() {
        let wide = |s: &str, bom: [u8; 2], f: fn(u16) -> [u8; 2]| bom.into_iter().chain(s.encode_utf16().flat_map(f)).collect::<Vec<u8>>();
        for (bytes, enc, eol) in [
            (b"a\nb\n".to_vec(), Enc::Utf8, Eol::Lf),
            (b"a\r\nb".to_vec(), Enc::Utf8, Eol::Crlf),
            ("Büro €\n".as_bytes().to_vec(), Enc::Utf8, Eol::Lf),
            (b"\xEF\xBB\xBF<x/>\r\n".to_vec(), Enc::Utf8Bom, Eol::Crlf),
            (b"B\xFCro \x80\n".to_vec(), Enc::Ansi, Eol::Lf),
            (wide("Büro\r\n", [0xFF, 0xFE], u16::to_le_bytes), Enc::Utf16Le, Eol::Crlf),
            (wide("Büro\n", [0xFE, 0xFF], u16::to_be_bytes), Enc::Utf16Be, Eol::Lf),
            (Vec::new(), Enc::Utf8, Eol::Lf),
            (b"\x1b[31mrot\x1b[0m\n".to_vec(), Enc::Utf8, Eol::Lf),
        ] {
            let d = decode(&bytes, Eol::Lf).unwrap_or_else(|| panic!("{bytes:?}"));
            assert_eq!((d.enc, d.eol, d.mixed), (enc, eol, false), "{bytes:?}");
            assert!(!d.text.contains('\r'));
            assert_eq!(encode(&d.text, d.enc, d.eol).unwrap(), bytes);
        }
        assert_eq!(decode(b"x", Eol::Crlf).unwrap().eol, Eol::Crlf, "ohne Umbruch gilt die Vorgabe");
    }

    #[test]
    fn no_text() {
        for b in [&b"PK\x03\x04\x00\x00"[..], b"%PDF-1.7\n", b"{\\rtf1 x}", b"\xFF\xD8\xFF\xE0\x10JFIF", b"\xFF\xFEa", b"\x81\x8D\x02"] {
            assert_eq!(decode(b, Eol::Lf), None, "{b:?}");
        }
    }

    #[test]
    fn mixed_line_endings_become_one() {
        let d = decode(b"a\r\nb\r\nc\n", Eol::Lf).unwrap();
        assert_eq!((d.eol, d.mixed), (Eol::Crlf, true));
        assert_eq!(encode(&d.text, d.enc, d.eol).unwrap(), b"a\r\nb\r\nc\r\n");
        assert_eq!(encode("a\r\nb\n", Enc::Utf8, Eol::Lf).unwrap(), b"a\nb\n", "eingefügt aus Windows");
    }

    /// Was die Kodierung nicht kennt, würde sonst still zum Fragezeichen
    #[test]
    fn missing_character_is_named() {
        assert_eq!(encode("gut? ja ✓", Enc::Ansi, Eol::Lf), Err('✓'));
        assert_eq!(encode("gut? ä€", Enc::Ansi, Eol::Lf).unwrap(), b"gut? \xE4\x80");
    }

    #[test]
    fn search_and_replace() {
        let t = "Port 80\nport 443";
        assert_eq!(find(t, "PORT", 0, true, false), Some((0, 4)));
        assert_eq!(find(t, "PORT", 4, true, false), Some((8, 12)));
        assert_eq!(find(t, "port", 0, true, true), Some((8, 12)));
        assert_eq!(find(t, "port", 8, false, false), Some((0, 4)), "rückwärts davor");
        assert_eq!(find(t, "port", 0, false, false), None);
        assert_eq!(find(t, "443", 0, true, false), Some((13, 16)), "ganz am Ende");
        assert_eq!(find(t, "443", 99, false, false), Some((13, 16)));
        assert_eq!((find(t, "", 0, true, false), find("a", "ab", 0, true, false)), (None, None));
        assert_eq!(replace_all(t, "port", "Ä", false), ("Ä 80\nÄ 443".into(), 2));
        assert_eq!(replace_all("aaa", "aa", "b", true), ("ba".into(), 1));
        assert_eq!(replace_all(t, "", "x", true).1, 0);
    }

    #[test]
    fn lines() {
        let t = "eins\nzwö\n\nvier";
        assert_eq!([line_col(t, 0), line_col(t, 7), line_col(t, 9), line_col(t, 99)], [(1, 1), (2, 3), (3, 1), (4, 5)]);
        assert_eq!([0, 1, 2, 3, 4, 9].map(|l| line_start(t, l)), [0, 0, 5, 9, 10, 14]);
        let i = Index::new(t);
        assert_eq!((0..i.lines()).map(|n| i.line(t, n)).collect::<Vec<_>>(), ["eins", "zwö", "", "vier"]);
        assert_eq!((i.line_of(0), i.line_of(5), i.line_of(14)), (0, 1, 3));
        assert_eq!((i.range(1, 1), i.range(1, 3)), ((5, 8), (5, 14)));
    }
}
