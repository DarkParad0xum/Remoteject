//! `Host`-Blöcke der OpenSSH-`config` bearbeiten. Geändert werden nur die Zeilen, die der Dialog
//! anfasst; Kommentare, Leerzeilen, andere Optionen, `Include`, `Match` und Zeilenenden bleiben.

use std::path::Path;

use zeroize::Zeroizing;

use super::config;
use super::files::{FileOp, KeyFs, apply_ops};

const NOT_UTF8: &str = "Die config ist kein gültiges UTF-8. Bitte mit \"Im Editor öffnen\" bearbeiten.";

/// Ein `Host`-Block: Zeilen `[start, end)`, `end` nach der letzten Optionszeile
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HostBlock {
    pub start: usize,
    pub end: usize,
    pub patterns: String,
    pub host_name: String,
    pub user: String,
    pub port: String,
    pub identity: Vec<String>,
    /// Weitere Optionen im Block
    pub other: usize,
}

/// Die Datei, wie sie gelesen wurde
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ConfigFile {
    pub text: String,
    pub exists: bool,
    /// Die Datei als Bytes, wie gelesen; `config.old` und der Vergleich vor dem Speichern nutzen sie
    pub raw: Vec<u8>,
    /// Gültiges UTF-8? Sonst wird nicht gespeichert, nur im Editor bearbeitet
    pub utf8: bool,
    pub blocks: Vec<HostBlock>,
    pub match_blocks: usize,
    pub includes: usize,
}

/// Inhalt des Dialogs
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HostEdit {
    pub patterns: String,
    pub host_name: String,
    pub user: String,
    pub port: String,
    pub identity: String,
}

/// Eine Optionszeile: Schlüsselwort klein, Wert ohne Anführungszeichen, Beginn und Ende des Werts in
/// der Zeile (dahinter kann ein Kommentar stehen)
struct Opt {
    key: String,
    value: String,
    value_at: usize,
    value_end: usize,
}

/// Länge des Werts am Anfang von `rest`, ohne Kommentar dahinter: `#` am Wortanfang außerhalb von
/// Anführungszeichen, wie bei OpenSSH
fn value_len(rest: &str) -> usize {
    let (mut quoted, mut word) = (false, false);
    for (i, c) in rest.char_indices() {
        match c {
            '#' if !quoted && !word => return rest[..i].trim_end().len(),
            '"' => (quoted, word) = (!quoted, true),
            c => word = quoted || !c.is_whitespace(),
        }
    }
    rest.trim_end().len()
}

/// Zeile ohne Zeilenende als Option lesen; Leer- und Kommentarzeilen geben `None`
fn option(line: &str) -> Option<Opt> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let indent = line.len() - trimmed.len();
    let key_len = trimmed.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(trimmed.len());
    let mut at = indent + key_len;
    let rest = &line[at..];
    let sep = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    at += sep;
    if line[at..].starts_with('=') {
        at += 1;
        at += line[at..].len() - line[at..].trim_start_matches([' ', '\t']).len();
    }
    let end = at + value_len(&line[at..]);
    let raw = &line[at..end];
    let value = raw.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(raw).to_string();
    Some(Opt { key: trimmed[..key_len].to_ascii_lowercase(), value, value_at: at, value_end: end })
}

