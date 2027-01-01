//! Updates aus den Releases im Repo, bei einer Datenbank auf einem Remoteject-Server von dort.
//!
//! Zu jedem Release gehört `update.json` (Version, SHA-256 und Größe der exe und der
//! system.msi, Signatur). Signiert wird beim Bauen des Releases mit dem Herausgeber-Schlüssel,
//! der nur auf dem Build-Rechner liegt (`keys\update-signing.key`); geprüft wird hier gegen den
//! fest eingebauten öffentlichen Schlüssel. Wer die Releases verändern kann, kann deshalb
//! trotzdem keine fremde Programmdatei und kein fremdes Installationsprogramm unterschieben.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::dbfile::crypto;
use crate::dbfile::file::{from_hex, to_hex};

use crate::edition::{RELEASES_AT, UPDATE_DOWNLOADS};
/// Öffentlicher Schlüssel des Herausgebers (Ed25519, hex), nur für Remoteject.
pub use crate::edition::UPDATE_KEY as PUBLIC_KEY_HEX;

/// Version dieser exe.
pub const OWN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Inhalt von `update.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub version: String,
    /// SHA-256 (hex) und Größe der exe
    pub sha256: String,
    pub size: u64,
    /// SHA-256 (hex) und Größe der system.msi
    pub msi_sha256: String,
    pub msi_size: u64,
    pub sig: String,
}

/// Signierte Nachricht. Eigene Kennung, damit kein Manifest eines anderen Programms passt. Sie darf nie anders
/// heißen, sonst nehmen verteilte Fassungen kein Update mehr.
fn message(m: &Manifest) -> String {
    format!("{}|{}|{}|{}|{}|{}", crate::edition::UPDATE_SIGN_ID, m.version, m.sha256, m.size, m.msi_sha256, m.msi_size)
}

fn sha256_hex(data: &[u8]) -> String {
    to_hex(&crypto::sha256_plain(data))
}

/// Signiert Programmdatei und system.msi (beim Bauen des Releases).
pub fn sign(exe: &[u8], msi: &[u8], key: &ed25519_dalek::SigningKey, version: &str) -> Manifest {
    let mut m = Manifest {
        version: version.into(),
        sha256: sha256_hex(exe),
        size: exe.len() as u64,
        msi_sha256: sha256_hex(msi),
        msi_size: msi.len() as u64,
        sig: String::new(),
    };
    m.sig = to_hex(&crypto::sign(key, message(&m).as_bytes()));
    m
}

/// Prüft die Signatur der Versionsangabe.
pub fn verify_manifest(m: &Manifest, public_hex: &str) -> Result<(), String> {
    use crate::i18n::t;
    let pk = from_hex(public_hex).ok_or_else(|| t("Update-Schlüssel ungültig.", "Invalid update key.").to_string())?;
    let sig = from_hex(&m.sig).ok_or_else(|| t("Update-Signatur ungültig.", "Invalid update signature.").to_string())?;
    if crypto::verify(&pk, message(m).as_bytes(), &sig) {
        Ok(())
    } else {
        Err(t("Die Update-Signatur stimmt nicht. Das Update wird nicht installiert.", "The update signature does not match. The update is not installed.").into())
    }
}

/// Prüft die geladene Programmdatei gegen die signierte Versionsangabe: Signatur, Länge, SHA-256.
pub fn verify_exe(m: &Manifest, exe: &[u8], public_hex: &str) -> Result<(), String> {
    verify_manifest(m, public_hex)?;
    if exe.len() as u64 != m.size || !sha256_hex(exe).eq_ignore_ascii_case(&m.sha256) {
        return Err(crate::i18n::t(
            "Die geladene Programmdatei passt nicht zur Signatur. Das Update wird nicht installiert.",
            "The downloaded program file does not match the signature. The update is not installed.",
        )
        .into());
    }
    Ok(())
}

/// Prüft die geladene system.msi gegen die signierte Versionsangabe: Signatur, Länge, SHA-256.
pub fn verify_msi(m: &Manifest, msi: &[u8], public_hex: &str) -> Result<(), String> {
    verify_manifest(m, public_hex)?;
    if msi.len() as u64 != m.msi_size || !sha256_hex(msi).eq_ignore_ascii_case(&m.msi_sha256) {
        return Err(crate::i18n::t(
            "Das geladene Installationsprogramm passt nicht zur Signatur. Das Update wird nicht installiert.",
            "The downloaded installer does not match the signature. The update is not installed.",
        )
        .into());
    }
    Ok(())
}

/// Versionstripel aus `5.0.4` oder `v5.0.4`.
pub fn version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    // nur Ziffern: `parse` nähme auch ein Pluszeichen
    let num = |p: Option<&str>| p.filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).and_then(|p| p.parse::<u32>().ok());
    let mut it = s.split('.');
    let v = (num(it.next())?, num(it.next())?, num(it.next())?);
    if it.next().is_some() {
        return None;
    }
    Some(v)
}

/// Ist `candidate` neuer als `own`? Unlesbare Versionen sind nie neuer.
pub fn is_newer(candidate: &str, own: &str) -> bool {
    matches!((version(candidate), version(own)), (Some(c), Some(o)) if c > o)
}

/// Grenze für Updates aus den Versionen der Server in der Datenbankliste.
#[derive(Debug, Clone, PartialEq)]
pub enum Cap {
    /// Kein Server in der Liste: keine Grenze
    None,
    /// Höchstens diese Version (die kleinste aller Server); `server` ist dessen Basisadresse
    Upto { version: String, server: String },
    /// Ein Server war nicht erreichbar oder lieferte keine lesbare Version: nichts anbieten
    Unknown { server: String, error: String },
}

/// Grenze aus den Antworten der Server (Basisadresse, Version oder Fehler). Rein, ohne Netz.
/// Ein Fehler oder eine unlesbare Version gewinnt vor allem anderen, sonst gilt die kleinste.
pub fn cap_from(servers: &[(String, Result<String, String>)]) -> Cap {
    let mut lowest: Option<((u32, u32, u32), &str, &str)> = None;
    for (server, r) in servers {
        let v = match r {
            Ok(v) => v,
            Err(e) => return Cap::Unknown { server: server.clone(), error: e.clone() },
        };
        let Some(parsed) = version(v) else {
            return Cap::Unknown { server: server.clone(), error: crate::i18n::tf("Version unlesbar: {}", "Unreadable version: {}", &[v]) };
        };
        if lowest.map_or(true, |(l, _, _)| parsed < l) {
            lowest = Some((parsed, v, server));
        }
    }
    match lowest {
        Some((_, v, server)) => Cap::Upto { version: v.trim().trim_start_matches('v').to_string(), server: server.to_string() },
        None => Cap::None,
    }
}

/// Fragt jeden Server der Liste (Einträge mit `url`, je Basisadresse einmal, Fingerabdruck aus
/// `known_hosts`) nach seiner Version. Blockiert, deshalb nur im Hintergrund aufrufen.
pub fn server_cap(reg: &crate::dbreg::Registry) -> Cap {
    use crate::server::client::{server_version, ServerTarget};
    let mut asked: Vec<(String, Result<String, String>)> = Vec::new();
    for e in reg.list.iter().filter(|e| !e.url.is_empty()) {
        // Zuordnung wie beim Öffnen: Basisadresse aus der URL, Pin unter `host_id`
        let (base, pinned) = match ServerTarget::parse(&e.url) {
            Ok(t) => (t.host_id(), reg.known_hosts.get(&t.host_id()).cloned().unwrap_or_default()),
            Err(err) => {
                asked.push((e.url.clone(), Err(err)));
                continue;
            }
        };
        if asked.iter().any(|(b, _)| *b == base) {
            continue;
        }
        let r = server_version(&base, &pinned);
        asked.push((base, r.map_err(String::from)));
    }
    cap_from(&asked)
}

/// Darf `found_version` angeboten werden? Sonst der Text für die manuelle Prüfung.
pub fn allowed(found_version: &str, cap: &Cap) -> Result<(), String> {
    use crate::i18n::tf;
    match cap {
        Cap::None => Ok(()),
        Cap::Upto { version, server } => {
            if is_newer(found_version, version) {
                Err(tf(
                    "Version {} ist verfügbar, der Server {} hat aber erst {}. Erst den Server aktualisieren.",
                    "Version {} is available, but the server {} is only at {}. Update the server first.",
                    &[found_version, server, version],
                ))
            } else {
                Ok(())
            }
        }
        Cap::Unknown { server, error } => Err(tf(
            "Der Server {} ist nicht erreichbar ({}). Updates werden erst angeboten, wenn alle Server der Liste antworten.",
            "The server {} is not reachable ({}). Updates are only offered when all servers in the list respond.",
            &[server, error],
        )),
    }
}

/// `<datei>` + Endung, im selben Ordner.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Erzeugt den Herausgeber-Schlüssel: 32-Byte-Seed hex nach `path`, öffentlicher Schlüssel hex
/// nach `<path>.pub`. Eine vorhandene Schlüsseldatei wird nie überschrieben.
pub fn keygen(path: &Path) -> Result<String, String> {
    if path.exists() {
        return Err(format!("{} gibt es schon, wird nicht überschrieben.", path.display()));
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let key = ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng);
    let seed = Zeroizing::new(to_hex(&key.to_bytes()));
    // create_new: auch wer zwischen Prüfung und Schreiben anlegt, wird nicht überschrieben
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(seed.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    let public = to_hex(&key.verifying_key().to_bytes());
    let pub_file = beside(path, ".pub");
    std::fs::write(&pub_file, &public).map_err(|e| format!("{}: {e}", pub_file.display()))?;
    Ok(public)
}

/// Signiert `exe` und die system.msi `msi` mit dem Schlüssel aus `key` und schreibt `update.json`
/// nach `out`. Bricht ab, wenn der Schlüssel nicht zu `PUBLIC_KEY_HEX` passt.
pub fn sign_file(exe: &Path, msi: &Path, key: &Path, version_text: &str, out: &Path) -> Result<(), String> {
    if version(version_text).is_none() {
        return Err(format!("Version ungültig: {version_text}"));
    }
    let data = std::fs::read(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let msi_data = std::fs::read(msi).map_err(|e| format!("{}: {e}", msi.display()))?;
    let raw = Zeroizing::new(std::fs::read_to_string(key).map_err(|e| format!("{}: {e}", key.display()))?);
    let bytes = Zeroizing::new(from_hex(raw.trim()).unwrap_or_default());
    let seed: [u8; 32] = bytes.as_slice().try_into().map_err(|_| format!("{}: kein Schlüssel (32 Byte hex erwartet).", key.display()))?;
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    if to_hex(&key.verifying_key().to_bytes()) != PUBLIC_KEY_HEX {
        return Err("Der Schlüssel passt nicht zum öffentlichen Schlüssel im Programm (PUBLIC_KEY_HEX).".into());
    }
    let m = sign(&data, &msi_data, &key, version_text);
    // Gegenprobe wie beim Installieren
    verify_exe(&m, &data, PUBLIC_KEY_HEX)?;
    verify_msi(&m, &msi_data, PUBLIC_KEY_HEX)?;
    let json = serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?;
    std::fs::write(out, json).map_err(|e| format!("{}: {e}", out.display()))
}

/// Release-Werkzeuge über die Startargumente (make-release.ps1), Exit-Code 0 oder 1. `None`:
/// kein Werkzeug gefragt. Die exe hat keine Konsole, Fehler stehen deshalb zusätzlich in
/// `<ziel>.error.txt`.
///   --update-keygen <schlüsseldatei>
///   --update-sign <exe> <system.msi> <schlüsseldatei> <version> <update.json>
pub fn cli(args: &[String]) -> Option<i32> {
    let (result, target) = match args.first().map(String::as_str) {
        Some("--update-keygen") => match args {
            [_, path] => (keygen(Path::new(path)).map(|public| println!("{public}")), Some(path)),
            _ => (Err("Aufruf: --update-keygen <schlüsseldatei>".to_string()), None),
        },
        Some("--update-sign") => match args {
            [_, exe, msi, key, v, out] => (sign_file(Path::new(exe), Path::new(msi), Path::new(key), v, Path::new(out)), Some(out)),
            _ => (Err("Aufruf: --update-sign <exe> <system.msi> <schlüsseldatei> <version> <update.json>".to_string()), None),
        },
        _ => return None,
    };
    let error_file = target.map(|t| beside(Path::new(t), ".error.txt"));
    match result {
        Ok(()) => {
            // Fehler eines früheren Laufs gelten nicht mehr
            if let Some(f) = error_file {
                let _ = std::fs::remove_file(f);
            }
            Some(0)
        }
        Err(e) => {
            eprintln!("{e}");
            if let Some(f) = error_file {
                let _ = std::fs::write(f, &e);
            }
            Some(1)
        }
    }
}

/// Repo mit den Releases und der Zugang dazu.
#[derive(Clone, PartialEq, Default)]
pub struct GitAccess {
    /// API-Adresse (`https://host/api/v1/repos/besitzer/repo`)
    pub repo: String,
    /// Inhalt des Kopfs `Authorization`, leer = ohne Anmeldung
    pub auth: String,
}

