//! Datei > Backup und Wiederherstellen, dazu die automatische Sicherung beim Beenden und wenn
//! eine Datenbank während der Sitzung zugeht.
//!
//! Eine Sicherung ist ein Zip mit `database.rdpdb` (konsistente Kopie der Datei über
//! `VACUUM INTO`, verschlüsselt wie die Quelle) und `backup.json` (Kennung, Name, Zeitpunkt).
//! Ersetzt wird eine Datenbank nur durch eine Sicherung derselben Datenbank (`db_id`), die sich mit
//! der aktuellen Anmeldung öffnen lässt. Die Sicherung einer anderen Datenbank führt zu deren
//! Eintrag in der Liste oder wird als eigene Datenbank aufgenommen (`restore_kind`,
//! `import_backup`). Die automatische Sicherung schreibt je Datenbank einen
//! eigenen Ring `<Sicherungsordner>\<db_id>\rdpBackup_<n>.zip` mit Index `rdpBackup.index`.

use crate::app::App;
use crate::i18n::{t, tf};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Name der Datenbankdatei im Zip
const DB_ENTRY: &str = "database.rdpdb";
/// Angaben zur Sicherung im Zip
const INFO_ENTRY: &str = "backup.json";
/// Laufende Nummer der nächsten automatischen Sicherung, je Unterordner
const INDEX_FILE: &str = "rdpBackup.index";
const LOG_TARGET: &str = "Remoteject.Backup";

/// Inhalt von `backup.json`.
#[derive(Serialize, Deserialize)]
struct BackupInfo {
    db_id: String,
    name: String,
    /// Zeitpunkt der Sicherung (Ortszeit)
    created: String,
}

/// Datei, die beim Verwerfen wieder verschwindet (samt Journal). Nach einem Umbenennen gibt es
/// sie nicht mehr, dann bleibt das ohne Wirkung.
pub(crate) struct TempFile(pub(crate) PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(with_suffix(&self.0, "-journal"));
    }
}

/// Neue, noch nicht vorhandene Datei im Temp-Ordner des Datenordners.
pub(crate) fn temp_file(kind: &str) -> TempFile {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let f = TempFile(crate::winutil::temp_dir().join(format!("{kind}-{}-{n}.{}", std::process::id(), crate::dbfile::file::EXT)));
    let _ = std::fs::remove_file(&f.0);
    f
}

/// Hängt `suffix` an einen Dateinamen (`x.rdpdb` -> `x.rdpdb.before-restore`).
fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

fn io_err(what: &str, path: &Path, e: std::io::Error) -> String {
    format!("{what}\n{}\n\n{e}", path.display())
}

fn not_a_backup() -> String {
    t("Die Datei ist keine Sicherung einer Remoteject-Datenbank.", "The file is not a backup of a Remoteject database.").into()
}

fn no_db() -> String {
    t("Keine Datenbank geöffnet.", "No database open.").into()
}

/// Kopiert `src` als `dst`: erst daneben als `<dst>.restore`, dann umbenannt. So ersetzt das
/// Umbenennen auf demselben Laufwerk `dst` in einem Schritt, eine halbe Datei gibt es nie.
fn replace_with_copy(src: &Path, dst: &Path) -> Result<(), String> {
    let staged = TempFile(with_suffix(dst, ".restore"));
    std::fs::copy(src, &staged.0).map_err(|e| io_err(t("Die Datei lässt sich nicht schreiben:", "The file cannot be written:"), &staged.0, e))?;
    std::fs::rename(&staged.0, dst).map_err(|e| io_err(t("Die Datei lässt sich nicht ersetzen:", "The file cannot be replaced:"), dst, e))
}

// ---- Sichern -----------------------------------------------------------------------

/// Schreibt die Sicherung von `store` (Anzeigename `name`) nach `target`. Erst als `.part`
/// daneben, dann umbenannt: eine ältere Sicherung gleichen Namens bleibt bis zuletzt heil.
fn write_store_backup(store: &dyn Store, name: &str, target: &Path) -> Result<(), String> {
    let ops = store.file().ok_or_else(no_db)?;
    let copy = temp_file("backup");
    ops.vacuum_into(&copy.0)?;
    let info = BackupInfo { db_id: ops.db_id(), name: name.to_string(), created: crate::dbfile::file::now_string() };
    let part = TempFile(with_suffix(target, ".part"));
    let write_err = |e: String| format!("{}\n{}\n\n{e}", t("Die Sicherung lässt sich nicht schreiben:", "The backup cannot be written:"), target.display());
    {
        let file = std::fs::File::create(&part.0).map_err(|e| write_err(e.to_string()))?;
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(INFO_ENTRY, opts).map_err(|e| write_err(e.to_string()))?;
        zip.write_all(&serde_json::to_vec_pretty(&info).unwrap_or_default()).map_err(|e| write_err(e.to_string()))?;
        zip.start_file(DB_ENTRY, opts).map_err(|e| write_err(e.to_string()))?;
        let mut db = std::fs::File::open(&copy.0).map_err(|e| write_err(e.to_string()))?;
        std::io::copy(&mut db, &mut zip).map_err(|e| write_err(e.to_string()))?;
        zip.finish().map_err(|e| write_err(e.to_string()))?;
    }
    std::fs::rename(&part.0, target).map_err(|e| write_err(e.to_string()))
}