/// Zeilen samt Zeilenende
fn segments(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

fn content(seg: &str) -> &str {
    seg.trim_end_matches('\n').trim_end_matches('\r')
}

fn eol_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Zeile `line` (ohne Zeilenende) mit dem Wert `new`; ein Kommentar dahinter bleibt
fn with_value(line: &str, new: &str) -> String {
    let (at, end) = option(line).map_or((line.len(), line.len()), |o| (o.value_at, o.value_end));
    let rest = line[end..].trim_end();
    format!("{}{new}{}{rest}", &line[..at], if rest.starts_with('#') { " " } else { "" })
}

/// Wert für die Datei: mit Leerzeichen oder `#` am Anfang in Anführungszeichen
fn quote(v: &str) -> String {
    if v.contains(char::is_whitespace) || v.starts_with('#') { format!("\"{v}\"") } else { v.to_string() }
}

/// Liest die `Host`-Blöcke; `Match` schließt einen Block und zählt nur mit.
pub fn parse_blocks(text: &str, exists: bool) -> ConfigFile {
    let segs = segments(text);
    let mut cfg = ConfigFile { text: text.to_string(), exists, raw: text.as_bytes().to_vec(), utf8: true, ..Default::default() };
    let mut current: Option<HostBlock> = None;
    for (i, seg) in segs.iter().enumerate() {
        let Some(opt) = option(content(seg)) else { continue };
        match opt.key.as_str() {
            "host" | "match" => {
                cfg.blocks.extend(current.take());
                if opt.key == "host" {
                    current = Some(HostBlock { start: i, end: i + 1, patterns: content(seg)[opt.value_at..opt.value_end].to_string(), ..Default::default() });
                } else {
                    cfg.match_blocks += 1;
                }
                continue;
            }
            "include" => cfg.includes += 1,
            _ => {}
        }
        if let Some(b) = &mut current {
            b.end = i + 1;
            match opt.key.as_str() {
                "hostname" if b.host_name.is_empty() => b.host_name = opt.value,
                "user" if b.user.is_empty() => b.user = opt.value,
                "port" if b.port.is_empty() => b.port = opt.value,
                "identityfile" => b.identity.push(opt.value),
                "include" => {}
                _ => b.other += 1,
            }
        }
    }
    cfg.blocks.extend(current);
    cfg
}

/// Datei als Bytes lesen, `None`: es gibt sie nicht. Ist sie kein gültiges UTF-8, wird sie angezeigt,
/// aber nicht gespeichert (sonst würden fremde Bytes auch in unberührten Zeilen ersetzt).
pub fn from_bytes(bytes: Option<Vec<u8>>) -> ConfigFile {
    let exists = bytes.is_some();
    let raw = bytes.unwrap_or_default();
    let utf8 = std::str::from_utf8(&raw).is_ok();
    let mut cfg = parse_blocks(&String::from_utf8_lossy(&raw), exists);
    cfg.raw = raw;
    cfg.utf8 = utf8;
    cfg
}

/// Fehler im Dialog, `None`: gültig
pub fn edit_error(e: &HostEdit) -> Option<&'static str> {
    let fields = [&e.patterns, &e.host_name, &e.user, &e.port, &e.identity];
    if fields.iter().any(|f| f.contains(['"', '\n', '\r'])) {
        return Some("Anführungszeichen und Zeilenumbrüche sind nicht erlaubt");
    }
    if e.patterns.trim().is_empty() {
        return Some("Host-Muster fehlt");
    }
    if e.patterns.contains('#') {
        return Some("Host-Muster darf kein # enthalten");
    }
    if !e.port.trim().is_empty() && !matches!(e.port.trim().parse::<u32>(), Ok(1..=65535)) {
        return Some("Port muss zwischen 1 und 65535 liegen");
    }
    None
}

/// Neuer Text mit dem geänderten (`Some`) oder neuen (`None`) Block
pub fn apply_edit(cfg: &ConfigFile, target: Option<usize>, e: &HostEdit) -> String {
    let eol = eol_of(&cfg.text);
    let fields = [("HostName", "hostname", e.host_name.trim()), ("User", "user", e.user.trim()), ("Port", "port", e.port.trim()), ("IdentityFile", "identityfile", e.identity.trim())];
    let Some(block) = target.and_then(|i| cfg.blocks.get(i)) else {
        let mut lines = format!("Host {}{eol}", e.patterns.trim());
        for (name, _, value) in fields {
            if !value.is_empty() {
                lines.push_str(&format!("    {name} {}{eol}", quote(value)));
            }
        }
        // Vor ein "Host *": OpenSSH nimmt den ersten passenden Wert, die Vorgaben dort würden sonst gewinnen
        if let Some(star) = cfg.blocks.iter().find(|b| b.patterns.trim() == "*") {
            let mut segs = segments(&cfg.text);
            let mut at = star.start;
            while at > 0 && content(&segs[at - 1]).trim_start().starts_with('#') {
                at -= 1;
            }
            segs.insert(at, format!("{lines}{eol}"));
            return segs.concat();
        }
        let mut out = cfg.text.clone();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(eol);
        }
        out.push_str(&lines);
        return out;
    };
    let mut segs = segments(&cfg.text);
    // Ersetzen und Entfernen von unten nach oben, damit die Zeilennummern stimmen
    let mut missing = Vec::new();
    // Das Blockende wandert mit jeder entfernten Zeile mit, sonst reicht die Suche in den nächsten Block
    let mut end = block.end;
    for (name, key, value) in fields.iter().rev() {
        let line = (block.start + 1..end).find(|&i| option(content(&segs[i])).is_some_and(|o| o.key == *key));
        match (line, value.is_empty()) {
            (Some(i), true) => {
                segs.remove(i);
                end -= 1;
            }
            (Some(i), false) => {
                let c = content(&segs[i]);
                let ending = &segs[i][c.len()..];
                segs[i] = format!("{}{}", with_value(c, &quote(value)), if ending.is_empty() { eol } else { ending });
            }
            (None, false) => missing.push(format!("    {name} {}{eol}", quote(value))),
            (None, true) => {}
        }
    }
    let host = content(&segs[block.start]).to_string();
    let ending = segs[block.start][host.len()..].to_string();
    segs[block.start] = format!("{}{}", with_value(&host, e.patterns.trim()), if ending.is_empty() { eol.to_string() } else { ending });
    for line in missing {
        segs.insert(block.start + 1, line);
    }
    segs.concat()
}

