//! Optionen > SSH-Schlüssel (auch Toolbar): Reiter "Schlüssel", "config" und "Bekannte Hosts",
//! Knopfzeile, Dialoge. Lesen und Schreiben laufen in einem eigenen Hintergrund-Thread, die Logik
//! steht in `crate::sshkeys`.
//! Es geht um die Schlüssel des Windows-Benutzers dieses PCs: für jede Rolle, auch offline, nichts
//! davon in der Datenbank. Weitere Ordner und Spaltenbreiten stehen je PC in `databases.json`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use egui::{pos2, vec2, Align, Align2, Color32, FontId, Layout, Rect, Sense, Stroke, TextEdit, Ui, UiBuilder};
use zeroize::{Zeroize, Zeroizing};

use crate::app::{App, Tab, TabView};
use crate::i18n::{t, tf, translate};
use crate::icons::Glyph;
use crate::sshkeys::config_edit::{self, HostBlock, HostEdit};
use crate::sshkeys::files::{apply_ops, KeyFs};
use crate::sshkeys::keys::{self, KeyKind, KeyRow, Putty, Scan, Warning};
use crate::sshkeys::known_hosts::{self, KnownHost};
use crate::sshkeys::ops::{self, Edit, EditError, NewKey, PassChange};
use crate::sshkeys::openssh::KeyType;
use crate::theme::Palette;
use crate::ui_util;

/// Fester Schlüssel des Tabs: ein zweiter Klick holt den offenen nach vorn (`App::open_tab`)
pub const KEY: &str = "ssh-keys";

/// Höhe der Knopfzeile unter der Tabelle, der Reiter darüber, von Kopf und Zeilen der Tabelle
const BAR_H: f32 = 34.0;
const TAB_H: f32 = 26.0;
const HEADER_H: f32 = 22.0;
const ROW_H: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Keys,
    Config,
    Hosts,
}

/// Formular "Neuer Schlüssel"
#[derive(Default)]
pub(crate) struct NewForm {
    pub rsa: bool,
    /// Zielordner: `.ssh` oder ein weiterer Schlüsselordner
    pub folder: PathBuf,
    pub name: String,
    pub comment: String,
    /// Passwortfelder nullen sich beim Verwerfen selbst (`Zeroizing`)
    pub pass: Zeroizing<String>,
    pub pass2: Zeroizing<String>,
    pub error: Option<String>,
}

impl NewForm {
    /// Passwörter sofort nullen, etwa beim Abbrechen
    pub(crate) fn wipe(&mut self) {
        self.pass.zeroize();
        self.pass2.zeroize();
    }
}

/// Formular "Bearbeiten"
#[derive(Default)]
pub(crate) struct EditForm {
    row: Option<KeyRow>,
    new_name: String,
    comment: String,
    old_pass: Zeroizing<String>,
    remove: bool,
    pass: Zeroizing<String>,
    pass2: Zeroizing<String>,
    error: Option<String>,
}

impl EditForm {
    fn wipe(&mut self) {
        self.old_pass.zeroize();
        self.pass.zeroize();
        self.pass2.zeroize();
    }
    fn encrypted(&self) -> bool {
        self.row.as_ref().is_some_and(|r| r.encrypted == Some(true))
    }
}

/// Passwort für "Als PuTTY speichern" bei einem verschlüsselten Schlüssel
#[derive(Default)]
pub(crate) struct PassForm {
    row: Option<KeyRow>,
    pass: Zeroizing<String>,
    error: Option<String>,
}

/// Formular für einen `Host`-Block; `index` None heißt neuer Block
#[derive(Default)]
pub(crate) struct HostForm {
    index: Option<usize>,
    /// Text des Blocks beim Öffnen; nach einem Neulesen wird nur in denselben Block geschrieben
    orig: String,
    edit: HostEdit,
    error: Option<String>,
}

enum Dialog {
    New(NewForm),
    /// Liste der Schlüsselordner, mit Fehlertext vom letzten Hinzufügen
    Folders(Option<String>),
    Host(HostForm),
    DeleteBlock(usize, String),
    Edit(EditForm),
    Ppk(PassForm),
    Delete(KeyRow),
    DeleteHost(KnownHost),
    Message(String),
}

/// Ergebnis eines Hintergrundauftrags: Erfolg der Aktion und der neue Stand
struct Done {
    result: Result<(), String>,
    scan: Scan,
    /// PuTTYgen, wenn dieser Auftrag danach gesucht hat (`SshKeysTab::puttygen_from`)
    puttygen: Option<Option<PathBuf>>,
}

pub struct SshKeysTab {
    fs: Arc<dyn KeyFs>,
    dir: PathBuf,
    home: PathBuf,
    user: String,
    puttygen: Option<PathBuf>,
    /// PuTTY-Einstellungen, nach denen PuTTYgen im nächsten Hintergrundauftrag gesucht wird
    /// (`from_app`): das Öffnen des Tabs fasst das Dateisystem nicht an
    puttygen_from: Option<crate::model::PuttyConfig>,
    /// Die Suche nach PuTTYgen läuft gerade
    puttygen_searching: bool,
    scan: Option<Scan>,
    page: Page,
    /// Markierter Schlüssel als Ordner und Name, damit nach dem Neulesen keine verschobene Zeile gilt
    selected: Option<PathBuf>,
    /// Markierte Zeile in known_hosts als Zeilennummer
    selected_host: Option<usize>,
    /// Markierter Block der config als Index
    selected_block: Option<usize>,
    dialog: Option<Dialog>,
    /// Spaltenbreiten je Reiter (Schlüssel, config, Bekannte Hosts) als Anteile, ziehbar
    widths: [Vec<f32>; 3],
    /// Breiten geändert und noch nicht gespeichert
    widths_changed: bool,
    /// Weitere Schlüsselordner neben `dir`
    folders: Vec<PathBuf>,
    /// Ordnerliste geändert und noch nicht gespeichert
    folders_changed: bool,
    /// Ordner, deren Abfrage noch läuft (tote Freigabe); werden bis dahin nicht erneut gefragt
    probes: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    busy: Option<&'static str>,
    rx: Option<Receiver<Done>>,
    /// Der laufende Auftrag kommt aus dem OK eines Dialogs: nur dann schließt sein Erfolg den Dialog
    job_from_dialog: bool,
    /// Farben des Designs, je Bild aus `App::pal`
    pal: Palette,
    /// Erstes Bild steht noch aus: dann einmal lesen
    first_read: bool,
    /// Letztes Bild, in dem der Tab vorn war (`Context::cumulative_frame_nr`)
    last_frame: Option<u64>,
    /// Tab des Fotos (`demo_tab`): ohne Ordner anderer Hinweis
    demo: bool,
}

/// Bearbeiten und PuTTY nur bei einem lesbaren Paar ohne Hardware-Schlüssel
pub(crate) fn can_edit(row: &KeyRow) -> bool {
    row.kind == KeyKind::Pair && !row.algorithm.ends_with("-SK")
}

fn mismatch() -> String {
    t("Kennwörter stimmen nicht überein", "Passwords do not match").to_string()
}

/// Fehler im Formular "Neu", `None`: gültig
pub(crate) fn new_form_error(f: &NewForm) -> Option<String> {
    if let Err(e) = ops::valid_name(&f.name) {
        return Some(module_text(e));
    }
    (*f.pass != *f.pass2).then(mismatch)
}

fn edit_form_error(f: &EditForm) -> Option<String> {
    if let Err(e) = ops::valid_name(&f.new_name) {
        return Some(module_text(e));
    }
    if f.encrypted() && f.old_pass.is_empty() {
        return Some(t("Altes Kennwort fehlt", "Old password missing").into());
    }
    (!f.remove && *f.pass != *f.pass2).then(mismatch)
}

fn edit_error_text(e: EditError) -> String {
    match e {
        EditError::NeedPassphrase => t("Kennwort fehlt", "Password missing").into(),
        EditError::WrongPassphrase => t("Kennwort falsch", "Wrong password").into(),
        EditError::NameTaken => t("Name schon vergeben", "Name already taken").into(),
        EditError::BadName(s) => module_text(s),
        EditError::Other(s) => module_text(&s),
    }
}

/// Feste Meldungen des Bausteins `crate::sshkeys` (dort nur deutsch) auf
/// Englisch
const MODULE_TEXTS: &[(&str, &str)] = &[
    ("Name fehlt", "Name missing"),
    ("Ordner {}", "Folder {}"),
    ("Name enthält ein Zeichen, das Windows nicht erlaubt", "Name contains a character Windows does not allow"),
    ("Name gehört einer OpenSSH-Datei", "Name belongs to an OpenSSH file"),
    ("Name darf nicht auf .pub, .ppk, .old, .bak oder .tmp enden", "Name must not end in .pub, .ppk, .old, .bak or .tmp"),
    ("Name darf nicht mit Punkt oder Leerzeichen enden", "Name must not end with a dot or space"),
    ("Name schon vergeben", "Name already taken"),
    ("Kein privater Schlüssel", "No private key"),
    ("verschlüsseltes PEM wird nicht unterstützt", "encrypted PEM is not supported"),
    ("Schlüssel ist noch verschlüsselt", "Key is still encrypted"),
    ("Anführungszeichen und Zeilenumbrüche sind nicht erlaubt", "Quotes and line breaks are not allowed"),
    ("Host-Muster fehlt", "Host pattern missing"),
    ("Host-Muster darf kein # enthalten", "Host pattern must not contain #"),
    ("Port muss zwischen 1 und 65535 liegen", "Port must be between 1 and 65535"),
    ("Die config ist kein gültiges UTF-8. Bitte mit \"Im Editor öffnen\" bearbeiten.", "The config is not valid UTF-8. Please edit it with \"Open in editor\"."),
    ("Die config wurde inzwischen geändert und ist neu gelesen. Bitte den Eintrag neu wählen.", "The config has changed in the meantime and was read again. Please select the entry again."),
    ("known_hosts hat sich geändert, bitte neu lesen", "known_hosts has changed, please reload"),
];

/// Feste Wörter des Bausteins in den Tabellen
fn label(s: &str) -> &str {
    match s {
        "alle Hosts" => t("alle Hosts", "all hosts"),
        "gehasht" => t("gehasht", "hashed"),
        "unbekannt" => t("unbekannt", "unknown"),
        _ => s,
    }
}

fn labels(hosts: &[String]) -> String {
    hosts.iter().map(|h| label(h)).collect::<Vec<_>>().join(", ")
}

/// Bausteine zusammengesetzter Meldungen des Bausteins (Name oder Fehler des Systems dazwischen)
const MODULE_PARTS: &[(&str, &str)] = &[
    ("PuTTYgen nicht gestartet: ", "PuTTYgen not started: "),
    ("RSA-Schlüssel nicht erzeugt: ", "RSA key not generated: "),
    ("Schlüssel nicht erzeugt: ", "Key not generated: "),
    ("Schlüssel nicht geschrieben: ", "Key not written: "),
    ("PuTTY-Datei nicht geschrieben: ", "PuTTY file not written: "),
    ("PuTTY-Datei nicht verschlüsselt: ", "PuTTY file not encrypted: "),
    ("PuTTY-Datei für ", "PuTTY file for "),
    (" wird nicht unterstützt", " is not supported"),
    ("Passwort nicht verarbeitet: ", "Password not processed: "),
    ("PEM nicht lesbar: ", "PEM not readable: "),
    ("kein lesbarer Schlüssel: ", "no readable key: "),
    ("known_hosts nicht lesbar: ", "known_hosts not readable: "),
    (" nicht lesbar: ", " not readable: "),
    ("Einträge mit ", "Entries with "),
    (" werden nicht gelöscht", " are not deleted"),
    (" nicht angelegt: ", " not created: "),
    (" nicht geschrieben: ", " not written: "),
    (" nicht ersetzt: ", " not replaced: "),
    (" kommt zweimal vor", " occurs twice"),
    (". Rückfall unvollständig: ", ". Rollback incomplete: "),
    (" ist schon die neue Fassung", " is already the new version"),
    (" liegt noch als ", " is still stored as "),
];

/// Meldung des Bausteins in der eingestellten Sprache: auf Deutsch wie sie ist (Kennwort statt
/// Passwort, wie im übrigen Programm), auf Englisch über
/// `MODULE_TEXTS` und `MODULE_PARTS`
fn module_text(s: &str) -> String {
    module_text_in(s, crate::i18n::lang() == crate::i18n::Lang::En)
}

fn module_text_in(s: &str, english: bool) -> String {
    if !english {
        return s.replace("Passwort", "Kennwort");
    }
    if let Some((_, en)) = MODULE_TEXTS.iter().find(|(de, _)| *de == s) {
        return translate(en).to_string();
    }
    let mut out = s.to_string();
    if let Some(rest) = out.strip_prefix("Ordner ").filter(|r| r.contains(" nicht angelegt: ")) {
        out = translate("Folder {}").replacen("{}", rest, 1);
    }
    for (de, en) in MODULE_PARTS {
        out = out.replace(de, translate(en));
    }
    out
}

/// Eintrag "(keiner)" der Schlüsselauswahl im config-Dialog
fn no_key() -> String {
    t("(keiner)", "(none)").to_string()
}

/// Auswahl für "Schlüssel" im config-Dialog als (Anzeige, Wert für IdentityFile)
pub(crate) fn key_choices(rows: &[KeyRow], ssh_dir: &Path, home: &Path, current: &str) -> Vec<(String, String)> {
    let norm = |v: &str| v.replace('/', "\\").to_lowercase();
    let mut out = vec![(no_key(), String::new())];
    let mut known = false;
    let pairs: Vec<&KeyRow> = rows.iter().filter(|r| r.kind == KeyKind::Pair).collect();
    for r in &pairs {
        let full = row_id(r);
        let value = config_edit::identity_for_key(&full, ssh_dir);
        known |= !current.is_empty() && (norm(current) == norm(&value) || norm(current) == norm(&full.to_string_lossy()));
        // Gleicher Name in zwei Ordnern: Ordner mit anzeigen
        let twice = pairs.iter().filter(|o| o.name.to_lowercase() == r.name.to_lowercase()).count() > 1;
        let label = if twice { format!("{} ({})", r.name, folder_label(&r.folder, home)) } else { r.name.clone() };
        out.push((label, value));
    }
    if !current.is_empty() && !known {
        out.push((current.to_string(), current.to_string()));
    }
    out
}