/// Sicherung der aktiven Datenbank nach `target` (Zip).
pub fn write_backup(app: &App, target: &Path) -> Result<(), String> {
    if app.placeholder {
        return Err(no_db());
    }
    write_store_backup(&*app.db, &app.db_name(), target)
}

/// Nummer der nächsten automatischen Sicherung nach `n`:
/// Anzahl 0 zählt unbegrenzt hoch, sonst Ring 1..=Anzahl.
pub fn next_auto_index(n: i64, count: i64) -> i64 {
    if count > 0 && n >= count {
        1
    } else {
        n + 1
    }
}

/// Nummer für die anstehende Sicherung aus dem Index: fehlt er oder ist er ungültig, 1; liegt er
/// über der Anzahl (inzwischen verkleinert), wieder 1.
pub fn auto_slot(stored: Option<i64>, count: i64) -> i64 {
    stored.filter(|n| *n >= 1 && (count <= 0 || *n <= count)).unwrap_or(1)
}

/// Automatische Sicherung einer Datenbank nach ihren eigenen Einstellungen. `None`: aus
/// (`AutoBackupFileCount` -1) oder keine Datenbankdatei.
fn auto_backup_one(store: &dyn Store, name: &str, data_dir: &Path) -> Option<Result<PathBuf, String>> {
    let ops = store.file()?;
    let count = store.get_setting("AutoBackupFileCount").and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(-1);
    if count < 0 {
        return None;
    }
    // Ohne Pfad: Ordner Backup im Datenordner
    let base = store.get_setting("AutoBackupPath").map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).map(PathBuf::from).unwrap_or_else(|| data_dir.join("Backup"));
    let dir = base.join(ops.db_id());
    let run = || -> Result<PathBuf, String> {
        std::fs::create_dir_all(&dir).map_err(|e| io_err(t("Der Sicherungsordner lässt sich nicht anlegen:", "The backup folder cannot be created:"), &dir, e))?;
        let index = dir.join(INDEX_FILE);
        let n = auto_slot(std::fs::read_to_string(&index).ok().and_then(|s| s.trim().parse().ok()), count);
        let target = dir.join(format!("rdpBackup_{n}.zip"));
        write_store_backup(store, name, &target)?;
        std::fs::write(&index, next_auto_index(n, count).to_string()).map_err(|e| io_err(t("Der Index lässt sich nicht schreiben:", "The index cannot be written:"), &index, e))?;
        Ok(target)
    };
    Some(run())
}

/// Automatische Sicherung einer Datenbank, die jetzt zugeht (Beenden, Datei > Schließen,
/// Abmelden einer geparkten), in ihren eigenen Ring. Ergebnis und Fehler stehen in ihrem Logbuch.
pub fn auto_backup_store(store: &dyn Store, name: &str) {
    match auto_backup_one(store, name, &crate::winutil::data_dir()) {
        None => {}
        Some(Ok(target)) => store.log("Info", &format!("{} -> {}", t("Automatische Sicherung", "Automatic backup"), target.display()), LOG_TARGET),
        Some(Err(e)) => store.log("Error", &format!("{}: {e}", t("Automatische Sicherung fehlgeschlagen", "Automatic backup failed")), LOG_TARGET),
    }
}

/// Anzeigename der geparkten Datenbank `db` (Eintrag `i`): aus ihr selbst, sonst aus der Liste.
pub fn parked_name(app: &App, i: usize, db: &dyn Store) -> String {
    db.get_setting(crate::dbreg::NAME_KEY).filter(|n| !n.trim().is_empty()).or_else(|| app.db_reg.list.get(i).map(|e| e.name.clone())).unwrap_or_default()
}

/// Automatische Sicherung beim Beenden: jede offene Datenbank (die aktive und alle geparkten) in
/// ihren eigenen Ring, damit sich Sicherungen verschiedener Datenbanken nie überschreiben.
pub fn auto_backup(app: &App) {
    let mut open: Vec<(&dyn Store, String)> = Vec::new();
    if !app.placeholder {
        open.push((&*app.db, app.db_name()));
    }
    let mut parked: Vec<_> = app.parked.iter().collect();
    parked.sort_by_key(|(i, _)| **i);
    for (i, (db, _, _)) in parked {
        open.push((&**db, parked_name(app, *i, &**db)));
    }
    for (store, name) in open {
        auto_backup_store(store, &name);
    }
}

// ---- Wiederherstellen --------------------------------------------------------------

