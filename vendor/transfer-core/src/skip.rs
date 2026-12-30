//! Skip-Liste: Dateien und Ordner, die beim Übertragen übergangen werden
//! (Werkzeuge > Selektive Übertragung > Skip-Liste, und je Seite eine eigene).
//!
//! Format wie die skiplist.dat des Originals: `<Bereich>.<Maske>`, Bereich 0 = Dateien und
//! Ordner, 1 = nur Dateien, 2 = nur Ordner.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Both,
    Files,
    Folders,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SkipRule {
    pub scope: Scope,
    pub mask: String,
    /// Übertragen statt überspringen (Regeln der selektiven Übertragung).
    pub keep: bool,
}

/// Ein Eintrag wie "0.date"; ohne Bereich gilt er für beides.
pub fn parse_entry(s: &str) -> Option<SkipRule> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (scope, mask) = match s.split_once('.') {
        Some(("0", m)) => (Scope::Both, m),
        Some(("1", m)) => (Scope::Files, m),
        Some(("2", m)) => (Scope::Folders, m),
        _ => (Scope::Both, s),
    };
    (!mask.is_empty()).then(|| SkipRule { scope, mask: mask.to_string(), keep: false })
}

pub fn format_entry(r: &SkipRule) -> String {
    let n = match r.scope {
        Scope::Both => 0,
        Scope::Files => 1,
        Scope::Folders => 2,
    };
    format!("{n}.{}", r.mask)
}

/// Liste als ein Text (Einträge mit Zeilenumbruch getrennt), für Einstellungen und Seiten.
pub fn decode_list(s: &str) -> Vec<SkipRule> {
    s.lines().filter_map(parse_entry).collect()
}

pub fn encode_list(rules: &[SkipRule]) -> String {
    rules.iter().map(format_entry).collect::<Vec<_>>().join("\n")
}

/// Wird `name` übergangen?
/// Die erste passende Regel entscheidet; ohne Treffer wird übertragen.
pub fn skipped(rules: &[SkipRule], name: &str, is_dir: bool) -> bool {
    rules
        .iter()
        .find(|r| {
            let fits = match r.scope {
                Scope::Both => true,
                Scope::Files => !is_dir,
                Scope::Folders => is_dir,
            };
            fits && crate::files::wildcard(&r.mask, name)
        })
        .is_some_and(|r| !r.keep)
}

/// Gültige Regeln: der Schalter der Seite (Global/An/Aus) geht vor dem globalen; wenn an,
/// gelten globale und eigene Liste der Seite zusammen.
pub fn active_rules(global_on: bool, global: &str, site_on: Option<bool>, site: &str) -> Vec<SkipRule> {
    if !site_on.unwrap_or(global_on) {
        return Vec::new();
    }
    let mut rules = decode_list(global);
    rules.extend(decode_list(site));
    rules
}

/// Für relative Pfade wie "a/Sample/x.txt": übergangen, wenn der Name selbst oder ein Ordner
/// darüber passt.
pub fn skipped_path(rules: &[SkipRule], rel: &str, is_dir: bool) -> bool {
    let parts: Vec<&str> = rel.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts.iter().enumerate().any(|(i, name)| {
        let last = i + 1 == parts.len();
        skipped(rules, name, if last { is_dir } else { true })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(scope: Scope, mask: &str) -> SkipRule {
        SkipRule { scope, mask: mask.into(), keep: false }
    }

    #[test]
    fn reads_the_original_format() {
        assert_eq!(parse_entry("0.date"), Some(rule(Scope::Both, "date")));
        assert_eq!(parse_entry("1.*.nfo"), Some(rule(Scope::Files, "*.nfo")));
        assert_eq!(parse_entry("2.Sample"), Some(rule(Scope::Folders, "Sample")));
        assert_eq!(parse_entry("thumbs.db"), Some(rule(Scope::Both, "thumbs.db")), "ohne Bereich");
        assert_eq!(parse_entry("  "), None);
        assert_eq!(format_entry(&rule(Scope::Files, "*.nfo")), "1.*.nfo");
    }

    #[test]
    fn site_switch_and_lists_combine() {
        assert!(active_rules(false, "0.date", None, "0.imdb").is_empty(), "global aus, Seite auf Global");
        assert_eq!(active_rules(true, "0.date", None, "0.imdb"), vec![rule(Scope::Both, "date"), rule(Scope::Both, "imdb")]);
        assert_eq!(active_rules(false, "0.date", Some(true), "0.imdb").len(), 2, "Seite schaltet ein");
        assert!(active_rules(true, "0.date", Some(false), "0.imdb").is_empty(), "Seite schaltet aus");
    }

    #[test]
    fn folders_higher_up_count_too() {
        let rules = vec![rule(Scope::Folders, "Sample"), rule(Scope::Files, "*.nfo")];
        assert!(skipped_path(&rules, "Release/Sample/clip.mkv", false));
        assert!(skipped_path(&rules, "Release/Sample", true));
        assert!(skipped_path(&rules, "Release/info.nfo", false));
        assert!(!skipped_path(&rules, "Release/clip.mkv", false));
        assert!(!skipped_path(&rules, "Sample.mkv/x", false), "Datei namens Sample ist kein Ordner");
    }

    #[test]
    fn list_round_trips() {
        let rules = vec![rule(Scope::Both, "date"), rule(Scope::Folders, "Sample"), rule(Scope::Files, "*.tmp")];
        assert_eq!(decode_list(&encode_list(&rules)), rules);
        assert!(decode_list("").is_empty());
    }

    #[test]
    fn scope_decides_files_or_folders() {
        let rules = vec![rule(Scope::Files, "*.nfo"), rule(Scope::Folders, "Sample"), rule(Scope::Both, "date")];
        assert!(skipped(&rules, "release.NFO", false), "Groß/Klein egal");
        assert!(!skipped(&rules, "info.nfo", true), "nur Dateien");
        assert!(skipped(&rules, "Sample", true));
        assert!(!skipped(&rules, "Sample", false), "nur Ordner");
        assert!(skipped(&rules, "date", false) && skipped(&rules, "date", true));
        assert!(!skipped(&rules, "update", false), "ganzer Name, kein Teilstück");
    }
}