/// Neuer Text ohne den Block; Kommentare darüber bleiben
pub fn remove_block(cfg: &ConfigFile, index: usize) -> String {
    let Some(b) = cfg.blocks.get(index) else { return cfg.text.clone() };
    segments(&cfg.text).into_iter().enumerate().filter(|(i, _)| *i < b.start || *i >= b.end).map(|(_, s)| s).collect()
}

/// Schreibt `new_text`, wenn die Datei noch so ist wie gelesen. Der alte Stand kommt nach `config.old`.
pub fn save(fs: &dyn KeyFs, path: &Path, read: &ConfigFile, new_text: &str) -> Result<(), String> {
    if !read.utf8 {
        return Err(NOT_UTF8.into());
    }
    let now = fs.read_head(path, 16 << 20).ok();
    let unchanged = match (&now, read.exists) {
        (Some(b), true) => *b == read.raw,
        (None, false) => true,
        _ => false,
    };
    if !unchanged {
        return Err("Die config wurde inzwischen geändert und ist neu gelesen. Bitte den Eintrag neu wählen.".into());
    }
    let dir = path.parent().unwrap_or(path);
    if fs.list(dir).is_err() {
        fs.create_dir(dir).map_err(|e| format!("Ordner {} nicht angelegt: {e}", dir.display()))?;
    }
    let mut ops = Vec::new();
    if read.exists {
        ops.push(FileOp::Write { path: path.with_file_name("config.old"), data: Zeroizing::new(read.raw.clone()), like: Some(path.to_path_buf()) });
    }
    ops.push(FileOp::Write { path: path.to_path_buf(), data: Zeroizing::new(new_text.as_bytes().to_vec()), like: None });
    apply_ops(fs, &ops)
}

/// Text mit dem neuen Dateinamen in jedem `IdentityFile`, das auf `old` zeigt; `None`: keines tut es.
/// Schreibweise des Ordners und Kommentare bleiben.
fn rename_identity(text: &str, old: &Path, new_name: &str, home: &Path, user: &str) -> Option<String> {
    let old = config::norm(&old.to_string_lossy());
    let mut found = false;
    let out = segments(text)
        .into_iter()
        .map(|seg| {
            let line = content(&seg);
            let Some(o) = option(line).filter(|o| o.key == "identityfile" && config::expand(&o.value, home, user).is_some_and(|v| config::norm(&v) == old)) else { return seg };
            found = true;
            let folder = &o.value[..o.value.rfind(['/', '\\']).map_or(0, |i| i + 1)];
            format!("{}{}", with_value(line, &quote(&format!("{folder}{}", new_name.replace('%', "%%")))), &seg[line.len()..])
        })
        .collect();
    found.then_some(out)
}

