//! File entries shared by the local and remote browsers, and how sizes and dates are shown.

use chrono::NaiveDateTime;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<NaiveDateTime>,
    pub owner: String,
    pub group: String,
    pub attrib: String,
    pub hidden: bool,
    /// Drives in the local "My Computer" view.
    pub is_drive: bool,
    /// SFTP: Besitzer und Gruppe als Zahl, `owner`/`group` sind die Namen dazu (Attribute/CHMOD).
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// Einstellungen > Oberfläche > Größen- und Geschwindigkeitsformat (0 = Automatisch).
static SIZE_FMT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static SPEED_FMT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_formats(size: u8, speed: u8) {
    SIZE_FMT.store(size, std::sync::atomic::Ordering::Relaxed);
    SPEED_FMT.store(speed, std::sync::atomic::Ordering::Relaxed);
}

/// Ganze Zahl mit Tausenderpunkt (bzw. -komma ohne Dezimalkomma).
fn grouped(n: u64, comma: bool) -> String {
    let sep = if comma { '.' } else { ',' };
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

fn dec(v: f64, places: usize, unit: &str, comma: bool) -> String {
    let s = format!("{v:.places$}");
    format!("{} {unit}", if comma { s.replace('.', ",") } else { s })
}

/// Größe in festem Format: 1 Bytes, 2 KB, 3 MB. `list`: Spalte der Dateiliste (Bytes ohne Einheit).
pub fn size_fmt(bytes: u64, fmt: u8, list: bool, comma: bool) -> String {
    match fmt {
        1 if list => grouped(bytes, comma),
        1 => format!("{} Bytes", grouped(bytes, comma)),
        2 => format!("{} KB", grouped(bytes.div_ceil(1024), comma)),
        _ => dec(bytes as f64 / 1024.0 / 1024.0, 2, "MB", comma),
    }
}

/// Geschwindigkeit in festem Format: 1 KB/s, 2 MB/s.
pub fn speed_fmt(bytes_per_sec: f64, fmt: u8, comma: bool) -> String {
    match fmt {
        1 => dec(bytes_per_sec / 1024.0, 2, "KB/s", comma),
        _ => dec(bytes_per_sec / 1024.0 / 1024.0, 2, "MB/s", comma),
    }
}

/// Ganze KB, angefangene zählen voll (wie Explorer und WinSCP; das Original rundet ab, dann
/// stehen kleine Dateien als "0 KB" da).
fn list_kb(bytes: u64) -> String {
    format!("{} KB", bytes.div_ceil(1024))
}

/// List sizes as the original shows them: "1 KB", "4,10 MB".
pub fn size_list(bytes: u64) -> String {
    let fmt = SIZE_FMT.load(std::sync::atomic::Ordering::Relaxed);
    if fmt != 0 {
        return size_fmt(bytes, fmt, true, crate::i18n::decimal_comma());
    }
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB * KB {
        list_kb(bytes)
    } else if b < KB * KB * KB {
        decimal(b / (KB * KB), 2, "MB")
    } else {
        decimal(b / (KB * KB * KB), 2, "GB")
    }
}

/// Totals in the status line: "4,11 MB", "285,64 GB", bytes below 1 KB.
pub fn size_total(bytes: u64) -> String {
    let fmt = SIZE_FMT.load(std::sync::atomic::Ordering::Relaxed);
    if fmt != 0 {
        return size_fmt(bytes, fmt, false, crate::i18n::decimal_comma());
    }
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} Bytes")
    } else if b < KB * KB {
        decimal(b / KB, 2, "KB")
    } else if b < KB * KB * KB {
        decimal(b / (KB * KB), 2, "MB")
    } else if b < KB * KB * KB * KB {
        decimal(b / (KB * KB * KB), 2, "GB")
    } else {
        decimal(b / (KB * KB * KB * KB), 2, "TB")
    }
}

pub fn decimal(v: f64, places: usize, unit: &str) -> String {
    let s = format!("{v:.places$}");
    let s = if crate::i18n::decimal_comma() { s.replace('.', ",") } else { s };
    format!("{s} {unit}")
}

pub fn speed(bytes_per_sec: f64) -> String {
    let fmt = SPEED_FMT.load(std::sync::atomic::Ordering::Relaxed);
    if fmt != 0 {
        return speed_fmt(bytes_per_sec, fmt, crate::i18n::decimal_comma());
    }
    if bytes_per_sec < 1024.0 * 1024.0 {
        decimal(bytes_per_sec / 1024.0, 2, "KB/s")
    } else {
        decimal(bytes_per_sec / 1024.0 / 1024.0, 2, "MB/s")
    }
}

pub fn date(d: &Option<NaiveDateTime>) -> String {
    // Kurzes Datum wie in der Windows-Region eingestellt, dazu die Uhrzeit mit Sekunden.
    match d {
        None => String::new(),
        Some(d) => d.format(&format!("{} %H:%M:%S", crate::i18n::region().date)).to_string(),
    }
}