/// Ohne die Anmeldung, damit sie in keiner Meldung landet
impl std::fmt::Debug for GitAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "GitAccess({})", self.repo)
    }
}

/// Aus der Adresse, wie sie im Browser steht (`https://host/besitzer/repo/releases`, auch ohne `/releases`
/// oder mit einem Tag dahinter), die API-Adresse des Repos.
pub fn api_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !["https", "http"].contains(&scheme.as_str()) || rest.contains(['?', '#', '@', ' ']) {
        return None;
    }
    let mut parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    // Erst hinter Host, Besitzer und Repo: ein Repo darf selbst "releases" heißen
    if let Some(i) = parts.iter().skip(3).position(|p| *p == "releases") {
        parts.truncate(i + 3);
    }
    let [base @ .., owner, repo] = parts.as_slice() else { return None };
    (!base.is_empty()).then(|| format!("{scheme}://{}/api/v1/repos/{owner}/{}", base.join("/"), repo.trim_end_matches(".git")))
}

/// Umgekehrt: die Adresse der Releases im Browser.
pub fn web_url(api: &str) -> String {
    format!("{}/releases", api.trim_end_matches('/').replacen("/api/v1/repos/", "/", 1).replacen("://api.github.com/repos/", "://github.com/", 1))
}

/// Zugang aus den Einstellungen. Leere Adresse: das eingebaute Repo. Der eingebaute Token gehört nur
/// dorthin, an eine andere Adresse geht er nie. `None`: keine brauchbare Adresse.
pub fn access_with(url: &str, user: &str, pass: &str, builtin: Option<(&str, &str)>) -> Option<GitAccess> {
    use base64::Engine;
    let own = builtin.map(|(repo, token)| (repo.trim_end_matches('/'), token));
    let repo = if url.trim().is_empty() { own?.0.to_string() } else { api_url(url)? };
    let auth = match (user.trim(), pass.trim(), own.filter(|(r, _)| r.eq_ignore_ascii_case(&repo))) {
        ("", "", Some((_, token))) if !token.is_empty() => format!("token {token}"),
        (_, "", _) => String::new(),
        ("", token, _) => format!("token {token}"),
        (user, ..) => format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))),
    };
    Some(GitAccess { repo, auth })
}

/// Eingebautes Repo samt Token, leer, wenn das Repo keinen braucht.
pub fn builtin() -> Option<(&'static str, &'static str)> {
    crate::edition::UPDATE_REPO.zip(crate::edition::UPDATE_TOKEN)
}

/// Passwort zum Speichern, an das Windows-Konto gebunden. Leer bleibt leer; `None`: Windows verweigert.
pub fn seal_pass(plain: &str) -> Option<String> {
    use base64::Engine;
    if plain.is_empty() {
        return Some(String::new());
    }
    crate::crypto::dpapi_protect(plain.as_bytes()).map(|b| base64::engine::general_purpose::STANDARD.encode(b))
}

/// Gespeichertes Passwort im Klartext, leer wenn keins da ist oder es zu einem anderen Windows-Konto gehört.
pub fn plain_pass(stored: &str) -> zeroize::Zeroizing<String> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(stored).ok().filter(|b| !b.is_empty());
    let plain = raw.and_then(|b| crate::crypto::dpapi_unprotect(&b)).map(zeroize::Zeroizing::new);
    zeroize::Zeroizing::new(plain.map(|p| String::from_utf8_lossy(&p).into_owned()).unwrap_or_default())
}

/// Zeitlimits für Updates: Release-Angaben und update.json sind klein, die Programmdateien haben einige MB.
pub const LIMITS: crate::server::http::Limits = crate::server::http::Limits {
    connect: std::time::Duration::from_secs(10),
    api: std::time::Duration::from_secs(30),
    file: std::time::Duration::from_secs(120),
};

/// Größte Antwort der API und von update.json.
const MAX_API: u64 = 4 * 1024 * 1024;

/// Größtes Zip, das geladen wird: nie mehr im Speicher als die größte erlaubte exe.
const MAX_ZIP: u64 = MAX_EXE;

/// Neuere Version: geprüfte Versionsangabe und woher die Dateien kommen. Aus dem neuesten Release sind es die
/// Adresse des portablen Zips (auf dem Server des Repos).
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub manifest: Manifest,
    pub zip_url: String,
    /// Vom Remoteject-Server, dann ist die Adresse leer
    pub server: Option<ServerFiles>,
}

/// Name der Datei am Server, derselbe wie dort in `server/src/client.rs`.
pub mod rdpm_client {
    pub const EXE: &str = "Remoteject.exe";
}

type LoadFile = dyn Fn(&str) -> Result<Option<Vec<u8>>, String> + Send + Sync;

/// Holt Dateien vom Remoteject-Server der geöffneten Datenbank (`HttpRemote::client_file`), mit deren Anmeldung.
#[derive(Clone)]
pub struct ServerFiles(std::sync::Arc<LoadFile>);

impl ServerFiles {
    pub fn new(load: impl Fn(&str) -> Result<Option<Vec<u8>>, String> + Send + Sync + 'static) -> Self {
        ServerFiles(std::sync::Arc::new(load))
    }

    fn file(&self, name: &str) -> Result<Vec<u8>, String> {
        use crate::i18n::{t, tf};
        let missing = || t("Datei nicht gefunden.", "file not found.").to_string();
        (self.0)(name).and_then(|b| b.ok_or_else(missing)).map_err(|e| tf("Download fehlgeschlagen: {}", "Download failed: {}", &[&e]))
    }
}

impl std::fmt::Debug for ServerFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("ServerFiles")
    }
}

