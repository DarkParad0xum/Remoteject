//! Zeichensätze für FTP (Einstellungen > Verbindung > Zeichensatz, Seite > Optionen).
//!
//! Klein und ohne Abhängigkeit: ISO-8859-1 ist die Identität auf U+0000..U+00FF, Windows-1252
//! und ISO-8859-15 weichen davon in wenigen Zeichen ab, IBM850 hat eine eigene obere Hälfte.

/// Reihenfolge wie in der Auswahl: "(auto detect)", UTF-8, Windows-1252, ISO-8859-1,
/// ISO-8859-15, IBM850.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Charset {
    #[default]
    Auto,
    Utf8,
    Win1252,
    Latin1,
    Latin9,
    Cp850,
}

impl Charset {
    pub fn from_index(i: usize) -> Charset {
        match i {
            1 => Charset::Utf8,
            2 => Charset::Win1252,
            3 => Charset::Latin1,
            4 => Charset::Latin9,
            5 => Charset::Cp850,
            _ => Charset::Auto,
        }
    }
}

/// Windows-1252, Bytes 0x80..0x9F (undefinierte Stellen wie ISO-8859-1).
const W1252: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D, 0x017D, 0x008F,
    0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

/// ISO-8859-15: die acht Abweichungen von ISO-8859-1.
const LATIN9: [(u8, u16); 8] = [(0xA4, 0x20AC), (0xA6, 0x0160), (0xA8, 0x0161), (0xB4, 0x017D), (0xB8, 0x017E), (0xBC, 0x0152), (0xBD, 0x0153), (0xBE, 0x0178)];

/// IBM850, Bytes 0x80..0xFF.
const CP850: [u16; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF, 0x00EE, 0x00EC, 0x00C4, 0x00C5,
    0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9, 0x00FF, 0x00D6, 0x00DC, 0x00F8, 0x00A3, 0x00D8, 0x00D7, 0x0192,
    0x00E1, 0x00ED, 0x00F3, 0x00FA, 0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x00AE, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x00C1, 0x00C2, 0x00C0, 0x00A9, 0x2563, 0x2551, 0x2557, 0x255D, 0x00A2, 0x00A5, 0x2510,
    0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x00E3, 0x00C3, 0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x00A4,
    0x00F0, 0x00D0, 0x00CA, 0x00CB, 0x00C8, 0x0131, 0x00CD, 0x00CE, 0x00CF, 0x2518, 0x250C, 0x2588, 0x2584, 0x00A6, 0x00CC, 0x2580,
    0x00D3, 0x00DF, 0x00D4, 0x00D2, 0x00F5, 0x00D5, 0x00B5, 0x00FE, 0x00DE, 0x00DA, 0x00DB, 0x00D9, 0x00FD, 0x00DD, 0x00AF, 0x00B4,
    0x00AD, 0x00B1, 0x2017, 0x00BE, 0x00B6, 0x00A7, 0x00F7, 0x00B8, 0x00B0, 0x00A8, 0x00B7, 0x00B9, 0x00B3, 0x00B2, 0x25A0, 0x00A0,
];

/// Ein Byte eines 8-Bit-Zeichensatzes als Zeichen.
fn char_of(b: u8, cs: Charset) -> char {
    let u = match cs {
        _ if b < 0x80 => b as u16,
        Charset::Win1252 if b < 0xA0 => W1252[(b - 0x80) as usize],
        Charset::Latin9 => LATIN9.iter().find(|(x, _)| *x == b).map(|(_, u)| *u).unwrap_or(b as u16),
        Charset::Cp850 => CP850[(b - 0x80) as usize],
        _ => b as u16,
    };
    char::from_u32(u as u32).unwrap_or('?')
}

