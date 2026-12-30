//! Welche `Host`-Einträge der OpenSSH-`config` welchen Schlüssel nutzen. Nur lesen, nie schreiben.

use std::path::{Path, PathBuf};

use super::files::KeyFs;
use crate::i18n::tr;

/// Ein `IdentityFile` mit den Mustern des Blocks, in dem es steht
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostUse {
    pub patterns: Vec<String>,
    pub identity: PathBuf,
    pub in_match: bool,
}

/// Höchstens so viele `Include`-Ebenen, damit sich selbst einbindende Dateien nicht hängen
const MAX_DEPTH: usize = 16;

/// Aktueller Block: Muster eines `Host` oder ein `Match`
#[derive(Clone)]
struct Block {
    patterns: Vec<String>,
    in_match: bool,
}

/// Werte einer Zeile, Anführungszeichen beachtet. Ein Wort, das mit `#` beginnt, leitet wie bei
/// OpenSSH einen Kommentar bis zum Zeilenende ein.
fn words(value: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in value.chars() {
        match c {
            '#' if cur.is_empty() && !quoted => break,
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `*` und `?` ohne Beachtung der Groß- und Kleinschreibung
pub(super) fn glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some(c) => t.first().is_some_and(|x| x.to_lowercase().eq(c.to_lowercase())) && go(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

/// Pfad zum Vergleichen: Schrägstriche einheitlich, klein
pub(super) fn norm(p: &str) -> String {
    p.replace('/', "\\").to_lowercase()
}

/// `~`, `%d`, `%u`, `%%` auflösen; `%h`, `%r`, `%n` werden zu `*`. Andere Platzhalter: `None`.
/// Relative Pfade gelten ab dem Benutzerordner.
pub(super) fn expand(value: &str, home: &Path, user: &str) -> Option<String> {
    let home_s = home.to_string_lossy();
    let value = match value.strip_prefix('~') {
        Some(rest) => format!("{home_s}{rest}"),
        None => value.to_string(),
    };
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '%' => out.push('%'),
            'd' => out.push_str(&home_s),
            'u' => out.push_str(user),
            'h' | 'r' | 'n' => out.push('*'),
            _ => return None,
        }
    }
    let path = Path::new(&out);
    Some(if path.is_absolute() || out.starts_with('\\') || out.starts_with('/') { out } else { home.join(path).to_string_lossy().into_owned() })
}

/// Dateien für ein `Include`: relativ zu `.ssh`, Platzhalter nur im Dateinamen
fn include_files(fs: &dyn KeyFs, value: &str, ssh_dir: &Path, home: &Path) -> Vec<PathBuf> {
    let value = match value.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", home.to_string_lossy()),
        None => value.to_string(),
    };
    let path = if Path::new(&value).is_absolute() { PathBuf::from(&value) } else { ssh_dir.join(&value) };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else { return Vec::new() };
    let mut found: Vec<PathBuf> = fs.list(dir).unwrap_or_default().into_iter().filter(|f| glob(&name, &f.name)).map(|f| dir.join(f.name)).collect();
    found.sort();
    found
}

#[expect(clippy::too_many_arguments, reason = "Zustand der Rekursion")]
fn parse_file(fs: &dyn KeyFs, file: &Path, ssh_dir: &Path, home: &Path, user: &str, depth: usize, block: &mut Block, out: &mut Vec<HostUse>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(bytes) = fs.read_head(file, 1 << 20) else { return };
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
        let (key, rest) = line.split_at(split);
        let value = rest.trim_start().trim_start_matches('=').trim();
        match key.to_ascii_lowercase().as_str() {
            "host" => *block = Block { patterns: words(value), in_match: false },
            "match" => *block = Block { patterns: Vec::new(), in_match: true },
            "include" => {
                for v in words(value) {
                    for f in include_files(fs, &v, ssh_dir, home) {
                        parse_file(fs, &f, ssh_dir, home, user, depth + 1, block, out);
                    }
                }
            }
            "identityfile" => {
                if let Some(v) = words(value).first().and_then(|v| expand(v, home, user)) {
                    out.push(HostUse { patterns: block.patterns.clone(), identity: PathBuf::from(v), in_match: block.in_match });
                }
            }
            _ => {}
        }
    }
}

/// Alle `IdentityFile` aus `<ssh_dir>\config` samt `Include`. Fehlt die Datei: leer.
pub fn parse_config(fs: &dyn KeyFs, ssh_dir: &Path, home: &Path, user: &str) -> Vec<HostUse> {
    let mut out = Vec::new();
    // Vor dem ersten Host gilt alles für alle Hosts
    let mut block = Block { patterns: vec!["*".into()], in_match: false };
    parse_file(fs, &ssh_dir.join("config"), ssh_dir, home, user, 0, &mut block, &mut out);
    out
}