impl PartialEq for ServerFiles {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Antwort des Remoteject-Servers auf die Frage nach einem Update.
#[derive(Debug, PartialEq)]
pub enum FromServer {
    New(Found),
    /// Nichts Neueres, oder ihm liegen keine Programmdateien bei
    Nothing,
    /// Der Server liefert noch keine Updates aus
    TooOld,
}

/// Fragt den Remoteject-Server nach einer neueren Version als `own`.
pub fn check_server_with(files: &ServerFiles, own: &str, public_hex: &str) -> Result<FromServer, String> {
    #[derive(Deserialize)]
    struct Answer {
        update: Option<Manifest>,
    }
    let Some(raw) = (files.0)("")? else { return Ok(FromServer::TooOld) };
    let a: Answer = serde_json::from_slice(&raw).map_err(|e| crate::i18n::tf("Antwort des Servers unlesbar: {}", "Unreadable server response: {}", &[&e.to_string()]))?;
    let Some(m) = a.update else { return Ok(FromServer::Nothing) };
    verify_manifest(&m, public_hex)?;
    if !is_newer(&m.version, own) {
        return Ok(FromServer::Nothing);
    }
    Ok(FromServer::New(Found { manifest: m, zip_url: String::new(), server: Some(files.clone()) }))
}

fn git_refused() -> String {
    crate::i18n::tf("{} verweigert den Zugang zu den Releases.", "{} refuses access to the releases.", &[RELEASES_AT])
}

/// GET mit dem Zugang (nur auf dem Rechner des Repos, sonst ohne Anmeldung). `None`: 404, also nichts da. `file`: Zeitlimit für das Zip. Gelesen
/// wird höchstens `max` Bytes, eine größere Antwort ist ein Fehler.
fn git_get(url: &str, access: &GitAccess, file: bool, max: u64) -> Result<Option<Vec<u8>>, String> {
    use crate::server::http::{Client, Fail};
    // Leerer Pin: Prüfung über WebPKI und den Zertifikatsspeicher von Windows
    let client = Client::following(LIMITS);
    let auth = [("Authorization", access.auth.as_str())];
    let login = !access.auth.is_empty() && origin(url).is_some() && origin(url) == origin(&access.repo);
    let headers = if login { &auth[..] } else { &[][..] };
    let resp = match client.send_max(file, "GET", url, headers, None, max) {
        Ok(r) => r,
        // Mit Anmeldepflicht leitet Gitea ohne gültigen Token auf die Anmeldeseite (HTML, 200);
        // HTML gilt in der HTTP-Schicht als fremde Antwort
        Err(Fail::Foreign(200..=299)) => return Err(git_refused()),
        // Gitea meldet Fehler als {"message": ...}, nicht wie der Remoteject-Server als
        // {"error": ...}: beides zählt hier nach dem Status
        Err(Fail::Status(404, _) | Fail::Foreign(404)) => return Ok(None),
        Err(Fail::Status(401 | 403, _) | Fail::Foreign(401 | 403)) => return Err(git_refused()),
        // Kein Antworttext: der kann eine ganze HTML-Seite sein
        Err(Fail::Status(code, _) | Fail::Foreign(code)) => return Err(crate::i18n::tf("{} antwortet mit Fehler {}.", "{} answers with error {}.", &[RELEASES_AT, &code.to_string()])),
        Err(Fail::TooLarge(n)) => return Err(crate::i18n::tf("Die Antwort von {} ist größer als {} Bytes.", "The answer from {} is larger than {} bytes.", &[RELEASES_AT, &n.to_string()])),
        Err(Fail::Transport(m)) => return Err(crate::i18n::tf("{} nicht erreichbar: {}", "{} not reachable: {}", &[RELEASES_AT, &m])),
    };
    Ok(Some(resp.body))
}

/// Schema und Host samt Port (`http://host:port`), klein geschrieben. `None`: keine absolute
/// Adresse oder eine mit Benutzerangabe.
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if scheme.is_empty() || authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{authority}").to_ascii_lowercase())
}

/// Sieht im neuesten Release nach. `None`: kein Release, eins ohne `update.json` oder
/// nicht neuer als `own`. Fehler: der Server verweigert den Zugang, ist nicht erreichbar, oder die
/// Angabe im Release ist nicht vom Herausgeber signiert oder passt nicht zum Tag.
pub fn check_git_with(access: &GitAccess, own: &str, public_hex: &str) -> Result<Option<Found>, String> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    let unreadable = |e: serde_json::Error| crate::i18n::tf("Antwort von {} unlesbar: {}", "Unreadable answer from {}: {}", &[RELEASES_AT, &e.to_string()]);
    let Some(raw) = git_get(&format!("{}/releases/latest", access.repo.trim_end_matches('/')), access, false, MAX_API)? else { return Ok(None) };
    let rel: Release = serde_json::from_slice(&raw).map_err(unreadable)?;
    let url = |name: &str| rel.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone());
    // Die Anmeldung geht nur an den Server des Repos, nie an eine Adresse aus dem Release
    let home = origin(&access.repo);
    let same_server = |u: &str| {
        // Ohne lesbaren Server (etwa mit Benutzer in der Adresse) nie, auch wenn UPDATE_DOWNLOADS leer ist
        let from = origin(u);
        if from.is_some() && (from == home || from.as_deref() == UPDATE_DOWNLOADS) {
            Ok(())
        } else {
            Err(crate::i18n::t("Das Release verweist auf einen fremden Server.", "The release points to a foreign server.").to_string())
        }
    };
    let Some(json_url) = url("update.json") else { return Ok(None) };
    same_server(&json_url)?;
    let Some(raw) = git_get(&json_url, access, false, MAX_API)? else { return Ok(None) };
    let m: Manifest = serde_json::from_slice(&raw).map_err(unreadable)?;
    verify_manifest(&m, public_hex)?;
    // Signiert ist die Angabe, nicht der Tag: eine ältere Angabe unter neuem Tag ist ein Fehler.
    // Verglichen als Versionstripel, `--update-sign` übernimmt den Text so, wie er kommt.
    let v = version(&m.version).filter(|v| version(&rel.tag_name) == Some(*v)).ok_or_else(|| {
        crate::i18n::tf("Die Update-Angabe (Version {}) passt nicht zum Release {}.", "The update information (version {}) does not match release {}.", &[&m.version, &rel.tag_name])
    })?;
    if !is_newer(&m.version, own) {
        return Ok(None);
    }
    let lacks = |name: &str| crate::i18n::tf("Im Release {} fehlt {}.", "Release {} lacks {}.", &[&rel.tag_name, name]);
    let zip = format!("Remoteject-{}.{}.{}-windows-x64-portable.zip", v.0, v.1, v.2);
    let zip_url = url(&zip).ok_or_else(|| lacks(&zip))?;
    same_server(&zip_url)?;
    Ok(Some(Found { manifest: m, zip_url, server: None }))
}

/// Hierhin luden Fassungen bis 1.12.3 die system.msi, je Versuch in einen eigenen Unterordner.
pub fn msi_base_dir() -> PathBuf {
    std::env::temp_dir().join("Remoteject-Update")
}

/// Wie lange eine geladene MSI mindestens liegen bleibt.
const DOWNLOAD_KEEP_SECS: u64 = 3600;

/// Jüngste Änderungszeit der Dateien in `dir` (ein Versuch); hat er keine, die des Ordners
/// selbst. `None`: nicht lesbar.
fn newest_change(dir: &Path) -> Option<std::time::SystemTime> {
    let own = std::fs::symlink_metadata(dir).and_then(|m| m.modified()).ok();
    let Ok(list) = std::fs::read_dir(dir) else { return own };
    let mut newest = None;
    for e in list.flatten() {
        let t = e.metadata().and_then(|m| m.modified()).ok()?;
        newest = newest.max(Some(t));
    }
    newest.or(own)
}

/// Von Fassungen bis 1.12.3 geladene MSI unter `base` entfernen (je Versuch ein Unterordner). Was jünger
/// als eine Stunde ist, bleibt liegen: nach dem Start des Installationsprogramms kann das Programm neu
/// starten, während die UAC-Abfrage noch steht und msiexec die Datei noch nicht geöffnet hat. Was
/// noch gesperrt ist (msiexec liest gerade), bleibt ebenfalls liegen.
pub fn cleanup_downloads(base: &Path) {
    let Ok(list) = std::fs::read_dir(base) else { return };
    let now = std::time::SystemTime::now();
    for e in list.flatten() {
        let path = e.path();
        // Zeit in der Zukunft (Uhr zurückgestellt) oder unlesbar: lieber liegen lassen
        let old = newest_change(&path).and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age.as_secs() >= DOWNLOAD_KEEP_SECS);
        if old {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// Wartet höchstens `timeout`, bis der Prozess `pid` beendet ist. `true`: beendet oder gar
/// nicht (mehr) vorhanden; `false`: läuft nach dem Zeitlimit noch.
pub fn wait_for_exit(pid: u32, timeout: std::time::Duration) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true;
        }
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        let r = WaitForSingleObject(h, ms);
        CloseHandle(h);
        r != WAIT_TIMEOUT
    }
    #[cfg(not(windows))]
    {
        let t0 = std::time::Instant::now();
        while crate::winutil::process_alive(pid) {
            if t0.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        true
    }
}

/// Lädt die exe vom Remoteject-Server oder das portable Zip, prüft die exe darin gegen die signierte Angabe und tauscht sie aus.
/// Bei jedem Fehler bleibt `exe_path` unverändert.
pub fn install_with(found: &Found, access: &GitAccess, exe_path: &Path, public_hex: &str) -> Result<(), String> {
    install_capped(found, access, exe_path, public_hex, MAX_ZIP)
}

/// `install_with` mit wählbarer Grenze für das Zip (Tests).
fn install_capped(found: &Found, access: &GitAccess, exe_path: &Path, public_hex: &str, max: u64) -> Result<(), String> {
    let data = match &found.server {
        Some(files) => files.file(rdpm_client::EXE)?,
        None => {
            let zip = git_get(&found.zip_url, access, true, max)
                .map_err(|e| crate::i18n::tf("Download fehlgeschlagen: {}", "Download failed: {}", &[&e]))?
                .ok_or_else(|| crate::i18n::t("Download fehlgeschlagen: Datei nicht gefunden.", "Download failed: file not found.").to_string())?;
            unzip_exe(&zip)?
        }
    };
    verify_exe(&found.manifest, &data, public_hex)?;
    replace_exe(exe_path, &data)
}

/// Pfad der exe im portablen Zip (make-release.ps1 packt den Ordner `Remoteject`).
const EXE_IN_ZIP: &str = "Remoteject/Remoteject.exe";

/// Größte exe, die aus einem Zip ausgepackt wird (die echte hat gut 20 MB).
const MAX_EXE: u64 = 256 * 1024 * 1024;

/// Holt `Remoteject/Remoteject.exe` aus dem Zip. Geprüft wird sie danach gegen die signierte
/// Angabe; die Größe im Zip wird vorher begrenzt, damit ein lügender Eintrag keinen Speicher bekommt.
fn unzip_exe(zip: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let bad = || crate::i18n::t("Das geladene Zip ist beschädigt.", "The downloaded zip is damaged.").to_string();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|_| bad())?;
    // Compress-Archive aus Windows PowerShell schreibt Backslashes
    let Some(index) = (0..archive.len()).find(|&i| archive.name_for_index(i).is_some_and(|n| n.is_ok_and(|n| n.replace('\\', "/").eq_ignore_ascii_case(EXE_IN_ZIP)))) else {
        return Err(crate::i18n::tf("Im Zip fehlt {}.", "The zip lacks {}.", &[EXE_IN_ZIP]));
    };
    let mut entry = archive.by_index(index).map_err(|_| bad())?;
    let size = entry.size();
    if size > MAX_EXE {
        return Err(bad());
    }
    let mut out = Vec::with_capacity(size as usize);
    entry.by_ref().take(size + 1).read_to_end(&mut out).map_err(|_| bad())?;
    if out.len() as u64 != size {
        return Err(bad());
    }
    Ok(out)
}