/// Dateischritte, damit die `config` beim Umbenennen von `old` mitzieht (alter Stand nach
/// `config.old`). Leer, wenn sie ihn nicht nennt. Eingebundene Dateien (`Include`) bleiben.
pub fn rename_ops(fs: &dyn KeyFs, path: &Path, old: &Path, new_name: &str, home: &Path, user: &str) -> Result<Vec<FileOp>, String> {
    let cfg = from_bytes(fs.read_head(path, 16 << 20).ok());
    let Some(new) = rename_identity(&cfg.text, old, new_name, home, user) else { return Ok(Vec::new()) };
    if !cfg.utf8 {
        return Err(NOT_UTF8.into());
    }
    Ok(vec![
        FileOp::Write { path: path.with_file_name("config.old"), data: Zeroizing::new(cfg.raw), like: Some(path.to_path_buf()) },
        FileOp::Write { path: path.to_path_buf(), data: Zeroizing::new(new.into_bytes()), like: None },
    ])
}

/// Zeilen eines Blocks als Text, zum Vergleich nach einem Neulesen
pub fn block_text(cfg: &ConfigFile, index: usize) -> Option<String> {
    let b = cfg.blocks.get(index)?;
    Some(segments(&cfg.text).get(b.start..b.end)?.concat())
}

/// Eintrag für `IdentityFile` zu einer Schlüsseldatei: in `.ssh` als `~/.ssh/<name>`, sonst der volle Pfad
pub fn identity_for_key(private: &Path, ssh_dir: &Path) -> String {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    match (private.parent(), private.file_name()) {
        (Some(parent), Some(name)) if norm(parent) == norm(ssh_dir) => identity_for(&name.to_string_lossy()),
        // OpenSSH liest `\\` in der config als Escape (aus `\\\\srv` würde `\\srv`), `/` versteht es auch
        _ => private.to_string_lossy().replace('\\', "/"),
    }
}