/// Steht an der Stelle des Formulars noch derselbe Block?
fn form_is_stale(cfg: &config_edit::ConfigFile, form: &HostForm) -> bool {
    form.index.is_some_and(|i| config_edit::block_text(cfg, i).as_deref() != Some(form.orig.as_str()))
}

/// Der Eintrag aus `choices`, der zu `current` passt (Anzeige)
fn choice_label(choices: &[(String, String)], dir: &Path, current: &str) -> String {
    let norm = |v: &str| v.replace('/', "\\").to_lowercase();
    // `~/.ssh/x` steht in der config auch mal als voller Pfad
    let full = |value: &str| value.strip_prefix("~/.ssh/").map(|n| dir.join(n).to_string_lossy().into_owned());
    choices
        .iter()
        .find(|(_, value)| norm(value) == norm(current) || full(value).is_some_and(|f| norm(&f) == norm(current)))
        .map(|(l, _)| l.clone())
        .unwrap_or_else(no_key)
}

/// Was "Öffentlichen Schlüssel kopieren" in die Zwischenablage legt
pub(crate) fn copy_text(row: &KeyRow) -> Option<&str> {
    row.authorized.as_deref()
}

fn date(t: Option<std::time::SystemTime>) -> String {
    t.map(|t| chrono::DateTime::<chrono::Local>::from(t).format(&crate::i18n::date_time_format("%H:%M")).to_string()).unwrap_or_default()
}

/// Kennung einer Zeile: Ordner und Name (derselbe Name kann in zwei Ordnern liegen)
fn row_id(r: &KeyRow) -> PathBuf {
    r.folder.join(&r.name)
}

/// Ordner zur Anzeige: unter dem Benutzerordner als `~\...`, sonst wie er ist
pub(crate) fn folder_label(folder: &Path, home: &Path) -> String {
    if !home.as_os_str().is_empty() {
        if let Ok(rest) = folder.strip_prefix(home) {
            return if rest.as_os_str().is_empty() { "~".into() } else { format!("~\\{}", rest.display()) };
        }
    }
    folder.display().to_string()
}

/// Warnung einer Zeile zweisprachig (`Warning::text` des Bausteins ist nur deutsch)
fn warning_text(w: &Warning) -> &'static str {
    match w {
        Warning::PubMissing => t(".pub fehlt", ".pub missing"),
        Warning::PubMismatch => t(".pub passt nicht", ".pub does not match"),
        Warning::PpkStale => t("PuTTY-Datei veraltet", "PuTTY file outdated"),
        Warning::OthersCanRead => t("für andere lesbar", "readable by others"),
        Warning::NotInConfig => t("nicht in config", "not in config"),
    }
}

/// Zellen einer Schlüsselzeile in der Reihenfolge der Spalten
fn key_cells(r: &KeyRow, home: &Path) -> [String; 10] {
    let password = match r.encrypted {
        Some(true) => t("ja", "yes"),
        Some(false) => t("nein", "no"),
        None => "",
    };
    let putty = match r.putty {
        Putty::Missing => t("fehlt", "missing"),
        Putty::Present => t("ja", "yes"),
        Putty::Stale => t("veraltet", "outdated"),
    };
    let mut notes: Vec<&str> = match r.kind {
        KeyKind::Pair => Vec::new(),
        KeyKind::PublicOnly => vec![t("nur öffentlich", "public only")],
        KeyKind::PuttyOnly => vec![t("nur PuTTY", "PuTTY only")],
        KeyKind::Unreadable => vec![t("nicht lesbar", "unreadable")],
    };
    notes.extend(r.warnings.iter().map(warning_text));
    [
        r.name.clone(),
        folder_label(&r.folder, home),
        r.comment.clone(),
        label(&r.algorithm).to_string(),
        password.into(),
        putty.into(),
        labels(&r.hosts),
        r.sha256.as_deref().map(|s| s.trim_start_matches("SHA256:").to_string()).unwrap_or_default(),
        date(r.created),
        notes.join(", "),
    ]
}