/// System-MSI (für alle Benutzer): `edition::MANAGED_MARKER` liegt neben der exe. Dann
/// tauscht Remoteject nichts aus, Updates kommen über die Softwareverteilung.
pub fn managed(exe_dir: &Path) -> bool {
    exe_dir.join(crate::edition::MANAGED_MARKER).is_file()
}

/// Wohin die laufende exe beim Update weicht: `.old`, wenn die frei ist oder sich entfernen
/// lässt. Sonst läuft noch ein Prozess aus ihr (etwa der vor dem letzten Update gestartete),
/// dann ein eigener Name `.old-<Unix-Sekunden>`, bei Gleichstand mit angehängter Zahl.
fn aside_name(exe: &Path) -> PathBuf {
    let old = beside(exe, ".old");
    let _ = std::fs::remove_file(&old);
    if std::fs::symlink_metadata(&old).is_err() {
        return old;
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut name = beside(exe, &format!(".old-{secs}"));
    let mut n = 1;
    while std::fs::symlink_metadata(&name).is_ok() {
        name = beside(exe, &format!(".old-{secs}-{n}"));
        n += 1;
    }
    name
}

/// Ersetzt die exe: `.new` schreiben, laufende exe beiseite, `.new` an ihren Platz. Scheitert
/// ein Schritt, wird zurückgerollt und keine `.new` bleibt liegen.
pub fn replace_exe(exe: &Path, data: &[u8]) -> Result<(), String> {
    swap_exe_with(exe, data, &|from, to| std::fs::rename(from, to))
}

/// `replace_exe` mit austauschbarem Umbenennen (Tests lassen einen Schritt scheitern).
fn swap_exe_with(exe: &Path, data: &[u8], rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>) -> Result<(), String> {
    use crate::i18n::tf;
    let new = beside(exe, ".new");
    // Erst auf die Platte, dann umbenennen: sonst kann nach einem Stromausfall der neue Name mit
    // unvollständigem Inhalt dastehen
    let written = std::fs::File::create(&new).and_then(|mut f| {
        use std::io::Write;
        f.write_all(data)?;
        f.sync_all()
    });
    if let Err(e) = written {
        // halb geschriebene Datei nicht liegen lassen
        let _ = std::fs::remove_file(&new);
        return Err(tf(
            "Das Update kann nicht neben die Programmdatei geschrieben werden ({}). Ist der Ordner {} schreibgeschützt?",
            "The update cannot be written next to the program file ({}). Is the folder {} write-protected?",
            &[&e.to_string(), &exe.parent().unwrap_or(exe).display().to_string()],
        ));
    }
    let old = aside_name(exe);
    if let Err(e) = rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(tf("Die Programmdatei kann nicht ersetzt werden: {}", "The program file cannot be replaced: {}", &[&e.to_string()]));
    }
    if let Err(e) = rename(&new, exe) {
        // Scheitert auch das Zurückholen, die alte exe als letzter Versuch an ihren Platz
        // kopieren (eine laufende exe lässt sich lesen), damit überhaupt eine dasteht
        let back = rename(&old, exe).or_else(|_| std::fs::copy(&old, exe).map(|_| ()));
        let _ = std::fs::remove_file(&new);
        return Err(match back {
            Ok(()) => tf("Die Programmdatei kann nicht ersetzt werden: {}", "The program file cannot be replaced: {}", &[&e.to_string()]),
            Err(_) => tf(
                "Die Programmdatei kann nicht ersetzt werden: {}. Die bisherige liegt jetzt unter {}.",
                "The program file cannot be replaced: {}. The previous one is now at {}.",
                &[&e.to_string(), &old.display().to_string()],
            ),
        });
    }
    Ok(())
}

/// Ist `name` ein Rest eines früheren Updates zu `exe_name` (`.old` oder `.old-…`)?
fn is_leftover(exe_name: &str, name: &str) -> bool {
    let (exe_name, name) = (exe_name.to_lowercase(), name.to_lowercase());
    name.strip_prefix(&exe_name).is_some_and(|rest| rest == ".old" || rest.starts_with(".old-"))
}

