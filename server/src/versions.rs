//! Welche früheren Fassungen einer Datenbank bleiben (`versions/<name>/`). Nur die neuesten zu
//! behalten reicht nicht: viele Änderungen an einem Tag verdrängten sonst alle älteren Stände.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;

/// So viele Tage zurück bleibt je Tag die letzte Fassung.
const DAILY: i32 = 30;
/// So viele Tage zurück bleibt je Kalenderwoche die letzte Fassung.
const WEEKLY: i32 = 365;

/// Zeitpunkt aus dem Dateinamen (`JJJJMMTT-hhmmss…`, UTC). Die Änderungszeit der Datei taugt
/// dafür nicht: sie überlebt Kopieren und Zurückspielen des Datenordners nicht.
fn stamp_of(name: &str) -> Option<Timestamp> {
    let d = jiff::civil::DateTime::strptime("%Y%m%d-%H%M%S", name.get(..15)?).ok()?;
    Some(d.to_zoned(TimeZone::UTC).ok()?.timestamp())
}

/// Eine aufgehobene Fassung: `id` ist der Dateiname ohne Endung, `at` (Unix-Sekunden) der Zeitpunkt,
/// bis zu dem sie galt.
#[derive(Debug, PartialEq)]
pub struct Version {
    pub id: String,
    pub at: i64,
    pub size: u64,
}

/// Alle Fassungen in `dir`, neueste zuerst.
pub fn list(dir: &Path) -> Vec<Version> {
    let mut v: Vec<Version> = files(dir)
        .into_iter()
        .filter_map(|(ts, p)| Some(Version { id: p.file_stem()?.to_str()?.to_string(), at: ts.as_second(), size: p.metadata().ok()?.len() }))
        .collect();
    v.sort_by(|a, b| (b.at, &b.id).cmp(&(a.at, &a.id)));
    v
}

/// Datei zur Kennung aus `list`. Nur was dort wirklich steht, nie ein Pfad aus der Anfrage.
pub fn path_of(dir: &Path, id: &str) -> Option<PathBuf> {
    files(dir).into_iter().map(|f| f.1).find(|p| p.file_stem().is_some_and(|s| s == id))
}

/// Die Dateien aus `files`, die weg können: es bleiben die neuesten `keep`, dazu je Tag die letzte
/// der vergangenen 30 Tage und je Woche die letzte des vergangenen Jahres. `keep` 0 behält keine.
fn surplus(mut files: Vec<(Timestamp, PathBuf)>, today: Date, tz: &TimeZone, keep: usize) -> Vec<PathBuf> {
    // Neueste zuerst: die erste eines Tages oder einer Woche ist dann deren letzte
    files.sort_by(|a, b| b.cmp(a));
    let (mut days, mut weeks) = (HashSet::new(), HashSet::new());
    let mut out = vec![];
    for (i, (ts, path)) in files.into_iter().enumerate() {
        let day = ts.to_zoned(tz.clone()).date();
        let age = day.until(today).map(|s| s.get_days()).unwrap_or(i32::MAX);
        let week = day.iso_week_date();
        let last_of_day = days.insert(day) && age < DAILY;
        let last_of_week = weeks.insert((week.year(), week.week())) && age < WEEKLY;
        if keep == 0 || !(i < keep || last_of_day || last_of_week) {
            out.push(path);
        }
    }
    out
}

/// Fassungen in `dir` mit ihrem Zeitpunkt.
fn files(dir: &Path) -> Vec<(Timestamp, PathBuf)> {
    let Ok(list) = std::fs::read_dir(dir) else { return vec![] };
    list.flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "rdpdb"))
        .map(|f| {
            // Umbenannte Fassungen ohne Zeitstempel im Namen: Änderungszeit der Datei
            let by_file = || f.metadata().and_then(|m| m.modified()).ok().and_then(|t| Timestamp::try_from(t).ok()).unwrap_or(Timestamp::UNIX_EPOCH);
            (stamp_of(&f.file_name().to_string_lossy()).unwrap_or_else(by_file), f.path())
        })
        .collect()
}