/// Spalten je Reiter: Überschrift und Anteil der Breite ab Werk
fn key_cols() -> [(&'static str, f32); 10] {
    [
        (t("Name", "Name"), 0.13),
        (t("Ordner", "Folder"), 0.11),
        (t("Kommentar", "Comment"), 0.11),
        (t("Typ", "Type"), 0.07),
        (t("Kennwort", "Password"), 0.06),
        ("PuTTY", 0.055),
        ("Hosts", 0.1),
        ("SHA256", 0.105),
        (t("Erstellt", "Created"), 0.12),
        (t("Warnungen", "Warnings"), 0.14),
    ]
}

fn config_cols() -> [(&'static str, f32); 6] {
    [("Host", 0.22), ("HostName", 0.2), ("User", 0.12), ("Port", 0.07), (t("Schlüssel", "Key"), 0.27), (t("Weitere", "More"), 0.12)]
}

fn host_cols() -> [(&'static str, f32); 4] {
    [("Host", 0.36), (t("Typ", "Type"), 0.12), ("SHA256", 0.37), (t("Markierung", "Marker"), 0.15)]
}

/// `~/.ssh/id_x` als `id_x`, andere Pfade wie sie sind
fn short_identity(v: &str) -> String {
    v.strip_prefix("~/.ssh/").or_else(|| v.strip_prefix("~\\.ssh\\")).unwrap_or(v).to_string()
}

fn default_widths() -> [Vec<f32>; 3] {
    [key_cols().iter().map(|c| c.1).collect(), config_cols().iter().map(|c| c.1).collect(), host_cols().iter().map(|c| c.1).collect()]
}

/// Gespeicherte Breiten prüfen: drei Reiter, je so viele Spalten wie heute, Summe etwa 1
pub(crate) fn valid_widths(saved: &[Vec<f32>]) -> Option<[Vec<f32>; 3]> {
    let defaults = default_widths();
    if saved.len() != 3 {
        return None;
    }
    for (s, d) in saved.iter().zip(defaults.iter()) {
        let sum: f32 = s.iter().sum();
        if s.len() != d.len() || s.iter().any(|w| !w.is_finite() || *w < MIN_COL * 0.5) || !(0.95..=1.05).contains(&sum) {
            return None;
        }
    }
    Some([saved[0].clone(), saved[1].clone(), saved[2].clone()])
}

/// Host-Muster aus dem Schlüsselnamen: ohne `id_ed25519_`, `id_rsa_` usw.
pub(crate) fn host_suggestion(name: &str) -> String {
    const ALGOS: [&str; 6] = ["ed25519_sk", "ecdsa_sk", "ed25519", "ecdsa", "rsa", "dsa"];
    ["id_ed25519_sk_", "id_ecdsa_sk_", "id_ed25519_", "id_ecdsa_", "id_rsa_", "id_dsa_", "id_"]
        .iter()
        .find_map(|p| name.strip_prefix(p).filter(|rest| !rest.is_empty() && !ALGOS.contains(rest)))
        .unwrap_or(name)
        .to_string()
}

/// Dialog "Neuer Host-Eintrag" mit diesem Schlüssel
pub(crate) fn host_form_for_key(row: &KeyRow, ssh_dir: &Path) -> HostForm {
    let identity = config_edit::identity_for_key(&row_id(row), ssh_dir);
    HostForm { edit: HostEdit { patterns: host_suggestion(&row.name), identity, ..Default::default() }, ..Default::default() }
}

/// So lange wartet das Einlesen auf einen weiteren Schlüsselordner
const PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Kleinste Spaltenbreite als Anteil der Tabellenbreite (etwa 25 Pixel bei 870 Pixeln)
const MIN_COL: f32 = 0.03;

/// Grenze rechts von Spalte `left` um `delta` (Anteil der Breite) verschieben. Die rechte Nachbarin
/// gleicht aus, die Summe bleibt; keine Spalte wird schmaler als `MIN_COL`.
pub(crate) fn drag_column(widths: &mut [f32], left: usize, delta: f32) {
    if left + 1 >= widths.len() {
        return;
    }
    let total = widths[left] + widths[left + 1];
    let a = (widths[left] + delta).clamp(MIN_COL, (total - MIN_COL).max(MIN_COL));
    widths[left] = a;
    widths[left + 1] = total - a;
}

/// Text auf `max_w` kürzen, mit "…" am Ende
fn fit_text(p: &egui::Painter, text: &str, font: &FontId, max_w: f32) -> String {
    let width = |s: &str| p.layout_no_wrap(s.to_string(), font.clone(), Color32::BLACK).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if width(&cand) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// PuTTYgen suchen: erst `%ProgramFiles%\PuTTY`, dann neben der putty.exe aus den Optionen (ohne
/// Eintrag dort neben Remoteject.exe oder im PATH, wie beim Verbinden)
fn puttygen_for(cfg: &crate::model::PuttyConfig) -> Option<PathBuf> {
    let dir = crate::session::putty_exe(cfg).and_then(|p| Path::new(&p).parent().map(Path::to_path_buf)).unwrap_or_else(crate::winutil::exe_dir);
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    ops::find_puttygen(&dir, pf.as_deref(), &|p| p.is_file())
}

/// Schlüsselordner und Profil: `dir`, sonst `.ssh` im Profil. Ohne (absolutes) Profil bleibt der
/// Ordner leer, nie ein relatives `.ssh` im Arbeitsordner.
fn ssh_dir_for(dir: Option<PathBuf>, profile: Option<std::ffi::OsString>) -> (PathBuf, PathBuf) {
    let home = profile.map(PathBuf::from).filter(|h| h.is_absolute()).unwrap_or_default();
    let dir = match dir {
        Some(d) => d,
        None if home.as_os_str().is_empty() => PathBuf::new(),
        None => home.join(".ssh"),
    };
    let home = dir.parent().map(PathBuf::from).filter(|h| !h.as_os_str().is_empty()).unwrap_or(home);
    (dir, home)
}

/// Menü und Toolbar: den Tab öffnen oder den offenen nach vorn holen
pub fn open(app: &mut App) {
    if let Some(i) = app.tabs.iter().position(|t| matches!(t, Tab::View(v) if v.key() == KEY)) {
        app.active_tab = i;
        return;
    }
    let v = SshKeysTab::from_app(app, None);
    app.open_tab(Box::new(v));
}

/// Foto (REMOTEJECT_DIALOG=sshkeys): der Tab mit dem Ordner aus `REMOTEJECT_SSH_DIR`, Reiter aus
/// `REMOTEJECT_SSH_TAB` (keys, config, hosts). Fehlt `REMOTEJECT_SSH_DIR` oder ist der Pfad nicht absolut,
/// bleibt der Tab ohne Ordner (Hinweis, nichts gelesen): nie das echte Profil.
pub fn demo(app: &mut App) {
    let v = demo_tab(app, std::env::var_os("REMOTEJECT_SSH_DIR"), std::env::var("REMOTEJECT_SSH_TAB").ok());
    app.open_tab(Box::new(v));
}

/// Der Tab des Fotos aus den Werten der Umgebung. Keine weiteren Ordner aus `databases.json`.
fn demo_tab(app: &App, dir: Option<std::ffi::OsString>, tab: Option<String>) -> SshKeysTab {
    let dir = dir.map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_default();
    let mut v = SshKeysTab::from_app(app, Some(dir));
    v.demo = true;
    v.set_folders(&[]);
    if let Some(tab) = tab {
        v.show_tab(&tab);
    }
    v
}

/// Klicks in einer Tabelle
enum RowEvent {
    /// Grenze rechts von Spalte n um einen Anteil der Breite verschoben
    Resize(usize, f32),
    /// Doppelklick auf eine Grenze: Breiten des Reiters zurück
    ResetWidths,
    /// Maus an einer Grenze losgelassen: jetzt speichern
    ResizeDone,
    /// Kontextmenü: neuen Host-Eintrag mit diesem Schlüssel anlegen
    ToConfig(usize),
    Select(usize),
    Clear,
    CopyKey(usize),
    CopySha(usize),
}

impl SshKeysTab {
    /// Ansicht auf `dir` (sonst `%USERPROFILE%\.ssh`) mit Dateisystem `fs`. `home` kürzt Ordner in
    /// der Anzeige zu `~`, `user` steht im Kommentar neuer Schlüssel, `puttygen` ist die Exe für
    /// "In PuTTYgen öffnen" (fehlt sie, ist der Knopf ausgegraut).
    pub fn new(fs: Arc<dyn KeyFs>, dir: PathBuf, home: PathBuf, user: String, puttygen: Option<PathBuf>) -> Self {
        SshKeysTab {
            fs,
            dir,
            home,
            user,
            puttygen,
            puttygen_from: None,
            puttygen_searching: false,
            scan: None,
            page: Page::Keys,
            selected: None,
            selected_host: None,
            selected_block: None,
            dialog: None,
            widths: default_widths(),
            widths_changed: false,
            folders: Vec::new(),
            folders_changed: false,
            probes: Default::default(),
            busy: None,
            rx: None,
            job_from_dialog: false,
            pal: crate::theme::LIGHT,
            first_read: true,
            last_frame: None,
            demo: false,
        }
    }

    /// Ansicht auf das echte Dateisystem: `dir` oder `%USERPROFILE%\.ssh` des Prozesskontos, dazu
    /// weitere Ordner und Spaltenbreiten aus `databases.json`. PuTTYgen wird nach den Optionen im
    /// ersten Hintergrundauftrag gesucht, das Öffnen fasst das Dateisystem nicht an. Ein anderer
    /// `dir` (Beispielordner für Fotos) gilt samt seinem übergeordneten Ordner als Profil. Ohne
    /// Benutzerprofil bleibt `dir` leer (nie ein relatives `.ssh`), die Ansicht zeigt dann nur einen
    /// Hinweis.
    pub fn from_app(app: &App, dir: Option<PathBuf>) -> Self {
        #[cfg(not(test))]
        let profile = std::env::var_os("USERPROFILE");
        // Tests lesen nie das echte Profil, auch nicht über Menü und Toolbar
        #[cfg(test)]
        let profile = Some(std::env::temp_dir().join(format!("rdpm-ssh-profil-{}", std::process::id())).into_os_string());
        let (dir, home) = ssh_dir_for(dir, profile);
        let user = std::env::var("USERNAME").unwrap_or_default();
        let mut v = Self::new(Arc::new(crate::sshkeys::files::WinFs), dir, home, user, None);
        v.puttygen_from = Some(app.db.get_config(crate::model::Protocol::Putty));
        v.set_folders(&app.db_reg.ssh_folders);
        if let Some(w) = &app.db_reg.ssh_columns {
            v.set_widths(w);
        }
        v
    }

    /// Ohne Benutzerprofil gibt es keinen Schlüsselordner: dann wird nichts gelesen oder geschrieben
    fn no_dir(&self) -> bool {
        !self.dir.is_absolute()
    }

    /// Auftrag im Hintergrund, danach wird neu gelesen. Läuft schon einer, passiert nichts.
    /// `from_dialog`: kommt aus dem OK eines Dialogs, nur dann schließt der Erfolg ihn.
    fn start(&mut self, ctx: &egui::Context, label: &'static str, from_dialog: bool, job: impl FnOnce(&dyn KeyFs) -> Result<(), String> + Send + 'static) {
        if self.busy.is_some() || self.no_dir() {
            return;
        }
        let (tx, rx) = channel();
        let (fs, dir, home, user, ctx) = (self.fs.clone(), self.dir.clone(), self.home.clone(), self.user.clone(), ctx.clone());
        let folders = self.folders.clone();
        let probes = self.probes.clone();
        let lookup = self.puttygen_from.take();
        self.puttygen_searching = lookup.is_some();
        std::thread::spawn(move || {
            let result = job(&*fs);
            // Tote Freigaben halten nicht alles auf: wer nicht rasch antwortet, gilt als nicht erreichbar
            let (reachable, slow) = keys::probe_folders(fs.clone(), &folders, PROBE_LIMIT, &probes);
            let mut scan = keys::scan_all(&*fs, &dir, &reachable, &home, &user);
            scan.unreachable.extend(slow);
            let puttygen = lookup.map(|cfg| puttygen_for(&cfg));
            let _ = tx.send(Done { result, scan, puttygen });
            ctx.request_repaint();
        });
        self.busy = Some(label);
        self.job_from_dialog = from_dialog;
        self.rx = Some(rx);
    }

    /// Gespeicherte Schlüsselordner übernehmen (ohne Meldung zum Speichern)
    pub(crate) fn set_folders(&mut self, folders: &[String]) {
        self.folders = folders.iter().filter(|f| !f.trim().is_empty()).map(PathBuf::from).collect();
    }

    /// Weiteren Schlüsselordner aufnehmen; `.ssh` und schon vorhandene werden abgelehnt
    pub(crate) fn add_folder(&mut self, path: PathBuf) -> Result<(), String> {
        let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        if norm(&path) == norm(&self.dir) {
            return Err(t("Der Ordner .ssh ist immer dabei.", "The .ssh folder is always included.").into());
        }
        if self.folders.iter().any(|f| norm(f) == norm(&path)) {
            return Err(t("Der Ordner ist schon in der Liste.", "The folder is already in the list.").into());
        }
        self.folders.push(path);
        self.folders_changed = true;
        Ok(())
    }

    /// Schlüsselordner aus der Liste nehmen; Dateien bleiben unberührt
    pub(crate) fn remove_folder(&mut self, index: usize) {
        if index < self.folders.len() {
            self.folders.remove(index);
            self.folders_changed = true;
        }
    }

    /// Ordnerliste nach einer Änderung, einmal je Änderung (zum Speichern)
    pub(crate) fn take_folders_changed(&mut self) -> Option<Vec<String>> {
        std::mem::take(&mut self.folders_changed).then(|| self.folders.iter().map(|f| f.to_string_lossy().into_owned()).collect())
    }

    /// Gespeicherte Spaltenbreiten übernehmen, wenn sie zu den Spalten passen
    pub(crate) fn set_widths(&mut self, saved: &[Vec<f32>]) {
        if let Some(w) = valid_widths(saved) {
            self.widths = w;
        }
    }

    /// Breiten nach Ziehen oder Zurücksetzen, einmal je Änderung (zum Speichern)
    pub(crate) fn take_widths_changed(&mut self) -> Option<Vec<Vec<f32>>> {
        std::mem::take(&mut self.widths_changed).then(|| self.widths.to_vec())
    }

    /// Für den Bildschirmfoto-Modus: Reiter "keys", "config" oder "hosts" vorwählen
    pub(crate) fn show_tab(&mut self, name: &str) {
        self.page = match name {
            "config" => Page::Config,
            "hosts" => Page::Hosts,
            _ => Page::Keys,
        };
    }

    /// Für den Bildschirmfoto-Modus: einmal gelesen und kein Auftrag offen
    #[cfg_attr(not(test), allow(dead_code))] // nur Tests
    pub(crate) fn ready(&self) -> bool {
        self.scan.is_some() && self.busy.is_none()
    }

    /// Ordner neu lesen
    pub(crate) fn reload(&mut self, ctx: &egui::Context) {
        self.start(ctx, t("Lese SSH-Schlüssel ...", "Reading SSH keys ..."), false, |_| Ok(()));
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let done = match rx.try_recv() {
            Ok(d) => d,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // Der Auftrag ist abgestürzt: Knöpfe wieder frei, Stand bleibt der alte
                self.busy = None;
                self.rx = None;
                self.puttygen_searching = false;
                self.dialog = Some(Dialog::Message(
                    t(
                        "Interner Fehler im Hintergrund, die Aktion ist nicht fertig geworden. Bitte neu lesen und prüfen.",
                        "Internal error in the background, the action did not finish. Please reload and check.",
                    )
                    .into(),
                ));
                return;
            }
        };
        self.busy = None;
        self.rx = None;
        self.scan = Some(done.scan);
        if let Some(p) = done.puttygen {
            self.puttygen = p;
        }
        self.puttygen_searching = false;
        let from_dialog = std::mem::take(&mut self.job_from_dialog);
        match done.result {
            // Das Formular, dessen OK den Auftrag gestartet hat, ist erledigt. Meldungen und die
            // Ordnerliste bleiben offen, und ein bloßes Neulesen schließt nie, was gerade getippt wird
            Ok(()) => {
                if from_dialog && !matches!(self.dialog, Some(Dialog::Message(_) | Dialog::Folders(_))) {
                    self.dialog = None;
                }
            }
            Err(e) => {
                let e = module_text(&e);
                match &mut self.dialog {
                    Some(Dialog::New(f)) if from_dialog => f.error = Some(e),
                    Some(Dialog::Edit(f)) if from_dialog => f.error = Some(e),
                    Some(Dialog::Ppk(f)) if from_dialog => f.error = Some(e),
                    Some(Dialog::Host(f)) if from_dialog => f.error = Some(e),
                    // Ein offenes Formular bleibt; die Meldung ginge sonst über dessen Eingaben
                    Some(Dialog::New(_) | Dialog::Edit(_) | Dialog::Ppk(_) | Dialog::Host(_)) => {}
                    _ => self.dialog = Some(Dialog::Message(e)),
                }
            }
        }
    }

    fn rows(&self) -> &[KeyRow] {
        self.scan.as_ref().map(|s| s.rows.as_slice()).unwrap_or_default()
    }

    fn selected_row(&self) -> Option<&KeyRow> {
        let id = self.selected.as_deref()?;
        self.rows().iter().find(|r| row_id(r) == id)
    }

    fn selected_known(&self) -> Option<&KnownHost> {
        let line = self.selected_host?;
        self.scan.as_ref()?.known.iter().find(|k| k.line_no == line)
    }

    pub(crate) fn draw(&mut self, ui: &mut Ui, r: Rect) {
        self.poll();
        let tabs = Rect::from_min_max(r.min, pos2(r.right(), r.top() + TAB_H));
        let bar = Rect::from_min_max(pos2(r.left(), r.bottom() - BAR_H), r.max);
        let table = Rect::from_min_max(pos2(r.left(), tabs.bottom()), pos2(r.right(), bar.top()));
        self.draw_tabs(ui, tabs);
        let events = match self.page {
            Page::Keys => self.draw_keys(ui, table),
            Page::Config => self.draw_config(ui, table),
            Page::Hosts => self.draw_hosts(ui, table),
        };
        let ctx = ui.ctx().clone();
        for e in events {
            self.on_row(&ctx, e);
        }
        self.draw_bar(ui, bar);
        self.draw_dialog(&ctx);
    }

    fn draw_tabs(&mut self, ui: &mut Ui, r: Rect) {
        let mut c = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(2.0, 2.0))).layout(Layout::left_to_right(Align::Center)));
        c.spacing_mut().item_spacing.x = 4.0;
        // Bei offenem Dialog kein Wechsel: das Neulesen danach räumte sonst sein Formular weg
        if self.dialog.is_some() {
            c.disable();
        }
        let known = self.scan.as_ref().map_or(0, |s| s.known.len());
        let blocks = self.scan.as_ref().map_or(0, |s| s.config.blocks.len());
        let count = |name: &str, n: usize| if n > 0 { format!("{name} ({n})") } else { name.to_string() };
        let mut switched = false;
        for (page, label) in [(Page::Keys, t("Schlüssel", "Keys").to_string()), (Page::Config, count("config", blocks)), (Page::Hosts, count(t("Bekannte Hosts", "Known hosts"), known))] {
            if c.selectable_label(self.page == page, label).clicked() && self.page != page {
                self.page = page;
                switched = true;
            }
        }
        // Dateien ändern sich auch außerhalb, etwa im Editor: beim Wechsel frisch lesen
        if switched {
            let ctx = c.ctx().clone();
            self.reload(&ctx);
        }
    }

    fn page_index(&self) -> usize {
        match self.page {
            Page::Keys => 0,
            Page::Config => 1,
            Page::Hosts => 2,
        }
    }

    fn on_row(&mut self, ctx: &egui::Context, e: RowEvent) {
        let t = self.page_index();
        match (self.page, e) {
            (_, RowEvent::Resize(left, delta)) => drag_column(&mut self.widths[t], left, delta),
            (_, RowEvent::ResetWidths) => {
                self.widths[t] = default_widths()[t].clone();
                self.widths_changed = true;
            }
            (_, RowEvent::ResizeDone) => self.widths_changed = true,
            (Page::Keys, RowEvent::ToConfig(i)) => {
                if let Some(row) = self.rows().get(i).filter(|r| r.kind == KeyKind::Pair) {
                    self.dialog = Some(Dialog::Host(host_form_for_key(row, &self.dir)));
                }
            }
            (Page::Keys, RowEvent::Select(i)) => self.selected = self.rows().get(i).map(row_id),
            (Page::Hosts, RowEvent::Select(i)) => self.selected_host = self.scan.as_ref().and_then(|s| s.known.get(i)).map(|k| k.line_no),
            (Page::Config, RowEvent::Select(i)) => self.selected_block = Some(i),
            (Page::Config, RowEvent::Clear) => self.selected_block = None,
            (Page::Keys, RowEvent::Clear) => self.selected = None,
            (Page::Hosts, RowEvent::Clear) => self.selected_host = None,
            (Page::Keys, RowEvent::CopyKey(i)) => {
                if let Some(text) = self.rows().get(i).and_then(copy_text) {
                    ctx.copy_text(text.to_string());
                }
            }
            (Page::Keys, RowEvent::CopySha(i)) => {
                if let Some(text) = self.rows().get(i).and_then(|r| r.sha256.clone()) {
                    ctx.copy_text(text);
                }
            }
            (Page::Hosts, RowEvent::CopySha(i)) => {
                if let Some(text) = self.scan.as_ref().and_then(|s| s.known.get(i)).map(|k| k.sha256.clone()).filter(|s| !s.is_empty()) {
                    ctx.copy_text(text);
                }
            }
            _ => {}
        }
    }

    /// Hinweis statt Tabelle, `None`: es gibt Zeilen
    fn empty_hint(&self, rows: usize) -> Option<String> {
        let missing = |dir: &Path| tf("Den Ordner {} gibt es noch nicht. \"Neu ...\" legt ihn an.", "The folder {} does not exist yet. \"New ...\" creates it.", &[&dir.display().to_string()]);
        if self.no_dir() && self.demo {
            return Some(t(
                "Kein Beispielordner gesetzt (REMOTEJECT_SSH_DIR fehlt oder ist nicht absolut).",
                "No example folder set (REMOTEJECT_SSH_DIR missing or not absolute).",
            )
            .into());
        }
        if self.no_dir() {
            return Some(t(
                "Kein Benutzerprofil (USERPROFILE fehlt): der Ordner .ssh lässt sich nicht bestimmen.",
                "No user profile (USERPROFILE missing): the .ssh folder cannot be determined.",
            )
            .into());
        }
        match &self.scan {
            None => Some(t("Lese SSH-Schlüssel ...", "Reading SSH keys ...").into()),
            Some(s) if s.missing_dir && rows == 0 => Some(missing(&s.dir)),
            Some(s) if rows == 0 => Some(match self.page {
                Page::Keys => tf("Keine Schlüssel in {}", "No keys in {}", &[&s.dir.display().to_string()]),
                Page::Config => tf("Keine Host-Einträge in {}", "No host entries in {}", &[&s.config_path.display().to_string()]),
                Page::Hosts => tf("Keine Einträge in {}", "No entries in {}", &[&s.known_path.display().to_string()]),
            }),
            _ => None,
        }
    }

    fn draw_keys(&self, ui: &mut Ui, r: Rect) -> Vec<RowEvent> {
        let cells: Vec<(Vec<String>, bool, String)> = self
            .rows()
            .iter()
            .map(|row| {
                let tip = format!("{}\n{}\n{}", row.private.as_ref().or(row.public.as_ref()).or(row.ppk.as_ref()).map(|p| p.display().to_string()).unwrap_or_default(), row.sha256.clone().unwrap_or_default(), labels(&row.hosts));
                (key_cells(row, &self.home).to_vec(), self.selected.as_deref() == Some(row_id(row).as_path()), tip)
            })
            .collect();
        let hint = self.empty_hint(cells.len());
        // Hinweise unter der Tabelle: nicht erreichbare Ordner, übrige Zwischendateien
        let mut notes = Vec::new();
        if let Some(s) = &self.scan {
            if s.missing_dir && !s.rows.is_empty() {
                notes.push(tf("Den Ordner {} gibt es noch nicht. \"Neu ...\" legt ihn an.", "The folder {} does not exist yet. \"New ...\" creates it.", &[&s.dir.display().to_string()]));
            }
            if !s.unreachable.is_empty() {
                let list: Vec<String> = s.unreachable.iter().map(|d| d.display().to_string()).collect();
                notes.push(tf("Ordner nicht erreichbar: {}", "Folder not reachable: {}", &[&list.join(", ")]));
            }
            if !s.leftovers.is_empty() {
                notes.push(tf("Zwischendateien eines abgebrochenen Schreibens übrig, bitte prüfen: {}", "Temporary files of an aborted write left over, please check: {}", &[&s.leftovers.join(", ")]));
            }
        }
        let table_r = Rect::from_min_max(r.min, pos2(r.right(), r.bottom() - 20.0 * notes.len() as f32));
        let events = self.table(ui, table_r, &key_cols(), cells, hint, true);
        for (i, text) in notes.into_iter().enumerate() {
            let y = table_r.bottom() + 10.0 + 20.0 * i as f32;
            ui.painter().text(pos2(r.left() + 6.0, y), Align2::LEFT_CENTER, text, FontId::proportional(12.0), self.pal.danger);
        }
        events
    }

    fn draw_config(&self, ui: &mut Ui, r: Rect) -> Vec<RowEvent> {
        let cfg = self.scan.as_ref().map(|s| &s.config);
        let blocks: &[HostBlock] = cfg.map(|c| c.blocks.as_slice()).unwrap_or_default();
        let cells: Vec<(Vec<String>, bool, String)> = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let key = match b.identity.as_slice() {
                    [] => String::new(),
                    [one] => short_identity(one),
                    [one, rest @ ..] => format!("{} +{}", short_identity(one), rest.len()),
                };
                let cells = vec![b.patterns.clone(), b.host_name.clone(), b.user.clone(), b.port.clone(), key, if b.other > 0 { b.other.to_string() } else { String::new() }];
                (cells, self.selected_block == Some(i), b.identity.join("\n"))
            })
            .collect();
        let hint = self.empty_hint(cells.len());
        // Unten bleibt Platz für den Hinweis auf Match und Include
        let extra = cfg.map_or(String::new(), |c| {
            let mut parts = Vec::new();
            if c.match_blocks > 0 {
                parts.push(if c.match_blocks == 1 { t("1 Match-Block", "1 Match block").to_string() } else { tf("{} Match-Blöcke", "{} Match blocks", &[&c.match_blocks.to_string()]) });
            }
            if c.includes > 0 {
                parts.push(if c.includes == 1 { t("1 Include-Zeile", "1 Include line").to_string() } else { tf("{} Include-Zeilen", "{} Include lines", &[&c.includes.to_string()]) });
            }
            if parts.is_empty() {
                String::new()
            } else {
                tf("{} bitte im Editor bearbeiten", "{}: please edit in the editor", &[&parts.join(t(" und ", " and "))])
            }
        });
        let table_r = if extra.is_empty() { r } else { Rect::from_min_max(r.min, pos2(r.right(), r.bottom() - 20.0)) };
        let events = self.table(ui, table_r, &config_cols(), cells, hint, false);
        if !extra.is_empty() {
            ui.painter().text(pos2(r.left() + 6.0, r.bottom() - 10.0), Align2::LEFT_CENTER, extra, FontId::proportional(12.0), self.pal.text_weak);
        }
        events
    }

    fn draw_hosts(&self, ui: &mut Ui, r: Rect) -> Vec<RowEvent> {
        let known: &[KnownHost] = self.scan.as_ref().map(|s| s.known.as_slice()).unwrap_or_default();
        let cells: Vec<(Vec<String>, bool, String)> = known
            .iter()
            .map(|k| {
                let cells = vec![label(&k.hosts).to_string(), label(&k.algorithm).to_string(), k.sha256.trim_start_matches("SHA256:").to_string(), k.marker.clone().unwrap_or_default()];
                (cells, self.selected_host == Some(k.line_no), k.raw.chars().take(200).collect())
            })
            .collect();
        let hint = self.empty_hint(cells.len());
        self.table(ui, r, &host_cols(), cells, hint, false)
    }

    /// Tabelle wie im Logbuch (Kopf, Linien, Auswahl), aber mit Spalten als Anteilen der Breite,
    /// damit sich die Breiten je PC speichern lassen. Grenzen im Kopf sind ziehbar, ein Doppelklick
    /// stellt die Breiten des Reiters zurück. Zeilen zum Anklicken mit Rechtsklickmenü; die letzte
    /// Spalte der Schlüssel (Warnungen) ist rot.
    fn table(&self, ui: &mut Ui, r: Rect, cols: &[(&str, f32)], rows: Vec<(Vec<String>, bool, String)>, hint: Option<String>, keys_tab: bool) -> Vec<RowEvent> {
        let mut events = Vec::new();
        let pal = self.pal;
        let p = ui.painter().clone();
        p.rect_filled(r, 0.0, pal.grid_bg);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, pal.grid_line), egui::StrokeKind::Inside);
        let inner = r.shrink(1.0);
        let font = egui::TextStyle::Body.resolve(ui.style());
        let span = (inner.width() - 12.0).max(1.0);
        let widths = &self.widths[self.page_index()];
        let xs: Vec<f32> = widths
            .iter()
            .scan(inner.left() + 6.0, |x, w| {
                let at = *x;
                *x += w * span;
                Some(at)
            })
            .collect();
        let header = Rect::from_min_size(inner.min, vec2(inner.width(), HEADER_H));
        p.rect_filled(header, 0.0, pal.grid_header);
        p.line_segment([header.left_bottom(), header.right_bottom()], Stroke::new(1.0, pal.grid_line));
        for (i, (title, _)) in cols.iter().enumerate() {
            if i > 0 {
                let line_x = xs[i] - 6.5;
                // Ziehbare Grenze: etwas breiter als die Linie, damit man sie trifft
                let grip = Rect::from_min_max(pos2(line_x - 4.0, header.top()), pos2(line_x + 4.0, header.bottom()));
                let resp = ui.interact(grip, ui.scope_id().with(("ssh_spalte", self.page_index(), i)), Sense::click_and_drag());
                let active = resp.hovered() || resp.dragged();
                if active {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if resp.dragged() && resp.drag_delta().x != 0.0 {
                    events.push(RowEvent::Resize(i - 1, resp.drag_delta().x / span));
                }
                if resp.drag_stopped() {
                    events.push(RowEvent::ResizeDone);
                }
                if resp.double_clicked() {
                    events.push(RowEvent::ResetWidths);
                }
                let color = if active { pal.accent } else { pal.grid_line };
                p.line_segment([pos2(line_x, header.top()), pos2(line_x, header.bottom())], Stroke::new(if active { 2.0 } else { 1.0 }, color));
            }
            let room = xs.get(i + 1).copied().unwrap_or(inner.right()) - 8.0 - xs[i];
            p.text(pos2(xs[i], header.center().y), Align2::LEFT_CENTER, fit_text(&p, title, &font, room), font.clone(), pal.text);
        }
        let body = Rect::from_min_max(pos2(inner.left(), header.bottom() + 1.0), inner.max);
        if let Some(h) = hint {
            p.text(pos2(body.left() + 8.0, body.top() + 10.0), Align2::LEFT_TOP, h, font, pal.text_weak);
            return events;
        }
        // Bei offenem Dialog nichts anklicken: das Kontextmenü ersetzte sonst sein Formular
        let active = self.busy.is_none() && self.dialog.is_none();
        let mut child = ui.new_child(UiBuilder::new().max_rect(body));
        child.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical().id_salt(("ssh_liste", self.page_index())).auto_shrink([false, false]).show(&mut child, |ui| {
            for (i, (cells, selected, tip)) in rows.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), if active { Sense::click() } else { Sense::hover() });
                ui_util::name_option(&resp, active, *selected, &cells.iter().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(", "));
                let p = ui.painter();
                if *selected {
                    p.rect_filled(rect, 0.0, pal.select_weak);
                } else if active && resp.hovered() {
                    p.rect_filled(rect, 0.0, pal.select_weak.gamma_multiply(0.45));
                }
                p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, pal.grid_line.gamma_multiply(0.5)));
                for (c, text) in cells.iter().enumerate() {
                    let right = xs.get(c + 1).copied().unwrap_or(inner.right()) - 8.0;
                    let color = if c == cells.len() - 1 && keys_tab { pal.danger } else { pal.text };
                    let shown = fit_text(p, text, &font, right - xs[c]);
                    p.text(pos2(xs[c], rect.center().y), Align2::LEFT_CENTER, shown, font.clone(), color);
                }
                if resp.clicked() || resp.secondary_clicked() {
                    events.push(RowEvent::Select(i));
                }
                let resp = resp.on_hover_text(tip);
                if !active {
                    continue;
                }
                resp.context_menu(|ui| {
                    if keys_tab && ui.button(t("Öffentlichen Schlüssel kopieren", "Copy public key")).clicked() {
                        events.push(RowEvent::CopyKey(i));
                        ui.close();
                    }
                    if keys_tab && ui.button(t("In config übernehmen ...", "Add to config ...")).clicked() {
                        events.push(RowEvent::ToConfig(i));
                        ui.close();
                    }
                    if ui.button(t("Fingerabdruck kopieren", "Copy fingerprint")).clicked() {
                        events.push(RowEvent::CopySha(i));
                        ui.close();
                    }
                });
            }
            let rest = ui.available_height();
            if active && rest > 0.0 && ui.allocate_exact_size(vec2(ui.available_width(), rest), Sense::click()).1.clicked() {
                events.push(RowEvent::Clear);
            }
        });
        events
    }

    fn draw_bar(&mut self, ui: &mut Ui, r: Rect) {
        let mut c = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(0.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
        c.spacing_mut().item_spacing.x = 6.0;
        self.draw_buttons(&mut c);
        // Rechts, was die Knöpfe frei lassen: was gerade läuft oder wie viele Schlüssel es sind
        let font = FontId::proportional(12.0);
        let room = r.right() - 6.0 - c.min_rect().right() - 12.0;
        if let Some(s) = self.status().filter(|_| room > 40.0) {
            let s = fit_text(c.painter(), &s, &font, room);
            c.painter().text(pos2(r.right() - 6.0, r.center().y), Align2::RIGHT_CENTER, s, font, self.pal.text_weak);
        }
    }

    fn draw_buttons(&mut self, c: &mut Ui) {
        let free = self.busy.is_none() && self.dialog.is_none() && !self.no_dir();
        let button = |c: &mut Ui, glyph: Glyph, enabled: bool, text: &str, tip: &str| ui_util::icon_button(c, glyph, text, enabled).on_hover_text(tip).on_disabled_hover_text(tip).clicked();
        let ctx = c.ctx().clone();
        if self.page == Page::Config {
            let block = self.selected_block.and_then(|i| self.scan.as_ref()?.config.blocks.get(i).cloned().map(|b| (i, b)));
            let ready = free && self.scan.is_some();
            if button(c, Glyph::New, ready, t("Neu ...", "New ..."), t("Neuen Host-Eintrag anlegen", "Create a new host entry")) {
                self.dialog = Some(Dialog::Host(HostForm::default()));
            }
            if button(c, Glyph::Edit, ready && block.is_some(), t("Bearbeiten ...", "Edit ..."), t("Host-Muster, HostName, User, Port und Schlüssel ändern", "Change host pattern, HostName, User, Port and key")) {
                if let Some((i, b)) = &block {
                    let edit = HostEdit { patterns: b.patterns.clone(), host_name: b.host_name.clone(), user: b.user.clone(), port: b.port.clone(), identity: b.identity.first().cloned().unwrap_or_default() };
                    let orig = self.scan.as_ref().and_then(|s| config_edit::block_text(&s.config, *i)).unwrap_or_default();
                    self.dialog = Some(Dialog::Host(HostForm { index: Some(*i), orig, edit, error: None }));
                }
            }
            if button(c, Glyph::Delete, ready && block.is_some(), t("Löschen", "Delete"), t("Host-Eintrag aus der config löschen", "Delete the host entry from the config")) {
                if let Some((i, b)) = block {
                    self.dialog = Some(Dialog::DeleteBlock(i, b.patterns));
                }
            }
            let path = self.scan.as_ref().map(|s| s.config_path.clone()).unwrap_or_else(|| self.dir.join("config"));
            if button(c, Glyph::Open, free, t("Im Editor öffnen", "Open in editor"), t("config in Notepad öffnen, für Match, Include und weitere Optionen", "Open the config in Notepad, for Match, Include and other options")) {
                let notepad = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32").join("notepad.exe");
                if let Err(e) = std::process::Command::new(notepad).arg(&path).spawn() {
                    self.dialog = Some(Dialog::Message(tf("Notepad nicht gestartet: {}", "Notepad not started: {}", &[&e.to_string()])));
                }
            }
            return;
        }
        if self.page == Page::Hosts {
            let entry = self.selected_known().cloned();
            let ok = free && entry.as_ref().is_some_and(|k| k.marker.is_none());
            if button(c, Glyph::Delete, ok, t("Eintrag löschen", "Delete entry"), t("Eintrag aus known_hosts löschen, etwa wenn ein Server einen neuen Schlüssel hat", "Delete the entry from known_hosts, for example when a server has a new key")) {
                self.dialog = entry.map(Dialog::DeleteHost);
            }
            return;
        }
        let row = self.selected_row().cloned();
        let pair = row.as_ref().is_some_and(can_edit);
        if button(c, Glyph::New, free, t("Neu ...", "New ..."), t("Neuen Schlüssel erzeugen", "Generate a new key")) {
            self.dialog = Some(Dialog::New(self.new_form()));
        }
        if button(c, Glyph::Folder, free, t("Ordner ...", "Folders ..."), t("Weitere Schlüsselordner hinzufügen oder entfernen", "Add or remove additional key folders")) {
            self.dialog = Some(Dialog::Folders(None));
        }
        if button(c, Glyph::Edit, free && pair, t("Bearbeiten ...", "Edit ..."), t("Name, Kommentar und Kennwort ändern", "Change name, comment and password")) {
            if let Some(r) = &row {
                self.dialog = Some(Dialog::Edit(EditForm { new_name: r.name.clone(), comment: r.comment.clone(), row: Some(r.clone()), ..Default::default() }));
            }
        }
        if button(c, Glyph::Save, free && pair, t("Als PuTTY speichern", "Save as PuTTY"), t("Als .ppk (PuTTY Format 3) neben den Schlüssel, mit demselben Kennwort", "As .ppk (PuTTY format 3) next to the key, with the same password")) {
            if let Some(r) = row.clone() {
                if r.encrypted == Some(true) {
                    self.dialog = Some(Dialog::Ppk(PassForm { row: Some(r), ..Default::default() }));
                } else {
                    self.start(&ctx, t("Schreibe ...", "Writing ..."), false, move |fs| {
                        let o = ops::ppk_ops(fs, &r, None).map_err(edit_error_text)?;
                        apply_ops(fs, &o)
                    });
                }
            }
        }
        let gen_tip = match &self.puttygen {
            None if self.no_dir() => t("PuTTYgen nicht verfügbar (kein Benutzerprofil)", "PuTTYgen not available (no user profile)").to_string(),
            None if self.puttygen_searching || self.puttygen_from.is_some() => t("PuTTYgen wird gesucht ...", "Looking for PuTTYgen ...").to_string(),
            Some(p) => tf("Schlüssel in PuTTYgen öffnen ({})", "Open the key in PuTTYgen ({})", &[&p.display().to_string()]),
            None => t(
                r"PuTTYgen nicht gefunden (C:\Program Files\PuTTY oder neben der putty.exe aus den Einstellungen)",
                r"PuTTYgen not found (C:\Program Files\PuTTY or next to the putty.exe from the settings)",
            )
            .to_string(),
        };
        if button(c, Glyph::Open, free && pair && self.puttygen.is_some(), t("In PuTTYgen öffnen", "Open in PuTTYgen"), &gen_tip) {
            if let (Some(exe), Some(key)) = (&self.puttygen, row.as_ref().and_then(|r| r.private.clone())) {
                if let Err(e) = ops::open_in_puttygen(exe, &key) {
                    self.dialog = Some(Dialog::Message(module_text(&e)));
                }
            }
        }
        let text = row.as_ref().and_then(copy_text).map(str::to_string);
        if button(c, Glyph::Copy, free && text.is_some(), t("Öffentlichen Schlüssel kopieren", "Copy public key"), t("Zeile für authorized_keys in die Zwischenablage", "Line for authorized_keys to the clipboard")) {
            if let Some(t) = text {
                ctx.copy_text(t);
            }
        }
        if button(c, Glyph::Delete, free && row.is_some(), t("Löschen", "Delete"), t("Schlüssel samt .pub und .ppk in den Papierkorb", "Move the key with .pub and .ppk to the recycle bin")) {
            self.dialog = row.map(Dialog::Delete);
        }
    }

    /// Formular "Neuer Schlüssel", Ordner wie die markierte Zeile, sonst `.ssh`
    fn new_form(&self) -> NewForm {
        let comment = format!("{}@{}", self.user, std::env::var("COMPUTERNAME").unwrap_or_default());
        let folder = self.selected_row().map(|r| r.folder.clone()).filter(|f| !f.as_os_str().is_empty()).unwrap_or_else(|| self.dir.clone());
        NewForm { name: "id_ed25519_".into(), comment, folder, ..Default::default() }
    }

    pub(crate) fn status(&self) -> Option<String> {
        if let Some(b) = self.busy {
            return Some(b.into());
        }
        let s = self.scan.as_ref()?;
        if s.missing_dir && s.rows.is_empty() {
            return Some(t("Ordner .ssh gibt es noch nicht, \"Neu\" legt ihn an", "The .ssh folder does not exist yet, \"New\" creates it").into());
        }
        let warn = s.rows.iter().filter(|r| r.warnings.iter().any(|w| *w != Warning::NotInConfig)).count();
        let n = s.rows.len().to_string();
        Some(if warn > 0 { tf("{} Schlüssel, {} mit Warnung", "{} keys, {} with warning", &[&n, &warn.to_string()]) } else { tf("{} Schlüssel", "{} keys", &[&n]) })
    }

    /// Bild `frame` mit dem Tab vorn. Fehlte er im Bild davor, war er hinten: Rückfragen zum Löschen
    /// gehen dann zu.
    fn on_frame(&mut self, frame: u64) {
        if self.last_frame.is_some_and(|f| f + 1 < frame) {
            self.reset_question();
        }
        self.last_frame = Some(frame);
    }

    /// Offene Rückfragen schließen (Tab hat den Vordergrund verlassen). Formulare bleiben samt Eingaben.
    pub(crate) fn reset_question(&mut self) {
        if matches!(self.dialog, Some(Dialog::Delete(_) | Dialog::DeleteHost(_) | Dialog::DeleteBlock(..))) {
            self.dialog = None;
        }
    }

    fn draw_dialog(&mut self, ctx: &egui::Context) {
        let choices = match &self.dialog {
            Some(Dialog::Host(f)) => key_choices(self.rows(), &self.dir, &self.home, &f.edit.identity),
            _ => Vec::new(),
        };
        let dir = self.dir.clone();
        let recycle_ok = match &self.dialog {
            Some(Dialog::Delete(r)) => ops::delete_paths(r).first().is_none_or(|p| self.fs.has_recycle_bin(p)),
            _ => true,
        };
        let home = self.home.clone();
        // Ordner zur Anzeige: .ssh zuerst, dann die weiteren
        let folder_labels: Vec<(PathBuf, String)> = std::iter::once(self.dir.clone())
            .chain(self.folders.iter().cloned())
            .map(|f| {
                let label = folder_label(&f, &self.home);
                (f, label)
            })
            .collect();
        let pal = self.pal;
        let mut folder_act: Option<FolderAct> = None;
        let Some(dialog) = &mut self.dialog else { return };
        let busy = self.busy.is_some();
        let mut action: Option<Act> = None;
        let (glyph, title, kind) = dialog_head(dialog);
        let mut open = true;
        let win = egui::Window::new(title).id(egui::Id::unique(("ssh_dialog", kind))).collapsible(false).resizable(false).anchor(Align2::CENTER_TOP, vec2(0.0, 120.0)).fixed_size(vec2(460.0, 0.0));
        ui_util::titled(ctx, win, glyph, title, Some(&mut open), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let field = |ui: &mut Ui, label: &str, text: &mut String, password: bool| {
                ui.horizontal(|ui| {
                    ui.add_sized([150.0, 20.0], egui::Label::new(label));
                    if password {
                        ui_util::password_edit(ui, text, 290.0, true, None);
                    } else {
                        ui.add(TextEdit::singleline(text).desired_width(290.0));
                    }
                });
            };
            let grey = |ui: &mut Ui, text: &str| {
                ui.colored_label(pal.text_weak, text);
            };
            match dialog {
                Dialog::New(f) => {
                    ui.horizontal(|ui| {
                        ui.add_sized([150.0, 20.0], egui::Label::new(t("Typ", "Type")));
                        ui.radio_value(&mut f.rsa, false, "ED25519");
                        ui.radio_value(&mut f.rsa, true, "RSA 4096");
                    });
                    if folder_labels.len() > 1 {
                        ui.horizontal(|ui| {
                            ui.add_sized([150.0, 20.0], egui::Label::new(t("Ordner", "Folder")));
                            let shown = folder_labels.iter().find(|(p, _)| *p == f.folder).map(|(_, l)| l.clone()).unwrap_or_else(|| f.folder.display().to_string());
                            egui::ComboBox::from_id_salt("ssh_neu_ordner").selected_text(shown).width(290.0).show_ui(ui, |ui| {
                                for (p, l) in &folder_labels {
                                    if ui.selectable_label(*p == f.folder, l).clicked() {
                                        f.folder = p.clone();
                                    }
                                }
                            });
                        });
                    }
                    field(ui, t("Dateiname", "File name"), &mut f.name, false);
                    field(ui, t("Kommentar", "Comment"), &mut f.comment, false);
                    field(ui, t("Kennwort (optional)", "Password (optional)"), &mut f.pass, true);
                    field(ui, t("Wiederholen", "Repeat"), &mut f.pass2, true);
                    action = dialog_buttons(ui, &pal, f.error.as_deref(), busy, Glyph::Save, t("Erzeugen", "Generate"));
                }
                Dialog::Edit(f) => {
                    field(ui, t("Dateiname", "File name"), &mut f.new_name, false);
                    field(ui, t("Kommentar", "Comment"), &mut f.comment, false);
                    if f.encrypted() {
                        field(ui, t("Altes Kennwort", "Old password"), &mut f.old_pass, true);
                        ui.checkbox(&mut f.remove, t("Kennwort entfernen", "Remove password"));
                    }
                    if !f.remove {
                        let hint = if f.encrypted() { t("Neues Kennwort (leer: bleibt)", "New password (empty: keep)") } else { t("Neues Kennwort (optional)", "New password (optional)") };
                        field(ui, hint, &mut f.pass, true);
                        field(ui, t("Wiederholen", "Repeat"), &mut f.pass2, true);
                    }
                    if f.row.as_ref().is_some_and(|r| r.ppk.is_some()) {
                        grey(ui, t("Die PuTTY-Datei wird mit geändert.", "The PuTTY file is changed as well."));
                    }
                    if f.row.as_ref().is_some_and(|r| r.pem) {
                        grey(ui, t("Der Schlüssel liegt im alten PEM-Format und wird im OpenSSH-Format gespeichert. Ältere Programme lesen das nicht.", "The key is in the old PEM format and will be saved in OpenSSH format. Older programs cannot read that."));
                    }
                    if f.row.as_ref().is_some_and(|r| !r.hosts.is_empty() && !r.name.eq_ignore_ascii_case(&f.new_name)) {
                        grey(ui, t("Die config nutzt ihn und bekommt den neuen Namen, der alte Stand bleibt als config.old. Mit Include eingebundene Dateien bitte selbst anpassen.", "The config uses it and gets the new name, the old state is kept as config.old. Please adjust files pulled in by Include yourself."));
                    }
                    grey(ui, t("Schlüssel, die Skripte ohne Rückfrage nutzen, brauchen das Kennwort im ssh-agent oder bleiben ohne.", "Keys that scripts use without prompting need the password in the ssh-agent or stay without one."));
                    action = dialog_buttons(ui, &pal, f.error.as_deref(), busy, Glyph::Save, t("Übernehmen", "Apply"));
                }
                Dialog::Host(f) => {
                    field(ui, t("Host-Muster", "Host pattern"), &mut f.edit.patterns, false);
                    field(ui, "HostName", &mut f.edit.host_name, false);
                    field(ui, "User", &mut f.edit.user, false);
                    field(ui, "Port", &mut f.edit.port, false);
                    ui.horizontal(|ui| {
                        ui.add_sized([150.0, 20.0], egui::Label::new(t("Schlüssel", "Key")));
                        let shown = choice_label(&choices, &dir, &f.edit.identity);
                        egui::ComboBox::from_id_salt("ssh_host_schluessel").selected_text(shown).width(290.0).show_ui(ui, |ui| {
                            for (label, value) in &choices {
                                if ui.selectable_label(*value == f.edit.identity, label).clicked() {
                                    f.edit.identity = value.clone();
                                }
                            }
                        });
                    });
                    grey(ui, t("Andere Optionen des Eintrags bleiben unverändert. Der alte Stand bleibt als config.old.", "Other options of the entry stay unchanged. The old state is kept as config.old."));
                    let ok = if f.index.is_some() { t("Übernehmen", "Apply") } else { t("Anlegen", "Create") };
                    action = dialog_buttons(ui, &pal, f.error.as_deref(), busy, Glyph::Save, ok);
                }
                Dialog::Folders(error) => {
                    for (i, (_, label)) in folder_labels.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add_sized([340.0, 20.0], egui::Label::new(label.as_str()).truncate());
                            if i == 0 {
                                grey(ui, t("immer dabei", "always included"));
                            } else if ui_util::icon_button(ui, Glyph::Remove, t("Entfernen", "Remove"), !busy).clicked() {
                                folder_act = Some(FolderAct::Remove(i - 1));
                            }
                        });
                    }
                    grey(ui, t("Entfernen nimmt den Ordner nur aus der Liste, die Dateien bleiben. config und known_hosts liegen immer in .ssh.", "Remove only takes the folder off the list, the files stay. config and known_hosts are always in .ssh."));
                    if let Some(e) = error.as_deref() {
                        ui.colored_label(pal.danger, e);
                    }
                    ui_util::footer_row(ui, |ui| {
                        if ui_util::icon_button(ui, Glyph::Exit, t("Schließen", "Close"), true).clicked() {
                            folder_act = Some(FolderAct::Close);
                        }
                        if ui_util::icon_button(ui, Glyph::Add, t("Hinzufügen ...", "Add ..."), !busy).clicked() {
                            folder_act = Some(FolderAct::Add);
                        }
                    });
                }
                Dialog::DeleteBlock(_, patterns) => {
                    ui.label(tf(
                        "\"Host {}\" samt seinen Optionen aus der config löschen? Kommentare darüber bleiben, der alte Stand bleibt als config.old.",
                        "Delete \"Host {}\" with its options from the config? Comments above it stay, the old state is kept as config.old.",
                        &[patterns.as_str()],
                    ));
                    action = dialog_buttons(ui, &pal, None, busy, Glyph::Delete, t("Löschen", "Delete"));
                }
                Dialog::Ppk(f) => {
                    field(ui, t("Kennwort des Schlüssels", "Password of the key"), &mut f.pass, true);
                    action = dialog_buttons(ui, &pal, f.error.as_deref(), busy, Glyph::Save, t("Speichern", "Save"));
                }
                Dialog::Delete(r) => {
                    let files: Vec<String> = ops::delete_paths(r).iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                    let place = folder_label(&r.folder, &home);
                    let files = files.join(", ");
                    if recycle_ok {
                        ui.label(tf("{} aus {} in den Papierkorb legen?", "Move {} from {} to the recycle bin?", &[&files, &place]));
                    } else {
                        ui.label(tf("{} aus {} endgültig löschen?", "Permanently delete {} from {}?", &[&files, &place]));
                        ui.colored_label(pal.danger, t("An diesem Ort gibt es keinen Papierkorb, die Dateien lassen sich nicht zurückholen.", "There is no recycle bin at this location, the files cannot be restored."));
                    }
                    if !r.hosts.is_empty() {
                        ui.colored_label(pal.danger, tf("Die config nutzt ihn noch für: {}", "The config still uses it for: {}", &[&labels(&r.hosts)]));
                    }
                    action = dialog_buttons(ui, &pal, None, busy, Glyph::Delete, t("Löschen", "Delete"));
                }
                Dialog::DeleteHost(k) => {
                    let (hosts, algo) = (label(&k.hosts), label(&k.algorithm));
                    ui.label(tf("{} ({}) aus known_hosts löschen? Die alte Datei bleibt als known_hosts.old.", "Delete {} ({}) from known_hosts? The old file is kept as known_hosts.old.", &[&hosts, &algo]));
                    action = dialog_buttons(ui, &pal, None, busy, Glyph::Delete, t("Löschen", "Delete"));
                }
                Dialog::Message(text) => {
                    ui.label(text.as_str());
                    ui_util::footer_row(ui, |ui| {
                        if ui_util::icon_button(ui, Glyph::Check, "OK", true).clicked() {
                            action = Some(Act::Cancel);
                        }
                    });
                }
            }
        });
        // Schließen-Kreuz der Kopfleiste wie Abbrechen
        if !open {
            if matches!(self.dialog, Some(Dialog::Folders(_))) {
                folder_act = Some(FolderAct::Close);
            } else {
                action = Some(Act::Cancel);
            }
        }
        match action {
            Some(Act::Cancel) if !busy => self.close_dialog(),
            Some(Act::Ok) if !busy => self.confirm(ctx),
            _ => {}
        }
        match folder_act {
            Some(FolderAct::Close) => self.dialog = None,
            Some(FolderAct::Remove(i)) => {
                self.remove_folder(i);
                self.reload(ctx);
            }
            Some(FolderAct::Add) => {
                if let Some(path) = rfd::FileDialog::new().set_title(t("Schlüsselordner auswählen", "Choose key folder")).pick_folder() {
                    match self.add_folder(path) {
                        Ok(()) => {
                            self.dialog = Some(Dialog::Folders(None));
                            self.reload(ctx);
                        }
                        Err(e) => self.dialog = Some(Dialog::Folders(Some(e))),
                    }
                }
            }
            None => {}
        }
    }

    fn close_dialog(&mut self) {
        match &mut self.dialog {
            Some(Dialog::New(f)) => f.wipe(),
            Some(Dialog::Edit(f)) => f.wipe(),
            Some(Dialog::Ppk(f)) => f.pass.zeroize(),
            _ => {}
        }
        self.dialog = None;
    }

    /// OK im Dialog: prüfen, dann im Hintergrund ausführen
    fn confirm(&mut self, ctx: &egui::Context) {
        let known_path = self.scan.as_ref().map(|s| s.known_path.clone()).unwrap_or_else(|| self.dir.join("known_hosts"));
        let writing = t("Schreibe ...", "Writing ...");
        match &mut self.dialog {
            Some(Dialog::New(f)) => {
                if let Some(e) = new_form_error(f) {
                    f.error = Some(e);
                    return;
                }
                f.error = None;
                let req = NewKey {
                    name: f.name.clone(),
                    kind: if f.rsa { KeyType::Rsa { bits: 4096 } } else { KeyType::Ed25519 },
                    comment: f.comment.clone(),
                    pass: (!f.pass.is_empty()).then(|| Zeroizing::new(f.pass.to_string())),
                };
                let label = if f.rsa { t("Erzeuge Schlüssel ...", "Generating key ...") } else { writing };
                let folder = f.folder.clone();
                self.selected = Some(folder.join(&req.name));
                self.start(ctx, label, true, move |fs| apply_ops(fs, &ops::create_ops(fs, &folder, &req)?));
            }
            Some(Dialog::Edit(f)) => {
                if let Some(e) = edit_form_error(f) {
                    f.error = Some(e);
                    return;
                }
                f.error = None;
                let Some(row) = f.row.clone() else { return };
                let edit = Edit {
                    new_name: f.new_name.clone(),
                    comment: f.comment.clone(),
                    old_pass: f.encrypted().then(|| Zeroizing::new(f.old_pass.to_string())),
                    pass: if f.remove {
                        PassChange::Remove
                    } else if f.pass.is_empty() {
                        PassChange::Keep
                    } else {
                        PassChange::Set(Zeroizing::new(f.pass.to_string()))
                    },
                };
                self.selected = Some(row.folder.join(&edit.new_name));
                let (config, home, user) = (self.dir.join("config"), self.home.clone(), self.user.clone());
                self.start(ctx, writing, true, move |fs| {
                    let mut o = ops::edit_ops(fs, &row, &edit).map_err(edit_error_text)?;
                    if let Some(old) = row.private.as_ref().filter(|_| !row.name.eq_ignore_ascii_case(&edit.new_name)) {
                        o.extend(config_edit::rename_ops(fs, &config, old, &edit.new_name, &home, &user)?);
                    }
                    apply_ops(fs, &o)
                });
            }
            Some(Dialog::Ppk(f)) => {
                let Some(row) = f.row.clone() else { return };
                let pass = Zeroizing::new(f.pass.to_string());
                self.start(ctx, writing, true, move |fs| {
                    let o = ops::ppk_ops(fs, &row, Some(pass.as_str())).map_err(edit_error_text)?;
                    apply_ops(fs, &o)
                });
            }
            Some(Dialog::Delete(r)) => {
                let paths = ops::delete_paths(r);
                self.selected = None;
                self.start(ctx, t("Lösche ...", "Deleting ..."), true, move |fs| {
                    fs.recycle(&paths).map_err(|left| {
                        let names: Vec<String> = left.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                        tf("Nicht in den Papierkorb gelegt: {}", "Not moved to the recycle bin: {}", &[&names.join(", ")])
                    })
                });
            }
            Some(Dialog::Host(f)) => {
                if let Some(e) = config_edit::edit_error(&f.edit) {
                    f.error = Some(module_text(e));
                    return;
                }
                f.error = None;
                let Some(scan) = &self.scan else { return };
                if form_is_stale(&scan.config, f) {
                    f.error = Some(t("Der Eintrag hat sich inzwischen geändert. Bitte abbrechen und neu wählen.", "The entry has changed in the meantime. Please cancel and select it again.").into());
                    return;
                }
                let (cfg, path) = (scan.config.clone(), scan.config_path.clone());
                let new_text = config_edit::apply_edit(&cfg, f.index, &f.edit);
                self.selected_block = f.index;
                self.start(ctx, writing, true, move |fs| config_edit::save(fs, &path, &cfg, &new_text));
            }
            Some(Dialog::DeleteBlock(i, _)) => {
                let i = *i;
                let Some(scan) = &self.scan else { return };
                let (cfg, path) = (scan.config.clone(), scan.config_path.clone());
                let new_text = config_edit::remove_block(&cfg, i);
                self.selected_block = None;
                self.start(ctx, writing, true, move |fs| config_edit::save(fs, &path, &cfg, &new_text));
            }
            Some(Dialog::DeleteHost(k)) => {
                let entry = k.clone();
                self.selected_host = None;
                self.start(ctx, writing, true, move |fs| known_hosts::remove_entry(fs, &known_path, &entry));
            }
            _ => self.close_dialog(),
        }
    }
}

