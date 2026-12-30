//! Werkzeuge > Ordnerinhalt vergleichen, mit den Optionen des Untermenüs.

use crate::files::FileEntry;

#[derive(Clone, Copy, Debug, Default)]
pub struct CmpOpts {
    /// Groß- / Kleinschreibung beachten.
    pub case: bool,
    /// Teilweise Übereinstimmung: ein Name beginnt mit dem anderen (datei.zip, datei.zip.part).
    pub partial: bool,
    pub size: bool,
    /// Datum auf die Minute genau.
    pub date: bool,
    /// Größe von ASCII-Dateien nicht vergleichen (Zeilenenden ändern sie beim Übertragen).
    pub no_ascii_size: bool,
    /// Dateierweiterungen ausschließen.
    pub no_ext: bool,
}

fn key(e: &FileEntry, o: &CmpOpts) -> String {
    let n = if o.no_ext && !e.is_dir { e.name.rsplit_once('.').map(|(b, _)| b).filter(|b| !b.is_empty()).unwrap_or(&e.name) } else { &e.name };
    if o.case { n.to_string() } else { n.to_lowercase() }
}

fn same(x: &FileEntry, y: &FileEntry, o: &CmpOpts, is_ascii: &dyn Fn(&str) -> bool) -> bool {
    if x.is_dir != y.is_dir {
        return false;
    }
    let (kx, ky) = (key(x, o), key(y, o));
    let name = kx == ky || (o.partial && (kx.starts_with(&ky) || ky.starts_with(&kx)));
    if !name {
        return false;
    }
    if x.is_dir {
        return true;
    }
    if o.size && x.size != y.size && !(o.no_ascii_size && is_ascii(&x.name)) {
        return false;
    }
    if o.date {
        let minute = |e: &FileEntry| e.modified.map(|m| m.format("%Y%m%d%H%M").to_string());
        if minute(x) != minute(y) {
            return false;
        }
    }
    true
}

/// Für beide Listen: hat der Eintrag ein Gegenstück in der anderen?
pub fn matched(a: &[FileEntry], b: &[FileEntry], o: &CmpOpts, is_ascii: &dyn Fn(&str) -> bool) -> (Vec<bool>, Vec<bool>) {
    let l = a.iter().map(|x| b.iter().any(|y| same(x, y, o, is_ascii))).collect();
    let r = b.iter().map(|y| a.iter().any(|x| same(x, y, o, is_ascii))).collect();
    (l, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileEntry;

    fn f(name: &str, size: u64) -> FileEntry {
        FileEntry { name: name.into(), size, ..Default::default() }
    }
    fn d(name: &str) -> FileEntry {
        FileEntry { name: name.into(), is_dir: true, ..Default::default() }
    }

    #[test]
    fn names_size_and_options() {
        let a = [f("A.txt", 10), f("b.txt", 5), d("Ordner"), f("c.zip", 1)];
        let b = [f("a.txt", 11), f("b.txt", 5), d("ordner"), f("c.zip.part", 1)];
        let no_ascii = |_: &str| false;
        let mut o = CmpOpts { case: true, ..Default::default() };
        assert_eq!(matched(&a, &b, &o, &no_ascii).0, [false, true, false, false], "Groß/klein zählt");
        o.case = false;
        assert_eq!(matched(&a, &b, &o, &no_ascii).0, [true, true, true, false]);
        o.size = true;
        assert_eq!(matched(&a, &b, &o, &no_ascii).0, [false, true, true, false], "A.txt hat andere Größe, Ordner ohne Größe");
        o.no_ascii_size = true;
        assert_eq!(matched(&a, &b, &o, &|n: &str| n.ends_with(".txt")).0, [true, true, true, false], "ASCII-Größe zählt nicht");
        o.partial = true;
        let (l, r) = matched(&a, &b, &o, &no_ascii);
        assert_eq!(l[3], true, "c.zip passt teilweise zu c.zip.part");
        assert_eq!(r[3], true);
        let o = CmpOpts { no_ext: true, ..Default::default() };
        assert_eq!(matched(&[f("bild.jpg", 1)], &[f("bild.png", 2)], &o, &no_ascii).0, [true], "ohne Endung");
    }

    #[test]
    fn date_compares_to_the_minute() {
        let t = |m: u32, s: u32| chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(10, m, s);
        let a = [FileEntry { name: "x".into(), modified: t(5, 10), ..Default::default() }];
        let b = [FileEntry { name: "x".into(), modified: t(5, 40), ..Default::default() }];
        let c = [FileEntry { name: "x".into(), modified: t(6, 0), ..Default::default() }];
        let o = CmpOpts { date: true, ..Default::default() };
        assert_eq!(matched(&a, &b, &o, &|_| false).0, [true]);
        assert_eq!(matched(&a, &c, &o, &|_| false).0, [false]);
    }
}