/// Beim Start: Reste früherer Updates (`.new`, `.old`, `.old-…`) entfernen. Was noch in Gebrauch
/// ist, bleibt bis zum nächsten Start liegen.
pub fn cleanup(exe: &Path) {
    let _ = std::fs::remove_file(beside(exe, ".new"));
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(list) = std::fs::read_dir(dir) else {
        return;
    };
    for e in list.flatten() {
        if e.file_name().to_str().is_some_and(|n| is_leftover(exe_name, n)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn throwaway_key() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng)
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rdpm-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn signed_manifest_roundtrip() {
        let key = throwaway_key();
        let public = to_hex(&key.verifying_key().to_bytes());
        let exe = b"MZ das ist die neue exe".to_vec();
        let msi = b"MSI das ist die neue system.msi, etwas laenger".to_vec();
        let m = sign(&exe, &msi, &key, "5.1.1");
        assert_eq!(m.version, "5.1.1");
        assert_eq!(m.size, exe.len() as u64);
        assert_eq!(m.sha256.len(), 64);
        assert_eq!(m.msi_size, msi.len() as u64);
        assert_eq!(m.msi_sha256, sha256_hex(&msi));
        assert_eq!(message(&m), format!("{}|5.1.1|{}|{}|{}|{}", crate::edition::UPDATE_SIGN_ID, m.sha256, m.size, m.msi_sha256, m.msi_size));
        verify_manifest(&m, &public).unwrap();
        verify_exe(&m, &exe, &public).unwrap();
        verify_msi(&m, &msi, &public).unwrap();
        // Feldnamen in update.json
        let json: serde_json::Value = serde_json::to_value(&m).unwrap();
        for k in ["version", "sha256", "size", "msi_sha256", "msi_size", "sig"] {
            assert!(json.get(k).is_some(), "{k}");
        }
        // exe und MSI sind nicht austauschbar
        assert!(verify_msi(&m, &exe, &public).is_err(), "exe als MSI");
        assert!(verify_exe(&m, &msi, &public).is_err(), "MSI als exe");

        assert!(verify_msi(&m, b"MSI eine andere", &public).is_err(), "andere MSI");
        let mut longer_msi = msi.clone();
        longer_msi.push(0);
        assert!(verify_msi(&m, &longer_msi, &public).is_err(), "längere MSI");
        let mut ms = m.clone();
        ms.msi_size += 1;
        assert!(verify_msi(&ms, &msi, &public).is_err(), "geänderte MSI-Größe");
        assert!(verify_exe(&ms, &exe, &public).is_err(), "geänderte MSI-Größe bricht auch die exe");
        let mut mh = m.clone();
        mh.msi_sha256 = to_hex(&[0u8; 32]);
        assert!(verify_msi(&mh, &msi, &public).is_err(), "geänderter MSI-Hash");
        assert!(verify_msi(&m, &msi, &to_hex(&throwaway_key().verifying_key().to_bytes())).is_err(), "MSI, fremder Schlüssel");

        assert!(verify_exe(&m, b"MZ eine andere exe", &public).is_err(), "andere exe");
        let mut longer = exe.clone();
        longer.push(0);
        assert!(verify_exe(&m, &longer, &public).is_err(), "längere exe");
        let mut v = m.clone();
        v.version = "5.2.1".into();
        assert!(verify_exe(&v, &exe, &public).is_err(), "geänderte Version");
        let mut s = m.clone();
        s.size += 1;
        assert!(verify_exe(&s, &exe, &public).is_err(), "geänderte Größe");
        let mut h = m.clone();
        h.sha256 = to_hex(&[0u8; 32]);
        assert!(verify_exe(&h, &exe, &public).is_err(), "geänderter Hash");
        let other = to_hex(&throwaway_key().verifying_key().to_bytes());
        assert!(verify_exe(&m, &exe, &other).is_err(), "fremder Schlüssel");
        assert!(verify_exe(&m, &exe, "murks").is_err(), "kaputter Schlüssel");
        let mut g = m.clone();
        g.sig = "murks".into();
        assert!(verify_exe(&g, &exe, &public).is_err(), "kaputte Signatur");
    }

    #[test]
    fn versions_compare() {
        assert_eq!(version("v5.0.4"), Some((5, 0, 4)));
        assert_eq!(version("5.0.4"), Some((5, 0, 4)));
        assert_eq!(version("5.0"), None);
        assert_eq!(version("5.0.4.1"), None);
        assert_eq!(version("murks"), None);
        assert_eq!(version(""), None);
        assert!(is_newer("5.1.1", "5.0.4"));
        assert!(!is_newer("5.0.4", "5.0.4"));
        assert!(!is_newer("5.0.3", "5.0.4"));
        assert!(is_newer("5.0.10", "5.0.9"));
        assert!(is_newer("v5.0.5", "5.0.4"));
        assert!(!is_newer("murks", "5.0.4"));
        assert!(!is_newer("5.0.5", "murks"));
        assert!(version(OWN_VERSION).is_some(), "eigene Version lesbar");
    }

    #[test]
    fn keygen_refuses_to_overwrite() {
        let dir = test_dir("keygen");
        let path = dir.join("keys").join("update-signing.key");
        let public = keygen(&path).unwrap();
        assert_eq!(public.len(), 64);
        assert!(public.chars().all(|c| c.is_ascii_hexdigit()));
        let pub_file = dir.join("keys").join("update-signing.key.pub");
        assert_eq!(std::fs::read_to_string(&pub_file).unwrap().trim(), public);
        let before = std::fs::read(&path).unwrap();
        // Seed hex, und der öffentliche Schlüssel gehört dazu
        let seed: [u8; 32] = from_hex(String::from_utf8(before.clone()).unwrap().trim()).unwrap().try_into().unwrap();
        assert_eq!(to_hex(&ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes()), public);

        assert!(keygen(&path).is_err(), "zweiter Aufruf");
        assert_eq!(std::fs::read(&path).unwrap(), before, "Datei unverändert");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ein Schlüssel, der nicht zu `PUBLIC_KEY_HEX` passt, signiert nichts; über die
    /// Startargumente landet der Fehler zusätzlich neben dem Ziel (die exe hat keine Konsole).
    #[test]
    fn sign_file_refuses_foreign_key() {
        let dir = test_dir("signfile");
        let exe = dir.join("Remoteject.exe");
        std::fs::write(&exe, b"MZ exe").unwrap();
        let msi = dir.join("Remoteject-5.0.4-windows-x64-system.msi");
        std::fs::write(&msi, b"MSI").unwrap();
        let key = dir.join("fremd.key");
        std::fs::write(&key, to_hex(&throwaway_key().to_bytes())).unwrap();
        let out = dir.join("update.json");
        let err = sign_file(&exe, &msi, &key, "5.0.4", &out).unwrap_err();
        assert!(err.contains("passt nicht"), "{err}");
        assert!(!out.exists());
        // Fehlende MSI: Fehler mit ihrem Pfad
        let err = sign_file(&exe, &dir.join("fehlt.msi"), &key, "5.0.4", &out).unwrap_err();
        assert!(err.contains("fehlt.msi"), "{err}");
        assert!(!out.exists());

        let s = |p: &Path| p.to_string_lossy().into_owned();
        let args: Vec<String> = vec!["--update-sign".into(), s(&exe), s(&msi), s(&key), "5.0.4".into(), s(&out)];
        assert_eq!(cli(&args), Some(1));
        assert!(!out.exists());
        let msg = std::fs::read_to_string(dir.join("update.json.error.txt")).unwrap();
        assert!(msg.contains("passt nicht"), "{msg}");
        // Aufruf in alter Form (ohne MSI): Fehler, nichts geschrieben
        let old: Vec<String> = vec!["--update-sign".into(), s(&exe), s(&key), "5.0.4".into(), s(&out)];
        assert_eq!(cli(&old), Some(1));
        assert!(!out.exists());

        assert_eq!(cli(&["--screenshot".to_string(), "x.png".to_string()]), None, "andere Argumente");
        assert_eq!(cli(&[]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::testgitea::{msi_name, test_zip, zip_name, FakeGitea, TOKEN};

    fn public_of(key: &ed25519_dalek::SigningKey) -> String {
        to_hex(&key.verifying_key().to_bytes())
    }

    /// Adresse, wie sie im Browser steht, und zurück.
    #[test]
    fn release_address_from_the_browser() {
        let api = "https://git.example.com/api/v1/repos/team/tool";
        for url in ["https://git.example.com/team/tool", " https://git.example.com/team/tool/ ", "HTTPS://git.example.com/team/tool/releases", "https://git.example.com/team/tool/releases/tag/v1.2.3", "https://git.example.com/team/tool.git"] {
            assert_eq!(api_url(url).as_deref(), Some(api), "{url}");
        }
        assert_eq!(api_url("http://host:3000/gitea/team/tool/releases").as_deref(), Some("http://host:3000/gitea/api/v1/repos/team/tool"), "Gitea unter einem Pfad");
        assert_eq!(api_url("https://git.example.com/team/releases").as_deref(), Some("https://git.example.com/api/v1/repos/team/releases"), "Repo heißt so");
        for url in ["", "git.example.com/team/tool", "ftp://git.example.com/team/tool", "https://git.example.com/team", "https://name:pw@git.example.com/team/tool", "https://git.example.com/team/tool?x=1"] {
            assert_eq!(api_url(url), None, "{url}");
        }
        assert_eq!(web_url(api), "https://git.example.com/team/tool/releases");
        assert_eq!(api_url(&web_url(api)).as_deref(), Some(api));
    }

    /// Der eingebaute Token geht nur an das eingebaute Repo, eigene Zugangsdaten gehen vor.
    #[test]
    fn builtin_token_stays_with_its_repo() {
        let built = Some(("https://git.example.com/api/v1/repos/team/tool", "GEHEIM"));
        let auth = |url: &str, user: &str, pass: &str| access_with(url, user, pass, built).unwrap().auth;
        assert_eq!(auth("", "", ""), "token GEHEIM");
        assert_eq!(auth("https://git.example.com/team/tool/releases", "", ""), "token GEHEIM");
        for other in ["https://git.example.com/team/anderes", "https://boese.example.com/team/tool", "http://git.example.com/team/tool"] {
            assert_eq!(auth(other, "", ""), "", "{other}");
            assert_eq!(auth(other, "name", ""), "", "{other}");
        }
        assert_eq!(auth("", "", "eigener"), "token eigener");
        assert_eq!(auth("", "name", "pw"), "Basic bmFtZTpwdw==");
        assert_eq!(access_with("", "", "", None), None, "nichts eingebaut");
        assert_eq!(access_with("murks", "", "", built), None);
        assert!(!format!("{:?}", access_with("", "", "", built)).contains("GEHEIM"));
    }

    #[test]
    fn stored_password_roundtrip() {
        assert_eq!(seal_pass("").as_deref(), Some(""));
        let stored = seal_pass("pässwort").unwrap();
        assert!(!stored.contains("wort"));
        assert_eq!(*plain_pass(&stored), "pässwort");
        for bad in ["", "murks", "AAAA"] {
            assert_eq!(*plain_pass(bad), "", "{bad}");
        }
    }

    /// Älter als das Release: Angebot samt Adresse des portablen Zips.
    #[test]
    fn git_offers_newer_release() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let m = g.publish(&key, "5.1.1", b"MZ Fassung 5.1.1");
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().expect("Angebot");
        assert_eq!(found.manifest, m);
        assert_eq!(found.zip_url, g.url("v5.1.1", &zip_name("5.1.1")));
        // Repo-Adresse mit Schrägstrich am Ende geht auch
        assert!(check_git_with(&GitAccess { repo: format!("{}/", g.api()), ..g.access(TOKEN) }, "5.0.4", &public_of(&key)).unwrap().is_some());
        // Fremder Schlüssel: abgelehnt
        assert!(check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&throwaway_key())).is_err());
    }

    #[test]
    fn git_same_version_is_none() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        g.publish(&key, "5.1.1", b"MZ");
        assert!(check_git_with(&g.access(TOKEN), "5.1.1", &public_of(&key)).unwrap().is_none());
        assert!(check_git_with(&g.access(TOKEN), "v5.1.1", &public_of(&key)).unwrap().is_none());
        assert!(check_git_with(&g.access(TOKEN), "5.2.1", &public_of(&key)).unwrap().is_none(), "eigene neuer");
    }

    /// Falscher Token: Gitea mit Anmeldepflicht leitet auf die Anmeldeseite (HTML mit 200), ein
    /// abgelaufener Token bekommt 401. Beides ist ein Fehler und kein "aktuell".
    #[test]
    fn login_page_is_refused() {
        // Die Sprache gilt für den ganzen Prozess, umgestellt wird sie nur unter dieser Sperre
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let key = throwaway_key();
        let g = FakeGitea::start();
        g.publish(&key, "5.1.1", b"MZ");
        for token in ["falsch", "abgelaufen"] {
            let e = check_git_with(&g.access(token), "5.0.4", &public_of(&key)).unwrap_err();
            assert!(e.contains("verweigert"), "{token}: {e}");
        }
    }

    /// Ein signiertes update.json einer anderen Version unter einem neueren Tag wird abgelehnt.
    /// Verglichen wird über `version()`, nicht als Text.
    #[test]
    fn git_manifest_must_match_tag() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let old = sign(b"MZ", b"MSI", &key, "5.0.9");
        g.release("v5.1.1", &["update.json", &zip_name("5.1.1"), &msi_name("5.1.1")]);
        g.set("/dl/v5.1.1/update.json", serde_json::to_vec(&old).unwrap());
        assert!(check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).is_err());

        // Gleiche Version, nur anders geschrieben: passt
        let m = sign(b"MZ", b"MSI", &key, "v5.1.1");
        g.release("5.1.1", &["update.json", &zip_name("5.1.1"), &msi_name("5.1.1")]);
        g.set("/dl/5.1.1/update.json", serde_json::to_vec(&m).unwrap());
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().expect("Angebot");
        assert_eq!(found.zip_url, g.url("5.1.1", &zip_name("5.1.1")));

        // Unlesbare Version im Manifest: Fehler, auch wenn sie dem Tag gleicht
        let murks = sign(b"MZ", b"MSI", &key, "murks");
        g.release("murks", &["update.json"]);
        g.set("/dl/murks/update.json", serde_json::to_vec(&murks).unwrap());
        assert!(check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).is_err());
    }

    /// Release ohne update.json (vor dem Updater gebaut): kein Angebot, kein Fehler.
    #[test]
    fn git_release_without_update_json_is_none() {
        let g = FakeGitea::start();
        g.release("v5.1.1", &[&zip_name("5.1.1")]);
        assert!(check_git_with(&g.access(TOKEN), "5.0.4", PUBLIC_KEY_HEX).unwrap().is_none());
    }

    /// Noch gar kein Release: Gitea antwortet 404.
    #[test]
    fn git_no_release_is_none() {
        let g = FakeGitea::start();
        assert!(check_git_with(&g.access(TOKEN), "5.0.4", PUBLIC_KEY_HEX).unwrap().is_none());
    }

    /// Release mit update.json, aber ohne portables Zip: Fehler mit dem fehlenden Namen.
    #[test]
    fn git_release_without_zip_is_error() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let m = sign(b"MZ", b"MSI", &key, "5.1.1");
        g.release("v5.1.1", &["update.json", &msi_name("5.1.1")]);
        g.set("/dl/v5.1.1/update.json", serde_json::to_vec(&m).unwrap());
        let e = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap_err();
        assert!(e.contains(&zip_name("5.1.1")), "{e}");
    }

    /// Setzt die prozessweite Sprache beim Verwerfen auf Deutsch zurück, auch nach einem Fehlschlag.
    struct German;

    impl Drop for German {
        fn drop(&mut self) {
            crate::i18n::set_lang(crate::i18n::Lang::De);
        }
    }

    /// Die Prüfmeldungen landen in der Oberfläche, also gibt es sie auch englisch.
    #[test]
    fn verify_texts_in_both_languages() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let _german = German;
        let key = throwaway_key();
        let m = sign(b"MZ", b"MSI", &key, "5.1.1");
        let mut bad_sig = m.clone();
        bad_sig.sig = "murks".into();
        let other = public_of(&throwaway_key());
        let errors = || {
            [
                verify_manifest(&m, "murks").unwrap_err(),
                verify_manifest(&bad_sig, &public_of(&key)).unwrap_err(),
                verify_manifest(&m, &other).unwrap_err(),
                verify_exe(&m, b"MZ andere", &public_of(&key)).unwrap_err(),
                verify_msi(&m, b"MSI andere", &public_of(&key)).unwrap_err(),
            ]
        };
        let de = errors();
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let en = errors();
        for (d, e) in de.iter().zip(&en) {
            assert_ne!(d, e);
            assert!(e.is_ascii(), "{e}");
        }
    }

    /// Das Zip wird höchstens bis zur Grenze gelesen: weder eine behauptete noch eine
    /// tatsächlich größere Antwort kommt in den Speicher.
    #[test]
    fn download_stops_at_limit() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let exe = b"MZ Fassung 5.1.1".to_vec();
        g.publish(&key, "5.1.1", &exe);
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().unwrap();
        let zip_path = format!("/dl/v5.1.1/{}", zip_name("5.1.1"));
        let good = test_zip(&[("Remoteject/Remoteject.exe", &exe)]);
        assert!(good.len() < 1024);
        let dir = test_dir("limit");
        let target = dir.join("Remoteject.exe");
        std::fs::write(&target, b"MZ alt").unwrap();

        // Größer als die Grenze
        g.set(&zip_path, vec![0u8; 64 * 1024]);
        let e = install_capped(&found, &g.access(TOKEN), &target, &public_of(&key), 1024).unwrap_err();
        assert!(e.contains("1024"), "{e}");
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        // Nur behauptet (10 GB): abgelehnt, bevor gelesen wird
        g.set(&zip_path, good.clone());
        g.announce(&zip_path, 10 * 1024 * 1024 * 1024);
        let e = install_capped(&found, &g.access(TOKEN), &target, &public_of(&key), 1024).unwrap_err();
        assert!(e.contains("1024"), "{e}");
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        assert!(!beside(&target, ".new").exists());
        // Gegenprobe: innerhalb der Grenze geht es
        g.announce(&zip_path, good.len() as u64);
        install_capped(&found, &g.access(TOKEN), &target, &public_of(&key), 1024).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), exe);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Der Token geht nur an den Server des Repos: verweist das Release auf einen anderen Host,
    /// Port oder ein anderes Schema, wird dort nichts angefragt.
    #[test]
    fn foreign_asset_url_is_refused() {
        // Die Sprache gilt für den ganzen Prozess, umgestellt wird sie nur unter dieser Sperre
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let key = throwaway_key();
        let g = FakeGitea::start();
        let foreign = FakeGitea::start();
        let m = g.publish(&key, "5.1.1", b"MZ");
        foreign.publish(&key, "5.1.1", b"MZ");
        let zip = zip_name("5.1.1");
        let json_url = g.url("v5.1.1", "update.json");
        let zip_url = g.url("v5.1.1", &zip);
        let https = |u: &str| u.replacen("http://", "https://", 1);
        let cases = [
            ("update.json fremd", foreign.url("v5.1.1", "update.json"), zip_url.clone()),
            ("Zip fremd", json_url.clone(), foreign.url("v5.1.1", &zip)),
            ("Zip anderer Port", json_url.clone(), zip_url.replacen("127.0.0.1:", "127.0.0.1:1", 1)),
            ("anderes Schema", https(&json_url), zip_url.clone()),
            ("anderer Host", json_url.replacen("127.0.0.1", "127.0.0.2", 1), zip_url.clone()),
            ("Benutzer in der Adresse", json_url.replacen("http://", "http://x@", 1), zip_url.clone()),
        ];
        for (what, j, z) in cases {
            g.release_urls("v5.1.1", &[("update.json", j), (zip.as_str(), z)]);
            let e = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap_err();
            assert!(e.contains("fremden Server"), "{what}: {e}");
        }
        assert!(foreign.requests().is_empty(), "{:?}", foreign.requests());

        // Gleicher Server, nur anders geschrieben: geht
        g.release_urls("v5.1.1", &[("update.json", json_url.replacen("http://", "HTTP://", 1)), (zip.as_str(), zip_url.clone())]);
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().unwrap();
        assert_eq!(found.manifest, m);
    }

    #[test]
    fn install_swaps_exe() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let exe = b"MZ Fassung 5.1.1".to_vec();
        g.publish(&key, "5.1.1", &exe);
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().unwrap();
        let dir = test_dir("install");
        let target = dir.join("Remoteject.exe");
        std::fs::write(&target, b"MZ alt").unwrap();
        install_with(&found, &g.access(TOKEN), &target, &public_of(&key)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), exe);
        assert_eq!(std::fs::read(beside(&target, ".old")).unwrap(), b"MZ alt");
        assert!(!beside(&target, ".new").exists());
        cleanup(&target);
        assert!(!beside(&target, ".old").exists());
        assert_eq!(std::fs::read(&target).unwrap(), exe);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Großbuchstaben im SHA-256 des Manifests: dieselbe Datei, wird angenommen.
    #[test]
    fn sha256_compares_case_insensitive() {
        let key = throwaway_key();
        let exe = b"MZ exe".to_vec();
        let msi = b"MSI".to_vec();
        let mut m = sign(&exe, &msi, &key, "5.1.1");
        m.sha256 = m.sha256.to_uppercase();
        m.msi_sha256 = m.msi_sha256.to_uppercase();
        m.sig = to_hex(&crypto::sign(&key, message(&m).as_bytes()));
        verify_exe(&m, &exe, &public_of(&key)).unwrap();
        verify_msi(&m, &msi, &public_of(&key)).unwrap();
    }

    /// Falsche exe, Zip ohne exe, kein Zip, Zip mit lügender Größe: Fehler, die laufende exe
    /// bleibt bytegleich und nichts bleibt liegen.
    #[test]
    fn bad_zip_keeps_old_exe() {
        let key = throwaway_key();
        let g = FakeGitea::start();
        let exe = b"MZ Fassung 5.1.1".to_vec();
        g.publish(&key, "5.1.1", &exe);
        let found = check_git_with(&g.access(TOKEN), "5.0.4", &public_of(&key)).unwrap().unwrap();
        let zip_path = format!("/dl/v5.1.1/{}", zip_name("5.1.1"));

        let good = test_zip(&[("Remoteject/Remoteject.exe", &exe)]);
        let cd = good.windows(4).rposition(|w| w == 0x0201_4b50u32.to_le_bytes()).unwrap();
        let lying = |size: u32| {
            let mut z = good.clone();
            z[cd + 24..cd + 28].copy_from_slice(&size.to_le_bytes());
            z
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("falsche exe", test_zip(&[("Remoteject/Remoteject.exe", b"MZ boese")])),
            ("ohne exe", test_zip(&[("Remoteject/CHANGELOG.md", b"nur Text")])),
            ("exe am falschen Ort", test_zip(&[("Remoteject.exe", &exe)])),
            ("kein Zip", b"kein Zip".to_vec()),
            ("abgeschnitten", good[..good.len() / 2].to_vec()),
            ("Größe 2 GB", lying(0x7FFF_FFFF)),
            ("Größe zu klein", lying(2)),
        ];
        let dir = test_dir("badzip");
        let target = dir.join("Remoteject.exe");
        for (what, zip) in cases {
            g.set(&zip_path, zip);
            std::fs::write(&target, b"MZ alt").unwrap();
            assert!(install_with(&found, &g.access(TOKEN), &target, &public_of(&key)).is_err(), "{what}");
            assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt", "{what}");
            assert!(!beside(&target, ".new").exists(), "{what}");
            assert!(!beside(&target, ".old").exists(), "{what}");
        }
        // Zip nicht mehr da
        g.remove(&zip_path);
        assert!(install_with(&found, &g.access(TOKEN), &target, &public_of(&key)).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        // Gegenprobe: das echte Zip geht durch
        g.set(&zip_path, good);
        install_with(&found, &g.access(TOKEN), &target, &public_of(&key)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), exe);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unzip_accepts_backslash_and_case() {
        assert_eq!(unzip_exe(&test_zip(&[("remoteject\\REMOTEJECT.EXE", b"MZ")])).unwrap(), b"MZ");
        assert!(unzip_exe(&test_zip(&[("Remoteject/Remoteject.exe.bak", b"MZ")])).is_err());
    }

    /// Hebt beim Verwerfen die Sperre des Ordners wieder auf, auch wenn der Test scheitert.
    #[cfg(windows)]
    struct Unlock(PathBuf);

    #[cfg(windows)]
    impl Drop for Unlock {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls").arg(&self.0).args(["/remove:d", "*S-1-1-0"]).output();
        }
    }

    /// exe-Ordner nicht beschreibbar, laufende exe nicht verschiebbar oder `.new` nicht
    /// umbenennbar: Fehler mit klarer Meldung, alte exe bytegleich, keine `.new` übrig.
    #[cfg(windows)]
    #[test]
    fn swap_rolls_back_on_failure() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir("swapfail");

        // Ordner schreibgeschützt (Jeder darf keine Datei anlegen)
        let ro = dir.join("schreibgeschuetzt");
        std::fs::create_dir_all(&ro).unwrap();
        let target = ro.join("Remoteject.exe");
        std::fs::write(&target, b"MZ alt").unwrap();
        let out = std::process::Command::new("icacls").arg(&ro).args(["/deny", "*S-1-1-0:(WD,AD)"]).output().unwrap();
        assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stdout));
        let unlock = Unlock(ro.clone());
        let e = replace_exe(&target, b"MZ neu").unwrap_err();
        // Die Meldung nennt den Ordner (sprachunabhängig geprüft, die Sprache gilt prozessweit)
        assert!(e.contains(&ro.display().to_string()), "{e}");
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        assert!(!beside(&target, ".new").exists());
        drop(unlock);

        // Laufende exe lässt sich nicht verschieben (geöffnet ohne Freigabe zum Löschen)
        let target = dir.join("Remoteject.exe");
        std::fs::write(&target, b"MZ alt").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&target).unwrap();
        assert!(replace_exe(&target, b"MZ neu").is_err());
        drop(held);
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        assert!(!beside(&target, ".new").exists());
        assert!(!beside(&target, ".old").exists());

        // `.new` lässt sich nicht an den Platz der exe umbenennen: alte exe kommt zurück
        let fail_new = |from: &Path, to: &Path| {
            if from.to_string_lossy().ends_with(".new") {
                Err(std::io::Error::other("gesperrt"))
            } else {
                std::fs::rename(from, to)
            }
        };
        assert!(swap_exe_with(&target, b"MZ neu", &fail_new).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt");
        assert!(!beside(&target, ".new").exists());
        assert!(!beside(&target, ".old").exists());

        // Nach dem Beiseiteschieben scheitert jedes Umbenennen, auch das Zurückholen: die alte
        // exe wird als letzter Versuch an ihren Platz kopiert
        let count = std::cell::Cell::new(0);
        let fail_after_first = |from: &Path, to: &Path| {
            count.set(count.get() + 1);
            if count.get() > 1 {
                Err(std::io::Error::other("gesperrt"))
            } else {
                std::fs::rename(from, to)
            }
        };
        assert!(swap_exe_with(&target, b"MZ neu", &fail_after_first).is_err());
        assert!(count.get() >= 3, "beide Umbenennungen versucht: {}", count.get());
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ alt", "exe wieder am Platz");
        assert!(!beside(&target, ".new").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_marker() {
        let dir = test_dir("managed");
        assert!(!managed(&dir));
        std::fs::write(dir.join(crate::edition::MANAGED_MARKER), b"").unwrap();
        assert!(managed(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftover_names() {
        assert!(is_leftover("Remoteject.exe", "Remoteject.exe.old"));
        assert!(is_leftover("Remoteject.exe", "remoteject.exe.old-1763200000"));
        assert!(is_leftover("Remoteject.exe", "Remoteject.exe.old-1763200000-2"));
        assert!(!is_leftover("Remoteject.exe", "Remoteject.exe"));
        assert!(!is_leftover("Remoteject.exe", "Remoteject.exe.new"));
        assert!(!is_leftover("Remoteject.exe", "Remoteject.exe.older"));
        assert!(!is_leftover("Remoteject.exe", "Andere.exe.old"));
    }

    /// Lässt sich `.old` nicht entfernen (hier: ein Ordner statt einer laufenden Datei), weicht die
    /// exe auf einen eigenen Namen aus. Das Aufräumen entfernt alle Reste, die es kann.
    #[test]
    fn busy_old_gets_unique_name() {
        let dir = test_dir("busy");
        let path = dir.join("Remoteject.exe");
        let busy = beside(&path, ".old");
        std::fs::create_dir_all(busy.join("drin")).unwrap();
        std::fs::write(&path, b"MZ eins").unwrap();
        replace_exe(&path, b"MZ zwei").unwrap();
        replace_exe(&path, b"MZ drei").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"MZ drei");
        let asides = || -> Vec<String> { std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).filter(|n| n.starts_with("Remoteject.exe.old-")).collect() };
        let mut found = asides();
        found.sort();
        assert_eq!(found.len(), 2, "{found:?}");
        let mut contents: Vec<_> = found.iter().map(|n| std::fs::read(dir.join(n)).unwrap()).collect();
        contents.sort();
        assert_eq!(contents, vec![b"MZ eins".to_vec(), b"MZ zwei".to_vec()]);
        std::fs::write(dir.join("Andere.exe.old"), b"bleibt").unwrap();
        std::fs::write(beside(&path, ".new"), b"halb").unwrap();
        cleanup(&path);
        assert!(busy.is_dir(), "nicht entfernbar, bleibt liegen");
        assert!(dir.join("Andere.exe.old").exists());
        assert!(!beside(&path, ".new").exists());
        assert!(asides().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"MZ drei");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Prüft ein mit `--update-sign` erzeugtes `update.json` (Pfad in `REMOTEJECT_TEST_UPDATE_JSON`)
    /// gegen die gebaute `target\release\Remoteject.exe`, die signierte system.msi (Pfad in
    /// `REMOTEJECT_TEST_UPDATE_MSI`) und den eingebauten Schlüssel.
    #[test]
    #[ignore]
    fn release_signature_matches_key() {
        let json = std::env::var("REMOTEJECT_TEST_UPDATE_JSON").expect("REMOTEJECT_TEST_UPDATE_JSON setzen");
        let msi = std::env::var("REMOTEJECT_TEST_UPDATE_MSI").expect("REMOTEJECT_TEST_UPDATE_MSI setzen");
        let m: Manifest = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();
        let exe = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("release").join("Remoteject.exe")).unwrap();
        verify_exe(&m, &exe, PUBLIC_KEY_HEX).unwrap();
        verify_msi(&m, &std::fs::read(msi).unwrap(), PUBLIC_KEY_HEX).unwrap();
        assert_eq!(m.version, OWN_VERSION);
    }

    /// Fragt das echte Repo ab (Adresse und Lese-Token zur Laufzeit in `REMOTEJECT_UPDATE_REPO` und
    /// `REMOTEJECT_UPDATE_TOKEN`, ohne beide: nichts zu tun). Erst sinnvoll, wenn es ein Release gibt.
    #[test]
    #[ignore]
    fn live_gitea_answers() {
        let (Ok(repo), Ok(token)) = (std::env::var("REMOTEJECT_UPDATE_REPO"), std::env::var("REMOTEJECT_UPDATE_TOKEN")) else { return };
        let answer = check_git_with(&GitAccess { repo, auth: format!("token {token}") }, OWN_VERSION, PUBLIC_KEY_HEX);
        assert!(answer.is_ok(), "{:?}", answer.err());
    }

    fn ok(v: &str) -> Result<String, String> {
        Ok(v.to_string())
    }

    #[test]
    fn cap_from_takes_lowest() {
        let c = cap_from(&[("https://a.example.local".into(), ok("5.1.1")), ("https://b.example.local".into(), ok("5.0.4"))]);
        assert_eq!(c, Cap::Upto { version: "5.0.4".into(), server: "https://b.example.local".into() });
    }

    #[test]
    fn cap_from_unreachable_wins() {
        let c = cap_from(&[("https://a.example.local".into(), ok("5.0.4")), ("https://b.example.local".into(), Err("aus".into()))]);
        assert_eq!(c, Cap::Unknown { server: "https://b.example.local".into(), error: "aus".into() });
        // unlesbare Version zählt wie nicht erreichbar
        assert!(matches!(cap_from(&[("https://c".into(), ok("murks"))]), Cap::Unknown { .. }));
    }

    #[test]
    fn cap_from_empty_is_none() {
        assert_eq!(cap_from(&[]), Cap::None);
    }

    #[test]
    fn server_cap_holds_back_newer_release() {
        let cap = Cap::Upto { version: "5.0.4".into(), server: "https://remoteject.example.local".into() };
        let e = allowed("5.1.1", &cap).unwrap_err();
        assert_eq!(e, "Version 5.1.1 ist verfügbar, der Server https://remoteject.example.local hat aber erst 5.0.4. Erst den Server aktualisieren.");
        assert!(allowed("5.0.4", &cap).is_ok());
        assert!(allowed("5.0.3", &cap).is_ok());
        assert!(allowed("9.9.9", &Cap::None).is_ok());
        let e = allowed("5.0.4", &Cap::Unknown { server: "https://x.example.local".into(), error: "aus".into() }).unwrap_err();
        assert!(e.contains("nicht erreichbar") && e.contains("https://x.example.local"), "{e}");
    }

    /// `--nach-update <pid>`: Rückgabe erst nach dem Ende des Prozesses, mit einer pid ohne
    /// Prozess sofort.
    #[cfg(windows)]
    #[test]
    fn after_update_waits_for_old_process() {
        use std::time::{Duration, Instant};
        let mut child = std::process::Command::new("ping").args(["-n", "3", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let t0 = Instant::now();
        assert!(wait_for_exit(child.id(), Duration::from_secs(15)), "beendet");
        assert!(t0.elapsed() >= Duration::from_millis(1500), "zu früh zurück: {:?}", t0.elapsed());
        assert!(child.try_wait().unwrap().is_some(), "Kindprozess ist zu Ende");
        // pid ohne Prozess (die eben beendete ist schon abgeholt): sofort
        let t0 = Instant::now();
        assert!(wait_for_exit(child.id(), Duration::from_secs(15)));
        assert!(wait_for_exit(u32::MAX - 3, Duration::from_secs(15)));
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        // Läuft er länger als erlaubt: `false` nach dem Zeitlimit
        let mut long = std::process::Command::new("ping").args(["-n", "10", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let t0 = Instant::now();
        assert!(!wait_for_exit(long.id(), Duration::from_millis(300)));
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        let _ = long.kill();
        let _ = long.wait();
    }

    /// Beim Start: geladene MSI früherer Versuche weg, eine noch gesperrte bleibt liegen (beide
    /// älter als eine Stunde, jüngere bleiben ohnehin).
    #[cfg(windows)]
    #[test]
    fn cleanup_downloads_keeps_locked() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = test_dir("t4-downloads").join("Remoteject-Update");
        for d in ["1-alt", "2-gesperrt"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
            std::fs::write(base.join(d).join("x.msi"), b"MSI").unwrap();
        }
        for d in ["1-alt", "2-gesperrt"] {
            age(&base.join(d).join("x.msi"), 2 * 3600);
        }
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(base.join("2-gesperrt").join("x.msi")).unwrap();
        cleanup_downloads(&base);
        assert!(!base.join("1-alt").exists());
        assert!(base.join("2-gesperrt").join("x.msi").exists());
        drop(held);
        cleanup_downloads(&base);
        assert!(!base.join("2-gesperrt").exists());
        // Ordner fehlt: nichts passiert
        cleanup_downloads(&base.join("gibt-es-nicht"));
        let _ = std::fs::remove_dir_all(base.parent().unwrap());
    }

    /// Stellt die Änderungszeit von `path` um `secs` Sekunden zurück.
    fn age(path: &Path, secs: u64) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(secs)).unwrap();
    }

    /// Eine MSI jünger als eine Stunde bleibt liegen: ein Neustart, während noch die UAC-Abfrage
    /// steht, darf sie msiexec nicht unter den Füßen wegziehen. Eine ältere geht.
    #[test]
    fn cleanup_downloads_keeps_fresh() {
        let base = test_dir("t5-downloads").join("Remoteject-Update");
        for d in ["frisch", "alt", "knapp"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
            std::fs::write(base.join(d).join("x.msi"), b"MSI").unwrap();
        }
        age(&base.join("alt").join("x.msi"), 2 * 3600);
        age(&base.join("knapp").join("x.msi"), 3600 - 60);
        cleanup_downloads(&base);
        assert!(base.join("frisch").join("x.msi").exists(), "frisch bleibt");
        assert!(base.join("knapp").join("x.msi").exists(), "59 Minuten bleibt");
        assert!(!base.join("alt").exists(), "zwei Stunden geht");
        let _ = std::fs::remove_dir_all(base.parent().unwrap());
    }

    /// Der Text für eine unlesbare Server-Version kommt auch englisch.
    #[test]
    fn unreadable_server_version_in_both_languages() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let _german = German;
        let servers = [("https://c".to_string(), ok("murks"))];
        let Cap::Unknown { error: de, .. } = cap_from(&servers) else { panic!() };
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let Cap::Unknown { error: en, .. } = cap_from(&servers) else { panic!() };
        assert!(de.contains("murks") && en.contains("murks"), "{de} / {en}");
        assert_ne!(de, en);
    }

    #[test]
    fn server_cap_reads_registry() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir("t3-cap");
        let srv = crate::testutil::TestServer::start(&dir, false);
        let mut reg = crate::dbreg::Registry::default();
        let entry = |url: String| crate::dbreg::Entry { path: String::new(), name: String::new(), user: String::new(), keyfile: String::new(), last_used: 0, remembered_id: None, url };
        // eine Datei-Datenbank zählt nicht, derselbe Server zweimal wird nur einmal gefragt
        reg.list.push(entry(String::new()));
        reg.list.push(entry(srv.url()));
        reg.list.push(entry(srv.url().replace("/db/team", "/db/zweite")));
        let c = server_cap(&reg);
        assert_eq!(c, Cap::Upto { version: OWN_VERSION.into(), server: srv.target().base });
        drop(srv);
        assert!(matches!(server_cap(&reg), Cap::Unknown { .. }), "Server aus: nichts anbieten");
        assert_eq!(server_cap(&crate::dbreg::Registry::default()), Cap::None);
    }
}

/// Nachgebautes Gitea für Tests, auch für die in `app.rs`.
#[cfg(test)]
pub(crate) mod testgitea {
    use super::{sign, Manifest};
    use std::sync::{Arc, Mutex};

    /// Der einzige Token, den das Fake-Gitea annimmt. `abgelaufen` bekommt 401, jeder andere
    /// wird wie im echten Gitea mit Anmeldepflicht auf die Anmeldeseite umgeleitet.
    pub const TOKEN: &str = "geheim";
    /// Pfad der Repo-API
    pub const API: &str = "/api/v1/repos/team/Remoteject";

    /// Name des portablen Zips im Release.
    pub fn zip_name(version: &str) -> String {
        format!("Remoteject-{version}-windows-x64-portable.zip")
    }

    /// Name der system.msi im Release.
    pub fn msi_name(version: &str) -> String {
        format!("Remoteject-{version}-windows-x64-system.msi")
    }

    /// Inhalt der system.msi, die `publish` veröffentlicht (je Version anders).
    pub fn test_msi(version: &str) -> Vec<u8> {
        format!("MSI system.msi {version} ").repeat(16).into_bytes()
    }

    /// Zip mit Deflate wie von Compress-Archive.
    pub fn test_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Server auf `127.0.0.1:0`; Inhalte lassen sich nach dem Start setzen und ändern, weil die
    /// Download-Adressen am Port hängen. Der Thread läuft bis zum Ende des Testprozesses.
    pub struct FakeGitea {
        pub base: String,
        state: Arc<Mutex<State>>,
    }

    #[derive(Default)]
    struct State {
        /// Pfad -> Inhalt
        files: Vec<(String, Vec<u8>)>,
        /// Pfad -> behauptete Länge (Content-Length), der Inhalt bleibt kürzer
        announced: Vec<(String, u64)>,
        /// Alle angefragten Pfade, in der Reihenfolge
        requests: Vec<String>,
    }

    impl FakeGitea {
        pub fn start() -> Self {
            use std::io::{BufRead, BufReader, Write};
            let state: Arc<Mutex<State>> = Default::default();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let shared = state.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let Ok(clone) = stream.try_clone() else { continue };
                    let mut reader = BufReader::new(clone);
                    let mut first = String::new();
                    if reader.read_line(&mut first).is_err() {
                        continue;
                    }
                    let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                    let mut auth = String::new();
                    loop {
                        let mut l = String::new();
                        if reader.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = l.split_once(':') {
                            if k.eq_ignore_ascii_case("authorization") {
                                auth = v.trim().to_string();
                            }
                        }
                    }
                    let (found, announced) = {
                        let mut st = shared.lock().unwrap();
                        st.requests.push(path.clone());
                        let found = st.files.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone());
                        (found, st.announced.iter().find(|(p, _)| *p == path).map(|(_, n)| *n))
                    };
                    let (status, ctype, body, extra): (&str, &str, Vec<u8>, &str) = if path == "/user/login" {
                        ("200 OK", "text/html; charset=utf-8", b"<html>Anmelden</html>".to_vec(), "")
                    } else if auth == "token abgelaufen" {
                        ("401 Unauthorized", "application/json", b"{\"message\":\"token is required\"}".to_vec(), "")
                    } else if auth != format!("token {TOKEN}") {
                        ("303 See Other", "text/html; charset=utf-8", vec![], "Location: /user/login\r\n")
                    } else if let Some(b) = found {
                        ("200 OK", "application/octet-stream", b, "")
                    } else {
                        ("404 Not Found", "application/json", b"{\"message\":\"not found\"}".to_vec(), "")
                    };
                    let mut s = stream;
                    let length = if status.starts_with("200") { announced.unwrap_or(body.len() as u64) } else { body.len() as u64 };
                    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {length}\r\n{extra}Connection: close\r\n\r\n");
                    let _ = s.write_all(&body);
                }
            });
            FakeGitea { base: format!("http://127.0.0.1:{port}"), state }
        }

        /// Repo-API-Adresse wie `REMOTEJECT_UPDATE_REPO`.
        pub fn api(&self) -> String {
            format!("{}{API}", self.base)
        }

        /// Zugang zu diesem Repo mit `token`.
        pub fn access(&self, token: &str) -> super::GitAccess {
            super::GitAccess { repo: self.api(), auth: format!("token {token}") }
        }

        /// Download-Adresse einer Datei im Release `tag`.
        pub fn url(&self, tag: &str, name: &str) -> String {
            format!("{}/dl/{tag}/{name}", self.base)
        }

        /// Inhalt unter `path` setzen oder ersetzen.
        pub fn set(&self, path: &str, body: Vec<u8>) {
            let mut st = self.state.lock().unwrap();
            st.files.retain(|(p, _)| p != path);
            st.files.push((path.to_string(), body));
        }

        pub fn remove(&self, path: &str) {
            self.state.lock().unwrap().files.retain(|(p, _)| p != path);
        }

        /// Unter `path` eine größere Länge behaupten, als dann kommt.
        pub fn announce(&self, path: &str, length: u64) {
            let mut st = self.state.lock().unwrap();
            st.announced.retain(|(p, _)| p != path);
            st.announced.push((path.to_string(), length));
        }

        /// Bisher angefragte Pfade.
        pub fn requests(&self) -> Vec<String> {
            self.state.lock().unwrap().requests.clone()
        }

        /// Neuestes Release: Tag und die Namen seiner Dateien.
        pub fn release(&self, tag: &str, assets: &[&str]) {
            let a: Vec<(&str, String)> = assets.iter().map(|n| (*n, self.url(tag, n))).collect();
            self.release_urls(tag, &a);
        }

        /// Neuestes Release mit frei gewählten Download-Adressen (Name, Adresse).
        pub fn release_urls(&self, tag: &str, assets: &[(&str, String)]) {
            let a: Vec<serde_json::Value> = assets.iter().map(|(n, u)| serde_json::json!({ "name": n, "browser_download_url": u })).collect();
            let json = serde_json::json!({ "tag_name": tag, "draft": false, "prerelease": false, "assets": a });
            self.set(&format!("{API}/releases/latest"), json.to_string().into_bytes());
        }

        /// Vollständiges Release `v<version>` wie von make-release.ps1: update.json, signiert mit
        /// `key`, das portable Zip mit `Remoteject/Remoteject.exe`, die system.msi mit
        /// `test_msi(version)` und eine user.msi.
        pub fn publish(&self, key: &ed25519_dalek::SigningKey, version: &str, exe: &[u8]) -> Manifest {
            let system = test_msi(version);
            let m = sign(exe, &system, key, version);
            let tag = format!("v{version}");
            let zip = zip_name(version);
            let user = format!("Remoteject-{version}-windows-x64-user.msi");
            let msi = msi_name(version);
            self.release(&tag, &[&zip, &user, &msi, "update.json"]);
            self.set(&format!("/dl/{tag}/update.json"), serde_json::to_vec(&m).unwrap());
            self.set(&format!("/dl/{tag}/{zip}"), test_zip(&[("Remoteject/CHANGELOG.md", b"# Changelog"), ("Remoteject/Remoteject.exe", exe)]));
            self.set(&format!("/dl/{tag}/{user}"), b"MSI user.msi".to_vec());
            self.set(&format!("/dl/{tag}/{msi}"), system);
            m
        }
    }
}