impl TabView for SshKeysTab {
    fn title(&self) -> String {
        t("SSH-Schlüssel", "SSH keys").to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::SshKey
    }
    fn key(&self) -> String {
        KEY.to_string()
    }
    fn captures_keys(&self) -> bool {
        self.dialog.is_some()
    }
    fn on_lock(&mut self) {
        self.close_dialog();
    }
    fn ui(&mut self, ui: &mut Ui, app: &mut App) {
        self.pal = app.pal;
        self.on_frame(ui.ctx().cumulative_frame_nr());
        if self.first_read {
            self.first_read = false;
            let ctx = ui.ctx().clone();
            self.reload(&ctx);
        }
        let r = ui.available_rect_before_wrap();
        self.draw(ui, r);
        ui.advance_cursor_after_rect(r);
        // Je PC in databases.json, nie in der Datenbank
        let mut changed = false;
        if let Some(w) = self.take_widths_changed() {
            app.db_reg.ssh_columns = Some(w);
            changed = true;
        }
        if let Some(f) = self.take_folders_changed() {
            app.db_reg.ssh_folders = f;
            changed = true;
        }
        if changed {
            app.save_reg();
        }
    }
}

/// Symbol, Titel und Kennung (für die Fensterlage) eines Dialogs
fn dialog_head(d: &Dialog) -> (Glyph, &'static str, &'static str) {
    match d {
        Dialog::New(_) => (Glyph::New, t("Neuer SSH-Schlüssel", "New SSH key"), "new"),
        Dialog::Folders(_) => (Glyph::Folder, t("Schlüsselordner", "Key folders"), "folders"),
        Dialog::Host(f) if f.index.is_some() => (Glyph::Edit, t("Host-Eintrag bearbeiten", "Edit host entry"), "host"),
        Dialog::Host(_) => (Glyph::New, t("Neuer Host-Eintrag", "New host entry"), "host"),
        Dialog::DeleteBlock(..) => (Glyph::Delete, t("Host-Eintrag löschen", "Delete host entry"), "delblock"),
        Dialog::Edit(_) => (Glyph::Edit, t("Schlüssel bearbeiten", "Edit key"), "edit"),
        Dialog::Ppk(_) => (Glyph::Save, t("Als PuTTY speichern", "Save as PuTTY"), "ppk"),
        Dialog::Delete(_) => (Glyph::Delete, t("Schlüssel löschen", "Delete key"), "delete"),
        Dialog::DeleteHost(_) => (Glyph::Delete, t("Eintrag löschen", "Delete entry"), "delhost"),
        Dialog::Message(_) => (Glyph::SshKey, t("SSH-Schlüssel", "SSH keys"), "message"),
    }
}