/// Ein Zeichen als Byte eines 8-Bit-Zeichensatzes, `None` wenn es dort fehlt.
fn byte_of(c: char, cs: Charset) -> Option<u8> {
    let u = c as u32;
    if u < 0x80 {
        return Some(u as u8);
    }
    (0x80..=0xFFu8).find(|&b| char_of(b, cs) as u32 == u)
}

/// Bytes vom Server als Text. Automatisch: UTF-8, sonst Windows-1252. Fester Zeichensatz:
/// nicht strikt liest gültiges UTF-8 mit Nicht-ASCII trotzdem als UTF-8 (gemischte Server).
pub fn decode(bytes: &[u8], cs: Charset, strict: bool) -> String {
    let utf8 = std::str::from_utf8(bytes).ok();
    match cs {
        Charset::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Charset::Auto => utf8.map(str::to_string).unwrap_or_else(|| decode(bytes, Charset::Win1252, true)),
        _ => match utf8 {
            Some(s) if !strict && !s.is_ascii() => s.to_string(),
            _ => bytes.iter().map(|&b| char_of(b, cs)).collect(),
        },
    }
}

/// Text als Bytes für den Server. Automatisch heißt hier UTF-8; was im Zeichensatz fehlt,
/// wird zu "?".
pub fn encode(s: &str, cs: Charset) -> Vec<u8> {
    match cs {
        Charset::Auto | Charset::Utf8 => s.as_bytes().to_vec(),
        _ => s.chars().map(|c| byte_of(c, cs).unwrap_or(b'?')).collect(),
    }
}

/// Liest der Server kein UTF-8? (Automatisch: dann wird auch so geschickt.)
pub fn is_legacy(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_8BIT: [Charset; 4] = [Charset::Win1252, Charset::Latin1, Charset::Latin9, Charset::Cp850];

    #[test]
    fn umlauts_in_each_charset() {
        assert_eq!(decode("Größe".as_bytes(), Charset::Utf8, true), "Größe");
        assert_eq!(decode(b"Gr\xf6\xdfe", Charset::Win1252, true), "Größe");
        assert_eq!(decode(b"Gr\xf6\xdfe", Charset::Latin1, true), "Größe");
        assert_eq!(decode(b"Gr\xf6\xdfe", Charset::Latin9, true), "Größe");
        assert_eq!(decode(b"Gr\x94\xe1e", Charset::Cp850, true), "Größe");
    }

    #[test]
    fn differences_between_the_latin_sets() {
        assert_eq!(decode(b"\x80", Charset::Win1252, true), "€");
        assert_eq!(decode(b"\xa4", Charset::Latin9, true), "€");
        assert_eq!(decode(b"\xa4", Charset::Latin1, true), "¤");
    }

    #[test]
    fn every_byte_survives_a_round_trip() {
        for cs in ALL_8BIT {
            for b in 0u8..=255 {
                let s = decode(&[b], cs, true);
                assert_eq!(encode(&s, cs), vec![b], "{cs:?} Byte {b:#04x} -> {s:?}");
            }
        }
    }

    #[test]
    fn auto_reads_utf8_and_falls_back_to_1252() {
        assert_eq!(decode("Größe".as_bytes(), Charset::Auto, false), "Größe");
        assert_eq!(decode(b"Gr\xf6\xdfe", Charset::Auto, false), "Größe");
    }

    #[test]
    fn strict_keeps_the_chosen_charset() {
        // "Ã¶" sind die UTF-8-Bytes von ö, als Latin-1 gelesen
        assert_eq!(decode("ö".as_bytes(), Charset::Latin1, false), "ö", "nicht strikt: UTF-8 erkannt");
        assert_eq!(decode("ö".as_bytes(), Charset::Latin1, true), "Ã¶", "strikt: wie gewählt");
    }

    #[test]
    fn unmappable_becomes_question_mark() {
        assert_eq!(encode("a€b", Charset::Latin1), b"a?b");
        assert_eq!(encode("Größe", Charset::Utf8), "Größe".as_bytes());
    }
}