/// Entpackt `database.rdpdb` aus der Sicherung in den Temp-Ordner, dazu `backup.json`, falls
/// lesbar. Nur diese zwei Namen, nie ein Pfad aus dem Zip.
fn extract(zip: &Path) -> Result<(TempFile, Option<BackupInfo>), String> {
    let file = std::fs::File::open(zip).map_err(|e| io_err(t("Die Sicherung lässt sich nicht lesen:", "The backup cannot be read:"), zip, e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| not_a_backup())?;
    let info = archive.by_name(INFO_ENTRY).ok().and_then(|mut f| {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        serde_json::from_slice::<BackupInfo>(&buf).ok()
    });
    let mut entry = archive.by_name(DB_ENTRY).map_err(|_| not_a_backup())?;
    let copy = temp_file("restore");
    let mut out = std::fs::File::create(&copy.0).map_err(|e| io_err(t("Die Datei lässt sich nicht schreiben:", "The file cannot be written:"), &copy.0, e))?;
    std::io::copy(&mut entry, &mut out).map_err(|e| format!("{}\n\n{e}", t("Die Sicherung lässt sich nicht entpacken.", "The backup cannot be extracted.")))?;
    drop(out);
    Ok((copy, info))
}

/// Die Datenbank aus der Sicherung `zip`, geprüft auf dieselbe Kennung wie die offene.
pub(crate) fn extract_same(app: &App, zip: &Path) -> Result<TempFile, String> {
    let id = app.db.file().ok_or_else(no_db)?.db_id();
    let (copy, _) = extract(zip)?;
    if crate::dbfile::file::peek_db_id(&copy.0).map_err(|_| not_a_backup())? != id {
        return Err(other_db());
    }
    Ok(copy)
}

fn other_db() -> String {
    t("Die Sicherung gehört zu einer anderen Datenbank.", "The backup belongs to a different database.").into()
}

/// Nach einem Fehler beim Ersetzen die Datei `file` wieder öffnen; geht auch das nicht, bleibt
/// keine Datenbank geöffnet (Startbildschirm), die Meldung kommt an `err`.
fn reopen_after_error(app: &mut App, file: &Path, user: &str, kek: crate::dbfile::crypto::SecretKey, err: String) -> String {
    match app.reopen_db(file, user, kek) {
        Ok(()) => err,
        Err(e) => {
            app.close_db();
            format!("{err}\n\n{}\n{e}", t("Die Datenbank ließ sich danach nicht wieder öffnen:", "The database could not be reopened afterwards:"))
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Nur Tests: läuft beim Wiederherstellen nach dem Tausch der Datei, vor dem Öffnen
    static AFTER_SWAP: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// Spielt die Sicherung `zip` in die aktive Datenbank ein. Vorher geprüft: dieselbe `db_id` und
/// mit der aktuellen Anmeldung (Kontoschlüssel `App::kek`) zu öffnen. Dann wird die Datenbank
/// geschlossen, die bisherige Datei bleibt als `<Datei>.before-restore` daneben, die Sicherung
/// ersetzt sie in einem Schritt, und die Datenbank öffnet neu. Scheitert etwas nach dem
/// Schließen, kommt der bisherige Stand zurück und öffnet wieder; lässt er sich nicht
/// zurückkopieren, ist keine Datenbank offen und die Meldung nennt `.before-restore`.
pub fn restore_backup(app: &mut App, zip: &Path) -> Result<(), String> {
    if !app.db_ready() {
        return Err(no_db());
    }
    refuse_server(app)?;
    let ops = app.db.file().ok_or_else(no_db)?;
    let (path, user, db_id) = (ops.path().to_path_buf(), ops.me().username.clone(), ops.db_id());
    let kek = app.kek.clone().ok_or_else(|| t("Die Anmeldung an dieser Datenbank fehlt. Bitte die Datenbank schließen und neu anmelden.", "The sign-in for this database is missing. Please close the database and sign in again.").to_string())?;
    let (copy, _info) = extract(zip)?;
    let id = crate::dbfile::file::peek_db_id(&copy.0).map_err(|_| not_a_backup())?;
    if id != db_id {
        return Err(other_db());
    }
    match crate::dbfile::file::DbFile::open_with_kek(&copy.0, &user, &kek) {
        Ok(f) => drop(f),
        Err(e) => return Err(format!("{}\n\n{e}", t("Die Sicherung lässt sich mit der aktuellen Anmeldung nicht öffnen.", "The backup cannot be opened with the current sign-in."))),
    }
    // Schon vor dem Schließen neben die Datei kopieren: das Ersetzen ist dann nur noch ein
    // Umbenennen auf demselben Laufwerk
    let staged = TempFile(with_suffix(&path, ".restore"));
    std::fs::copy(&copy.0, &staged.0).map_err(|e| io_err(t("Die Datei lässt sich nicht schreiben:", "The file cannot be written:"), &staged.0, e))?;
    drop(copy);
    let before = with_suffix(&path, ".before-restore");
    // Der bisherige Stand erst als `.part` daneben: ein älteres `.before-restore` bleibt heil, bis
    // die Kopie vollständig ist
    let before_part = TempFile(with_suffix(&path, ".before-restore.part"));
    // Ab hier ist die Datenbank zu, jeder Weg endet mit wieder geöffneter Datei
    app.release_db();
    let swapped = std::fs::copy(&path, &before_part.0)
        .and_then(|_| std::fs::rename(&before_part.0, &before))
        .map_err(|e| io_err(t("Der bisherige Stand lässt sich nicht sichern:", "The current state cannot be saved:"), &before, e))
        .and_then(|_| std::fs::rename(&staged.0, &path).map_err(|e| io_err(t("Die Datei lässt sich nicht ersetzen:", "The file cannot be replaced:"), &path, e)));
    if let Err(e) = swapped {
        // Die Datei ist unverändert
        return Err(reopen_after_error(app, &path, &user, kek, e));
    }
    #[cfg(test)]
    AFTER_SWAP.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(&path)
        }
    });
    if let Err(e) = app.reopen_db(&path, &user, kek.clone()) {
        // Der Text richtet sich danach, ob das Zurückkopieren geklappt hat
        return Err(match replace_with_copy(&before, &path) {
            Ok(()) => {
                let e = format!("{}\n{e}", t("Die eingespielte Sicherung lässt sich nicht öffnen, der bisherige Stand ist zurück.", "The restored backup cannot be opened, the previous state is back."));
                reopen_after_error(app, &path, &user, kek, e)
            }
            Err(back) => {
                app.close_db();
                let head = tf(
                    "Die eingespielte Sicherung lässt sich nicht öffnen. Der bisherige Stand liegt in {}.",
                    "The restored backup cannot be opened. The previous state is in {}.",
                    &[&before.display().to_string()],
                );
                format!("{head}\n{e}\n\n{back}")
            }
        });
    }
    Ok(())
}

/// Eine Datenbank auf dem Server lässt sich nicht aus einer Sicherung wiederherstellen: die
/// Sicherung landete an `mutate` vorbei in der Cache-Kopie, und ein älterer Stand löst den
/// Rückspiel-Schutz aus. Alte Fassungen bewahrt der Server selbst auf.
fn server_restore_text() -> &'static str {
    t(
        "Eine Datenbank auf dem Server lässt sich hier nicht wiederherstellen: ein älterer Stand würde als Rückspiel abgelehnt. \
         Der Server bewahrt ältere Fassungen selbst auf, ein Administrator holt daraus Einträge mit Datei > \"Aus früherem Stand zurückholen\".",
        "A database on the server cannot be restored here: an older state would be refused as a rollback. \
         The server keeps older versions itself, an administrator brings back entries from them with File > \"Bring back from earlier state\".",
    )
}