/// Ausgewählter Knopf im Dialog
enum Act {
    Ok,
    Cancel,
}

/// Klick im Dialog "Schlüsselordner"
enum FolderAct {
    Add,
    Remove(usize),
    Close,
}

/// Fehlerzeile und die Knöpfe unten rechts (Hauptaktion, Abbrechen); während der Arbeit gesperrt
fn dialog_buttons(ui: &mut Ui, pal: &Palette, error: Option<&str>, busy: bool, glyph: Glyph, ok: &str) -> Option<Act> {
    if let Some(e) = error {
        ui.colored_label(pal.danger, e);
    }
    if busy {
        ui.colored_label(pal.text_weak, t("Bitte warten ...", "Please wait ..."));
    }
    let mut act = None;
    ui_util::footer_row(ui, |ui| {
        let r = ui_util::button_group(ui, &[(&glyph, ok, !busy), (&Glyph::Cancel, t("Abbrechen", "Cancel"), !busy)]);
        if r[0].clicked() {
            act = Some(Act::Ok);
        }
        if r[1].clicked() {
            act = Some(Act::Cancel);
        }
    });
    act
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshkeys::files::mem::MemFs;
    use crate::sshkeys::keys;
    use crate::sshkeys::openssh::tests::testdata;
    use std::time::SystemTime;

    fn ssh() -> PathBuf {
        PathBuf::from(r"C:\Users\t\.ssh")
    }

    fn home() -> PathBuf {
        PathBuf::from(r"C:\Users\t")
    }

    fn keys_dir() -> PathBuf {
        PathBuf::from(r"D:\Keys")
    }

    fn view_with(files: &[(&str, String)]) -> SshKeysTab {
        let fs = MemFs::with_dir(&ssh());
        for (n, d) in files {
            fs.put(&ssh().join(n), d.as_bytes(), SystemTime::UNIX_EPOCH);
        }
        let fs: Arc<dyn KeyFs> = Arc::new(fs);
        let mut v = SshKeysTab::new(fs.clone(), ssh(), home(), "t".into(), None);
        v.scan = Some(keys::scan(&*fs, &ssh(), &home(), "t"));
        v
    }

    fn rows(v: &SshKeysTab) -> Vec<KeyRow> {
        v.scan.as_ref().unwrap().rows.clone()
    }

    /// Alle Texte, die ein Bild zeichnet
    fn painted(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    fn area() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 500.0))
    }

    /// Ein Bild der Ansicht, die Texte darin
    fn frame_texts(ctx: &egui::Context, v: &mut SshKeysTab) -> Vec<String> {
        let input = egui::RawInput { screen_rect: Some(area()), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| v.draw(ui, area()));
        out.textures_delta.clear();
        painted(&out.shapes)
    }

    /// Drei Bilder: ein Fenster misst sich zuerst nur aus und zeigt sich erst danach
    fn draw_texts(v: &mut SshKeysTab) -> Vec<String> {
        let ctx = egui::Context::default();
        frame_texts(&ctx, v);
        frame_texts(&ctx, v);
        frame_texts(&ctx, v)
    }

    fn has(texts: &[String], want: &str) -> bool {
        texts.iter().any(|t| t == want)
    }

    /// Bis der Hintergrundauftrag fertig ist (höchstens 5 s)
    fn wait(v: &mut SshKeysTab) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while v.busy.is_some() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
            v.poll();
        }
    }

    #[test]
    fn view_lists_rows_and_columns() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        let texts = draw_texts(&mut v);
        let heads = [t("Schlüssel", "Keys"), t("Bekannte Hosts", "Known hosts"), t("Name", "Name"), t("Kommentar", "Comment"), t("Typ", "Type"), t("Kennwort", "Password"), "PuTTY", "Hosts", "SHA256", t("Erstellt", "Created"), t("Warnungen", "Warnings")];
        for want in heads.into_iter().chain(["id_a", "wegwerf", "ED25519", t("nein", "no")]) {
            assert!(has(&texts, want), "{want} fehlt in {texts:?}");
        }
    }

    #[test]
    fn buttons_follow_row_kind() {
        let v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub")), ("nur.pub", testdata("wegwerf-rsa.pub"))]);
        let r = rows(&v);
        assert!(can_edit(r.iter().find(|r| r.name == "id_a").unwrap()));
        let lonely = r.iter().find(|r| r.name == "nur").unwrap();
        assert_eq!(lonely.kind, KeyKind::PublicOnly);
        assert!(!can_edit(lonely));
    }

    #[test]
    fn new_dialog_refuses_mismatched_passwords() {
        let mut f = NewForm { name: "id_ok".into(), comment: "c".into(), pass: Zeroizing::new("eins".into()), pass2: Zeroizing::new("zwei".into()), ..Default::default() };
        assert_eq!(new_form_error(&f), Some(mismatch()));
        f.pass2 = Zeroizing::new("eins".into());
        assert_eq!(new_form_error(&f), None);
        f.name = "a/b".into();
        assert!(new_form_error(&f).is_some());
    }

    #[test]
    fn copy_puts_authorized_line_not_private() {
        let v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        let r = rows(&v);
        let text = copy_text(&r[0]).unwrap();
        assert_eq!(text, testdata("wegwerf.pub").trim_end());
        assert!(!text.contains("PRIVATE KEY"));
    }

    #[test]
    fn config_tab_lists_blocks() {
        let mut v = view_with(&[("config", "Host srv web\n    HostName 192.0.2.1\n    IdentityFile ~/.ssh/id_a\nMatch host x\n  User m\n".to_string())]);
        v.show_tab("config");
        let texts = draw_texts(&mut v);
        for want in ["config (1)", "Host", "HostName", "srv web", "192.0.2.1", "id_a", t("Im Editor öffnen", "Open in editor")] {
            assert!(has(&texts, want), "{want} fehlt in {texts:?}");
        }
        assert!(texts.iter().any(|x| x.contains(t("1 Match-Block", "1 Match block"))), "{texts:?}");
    }

    #[test]
    fn host_form_offers_keys_and_keeps_unknown_path() {
        let v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub")), ("nur.pub", testdata("wegwerf-rsa.pub"))]);
        let c = key_choices(&rows(&v), &ssh(), &home(), "~/.ssh/fremd");
        let labels: Vec<&str> = c.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, [no_key().as_str(), "id_a", "~/.ssh/fremd"]);
        assert_eq!(c[1].1, "~/.ssh/id_a");
        let known = key_choices(&rows(&v), &ssh(), &home(), r"C:\Users\t\.ssh\ID_A");
        assert_eq!(known.len(), 2, "vorhandener Pfad zu id_a ist kein eigener Eintrag: {known:?}");
    }

    #[test]
    fn retry_into_changed_block_is_refused() {
        let first = "Host web\n    HostName 192.0.2.1\n".to_string();
        let mut v = view_with(&[("config", first.clone())]);
        let cfg = v.scan.as_ref().unwrap().config.clone();
        let form = HostForm { index: Some(0), orig: config_edit::block_text(&cfg, 0).unwrap_or_default(), ..Default::default() };
        assert!(!form_is_stale(&cfg, &form));
        let fs = MemFs::with_dir(&ssh());
        fs.put(&ssh().join("config"), format!("Host neu\n    User x\n{first}").as_bytes(), SystemTime::UNIX_EPOCH);
        v.scan = Some(keys::scan(&fs, &ssh(), &home(), "t"));
        assert!(form_is_stale(&v.scan.as_ref().unwrap().config, &form), "Index 0 ist jetzt ein anderer Block");
    }

    #[test]
    fn worker_panic_frees_buttons() {
        let mut v = view_with(&[]);
        let ctx = egui::Context::default();
        v.start(&ctx, "Test ...", false, |_| panic!("absichtlich"));
        wait(&mut v);
        assert!(v.busy.is_none(), "Knöpfe bleiben gesperrt");
        assert!(matches!(v.dialog, Some(Dialog::Message(_))));
    }

    #[test]
    fn leftover_files_are_shown() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub")), ("id_a.keys-old", testdata("wegwerf"))]);
        let texts = draw_texts(&mut v);
        assert!(texts.iter().any(|x| x.contains("id_a.keys-old")), "{texts:?}");
    }

    #[test]
    fn dragging_a_border_keeps_the_sum() {
        let mut w = vec![0.2, 0.3, 0.5];
        drag_column(&mut w, 0, 0.1);
        assert!((w[0] - 0.3).abs() < 1e-6 && (w[1] - 0.2).abs() < 1e-6 && (w[2] - 0.5).abs() < 1e-6, "{w:?}");
        drag_column(&mut w, 0, 0.5);
        assert!((w[1] - MIN_COL).abs() < 1e-6 && (w.iter().sum::<f32>() - 1.0).abs() < 1e-6, "Nachbarin nie unter MIN_COL: {w:?}");
        drag_column(&mut w, 1, -1.0);
        assert!((w[1] - MIN_COL).abs() < 1e-6, "{w:?}");
        drag_column(&mut w, 2, 0.1);
        assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-6, "letzte Spalte hat keine Nachbarin: {w:?}");
    }

    /// Bilder mit Mauseingaben an der Ansicht
    fn mouse(ctx: &egui::Context, v: &mut SshKeysTab, events: Vec<egui::Event>) {
        let input = egui::RawInput { screen_rect: Some(area()), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| v.draw(ui, area()));
        out.textures_delta.clear();
    }

    fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    /// Grenze zwischen Spalte `i` und `i + 1` im Kopf: links + 6 + Anteile * (Breite - 12), Kopf unter den Reitern
    fn border(v: &SshKeysTab, i: usize) -> egui::Pos2 {
        let r = area();
        let x = r.left() + 1.0 + 6.0 + v.widths[0][..=i].iter().sum::<f32>() * (r.width() - 2.0 - 12.0) - 6.5;
        pos2(x, r.top() + TAB_H + 1.0 + HEADER_H / 2.0)
    }

    #[test]
    fn header_border_can_be_dragged() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        let before = v.widths[0].clone();
        let ctx = egui::Context::default();
        let p = border(&v, 0);
        mouse(&ctx, &mut v, vec![egui::Event::PointerMoved(p)]);
        mouse(&ctx, &mut v, vec![press(p, true)]);
        mouse(&ctx, &mut v, vec![egui::Event::PointerMoved(p + vec2(30.0, 0.0))]);
        mouse(&ctx, &mut v, vec![egui::Event::PointerMoved(p + vec2(60.0, 0.0))]);
        mouse(&ctx, &mut v, vec![press(p + vec2(60.0, 0.0), false)]);
        assert!(v.widths[0][0] > before[0] + 0.03, "{:?} -> {:?}", before, v.widths[0]);
        assert!((v.widths[0].iter().sum::<f32>() - before.iter().sum::<f32>()).abs() < 1e-4);
        assert!(v.take_widths_changed().is_some(), "nach dem Loslassen speichern");
        assert!(v.take_widths_changed().is_none(), "nur einmal");
    }

    /// Doppelklick auf eine Grenze stellt die Breiten des Reiters zurück und meldet sie zum Speichern
    #[test]
    fn double_click_on_border_resets_widths() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        drag_column(&mut v.widths[0], 0, 0.05);
        let ctx = egui::Context::default();
        let p = border(&v, 0);
        mouse(&ctx, &mut v, vec![egui::Event::PointerMoved(p)]);
        mouse(&ctx, &mut v, vec![press(p, true), press(p, false), press(p, true), press(p, false)]);
        mouse(&ctx, &mut v, Vec::new());
        assert_eq!(v.widths[0], default_widths()[0]);
        assert!(v.take_widths_changed().is_some());
    }

    #[test]
    fn saved_widths_are_checked() {
        let good: Vec<Vec<f32>> = default_widths().to_vec();
        assert!(valid_widths(&good).is_some());
        let mut short = good.clone();
        short[0].pop();
        assert!(valid_widths(&short).is_none(), "Spalte dazugekommen: Vorgabe");
        let mut nan = good.clone();
        nan[2][0] = f32::NAN;
        assert!(valid_widths(&nan).is_none());
        assert!(valid_widths(&good[..2]).is_none());
        let mut v = view_with(&[]);
        let mut wide = good.clone();
        drag_column(&mut wide[1], 0, 0.05);
        v.set_widths(&wide);
        assert_eq!(v.widths[1], wide[1]);
    }

    #[test]
    fn key_context_prepares_config_entry() {
        let v = view_with(&[("id_ed25519_dockhand", testdata("wegwerf")), ("id_ed25519_dockhand.pub", testdata("wegwerf.pub"))]);
        let f = host_form_for_key(&rows(&v)[0], &ssh());
        assert_eq!((f.index, f.edit.patterns.as_str(), f.edit.identity.as_str()), (None, "dockhand", "~/.ssh/id_ed25519_dockhand"));
        assert_eq!(host_suggestion("id_rsa"), "id_rsa", "ohne Rest bleibt der Name");
        assert_eq!(host_suggestion("mein_server"), "mein_server");
    }

    /// id_a in .ssh und in D:\Keys
    fn view_two() -> SshKeysTab {
        view_two_with(|_| {})
    }

    fn view_two_with(adjust: impl FnOnce(&mut MemFs)) -> SshKeysTab {
        let mut fs = MemFs::with_dir(&ssh());
        adjust(&mut fs);
        fs.add_dir(&keys_dir());
        for d in [ssh(), keys_dir()] {
            fs.put(&d.join("id_a"), testdata("wegwerf").as_bytes(), SystemTime::UNIX_EPOCH);
            fs.put(&d.join("id_a.pub"), testdata("wegwerf.pub").as_bytes(), SystemTime::UNIX_EPOCH);
        }
        let fs: Arc<dyn KeyFs> = Arc::new(fs);
        let mut v = SshKeysTab::new(fs.clone(), ssh(), home(), "t".into(), None);
        v.set_folders(&[r"D:\Keys".into()]);
        v.scan = Some(keys::scan_all(&*fs, &ssh(), &[keys_dir()], &home(), "t"));
        v
    }

    #[test]
    fn folder_label_shortens_home() {
        assert_eq!(folder_label(&ssh(), &home()), r"~\.ssh");
        assert_eq!(folder_label(&keys_dir(), &home()), r"D:\Keys");
    }

    #[test]
    fn selection_tells_folders_apart() {
        let mut v = view_two();
        let ctx = egui::Context::default();
        v.on_row(&ctx, RowEvent::Select(1));
        assert_eq!(v.selected_row().unwrap().folder, keys_dir());
        v.on_row(&ctx, RowEvent::Select(0));
        assert_eq!(v.selected_row().unwrap().folder, ssh());
    }

    #[test]
    fn new_key_goes_to_selected_folder() {
        let mut v = view_two();
        assert_eq!(v.new_form().folder, ssh(), "ohne Markierung .ssh");
        v.on_row(&egui::Context::default(), RowEvent::Select(1));
        assert_eq!(v.new_form().folder, keys_dir());
    }

    #[test]
    fn key_choices_shows_folder_on_same_name() {
        let v = view_two();
        let c = key_choices(&rows(&v), &ssh(), &home(), "");
        let labels: Vec<&str> = c.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, [no_key().as_str(), r"id_a (~\.ssh)", r"id_a (D:\Keys)"]);
        assert_eq!((c[1].1.as_str(), c[2].1.as_str()), ("~/.ssh/id_a", "D:/Keys/id_a"));
        let f = host_form_for_key(&rows(&v)[1], &ssh());
        assert_eq!(f.edit.identity, "D:/Keys/id_a");
    }

    #[test]
    fn unreachable_hint_is_drawn() {
        let mut v = view_with(&[("id_a", testdata("wegwerf"))]);
        let share = PathBuf::from(r"\\srv\keys");
        v.set_folders(&[share.to_string_lossy().into_owned()]);
        v.scan.as_mut().unwrap().unreachable = vec![share];
        let texts = draw_texts(&mut v);
        assert!(texts.iter().any(|x| x.contains(t("Ordner nicht erreichbar", "Folder not reachable")) && x.contains(r"\\srv\keys")), "{texts:?}");
    }

    #[test]
    fn folder_column_and_dialog_are_drawn() {
        let mut v = view_two();
        let texts = draw_texts(&mut v);
        assert!(has(&texts, t("Ordner", "Folder")), "Spaltenkopf fehlt: {texts:?}");
        assert!(has(&texts, r"D:\Keys"), "{texts:?}");
        assert!(has(&texts, t("Ordner ...", "Folders ...")), "Knopf fehlt: {texts:?}");
        v.dialog = Some(Dialog::Folders(None));
        let texts = draw_texts(&mut v);
        assert!(has(&texts, t("Hinzufügen ...", "Add ...")), "{texts:?}");
        assert!(has(&texts, t("Entfernen", "Remove")), "{texts:?}");
        assert!(has(&texts, t("Schlüsselordner", "Key folders")), "Titel in der Kopfleiste: {texts:?}");
    }

    #[test]
    fn missing_ssh_shows_extra_keys() {
        let fs = MemFs::with_dir(&keys_dir());
        fs.put(&keys_dir().join("id_a"), testdata("wegwerf").as_bytes(), SystemTime::UNIX_EPOCH);
        fs.put(&keys_dir().join("id_a.pub"), testdata("wegwerf.pub").as_bytes(), SystemTime::UNIX_EPOCH);
        let fs: Arc<dyn KeyFs> = Arc::new(fs);
        let mut v = SshKeysTab::new(fs.clone(), ssh(), home(), "t".into(), None);
        v.set_folders(&[r"D:\Keys".into()]);
        v.scan = Some(keys::scan_all(&*fs, &ssh(), &[keys_dir()], &home(), "t"));
        let texts = draw_texts(&mut v);
        assert!(has(&texts, "id_a"), "Schlüssel aus D:\\Keys fehlt: {texts:?}");
        let missing = t("gibt es noch nicht", "does not exist yet");
        assert!(texts.iter().any(|x| x.contains(missing)), "Hinweis auf .ssh fehlt: {texts:?}");
        assert_eq!(v.status(), Some(tf("{} Schlüssel", "{} keys", &["1"])));
    }

    #[test]
    fn delete_prompt_names_folder_and_missing_bin() {
        let mut v = view_two_with(|fs| fs.no_recycle = vec![keys_dir()]);
        let r = rows(&v);
        let (gone, bin) = (t("endgültig", "Permanently"), t("Papierkorb", "recycle bin"));
        v.dialog = Some(Dialog::Delete(r[1].clone()));
        let texts = draw_texts(&mut v).join(" | ");
        assert!(texts.contains(gone) && texts.contains(r"D:\Keys"), "{texts}");
        v.dialog = Some(Dialog::Delete(r[0].clone()));
        let texts = draw_texts(&mut v).join(" | ");
        assert!(texts.contains(bin) && texts.contains(r"~\.ssh") && !texts.contains(gone), "{texts}");
    }

    /// Ein `{}` im Dateinamen verschiebt in der Löschfrage nichts
    #[test]
    fn delete_prompt_with_braces_in_name() {
        let mut v = view_with(&[("id_{}", testdata("wegwerf")), ("id_{}.pub", testdata("wegwerf.pub"))]);
        v.dialog = Some(Dialog::Delete(rows(&v)[0].clone()));
        let texts = draw_texts(&mut v).join(" | ");
        assert!(texts.contains(r"id_{}, id_{}.pub") && texts.contains(r"~\.ssh"), "{texts}");
    }

    #[test]
    fn folders_dialog_stays_open_after_reload() {
        let mut v = view_two();
        v.dialog = Some(Dialog::Folders(None));
        v.reload(&egui::Context::default());
        wait(&mut v);
        assert!(v.busy.is_none());
        assert!(matches!(v.dialog, Some(Dialog::Folders(_))), "Dialog hat sich geschlossen");
    }

    #[test]
    fn add_folder_refuses_duplicates() {
        let mut v = view_with(&[]);
        assert!(v.add_folder(PathBuf::from(r"C:\Users\t\.SSH\")).is_err(), ".ssh ist immer dabei");
        assert!(v.add_folder(PathBuf::from(r"D:\Keys")).is_ok());
        assert_eq!(v.add_folder(PathBuf::from("d:/keys/")).unwrap_err(), t("Der Ordner ist schon in der Liste.", "The folder is already in the list."));
        assert_eq!(v.take_folders_changed(), Some(vec![r"D:\Keys".to_string()]));
        assert_eq!(v.take_folders_changed(), None);
    }

    #[test]
    fn remove_folder_reports_change() {
        let mut v = view_with(&[]);
        v.set_folders(&[r"D:\A".into(), r"D:\B".into()]);
        assert_eq!(v.take_folders_changed(), None);
        v.remove_folder(0);
        assert_eq!(v.take_folders_changed(), Some(vec![r"D:\B".to_string()]));
    }

    #[test]
    fn closing_dialog_zeroes_passwords() {
        let mut f = NewForm { pass: Zeroizing::new("geheim".into()), pass2: Zeroizing::new("geheim".into()), ..Default::default() };
        f.wipe();
        assert!(f.pass.is_empty() && f.pass2.is_empty());
    }

    /// Klick auf das Element mit dieser Beschriftung (über accesskit), `secondary`: Rechtsklick
    fn click_label(ctx: &egui::Context, v: &mut SshKeysTab, label: &str, secondary: bool) {
        ctx.enable_accesskit();
        let input = egui::RawInput { screen_rect: Some(area()), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| v.draw(ui, area()));
        out.textures_delta.clear();
        let nodes = out.platform_output.accesskit_update.expect("accesskit").nodes;
        let b = nodes.iter().filter(|(_, n)| n.label() == Some(label) || n.value() == Some(label)).find_map(|(_, n)| n.bounds()).unwrap_or_else(|| panic!("{label} fehlt"));
        let p = pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
        click_at(ctx, v, p, secondary);
    }

    fn click_at(ctx: &egui::Context, v: &mut SshKeysTab, p: egui::Pos2, secondary: bool) {
        let button = if secondary { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
        let ev = |pressed| egui::Event::PointerButton { pos: p, button, pressed, modifiers: Default::default() };
        mouse(ctx, v, vec![egui::Event::PointerMoved(p)]);
        mouse(ctx, v, vec![ev(true)]);
        mouse(ctx, v, vec![ev(false)]);
        mouse(ctx, v, Vec::new());
    }

    /// Bei offenem Formular: Reiter gesperrt, Zeilen ohne Kontextmenü, ein fertiges Neulesen lässt
    /// es samt Eingaben stehen. Erst sein eigenes OK schließt es.
    #[test]
    fn open_form_survives_reiter_rows_and_reload() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        let typed = |v: &SshKeysTab| match &v.dialog {
            Some(Dialog::New(f)) => Some((f.name.clone(), f.pass.to_string())),
            _ => None,
        };
        let mut f = v.new_form();
        f.name = "id_ed25519_neu".into();
        f.pass = Zeroizing::new("geheim12".into());
        f.pass2 = Zeroizing::new("geheim12".into());
        v.dialog = Some(Dialog::New(f));
        let want = Some(("id_ed25519_neu".to_string(), "geheim12".to_string()));
        let ctx = egui::Context::default();
        draw_texts(&mut v);
        click_label(&ctx, &mut v, "config", false);
        assert_eq!(v.page, Page::Keys, "Reiter gesperrt");
        assert!(v.busy.is_none(), "kein Neulesen");
        // Rechtsklick auf die erste Zeile: kein Kontextmenü
        let row = pos2(60.0, area().top() + TAB_H + 1.0 + HEADER_H + 1.0 + ROW_H / 2.0);
        click_at(&ctx, &mut v, row, true);
        assert!(!egui::Popup::is_any_open(&ctx), "Kontextmenü bei offenem Dialog");
        assert_eq!(typed(&v), want);
        v.reload(&ctx);
        wait(&mut v);
        assert_eq!(typed(&v), want, "Neulesen räumt das Formular nicht weg");
        // Ohne Dialog geht der Reiter wieder
        v.close_dialog();
        click_label(&ctx, &mut v, "config", false);
        assert_eq!(v.page, Page::Config);
    }

    /// Das OK eines Formulars schließt es nach Erfolg (Auftrag aus dem Dialog)
    #[test]
    fn own_confirm_closes_form() {
        let mut v = view_with(&[]);
        let mut f = v.new_form();
        f.name = "id_ed25519_ok".into();
        v.dialog = Some(Dialog::New(f));
        v.confirm(&egui::Context::default());
        assert!(v.busy.is_some());
        wait(&mut v);
        assert!(v.dialog.is_none(), "Formular erledigt");
        assert!(rows(&v).iter().any(|r| r.name == "id_ed25519_ok"));
    }

    /// PuTTYgen sucht der erste Hintergrundauftrag (neben der putty.exe aus den Optionen oder in
    /// %ProgramFiles%), bis dahin ist der Knopf aus und sagt, dass gesucht wird.
    #[test]
    fn puttygen_is_found_in_background() {
        let dir = std::env::temp_dir().join(format!("rdpm-ssh-puttygen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("putty.exe"), b"x").unwrap();
        std::fs::write(dir.join("puttygen.exe"), b"x").unwrap();
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        v.puttygen_from = Some(crate::model::PuttyConfig { putty_path: dir.join("putty.exe").display().to_string(), ..Default::default() });
        v.on_row(&egui::Context::default(), RowEvent::Select(0));
        let texts = draw_texts(&mut v);
        assert!(v.puttygen.is_none(), "noch nicht gesucht");
        assert!(v.busy.is_none() || v.puttygen_searching, "{texts:?}");
        v.reload(&egui::Context::default());
        assert!(v.puttygen_searching && v.puttygen_from.is_none());
        wait(&mut v);
        let pf = std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("PuTTY").join("PUTTYGEN.EXE")).filter(|p| p.is_file());
        assert_eq!(v.puttygen, Some(pf.unwrap_or(dir.join("puttygen.exe"))));
        assert!(!v.puttygen_searching);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Meldungen des Bausteins kommen auf Englisch, wenn die Oberfläche englisch ist
    #[test]
    fn module_messages_in_english() {
        for name in ["", "a/b", "config", "x.pub", "x."] {
            let de = ops::valid_name(name).unwrap_err();
            let en = module_text_in(de, true);
            assert!(en != de && en.is_ascii(), "{de} -> {en}");
            assert_eq!(module_text_in(de, false), de);
        }
        for e in [HostEdit::default(), HostEdit { patterns: "a#b".into(), ..Default::default() }, HostEdit { patterns: "a".into(), port: "0".into(), ..Default::default() }, HostEdit { patterns: "a\"b".into(), ..Default::default() }] {
            let de = config_edit::edit_error(&e).unwrap();
            assert!(module_text_in(de, true).is_ascii(), "{de}");
        }
        assert_eq!(module_text_in("PuTTYgen nicht gestartet: Zugriff verweigert", true), "PuTTYgen not started: Zugriff verweigert");
        assert_eq!(module_text_in(r"Ordner D:\Keys nicht angelegt: x", true), r"Folder D:\Keys not created: x");
        assert_eq!(edit_error_text(EditError::Other("Kein privater Schlüssel".into())), module_text("Kein privater Schlüssel"));
    }

    /// Eine Rückfrage zum Löschen geht zu, wenn der Tab hinten war; ein Formular bleibt
    #[test]
    fn delete_question_closes_after_tab_left() {
        let mut v = view_with(&[("id_a", testdata("wegwerf")), ("id_a.pub", testdata("wegwerf.pub"))]);
        v.dialog = Some(Dialog::Delete(rows(&v)[0].clone()));
        v.on_frame(5);
        v.on_frame(6);
        assert!(v.dialog.is_some(), "Tab bleibt vorn");
        v.on_frame(9);
        assert!(v.dialog.is_none(), "Tab war hinten");
        v.dialog = Some(Dialog::New(v.new_form()));
        v.on_frame(20);
        assert!(matches!(v.dialog, Some(Dialog::New(_))), "Formular bleibt");
    }

    /// Ohne Benutzerprofil kein relatives `.ssh`: Hinweis, Knöpfe aus, nichts gelesen
    #[test]
    fn no_profile_shows_hint() {
        assert_eq!(ssh_dir_for(None, None), (PathBuf::new(), PathBuf::new()));
        assert_eq!(ssh_dir_for(None, Some("".into())).0, PathBuf::new());
        assert_eq!(ssh_dir_for(None, Some("relativ".into())).0, PathBuf::new());
        assert_eq!(ssh_dir_for(None, Some(r"C:\Users\t".into())), (ssh(), home()));
        assert_eq!(ssh_dir_for(Some(ssh()), None), (ssh(), home()));
        let mut v = SshKeysTab::new(Arc::new(MemFs::default()), PathBuf::new(), PathBuf::new(), "t".into(), None);
        let ctx = egui::Context::default();
        v.reload(&ctx);
        assert!(v.busy.is_none(), "nichts gelesen");
        let texts = draw_texts(&mut v);
        assert!(texts.iter().any(|x| x.contains("USERPROFILE")), "{texts:?}");
        click_label(&ctx, &mut v, t("Neu ...", "New ..."), false);
        assert!(v.dialog.is_none(), "Neu gesperrt");
    }

    /// Ein offener Dialog des Tabs nimmt die Tasten (`TabView::captures_keys`), ohne Dialog nicht
    #[test]
    fn open_dialog_captures_keys() {
        let mut v = view_with(&[]);
        assert!(!v.captures_keys());
        v.dialog = Some(Dialog::New(v.new_form()));
        assert!(v.captures_keys());
        v.close_dialog();
        assert!(!v.captures_keys());
    }

    /// Spaltenbreiten und weitere Ordner stehen nach dem Ändern in `databases.json` (nicht in der
    /// Datenbank) und kommen nach einem Neustart in den neuen Tab.
    #[test]
    fn widths_and_folders_survive_restart() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-sshkeys-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut v = SshKeysTab::from_app(&app, Some(dir.join("beispiel").join(".ssh")));
        v.first_read = false;
        drag_column(&mut v.widths[2], 1, 0.04);
        v.widths_changed = true;
        v.add_folder(dir.join("Keys")).unwrap();
        let wanted = v.widths.to_vec();
        let before = app.db.all_settings();
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(area()), ..Default::default() }, |ui| v.ui(ui, &mut app));
        out.textures_delta.clear();
        let reg = crate::dbreg::Registry::load(&dir);
        assert_eq!(reg.ssh_columns.as_ref(), Some(&wanted));
        assert_eq!(reg.ssh_folders, vec![dir.join("Keys").to_string_lossy().into_owned()]);
        assert_eq!(app.db.all_settings(), before, "nichts in der Datenbank");
        drop(app);
        // Neustart: Liste frisch geladen, Tab neu gebaut
        let mut app = App::new(&egui::Context::default(), None);
        crate::testutil::login(&mut app);
        let v = SshKeysTab::from_app(&app, None);
        assert!(v.puttygen.is_none() && v.puttygen_from.is_some() && v.busy.is_none(), "PuTTYgen erst im Hintergrund gesucht");
        assert_eq!(v.widths.to_vec(), wanted);
        assert_eq!(v.folders, vec![dir.join("Keys")]);
        assert!(v.dir.starts_with(std::env::temp_dir()), "Tests nie mit dem echten Profil: {:?}", v.dir);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sperren schließt das offene Formular samt Passwörtern, auch im Tab einer App
    #[test]
    fn lock_closes_open_form() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-sshkeys-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        let mut v = view_with(&[]);
        let mut f = v.new_form();
        f.pass = "geheim".to_string().into();
        f.pass2 = "geheim".to_string().into();
        v.dialog = Some(Dialog::New(f));
        assert!(v.captures_keys());
        app.tabs.push(crate::app::Tab::View(Box::new(v)));
        app.lock();
        match &app.tabs[app.tabs.len() - 1] {
            crate::app::Tab::View(t) => assert!(!t.captures_keys(), "Formular zu"),
            _ => panic!("Tab fehlt"),
        }
        let mut v = view_with(&[]);
        let mut f = v.new_form();
        f.pass = "geheim".to_string().into();
        v.dialog = Some(Dialog::New(f));
        v.on_lock();
        assert!(v.dialog.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hinweis ohne Ordner: im Foto-Haken der fehlende Beispielordner, sonst das Profil
    #[test]
    fn empty_hint_names_missing_example_folder_only_in_demo() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-sshkeys-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = crate::testutil::open_app(&dir);
        let v = demo_tab(&app, None, None);
        let h = v.empty_hint(0).unwrap();
        assert!(h.contains("REMOTEJECT_SSH_DIR") && !h.contains("USERPROFILE"), "{h}");
        let mut v = demo_tab(&app, None, None);
        v.demo = false;
        assert!(v.empty_hint(0).unwrap().contains("USERPROFILE"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Foto-Haken ohne oder mit unbrauchbarem `REMOTEJECT_SSH_DIR`: kein Ordner, also nie das echte
    /// Profil; weitere Ordner aus `databases.json` kommen nie hinein
    #[test]
    fn demo_never_uses_real_profile_or_registry_folders() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-sshkeys-demo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = crate::testutil::open_app(&dir);
        app.db_reg.ssh_folders = vec![r"C:\echte\Ordner".into()];
        for unset in [None, Some(std::ffi::OsString::new()), Some("relativ".into())] {
            let mut v = demo_tab(&app, unset, Some("config".into()));
            assert!(v.no_dir() && v.dir.as_os_str().is_empty(), "kein Ordner: {:?}", v.dir);
            assert!(v.folders.is_empty(), "keine Ordner aus der Registry");
            assert_eq!(v.page, Page::Config);
            v.on_frame(5);
            assert!(v.busy.is_none() && v.scan.is_none(), "nichts gelesen");
        }
        let given = dir.join("beispiel").join(".ssh");
        let v = demo_tab(&app, Some(given.clone().into_os_string()), None);
        assert_eq!(v.dir, given);
        assert!(v.folders.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