pub fn duration(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

/// UTC to local time with today's offset, not the offset valid on that date: the original
/// shows a summer file time one hour early in winter (FileTimeToLocalFileTime behaviour).
pub fn utc_to_local_now_offset(utc: NaiveDateTime) -> NaiveDateTime {
    let off = chrono::Local::now().offset().local_minus_utc();
    utc + chrono::Duration::seconds(off as i64)
}

fn to_local(t: std::time::SystemTime) -> NaiveDateTime {
    let dt: chrono::DateTime<chrono::Utc> = t.into();
    utc_to_local_now_offset(dt.naive_utc())
}

pub fn list_local(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = e.metadata() else { continue };
        let (hidden, system) = hidden_system(&meta, &name);
        // Hidden system entries (desktop.ini, the "My Music" junctions) never show, as in
        // the original; plain hidden files follow the setting.
        if (system && hidden) || (hidden && !show_hidden) {
            continue;
        }
        let ft = e.file_type().ok();
        out.push(FileEntry {
            is_dir: meta.is_dir(),
            is_link: ft.map(|t| t.is_symlink()).unwrap_or(false),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified().ok().map(to_local),
            attrib: attrib_local(&meta),
            hidden,
            name,
            ..Default::default()
        });
    }
    Ok(out)
}

#[cfg(windows)]
fn hidden_system(meta: &std::fs::Metadata, _name: &str) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    let a = meta.file_attributes();
    (a & 0x2 != 0, a & 0x4 != 0)
}

#[cfg(not(windows))]
fn hidden_system(_meta: &std::fs::Metadata, name: &str) -> (bool, bool) {
    (name.starts_with('.'), false)
}

#[cfg(windows)]
fn attrib_local(meta: &std::fs::Metadata) -> String {
    use std::os::windows::fs::MetadataExt;
    let a = meta.file_attributes();
    let mut s = String::new();
    for (bit, c) in [(0x20, 'A'), (0x2, 'H'), (0x1, 'R'), (0x4, 'S')] {
        if a & bit != 0 {
            s.push(c);
        }
    }
    s
}

#[cfg(not(windows))]
fn attrib_local(_meta: &std::fs::Metadata) -> String {
    String::new()
}

/// Drive letters that exist, for the "My Computer" view.
pub fn drives() -> Vec<FileEntry> {
    let mut v = Vec::new();
    if cfg!(windows) {
        for c in b'A'..=b'Z' {
            let root = format!("{}:\\", c as char);
            if Path::new(&root).exists() {
                v.push(FileEntry { name: root, is_dir: true, is_drive: true, ..Default::default() });
            }
        }
    }
    v
}

/// Free space on the drive holding `path`.
#[cfg(windows)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free: u64 = 0;
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub fn free_space(_path: &Path) -> Option<u64> {
    None
}

pub fn documents_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Documents"))
        .filter(|p| p.exists())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("C:\\"))
}

/// Unix permission bits as "drwxr-xr-x".
pub fn mode_string(mode: u32, is_dir: bool, is_link: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_link { 'l' } else if is_dir { 'd' } else { '-' });
    for shift in [6, 3, 0] {
        let m = (mode >> shift) & 7;
        s.push(if m & 4 != 0 { 'r' } else { '-' });
        s.push(if m & 2 != 0 { 'w' } else { '-' });
        s.push(if m & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// Simple `*`/`?` matching, case-insensitive, for mask selection and skip lists.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard("*.txt", "a.TXT"));
        assert!(wildcard("a?c*", "abcdef"));
        assert!(!wildcard("*.txt", "a.txt.bak"));
    }

    #[test]
    fn size_format_follows_preferences() {
        // Einstellungen > Oberfläche > Größenformat: 1 Bytes, 2 KB, 3 MB
        assert_eq!(size_fmt(4_296_704, 1, true, true), "4.296.704");
        assert_eq!(size_fmt(4_296_704, 1, false, true), "4.296.704 Bytes");
        assert_eq!(size_fmt(4_296_704, 2, true, true), "4.196 KB");
        assert_eq!(size_fmt(4_296_704, 3, true, true), "4,10 MB");
        assert_eq!(size_fmt(4_296_704, 1, true, false), "4,296,704");
        assert_eq!(size_fmt(4_296_704, 3, true, false), "4.10 MB");
    }

    #[test]
    fn started_kilobytes_count_as_whole() {
        // wie Explorer und WinSCP: 69 Byte sind 1 KB, nicht 0 KB
        assert_eq!(list_kb(0), "0 KB");
        assert_eq!(list_kb(69), "1 KB");
        assert_eq!(list_kb(1024), "1 KB");
        assert_eq!(list_kb(1025), "2 KB");
        assert_eq!(list_kb(6 * 1024 + 300), "7 KB");
        assert_eq!(size_fmt(69, 2, true, true), "1 KB");
    }

    #[test]
    fn speed_format_follows_preferences() {
        // Geschwindigkeitsformat: 1 KB/s, 2 MB/s
        assert_eq!(speed_fmt(5_242_880.0, 1, true), "5120,00 KB/s");
        assert_eq!(speed_fmt(512_000.0, 2, true), "0,49 MB/s");
    }

    #[test]
    fn modes() {
        assert_eq!(mode_string(0o755, true, false), "drwxr-xr-x");
        assert_eq!(mode_string(0o644, false, false), "-rw-r--r--");
    }
}