/// Lehnt ab, wenn die offene Datenbank auf dem Server liegt (`server_restore_text`).
fn refuse_server(app: &App) -> Result<(), String> {
    if app.db.remote().is_some() {
        return Err(server_restore_text().into());
    }
    Ok(())
}

/// Was Datei > Wiederherstellen mit einer Sicherung macht, nach ihrer Kennung (`db_id`).
#[derive(Debug, PartialEq)]
pub enum RestoreKind {
    /// Sicherung der offenen Datenbank: sie ersetzen (`restore_backup`)
    Replace,
    /// Gehört zu Eintrag `i` der Liste: nicht doppelt aufnehmen, dort wiederherstellen
    Listed(usize),
    /// Gehört zu keiner Datenbank der Liste: als eigene aufnehmen, mit dem Namen aus `backup.json`
    Import(String),
}

/// Name für die Datenbank einer Sicherung: aus `backup.json`, sonst "Datenbank".
fn backup_db_name(info: Option<BackupInfo>) -> String {
    info.map(|i| i.name.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| t("Datenbank", "Database").to_string())
}

/// Eintrag der Liste mit der Kennung `id`. Zwei Einträge mit derselben Kennung teilten sich
/// lokale Datei, gemerkten Schlüssel und Sicherungsring, deshalb nie doppelt. Die offene und die
/// geparkten Datenbanken zählen mit ihrer Kennung, die übrigen mit der ihrer Datei; lässt die
/// sich nicht lesen, mit der vermerkten (`remembered_id`).
pub fn listed_db(app: &App, id: &str) -> Option<usize> {
    let dir = crate::winutil::data_dir();
    (0..app.db_reg.list.len()).find(|&i| {
        let open = if i == app.db_reg.active && !app.placeholder { app.db.file().map(|f| f.db_id()) } else { app.parked.get(&i).and_then(|(db, _, _)| db.file().map(|f| f.db_id())) };
        let e = &app.db_reg.list[i];
        match open.or_else(|| crate::dbfile::file::peek_db_id(&e.file(&dir)).ok()) {
            Some(file_id) => file_id == id,
            None => e.remembered_id.as_deref() == Some(id),
        }
    })
}

/// Wohin gehört die Sicherung `zip`? (siehe `RestoreKind`)
pub fn restore_kind(app: &App, zip: &Path) -> Result<RestoreKind, String> {
    let (copy, info) = extract(zip)?;
    let id = crate::dbfile::file::peek_db_id(&copy.0).map_err(|_| not_a_backup())?;
    drop(copy);
    if app.db_ready() && app.db.file().is_some_and(|f| f.db_id() == id) {
        return Ok(RestoreKind::Replace);
    }
    Ok(match listed_db(app, &id) {
        Some(i) => RestoreKind::Listed(i),
        None => RestoreKind::Import(backup_db_name(info)),
    })
}

/// Legt die Datenbank der Sicherung als `<dir>\<Name aus backup.json>.rdpdb` an (bei
/// Namensgleichheit mit Zähler), nimmt sie in `reg` auf und speichert die Liste. `activate`: der
/// neue Eintrag wird der aktive (Ersteinrichtung). Lässt sich die Liste nicht speichern, bleiben
/// weder Datei noch Eintrag zurück. Gibt Index und Datei zurück.
fn add_backup_to_list(zip: &Path, reg: &mut crate::dbreg::Registry, dir: &Path, activate: bool) -> Result<(usize, PathBuf), String> {
    let (copy, info) = extract(zip)?;
    crate::dbfile::file::peek_db_id(&copy.0).map_err(|_| not_a_backup())?;
    let name = backup_db_name(info);
    let target = crate::dbreg::new_file_for(&name, dir);
    replace_with_copy(&copy.0, &target)?;
    let before = reg.clone();
    let i = reg.add(&target, &name, "", "", dir);
    if activate {
        reg.active = i;
        reg.closed = false;
    }
    if let Err(e) = reg.save(dir) {
        *reg = before;
        let _ = std::fs::remove_file(&target);
        return Err(format!("{}\n{}\n\n{e}", t("Die Liste der Datenbanken lässt sich nicht schreiben:", "The list of databases cannot be written:"), dir.join(crate::dbreg::FILE).display()));
    }
    Ok((i, target))
}