/// Eintrag für `IdentityFile` zu einem Schlüssel in `.ssh`
pub fn identity_for(name: &str) -> String {
    format!("~/.ssh/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::mem::MemFs;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const SAMPLE: &str = "# Kopf\nInclude conf.d/*\nServerAliveInterval 30\n\n# Server A\nHost a a2\n    hostname 10.0.0.1\n    User root\n    Port 2222\n    IdentityFile ~/.ssh/id_a\n    ForwardAgent no\n\n# Server B\nHost b\n  HostName=b.example\n  IdentityFile ~/.ssh/id_b\n  IdentityFile ~/.ssh/id_b2\n\nMatch host x\n  User m\n";

    fn edit(p: &str, h: &str, u: &str, port: &str, id: &str) -> HostEdit {
        HostEdit { patterns: p.into(), host_name: h.into(), user: u.into(), port: port.into(), identity: id.into() }
    }

    #[test]
    fn blocks_with_fields_and_untouched_rest() {
        let c = parse_blocks(SAMPLE, true);
        assert_eq!((c.blocks.len(), c.match_blocks, c.includes), (2, 1, 1));
        let a = &c.blocks[0];
        assert_eq!((a.patterns.as_str(), a.host_name.as_str(), a.user.as_str(), a.port.as_str(), a.other), ("a a2", "10.0.0.1", "root", "2222", 1));
        assert_eq!(a.identity, ["~/.ssh/id_a"]);
        assert_eq!((a.start, a.end), (5, 11), "endet nach ForwardAgent, Leerzeile und Kommentar gehören zu b");
        let b = &c.blocks[1];
        assert_eq!((b.host_name.as_str(), b.identity.len()), ("b.example", 2));
    }

    #[test]
    fn edit_changes_only_field_lines() {
        let c = parse_blocks(SAMPLE, true);
        let new = apply_edit(&c, Some(0), &edit("a a2", "10.0.0.9", "admin", "", "~/.ssh/id_neu"));
        let want = SAMPLE.replace("    hostname 10.0.0.1\n", "    hostname 10.0.0.9\n").replace("    User root\n", "    User admin\n").replace("    Port 2222\n", "").replace("IdentityFile ~/.ssh/id_a\n", "IdentityFile ~/.ssh/id_neu\n");
        assert_eq!(new, want);
        let added = apply_edit(&c, Some(1), &edit("b", "b.example", "neu", "22", "~/.ssh/id_b"));
        assert!(added.contains("Host b\n    User neu\n    Port 22\n  HostName=b.example\n  IdentityFile ~/.ssh/id_b\n  IdentityFile ~/.ssh/id_b2\n"), "{added}");
    }

    #[test]
    fn edit_keeps_crlf_and_quotes_spaces() {
        let crlf = SAMPLE.replace('\n', "\r\n");
        let c = parse_blocks(&crlf, true);
        let new = apply_edit(&c, Some(0), &edit("a a2", "10.0.0.1", "root", "2222", "C:/Mein Ordner/id"));
        assert!(new.contains("    IdentityFile \"C:/Mein Ordner/id\"\r\n"), "{new}");
        assert!(!new.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn new_block_appended_and_remove_keeps_comments() {
        let c = parse_blocks(SAMPLE, true);
        let new = apply_edit(&c, None, &edit("neu", "192.0.2.1", "", "", "~/.ssh/id_x"));
        assert_eq!(new, format!("{SAMPLE}\nHost neu\n    HostName 192.0.2.1\n    IdentityFile ~/.ssh/id_x\n"));
        let empty = parse_blocks("", false);
        assert_eq!(apply_edit(&empty, None, &edit("x", "h", "", "", "")), "Host x\n    HostName h\n");
        let removed = remove_block(&c, 0);
        assert!(removed.contains("# Server A\n\n# Server B\nHost b\n"), "{removed}");
        assert!(!removed.contains("Host a"));
        assert!(removed.starts_with("# Kopf\nInclude conf.d/*\nServerAliveInterval 30\n"));
    }

    #[test]
    fn edit_two_removals_stay_inside_block() {
        let text = "Host a\n    HostName 10.0.0.1\n    Port 2222\n    IdentityFile ~/.ssh/id_a\nHost b\n    User deploy\n";
        let c = parse_blocks(text, true);
        assert_eq!(apply_edit(&c, Some(0), &edit("a", "10.0.0.1", "", "", "")), "Host a\n    HostName 10.0.0.1\nHost b\n    User deploy\n");
        assert_eq!(apply_edit(&c, Some(0), &edit("a", "10.0.0.1", "root", "", "")), "Host a\n    User root\n    HostName 10.0.0.1\nHost b\n    User deploy\n");
    }

    #[test]
    fn new_block_goes_before_host_star() {
        let c = parse_blocks("Host a\n  User x\n\n# Vorgaben\nHost *\n  User pat\n", true);
        assert_eq!(apply_edit(&c, None, &edit("srv", "", "root", "", "")), "Host a\n  User x\n\nHost srv\n    User root\n\n# Vorgaben\nHost *\n  User pat\n");
    }

    #[test]
    fn non_utf8_config_is_not_saved() {
        let path = PathBuf::from(r"C:\Users\t\.ssh\config");
        let fs = MemFs::with_dir(path.parent().unwrap());
        let raw = b"# M\xfcller\nHost a\n  User x\n".to_vec();
        fs.put(&path, &raw, SystemTime::UNIX_EPOCH);
        let c = from_bytes(Some(raw.clone()));
        assert!(c.exists && !c.utf8);
        assert_eq!(c.blocks.len(), 1);
        assert!(save(&fs, &path, &c, "Host a\n").unwrap_err().contains("UTF-8"));
        assert_eq!(fs.get(&path).unwrap(), raw);
        assert!(fs.get(&path.with_file_name("config.old")).is_none());
    }

    #[test]
    fn edit_error_checks_pattern_and_port() {
        assert!(edit_error(&edit("", "h", "", "", "")).is_some());
        assert!(edit_error(&edit("a#b", "h", "", "", "")).is_some());
        assert!(edit_error(&edit("a", "h", "", "70000", "")).is_some());
        assert!(edit_error(&edit("a", "h", "", "x", "")).is_some());
        assert!(edit_error(&edit("a", "h\"", "", "", "")).is_some());
        assert_eq!(edit_error(&edit("a b", "h", "u", "22", "~/.ssh/id")), None);
        assert_eq!(identity_for("id_x"), "~/.ssh/id_x");
    }

    #[test]
    fn identity_for_key_outside_ssh() {
        assert_eq!(identity_for_key(Path::new(r"C:\Users\t\.ssh\id_x"), Path::new(r"C:\Users\t\.SSH\")), "~/.ssh/id_x");
        // Volle Pfade mit `/`: OpenSSH liest `\\` in der config als Escape
        assert_eq!(identity_for_key(Path::new(r"D:\Meine Keys\id_y"), Path::new(r"C:\Users\t\.ssh")), "D:/Meine Keys/id_y");
        assert_eq!(identity_for_key(Path::new(r"\\srv\keys\id_a"), Path::new(r"C:\Users\t\.ssh")), "//srv/keys/id_a");
    }

    /// Kommentar hinter einem Wert: gehört nicht zum Wert und bleibt beim Ändern stehen
    #[test]
    fn trailing_comment_is_not_part_of_value() {
        let text = "Host a # alt\n  HostName 10.0.0.1   # Keller\n  Port 22 #2222\n  IdentityFile \"C:/Mein #1/id\" # x\n  User a#b\n";
        let c = parse_blocks(text, true);
        let b = &c.blocks[0];
        assert_eq!((b.patterns.as_str(), b.host_name.as_str(), b.port.as_str(), b.user.as_str()), ("a", "10.0.0.1", "22", "a#b"));
        assert_eq!(b.identity, ["C:/Mein #1/id"]);
        assert_eq!(apply_edit(&c, Some(0), &edit("a", "10.0.0.1", "a#b", "22", "C:/Mein #1/id")), text, "nichts geändert, nichts anders");
        let new = apply_edit(&c, Some(0), &edit("b", "10.0.0.9", "a#b", "22", "C:/Mein #1/id"));
        assert_eq!(new, text.replace("Host a #", "Host b #").replace("10.0.0.1 ", "10.0.0.9 "));
        assert_eq!(with_value("  Port # leer", "22"), "  Port 22 # leer");
    }

    /// Umbenennen: jede Schreibweise desselben Pfads zieht mit, andere Schlüssel nicht
    #[test]
    fn rename_follows_identity_file() {
        let ssh = PathBuf::from(r"C:\Users\t\.ssh");
        let home = PathBuf::from(r"C:\Users\t");
        let path = ssh.join("config");
        let fs = MemFs::with_dir(&ssh);
        let text = "Host a\r\n  IdentityFile ~/.ssh/id_a # alt\r\n  IdentityFile ~/.ssh/id_ab\r\nHost b\r\n  identityfile=\"C:/Users/%u/.ssh/ID_A\"\r\nHost c\r\n  IdentityFile ~/.ssh/id_%h\r\n";
        fs.put(&path, text.as_bytes(), SystemTime::UNIX_EPOCH);
        let ops = rename_ops(&fs, &path, &ssh.join("id_a"), "id neu", &home, "t").unwrap();
        apply_ops(&fs, &ops).unwrap();
        let want = text.replace("~/.ssh/id_a #", "\"~/.ssh/id neu\" #").replace("%u/.ssh/ID_A", "%u/.ssh/id neu");
        assert_eq!(String::from_utf8(fs.get(&path).unwrap()).unwrap(), want);
        assert_eq!(fs.get(&path.with_file_name("config.old")).unwrap(), text.as_bytes());
        assert!(rename_ops(&fs, &path, &ssh.join("id_x"), "id_y", &home, "t").unwrap().is_empty());
    }

    #[test]
    fn save_creates_missing_folder() {
        let path = PathBuf::from(r"C:\Users\t\.ssh\config");
        let fs = MemFs::default();
        assert!(fs.list(path.parent().unwrap()).is_err());
        save(&fs, &path, &parse_blocks("", false), "Host x\n").unwrap();
        assert!(fs.list(path.parent().unwrap()).is_ok(), "Ordner angelegt");
        assert_eq!(fs.get(&path).unwrap(), b"Host x\n");
    }

    #[test]
    fn save_refuses_changed_file_and_writes_old() {
        let path = PathBuf::from(r"C:\Users\t\.ssh\config");
        let fs = MemFs::with_dir(path.parent().unwrap());
        fs.put(&path, SAMPLE.as_bytes(), SystemTime::UNIX_EPOCH);
        let c = parse_blocks(SAMPLE, true);
        save(&fs, &path, &c, "neu\n").unwrap();
        assert_eq!(fs.get(&path).unwrap(), b"neu\n");
        assert_eq!(fs.get(&path.with_file_name("config.old")).unwrap(), SAMPLE.as_bytes());
        assert!(save(&fs, &path, &c, "nochmal\n").unwrap_err().contains("geändert"));
        let fresh = MemFs::with_dir(path.parent().unwrap());
        save(&fresh, &path, &parse_blocks("", false), "Host x\n").unwrap();
        assert!(fresh.get(&path.with_file_name("config.old")).is_none());
    }
}