/// Hosts, die `key` nutzen, in Dateireihenfolge ohne Doppelte. `Host *` heißt "alle Hosts",
/// ein `Match`-Block "Match".
pub fn hosts_for(uses: &[HostUse], key: &Path) -> Vec<String> {
    let key = norm(&key.to_string_lossy());
    let mut out: Vec<String> = Vec::new();
    for u in uses {
        let id = norm(&u.identity.to_string_lossy());
        let hit = if id.contains(['*', '?']) { glob(&id, &key) } else { id == key };
        if !hit {
            continue;
        }
        let labels = if u.in_match {
            vec!["Match".to_string()]
        } else if u.patterns.iter().any(|p| p == "*") {
            vec![tr("All hosts")]
        } else {
            u.patterns.clone()
        };
        for l in labels {
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::mem::MemFs;
    use std::time::SystemTime;

    fn home() -> PathBuf {
        PathBuf::from(r"C:\Users\t")
    }
    fn ssh() -> PathBuf {
        home().join(".ssh")
    }

    fn fs_with(files: &[(&str, &str)]) -> MemFs {
        let fs = MemFs::with_dir(&ssh());
        fs.create_dir(&ssh().join("conf.d")).unwrap();
        for (name, text) in files {
            fs.put(&ssh().join(name), text.as_bytes(), SystemTime::UNIX_EPOCH);
        }
        fs
    }

    fn hosts(fs: &MemFs, key: &str) -> Vec<String> {
        hosts_for(&parse_config(fs, &ssh(), &home(), "t"), &ssh().join(key))
    }

    #[test]
    fn host_lines_with_several_patterns() {
        let fs = fs_with(&[("config", "# Kommentar\nHost a b\n    HostName 10.0.0.1\n    IdentityFile ~/.ssh/id_x\nHost c\n  IdentityFile \"~/.ssh/id_x\"\n")]);
        assert_eq!(hosts(&fs, "id_x"), ["a", "b", "c"]);
        assert_eq!(hosts(&fs, "ID_X"), ["a", "b", "c"], "Windows: Groß und klein gleich");
        assert!(hosts(&fs, "id_y").is_empty());
    }

    #[test]
    fn trailing_comment_is_no_host() {
        let fs = fs_with(&[("config", "Host a # alter Server\n  IdentityFile ~/.ssh/id_x # bis Mai\nHost b#1\n  IdentityFile ~/.ssh/id_x\n")]);
        assert_eq!(hosts(&fs, "id_x"), ["a", "b#1"]);
    }

    #[test]
    fn star_host_counts_as_all() {
        let fs = fs_with(&[("config", "IdentityFile ~/.ssh/id_global\nHost *\n  IdentityFile ~/.ssh/id_star\n")]);
        assert_eq!(hosts(&fs, "id_star"), ["All hosts"]);
        assert_eq!(hosts(&fs, "id_global"), ["All hosts"], "vor dem ersten Host gilt für alle");
    }

    #[test]
    fn include_with_glob_and_depth_limit() {
        let fs = fs_with(&[
            ("config", "Include conf.d/*.conf\nInclude config\n"),
            ("conf.d/a.conf", "Host srv-a\n  IdentityFile ~/.ssh/id_a\n"),
            ("conf.d/b.txt", "Host srv-b\n  IdentityFile ~/.ssh/id_a\n"),
        ]);
        assert_eq!(hosts(&fs, "id_a"), ["srv-a"]);
    }

    #[test]
    fn tokens_and_equals_syntax() {
        let fs = fs_with(&[("config", "Host x\n  IdentityFile=%d/.ssh/id_y\nHost y\n  identityfile ~/.ssh/id_%h\nHost z\n  IdentityFile C:/Users/%u/.ssh/key_%%z\n")]);
        assert_eq!(hosts(&fs, "id_y"), ["x", "y"]);
        assert_eq!(hosts(&fs, "id_srv"), ["y"]);
        assert_eq!(hosts(&fs, "key_%z"), ["z"]);
    }

    #[test]
    fn match_block_marks_match() {
        let fs = fs_with(&[("config", "Match host x exec \"true\"\n  IdentityFile ~/.ssh/id_m\n")]);
        assert_eq!(hosts(&fs, "id_m"), ["Match"]);
    }

    #[test]
    fn missing_config_is_empty() {
        let fs = MemFs::with_dir(&ssh());
        assert!(parse_config(&fs, &ssh(), &home(), "t").is_empty());
    }
}