/// Sicherung einer Datenbank, die nicht in der Liste steht, als eigene Datenbank aufnehmen und
/// zu ihr wechseln (Anmeldebildschirm). Die offene Datenbank bleibt unberührt, bis die Anmeldung
/// gelingt. Gehört die Sicherung zu einer Datenbank der Liste, wird nichts aufgenommen.
pub fn import_backup(app: &mut App, zip: &Path) -> Result<usize, String> {
    if !app.can_open_db() {
        return Err(t("Bitte zuerst die Anmeldung abschließen oder entsperren.", "Please complete the sign-in or unlock first.").into());
    }
    match restore_kind(app, zip)? {
        RestoreKind::Import(_) => {}
        RestoreKind::Replace | RestoreKind::Listed(_) => return Err(t("Die Datenbank der Sicherung steht schon in der Liste.", "The database of the backup is already in the list.").into()),
    }
    let dir = crate::winutil::data_dir();
    let (i, target) = add_backup_to_list(zip, &mut app.db_reg, &dir, false)?;
    app.log("Info", &format!("{} -> {}", t("Sicherung als eigene Datenbank aufgenommen", "Backup added as a separate database"), target.display()), LOG_TARGET);
    app.switch_db(i)?;
    Ok(i)
}

/// Ersteinrichtung mit "Datensicherung einspielen": legt die Datenbank der Sicherung als
/// `<Datenordner>\<Name aus backup.json>.rdpdb` an (bei Namensgleichheit mit Zähler), trägt sie
/// in die Liste ein und macht sie aktiv. Angemeldet wird danach wie sonst über `App::start`.
pub fn restore_first_start(zip: &Path) -> Result<PathBuf, String> {
    let dir = crate::winutil::data_dir();
    let mut reg = crate::dbreg::Registry::load(&dir);
    add_backup_to_list(zip, &mut reg, &dir, true).map(|(_, target)| target)
}

// ---- Menü ----------------------------------------------------------------------------