/// Entfernt überzählige Fassungen aus `dir`. Andere Dateien darin bleiben.
pub fn prune(dir: &Path, keep: usize) {
    let now = jiff::Zoned::now();
    for p in surplus(files(dir), now.date(), now.time_zone(), keep) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(stamp: &str) -> (Timestamp, PathBuf) {
        (stamp_of(stamp).unwrap_or_else(|| panic!("{stamp}")), PathBuf::from(stamp))
    }

    fn kept(stamps: &[String], today: Date, keep: usize) -> Vec<String> {
        let gone: HashSet<PathBuf> = surplus(stamps.iter().map(|s| file(s)).collect(), today, &TimeZone::UTC, keep).into_iter().collect();
        stamps.iter().filter(|s| !gone.contains(Path::new(s))).cloned().collect()
    }

    /// Der Anlass: viele Änderungen an einem Tag dürfen die älteren Stände nicht verdrängen.
    #[test]
    fn busy_day_keeps_older_days() {
        let mut all = vec!["20261201-080000000Z".to_string(), "20261201-170000000Z".to_string(), "20261221-120000000Z".to_string()];
        all.extend((0..200).map(|i| format!("20261222-{:02}{:02}00000Z", 8 + i / 60, i % 60)));
        let left = kept(&all, Date::constant(2026, 12, 22), 50);
        assert_eq!(left.len(), 52, "{left:?}");
        assert_eq!(left[..2], ["20261201-170000000Z", "20261221-120000000Z"], "je Tag die letzte");
        assert_eq!(left[2..], all[all.len() - 50..], "die neuesten 50");
    }

    /// Ein Jahr mit drei Fassungen am Tag, nach jeder neuen aufgeräumt: 30 Tage lückenlos, davor
    /// je Woche eine, und nie mehr als dokumentiert.
    #[test]
    fn year_is_thinned_out() {
        let tz = TimeZone::UTC;
        let mut day = Date::constant(2025, 6, 2);
        let mut left: Vec<String> = vec![];
        for _ in 0..500 {
            for h in [8, 12, 18] {
                left.push(format!("{}-{h:02}0000000Z", day.strftime("%Y%m%d")));
                left = kept(&left, day, 5);
                assert!(left.len() <= 5 + 30 + 53, "{}", left.len());
            }
            day = day.tomorrow().unwrap();
        }
        let today = day.yesterday().unwrap();
        let ages: Vec<i32> = left.iter().map(|s| stamp_of(s).unwrap().to_zoned(tz.clone()).date().until(today).unwrap().get_days()).collect();
        assert!((0..30).all(|a| ages.contains(&a)), "je Tag eine: {ages:?}");
        assert!(left.iter().filter(|s| !s.contains("-18")).count() <= 4, "je Tag die letzte: {left:?}");
        assert!(ages.windows(2).all(|w| w[0] - w[1] <= 7), "keine Lücke über eine Woche: {ages:?}");
        assert!((358..365).contains(&ages[0]), "ein Jahr zurück: {ages:?}");
    }

    #[test]
    fn keep_zero_keeps_nothing() {
        let all = ["20261221-120000000Z".to_string(), "20261222-120000000Z".to_string()];
        assert!(kept(&all, Date::constant(2026, 12, 22), 0).is_empty());
        assert_eq!(kept(&all, Date::constant(2026, 12, 22), 1).len(), 2);
    }

    #[test]
    fn prune_leaves_other_files() {
        let d = std::env::temp_dir().join(format!("rdpm-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["20200101-100000000Z.rdpdb", "20200101-110000000Z.rdpdb", "notiz.txt"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        prune(&d, 1);
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["20200101-110000000Z.rdpdb", "notiz.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
