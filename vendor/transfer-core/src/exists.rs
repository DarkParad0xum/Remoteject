//! Optionen > Regeln für vorhandene Dateien (FrmFileExistOpt, FrmFileExistProp) und die
//! Rückfrage beim Übertragen (FrmExists).
//!
//! Je Richtung eine geordnete Liste: Größe und Datum der Quelle gegen das Ziel, die erste
//! passende Regel bestimmt die Aktion, sonst die Standardaktion. Gespeichert in exists.json.

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Act {
    Overwrite,
    #[default]
    Resume,
    Skip,
    Rename,
    Ask,
}

impl Act {
    pub const ALL: [Act; 5] = [Act::Overwrite, Act::Resume, Act::Skip, Act::Rename, Act::Ask];
    pub fn label(self) -> String {
        crate::i18n::tr(match self {
            Act::Overwrite => "Overwrite",
            Act::Resume => "Resume",
            Act::Skip => "Skip",
            Act::Rename => "Rename",
            Act::Ask => "Ask",
        })
    }
}

/// Größe der Quelle verglichen mit dem Ziel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SizeCmp {
    #[default]
    Any,
    Larger,
    Smaller,
    Equal,
}

/// Datum der Quelle verglichen mit dem Ziel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DateCmp {
    #[default]
    Any,
    Newer,
    Older,
    Same,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rule {
    pub size: SizeCmp,
    pub date: DateCmp,
    pub action: Act,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DirRules {
    pub rules: Vec<Rule>,
    pub default: Act,
}

impl DirRules {
    pub fn always(a: Act) -> Self {
        DirRules { rules: Vec::new(), default: a }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AllRules {
    pub down: DirRules,
    pub up: DirRules,
    pub fxp: DirRules,
}

impl AllRules {
    /// Aus der bisherigen Einstellung main/FileExists (0 Überschreiben, 1 Fortsetzen, 2 Überspringen).
    pub fn from_legacy(v: u8) -> Self {
        let a = [Act::Overwrite, Act::Resume, Act::Skip][v.min(2) as usize];
        AllRules { down: DirRules::always(a), up: DirRules::always(a), fxp: DirRules::always(a) }
    }
    pub fn encode(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
    pub fn decode(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }
}

fn size_fits(c: SizeCmp, src: u64, dst: u64) -> bool {
    match c {
        SizeCmp::Any => true,
        SizeCmp::Larger => src > dst,
        SizeCmp::Smaller => src < dst,
        SizeCmp::Equal => src == dst,
    }
}

/// Gleich heißt hier: höchstens zwei Sekunden auseinander (FAT und FTP runden).
fn date_fits(c: DateCmp, src: Option<NaiveDateTime>, dst: Option<NaiveDateTime>) -> bool {
    if c == DateCmp::Any {
        return true;
    }
    let (Some(s), Some(d)) = (src, dst) else { return false };
    let diff = (s - d).num_seconds();
    match c {
        DateCmp::Newer => diff > 2,
        DateCmp::Older => diff < -2,
        DateCmp::Same => diff.abs() <= 2,
        DateCmp::Any => true,
    }
}

pub fn decide(r: &DirRules, src_size: u64, src_date: Option<NaiveDateTime>, dst_size: u64, dst_date: Option<NaiveDateTime>) -> Act {
    r.rules.iter().find(|x| size_fits(x.size, src_size, dst_size) && date_fits(x.date, src_date, dst_date)).map(|x| x.action).unwrap_or(r.default)
}

/// Freier Name nach dem Muster "name (1).ext".
pub fn unique_name(name: &str, exists: &dyn Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !exists(c)).unwrap_or_else(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn t(h: u32) -> Option<chrono::NaiveDateTime> {
        NaiveDate::from_ymd_opt(2026, 11, 16).unwrap().and_hms_opt(h, 0, 0)
    }

    #[test]
    fn first_matching_rule_else_default() {
        let r = DirRules {
            rules: vec![
                Rule { size: SizeCmp::Equal, date: DateCmp::Same, action: Act::Skip },
                Rule { size: SizeCmp::Larger, date: DateCmp::Any, action: Act::Resume },
                Rule { size: SizeCmp::Any, date: DateCmp::Newer, action: Act::Overwrite },
            ],
            default: Act::Ask,
        };
        assert_eq!(decide(&r, 10, t(9), 10, t(9)), Act::Skip);
        assert_eq!(decide(&r, 20, t(9), 10, t(10)), Act::Resume, "Quelle größer");
        assert_eq!(decide(&r, 5, t(11), 10, t(10)), Act::Overwrite, "Quelle neuer");
        assert_eq!(decide(&r, 5, t(9), 10, t(10)), Act::Ask, "keine Regel");
        assert_eq!(decide(&r, 5, None, 10, t(10)), Act::Ask, "ohne Datum passt keine Datumsregel");
    }

    #[test]
    fn rename_finds_a_free_name() {
        let taken = ["a.txt", "a (1).txt", "ordner"];
        let ex = |n: &str| taken.contains(&n);
        assert_eq!(unique_name("a.txt", &ex), "a (2).txt");
        assert_eq!(unique_name("ordner", &ex), "ordner (1)");
        assert_eq!(unique_name("b.txt", &ex), "b (1).txt");
    }

    #[test]
    fn stored_rules_round_trip_and_migrate() {
        let mut a = AllRules::from_legacy(2);
        assert_eq!(a.down.default, Act::Skip);
        a.up.rules.push(Rule { size: SizeCmp::Smaller, date: DateCmp::Older, action: Act::Rename });
        assert_eq!(AllRules::decode(&a.encode()), Some(a));
    }
}