/// Vorschlag für den Dateinamen: Datei der Datenbank und Zeitpunkt.
fn backup_name(app: &App) -> String {
    let stem = app.db.file().and_then(|f| f.path().file_stem().map(|s| s.to_string_lossy().to_string())).unwrap_or_else(|| "Remoteject".into());
    format!("{stem}_Backup_{}.zip", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"))
}

/// Datei > Backup
pub fn backup_interactive(app: &mut App) {
    let Some(path) = rfd::FileDialog::new().set_file_name(backup_name(app)).add_filter("ZIP", &["zip"]).save_file() else { return };
    match write_backup(app, &path) {
        Ok(()) => {
            app.log("Info", &format!("Backup -> {}", path.display()), LOG_TARGET);
            app.info("Backup", t("Die Sicherung wurde erstellt.", "The backup was created."));
        }
        Err(e) => app.error("Backup", &e),
    }
}

/// Datei > Wiederherstellen, auch ohne offene Datenbank: die Sicherung der offenen ersetzt sie,
/// zu einer anderen Datenbank der Liste geht es nach Rückfrage dorthin, eine fremde lässt sich
/// als eigene Datenbank aufnehmen.
pub fn restore_interactive(app: &mut App) {
    let Some(zip) = rfd::FileDialog::new().add_filter("ZIP", &["zip"]).pick_file() else { return };
    let title = t("Wiederherstellen", "Restore");
    match restore_kind(app, &zip) {
        Err(e) => app.error(title, &e),
        Ok(RestoreKind::Replace) => match refuse_server(app) {
            Ok(()) => ask_replace(app, zip),
            Err(e) => app.error(title, &e),
        },
        // Gehört zu einer Datenbank auf dem Server: dort ginge es auch nicht
        Ok(RestoreKind::Listed(i)) if app.db_reg.list.get(i).is_some_and(|e| e.is_server()) => app.error(title, server_restore_text()),
        Ok(RestoreKind::Listed(i)) => {
            let name = app.db_reg.list.get(i).map(|e| if e.name.trim().is_empty() { crate::dbreg::default_name(Path::new(&e.path)) } else { e.name.clone() }).unwrap_or_default();
            let text = tf(
                "Die Sicherung gehört zur Datenbank \"{}\" aus der Liste. Bitte zu ihr wechseln und dort wiederherstellen.\n\nJetzt wechseln?",
                "The backup belongs to the database \"{}\" from the list. Please switch to it and restore there.\n\nSwitch now?",
                &[&name],
            );
            app.ask(
                title,
                &text,
                Box::new(move |app: &mut App| {
                    if let Err(e) = app.switch_db(i) {
                        app.error(title, &e);
                    }
                }),
            );
        }
        Ok(RestoreKind::Import(name)) => {
            let text = tf(
                "Die Sicherung gehört zu einer anderen Datenbank (\"{}\"). Als eigene Datenbank in die Liste aufnehmen?",
                "The backup belongs to a different database (\"{}\"). Add it to the list as a separate database?",
                &[&name],
            );
            app.ask(
                title,
                &text,
                Box::new(move |app: &mut App| {
                    if let Err(e) = import_backup(app, &zip) {
                        app.error(title, &e);
                    }
                }),
            );
        }
    }
}

/// Rückfrage vor dem Ersetzen der offenen Datenbank durch ihre Sicherung.
fn ask_replace(app: &mut App, zip: PathBuf) {
    let before = app.db.file().map(|f| with_suffix(f.path(), ".before-restore")).and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).unwrap_or_default();
    let text = tf(
        "Die Datenbank \"{}\" wird durch die Sicherung ersetzt. Der bisherige Stand bleibt als \"{}\" daneben liegen. Fortfahren?",
        "The database \"{}\" will be replaced by the backup. The current state stays next to it as \"{}\". Continue?",
        &[&app.db_name(), &before],
    );
    app.ask(
        t("Wiederherstellen", "Restore"),
        &text,
        Box::new(move |app: &mut App| match restore_backup(app, &zip) {
            Ok(()) => {
                app.log("Info", &format!("{} -> {}", t("Wiederhergestellt", "Restored"), zip.display()), LOG_TARGET);
                app.info(t("Wiederherstellen", "Restore"), t("Die Sicherung wurde eingespielt.", "The backup was restored."));
            }
            Err(e) => app.error(t("Wiederherstellen", "Restore"), &e),
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Connection, Protocol, ROOT_FOLDER};

    fn test_dir() -> PathBuf {
        let name = std::thread::current().name().unwrap_or("test").rsplit("::").next().unwrap_or("test").to_string();
        std::env::temp_dir().join(format!("rdpm-backup-{}-{name}", std::process::id()))
    }

    /// Leerer Testordner als Datenordner, darin `test.rdpdb` angemeldet (`testutil::open_app`).
    fn setup() -> (App, std::sync::MutexGuard<'static, ()>, PathBuf) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (crate::testutil::open_app(&dir), g, dir)
    }

    /// Zweite Datenbank mit demselben Konto und Kennwort wie die Testdatenbank, danach aktiv.
    fn second_db(app: &mut App, dir: &Path, file: &str) {
        let req = crate::app::NewDb {
            name: "Zweite".into(),
            path: dir.join(file),
            user: crate::testutil::USER.into(),
            display: "Admin".into(),
            password: crate::testutil::PASSWORD.into(),
            keyfile: None,
            create_keyfile: false,
            overwrite: false,
            remember: false,
        };
        app.create_db(&req).unwrap();
    }

    fn zip_entry(zip: &Path, name: &str) -> Vec<u8> {
        use std::io::Read;
        let mut a = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
        let mut buf = Vec::new();
        a.by_name(name).unwrap().read_to_end(&mut buf).unwrap();
        buf
    }

    fn db_id(app: &App) -> String {
        app.db.file().unwrap().db_id()
    }

    #[test]
    fn auto_index_ring() {
        let n = next_auto_index;
        assert_eq!((n(1, 3), n(2, 3), n(3, 3), n(5, 3)), (2, 3, 1, 1));
        assert_eq!((n(1, 0), n(41, 0)), (2, 42), "0 = unbegrenzt");
        // Nummer aus dem Index: fehlt oder ungültig ab 1, größer als die eingestellte Anzahl
        // (Anzahl verkleinert) wieder ab 1
        assert_eq!((auto_slot(None, 3), auto_slot(Some(0), 3), auto_slot(Some(2), 3)), (1, 1, 2));
        assert_eq!((auto_slot(Some(5), 3), auto_slot(Some(7), 0)), (1, 7));
    }

    /// Verbindung anlegen, sichern, löschen, wiederherstellen: sie ist wieder da, der vorherige
    /// Stand liegt als `.before-restore` daneben. Die Sicherung trägt Kennung und Namen.
    #[test]
    fn backup_roundtrip() {
        let (mut app, _g, dir) = setup();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Gesichert".into();
        let id = c.id.clone();
        app.save_conn(c);
        let zip = dir.join("sicherung.zip");
        write_backup(&app, &zip).unwrap();
        let info: serde_json::Value = serde_json::from_slice(&zip_entry(&zip, "backup.json")).unwrap();
        assert_eq!(info["db_id"].as_str(), Some(db_id(&app).as_str()));
        assert_eq!(info["name"].as_str(), Some("Test"));
        assert!(info["created"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(!zip_entry(&zip, "database.rdpdb").is_empty());

        app.db.delete_connection_hard(&id).unwrap();
        app.reload_all();
        assert!(app.conn(&id).is_none());
        restore_backup(&mut app, &zip).unwrap();
        assert!(app.conn(&id).is_some_and(|c| c.name == "Gesichert"), "Verbindung wieder da");
        assert!(dir.join("test.rdpdb.before-restore").is_file());
        assert!(app.db_ready() && app.kek.is_some() && app.db_reg.list.len() == 1);
        // Neu angemeldet: Schreiben geht weiter
        app.set_cfg("NachRestore", "ja");
        assert_eq!(app.db.get_setting("NachRestore").as_deref(), Some("ja"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Testaufbau für die Fehlerwege nach dem Schließen: Sicherung schreiben, danach eine
    /// Verbindung anlegen (steht nur im bisherigen Stand), `after_swap` macht die eingespielte
    /// Datei kaputt. Gibt Fehlertext und Kennung der Verbindung zurück.
    fn restore_broken(app: &mut App, dir: &Path, after_swap: impl Fn(&Path) + 'static) -> (String, String) {
        let zip = dir.join("sicherung.zip");
        write_backup(app, &zip).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Nur vorher".into();
        let id = c.id.clone();
        app.save_conn(c);
        AFTER_SWAP.with(|h| *h.borrow_mut() = Some(Box::new(after_swap)));
        let e = restore_backup(app, &zip).unwrap_err();
        AFTER_SWAP.with(|h| *h.borrow_mut() = None);
        (e, id)
    }

    /// Die eingespielte Sicherung lässt sich nach dem Tausch nicht öffnen: der bisherige Stand
    /// kommt zurück und ist wieder offen, die Meldung sagt genau das.
    #[test]
    fn restore_unopenable_brings_back_previous() {
        let (mut app, _g, dir) = setup();
        let (e, id) = restore_broken(&mut app, &dir, |p| std::fs::write(p, b"kaputt").unwrap());
        assert!(e.contains("der bisherige Stand ist zurück"), "{e}");
        assert!(app.db_ready() && app.conn(&id).is_some(), "bisheriger Stand offen");
        assert!(dir.join("test.rdpdb.before-restore").is_file());
        assert!(!dir.join("test.rdpdb.before-restore.part").exists());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dazu scheitert das Zurückkopieren: keine Datenbank offen (Startbildschirm), die Meldung
    /// behauptet nicht, der bisherige Stand sei zurück, sondern nennt die Datei, in der er liegt.
    #[test]
    fn restore_unopenable_without_way_back() {
        let (mut app, _g, dir) = setup();
        let (e, _) = restore_broken(&mut app, &dir, |p| {
            std::fs::write(p, b"kaputt").unwrap();
            // Ein Ordner, wo das Zurückkopieren seine Zwischendatei schreibt
            std::fs::create_dir(with_suffix(p, ".restore")).unwrap();
        });
        let before = dir.join("test.rdpdb.before-restore");
        assert!(!e.contains("ist zurück"), "{e}");
        assert!(e.contains("Die eingespielte Sicherung lässt sich nicht öffnen. Der bisherige Stand liegt in"), "{e}");
        assert!(e.contains(&before.display().to_string()), "{e}");
        assert!(app.no_db() && !app.db_ready(), "Startbildschirm");
        assert!(before.is_file());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sicherung von A mit gleichem Konto und Kennwort in B einspielen: A steht in der Liste, also
    /// verweist Wiederherstellen dorthin statt sie doppelt aufzunehmen. Ersetzen lehnt B ab, B
    /// bleibt unverändert.
    #[test]
    fn restore_other_database_refused() {
        let (mut app, _g, dir) = setup();
        second_db(&mut app, &dir, "b.rdpdb");
        app.switch_db(0).unwrap();
        let zip = dir.join("a.zip");
        write_backup(&app, &zip).unwrap();
        assert_eq!(restore_kind(&app, &zip), Ok(RestoreKind::Replace), "eigene Sicherung");
        app.switch_db(1).unwrap();
        let b = dir.join("b.rdpdb");
        let (bytes, mtime) = (std::fs::read(&b).unwrap(), std::fs::metadata(&b).unwrap().modified().unwrap());
        let id_b = db_id(&app);
        assert_eq!(restore_kind(&app, &zip), Ok(RestoreKind::Listed(0)), "A steht in der Liste");
        assert!(import_backup(&mut app, &zip).is_err(), "nicht doppelt aufnehmen");
        assert_eq!(app.db_reg.list.len(), 2);
        assert_eq!(crate::dbreg::Registry::load(&dir).list.len(), 2);
        assert_eq!(restore_backup(&mut app, &zip), Err(t("Die Sicherung gehört zu einer anderen Datenbank.", "The backup belongs to a different database.").to_string()));
        assert_eq!(std::fs::read(&b).unwrap(), bytes, "Inhalt");
        assert_eq!(std::fs::metadata(&b).unwrap().modified().unwrap(), mtime, "Zeitstempel");
        assert!(!dir.join("b.rdpdb.before-restore").exists());
        assert!(app.db_ready() && db_id(&app) == id_b);
        // Ohne lesbare Datei zählt die vermerkte Kennung des Eintrags
        let id_a = crate::dbfile::file::peek_db_id(&dir.join("test.rdpdb")).unwrap();
        let i = app.db_reg.add(&dir.join("fehlt.rdpdb"), "Weg", "", "", &dir);
        app.db_reg.list[i].remembered_id = Some(id_a);
        app.db_reg.list[0].path = "auch-weg.rdpdb".into();
        app.parked.remove(&0);
        assert_eq!(restore_kind(&app, &zip), Ok(RestoreKind::Listed(i)));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sicherung einer Datenbank, die nicht in der Liste steht: Wiederherstellen nimmt sie als
    /// eigene Datenbank auf (Datei im Datenordner nach dem Namen aus `backup.json`) und zeigt ihre
    /// Anmeldung; die offene Datenbank bleibt bis dahin offen und unverändert.
    #[test]
    fn restore_other_database_imports() {
        let (mut app, _g, dir) = setup();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Mitgenommen".into();
        let conn = c.id.clone();
        app.save_conn(c);
        let zip = dir.join("a.zip");
        write_backup(&app, &zip).unwrap();
        let id_a = db_id(&app);
        second_db(&mut app, &dir, "b.rdpdb");
        let id_b = db_id(&app);
        // A aus der Liste nehmen: die Sicherung gehört dann zu keiner Datenbank der Liste
        assert!(app.forget_db(0));
        assert_eq!(app.db_reg.list.len(), 1);
        assert_eq!(restore_kind(&app, &zip), Ok(RestoreKind::Import("Test".into())));
        let i = import_backup(&mut app, &zip).unwrap();
        assert_eq!(i, 1);
        let file = app.db_reg.list[i].file(&dir);
        assert_eq!(file, dir.join("Test (2).rdpdb"), "test.rdpdb liegt noch da");
        assert_eq!(crate::dbfile::file::peek_db_id(&file).unwrap(), id_a);
        assert_eq!(app.db_reg.list[i].name, "Test");
        assert_eq!(crate::dbreg::Registry::load(&dir).list.len(), 2, "gespeichert");
        assert!(app.login.as_ref().is_some_and(|l| l.index == i), "Anmeldung der neuen Datenbank");
        assert!(!app.placeholder && db_id(&app) == id_b, "B bleibt offen");
        app.login.as_mut().unwrap().user = crate::testutil::USER.into();
        crate::testutil::login(&mut app);
        assert_eq!((app.db_reg.active, db_id(&app)), (i, id_a));
        assert!(app.conn(&conn).is_some(), "Inhalt der Sicherung");
        assert!(app.parked.contains_key(&0), "B angemeldet im Hintergrund");
        assert_eq!(restore_kind(&app, &zip), Ok(RestoreKind::Replace), "jetzt die offene");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ohne offene Datenbank (Startbildschirm): eine Sicherung aus der Liste verweist auf ihren
    /// Eintrag, eine fremde wird aufgenommen und lässt sich anmelden.
    #[test]
    fn restore_without_open_db() {
        let (mut app, _g, dir) = setup();
        let zip_a = dir.join("a.zip");
        write_backup(&app, &zip_a).unwrap();
        second_db(&mut app, &dir, "b.rdpdb");
        let zip_b = dir.join("b.zip");
        write_backup(&app, &zip_b).unwrap();
        let id_b = db_id(&app);
        app.switch_db(0).unwrap();
        assert!(app.forget_db(1));
        app.close_db();
        assert!(app.no_db());
        assert_eq!(restore_kind(&app, &zip_a), Ok(RestoreKind::Listed(0)));
        assert_eq!(restore_kind(&app, &zip_b), Ok(RestoreKind::Import("Zweite".into())));
        let i = import_backup(&mut app, &zip_b).unwrap();
        assert_eq!(app.db_reg.list[i].file(&dir), dir.join("Zweite.rdpdb"));
        assert!(app.placeholder && app.login.as_ref().is_some_and(|l| l.index == i));
        app.login.as_mut().unwrap().user = crate::testutil::USER.into();
        crate::testutil::login(&mut app);
        assert_eq!((app.db_reg.active, db_id(&app)), (i, id_b));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Zwei offene Datenbanken: je ein Unterordner nach `db_id` mit eigenem Index und Ring.
    #[test]
    fn auto_backup_ring_per_db() {
        let (mut app, _g, dir) = setup();
        second_db(&mut app, &dir, "b.rdpdb");
        let target = dir.join("Sicherungen");
        let (id_b, id_a) = (db_id(&app), app.parked.get(&0).unwrap().0.file().unwrap().db_id());
        app.set_cfg("AutoBackupFileCount", "2");
        app.set_cfg("AutoBackupPath", &target.display().to_string());
        let parked = &app.parked.get(&0).unwrap().0;
        parked.set_setting("AutoBackupFileCount", "2");
        parked.set_setting("AutoBackupPath", &target.display().to_string());
        for _ in 0..3 {
            auto_backup(&app);
        }
        let mut subs: Vec<String> = std::fs::read_dir(&target).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        subs.sort();
        let mut want = vec![id_a.clone(), id_b.clone()];
        want.sort();
        assert_eq!(subs, want);
        for id in [&id_a, &id_b] {
            let sub = target.join(id);
            let mut files: Vec<String> = std::fs::read_dir(&sub).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
            files.sort();
            assert_eq!(files, ["rdpBackup.index", "rdpBackup_1.zip", "rdpBackup_2.zip"], "{id}");
            assert_eq!(std::fs::read_to_string(sub.join("rdpBackup.index")).unwrap().trim(), "2", "Ring: 1, 2, 1, als nächste 2");
            let info: serde_json::Value = serde_json::from_slice(&zip_entry(&sub.join("rdpBackup_1.zip"), "backup.json")).unwrap();
            assert_eq!(info["db_id"].as_str(), Some(id.as_str()));
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ersteinrichtung mit Sicherung: leerer Datenordner, danach liegt die Datei dort, die Liste
    /// hat genau einen aktiven Eintrag, und der Start zeigt dessen Anmeldung.
    #[test]
    fn first_start_restore_adds_entry() {
        let (mut app, _g, dir) = setup();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Mitgenommen".into();
        let id = c.id.clone();
        app.save_conn(c);
        let zip = dir.join("sicherung.zip");
        write_backup(&app, &zip).unwrap();
        let id_db = db_id(&app);
        drop(app);

        let data = dir.join("Neu");
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &data);
        let file = restore_first_start(&zip).unwrap();
        assert_eq!(file, data.join("Test.rdpdb"));
        assert_eq!(crate::dbfile::file::peek_db_id(&file).unwrap(), id_db);
        let reg = crate::dbreg::Registry::load(&data);
        assert_eq!(reg.list.len(), 1);
        assert!(reg.active == 0 && !reg.closed);
        assert_eq!(reg.list[0].file(&data), file);

        let mut app = App::new(&egui::Context::default(), None);
        let login = app.login.as_mut().expect("Anmeldebildschirm");
        login.user = crate::testutil::USER.into();
        crate::testutil::login(&mut app);
        assert!(app.conn(&id).is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
