//! Speicherschicht. Die Oberfläche spricht nur mit [`Store`]. Dahinter steckt
//! `dbfile::store::FileStore` (Datei `.rdpdb`), `server::remote::RemoteStore` (Datenbank auf dem
//! Server, als Cache-Kopie) oder ohne geöffnete Datenbank der Platzhalter [`Empty`].

use crate::dbfile::crypto::SecretKey;
use crate::dbfile::file::{Account, AccountState, Required, Role};
use crate::fault::Fault;
use crate::model::*;

pub trait Store {
    /// Wo die Daten liegen, für Anzeige und Meldungen (Pfad, später Server-Adresse)
    fn location(&self) -> String;
    fn get_config_blob(&self, protocol: Protocol) -> Option<Vec<u8>>;
    fn set_config_blob(&self, protocol: Protocol, blob: Vec<u8>) -> Result<(), Fault>;
    fn get_setting(&self, key: &str) -> Option<String>;
    fn set_setting(&self, key: &str, value: &str);
    fn all_settings(&self) -> Vec<(String, String)>;
    fn load_folders(&self) -> Vec<Folder>;
    fn save_folder(&self, f: &Folder) -> Result<(), Fault>;
    fn set_folder_expanded(&self, id: &str, expanded: bool);
    /// Lokaler Schalter dieser Person auf diesem PC (Tabelle `Expanded`), gesetzt über
    /// `set_folder_expanded`; für Kennungen, die kein Ordner sind (etwa `app::FAV_COLLAPSED`)
    fn local_flag(&self, id: &str) -> bool;
    fn load_connections(&self) -> Vec<Connection>;
    fn save_connection(&self, c: &Connection) -> Result<(), Fault>;
    fn purge_deleted(&self) -> Result<usize, Fault>;
    // Verbindung endgültig löschen: bisher nur aus Tests aufgerufen, das Programm bereinigt über
    // `purge_deleted`
    #[allow(dead_code)]
    fn delete_connection_hard(&self, id: &str) -> Result<usize, Fault>;
    fn load_credentials(&self) -> Vec<Credential>;
    fn save_credential(&self, c: &Credential) -> Result<(), Fault>;
    fn delete_credential(&self, id: &str) -> Result<(), Fault>;
    fn load_settings(&self) -> Vec<SettingProfile>;
    fn save_setting_profile(&self, s: &SettingProfile) -> Result<(), Fault>;
    fn delete_setting_profile(&self, id: &str) -> Result<(), Fault>;
    fn load_apps(&self) -> Vec<ExtApp>;
    fn save_app(&self, a: &ExtApp) -> Result<i64, Fault>;
    fn delete_app(&self, id: i64) -> Result<(), Fault>;
    fn load_keyseqs(&self) -> Vec<KeySequence>;
    fn save_keyseq(&self, k: &KeySequence) -> Result<(), Fault>;
    fn delete_keyseq(&self, id: &str) -> Result<(), Fault>;
    fn load_icons(&self) -> Vec<IconRow>;
    fn save_icon(&self, i: &IconRow) -> Result<(), Fault>;
    fn delete_icon(&self, id: &str) -> Result<(), Fault>;
    fn log(&self, class: &str, message: &str, target: &str);
    fn load_log(&self, from: &str, to: &str) -> Vec<LogEntry>;
    fn delete_log_range(&self, from: &str, to: &str) -> usize;
    fn delete_log_all(&self) -> usize;
    fn prune_log(&self, days: i64);
    fn enabled_plugins(&self) -> Vec<String>;
    fn set_enabled_plugins(&self, files: &[String]);
    fn checkpoint(&self);
    /// Beginnt einen gemeinsamen Vorgang: alles bis `end_group` gilt ganz oder gar nicht und ist beim
    /// Server ein Upload. Aufrufen über `App::grouped`.
    fn begin_group(&self) -> Result<(), Fault>;
    /// Schließt ihn ab; mit `commit = false` ist danach alles wie vorher.
    fn end_group(&self, commit: bool) -> Result<(), Fault>;
    /// Hat seit dem letzten Laden ein anderer PC etwas geändert? Dann neu laden. Setzt den Merker zurück.
    fn changed_elsewhere(&self) -> bool;
    /// Funktionen der Datenbankdatei, `None` beim Platzhalter
    fn file(&self) -> Option<&dyn FileOps> {
        None
    }
    /// Abgleich mit dem Server, `None` bei einer Datei
    fn remote(&self) -> Option<&dyn RemoteOps> {
        None
    }
}

/// Ergebnis von `RemoteOps::poll`.
#[derive(Debug, PartialEq)]
pub enum Poll {
    Nothing,
    /// Neuer Stand vom Server übernommen
    Changed,
    /// Server nicht mehr erreichbar, ab jetzt nur lesend
    WentOffline,
    /// Server wieder erreichbar, wieder schreibbar
    BackOnline,
    /// Datenbank gibt es am Server nicht mehr, ab jetzt nur lesend aus der Cache-Kopie: Meldung
    Gone,
    /// Stand nicht übernehmbar (Rückspiel, Konto gesperrt oder pausiert, Zertifikat geändert): Meldung
    Lost(crate::fault::Fault),
}

/// Stand eines Speichervorgangs im Hintergrund (`RemoteOps::bg_state`).
#[derive(Debug, PartialEq)]
pub enum BgState {
    Idle,
    /// Sperren und Holen laufen; dazu, wer gerade speichert, falls es daran hängt
    Waiting(Option<String>),
    /// Der UI-Thread ist dran: `bg_open`, ändern, `bg_send`
    Ready,
    /// Lädt hoch
    Sending,
    /// Vor der Änderung abgebrochen (ein wartender Aufruf kam dazwischen, oder der UI-Thread kam zu
    /// spät): neu beginnen. Genau einmal
    Restart,
    /// Fertig, genau einmal
    Done(Result<(), Fault>),
}

/// Was der Client nach einem fremden Stand für andere nachholt (`RemoteOps::catch_up_due`).
#[derive(Clone)]
pub enum CatchUp {
    /// Vorgemerkte Ordnerschlüssel erneuern
    Rekey,
    /// Eigenen Bereich für den Notfallschlüssel hinterlegen; Stand davor
    Escrow(Vec<u8>),
}

/// Datenbank auf dem Server (`server::remote::RemoteStore`).
pub trait RemoteOps {
    /// Einen Speichervorgang im Hintergrund beginnen: sperren und den neuesten Stand holen. Danach
    /// `bg_state` fragen; `ctx` wird neu gezeichnet, sobald sich dort etwas tut.
    fn bg_start(&self, ctx: &egui::Context);
    fn bg_state(&self) -> BgState;
    /// Bei `BgState::Ready`: neuesten Stand übernehmen, danach gehen Änderungen gesammelt in die
    /// Cache-Kopie. Bei `Err` ist der Vorgang zu Ende
    fn bg_open(&self) -> Result<(), Fault>;
    /// Die Änderung abschließen und hochladen: `true`, das Ergebnis meldet `bg_state`. `false`: nichts
    /// geändert (oder `commit = false`, dann ist alles wie vorher), der Vorgang ist zu Ende, bei `Err`
    /// auch
    fn bg_send(&self, commit: bool) -> Result<bool, Fault>;
    /// Abbrechen, solange noch nicht geändert ist, sonst wirkungslos
    fn bg_cancel(&self);
    /// Beim Beenden: höchstens `max` auf den laufenden Vorgang warten. Das Ergebnis, wenn er dabei
    /// fertig wurde; einer, der noch nicht hochlud, bricht ab (`None`)
    fn bg_drain(&self, max: std::time::Duration) -> Option<Result<(), Fault>>;
    /// Nach einem übernommenen fremden Stand: was jetzt nachzuholen ist, jeder Stand einmal
    fn catch_up_due(&self) -> Vec<CatchUp>;
    /// Eins davon nachholen, in einem Vorgang; Gründe, falls etwas weiter wartet
    fn catch_up(&self, which: &CatchUp) -> Result<Vec<String>, Fault>;
    /// Ergebnis dazu, erst nach der Bestätigung: Logbuch, und nach einer Ablehnung kein neuer Versuch
    fn catch_up_done(&self, which: CatchUp, r: Result<Vec<String>, Fault>);
    /// Nur lesend, weil der Server nicht erreichbar ist
    fn offline(&self) -> bool;
    /// Warum nicht erreichbar, wenn es mehr ist als fehlendes Netz: das Zertifikat unter der
    /// Adresse wurde abgelehnt (Hinweis in der Statusleiste)
    fn offline_reason(&self) -> Option<String>;
    /// Ist die letzte gescheiterte Änderung schon beim Hochladen gewesen? Dann kann der Server
    /// sie haben; scheiterte sie vorher (etwa an einer Prüfung in der Datei), sicher nicht
    fn upload_tried(&self) -> bool;
    /// Für Tests: läuft beim nächsten Hochladen kurz davor (etwa: Server anhalten)
    #[cfg(test)]
    fn before_upload(&self, f: Box<dyn FnOnce() + Send>);
    /// Für Tests: läuft beim nächsten Vorgang im Hintergrund vor dem Sperren
    #[cfg(test)]
    fn before_lock(&self, f: Box<dyn FnOnce() + Send>);
    /// Lädt Updates des Programms von diesem Server, zum Mitnehmen in den Hintergrund
    fn client_files(&self) -> crate::update::ServerFiles;
    /// Server-Adresse "https://host/db/name" (Port nur, wenn eingegeben)
    fn url(&self) -> String;
    /// OTP-Ticket der Anmeldung (neu vom Server oder mitgegeben), für die Sitzung und gemerkt in
    /// `remember.json`; `None` ohne OTP
    fn otp_ticket(&self) -> Option<String>;
    /// Nach dem Einrichten von OTP ("Anmeldung absichern"): mit dem bestätigten Code neu
    /// anmelden, damit es ein Ticket gibt (`otp_ticket`)
    fn confirm_otp(&self, code: &str) -> Result<(), Fault>;
    /// Letzte Anmeldungen vom Server holen (`HttpRemote::last_logins`), im Hintergrund; zeichnet neu,
    /// sobald die Antwort da ist
    fn last_logins(&self, ctx: &egui::Context) -> std::sync::mpsc::Receiver<Result<Option<crate::server::client::LastLogins>, Fault>>;
    /// Frühere Fassungen am Server (`HttpRemote::versions`), im Hintergrund wie `last_logins`
    fn versions(&self, ctx: &egui::Context) -> std::sync::mpsc::Receiver<Result<Option<Vec<crate::server::client::OldVersion>>, Fault>>;
    /// Eine davon nach `to` holen, im Hintergrund
    fn fetch_version(&self, ctx: &egui::Context, id: &str, to: &std::path::Path) -> std::sync::mpsc::Receiver<Result<(), Fault>>;
    /// Abgleich, blockiert nie: fragt höchstens alle `POLL_SECS` (oder bei `force`) im
    /// Hintergrund nach und übernimmt beim nächsten Aufruf, was dabei herauskam.
    fn poll(&self, ctx: &egui::Context, force: bool) -> Poll;
}

/// Was nur eine Datenbankdatei kann (Konto, Kennwortprüfung, Protokoll).
pub trait FileOps {
    fn me(&self) -> Account;
    /// Rolle oder Status in der Datei passten nicht zum signierten Protokoll: als Leser angemeldet
    fn role_downgraded(&self) -> bool;
    fn check_password(&self, login: &crate::dbfile::file::Login) -> bool;
    /// Protokoll prüfen (Optionen > Datenbank-Einstellungen > Wartung), Zahl der Einträge
    fn verify_audit(&self) -> Result<usize, Fault>;
    /// Änderungsprotokoll, neueste zuerst, nur für Administratoren
    fn audit_log(&self) -> Result<crate::dbfile::audit::AuditLog, Fault>;
    /// Feste Kennung der Datenbank (Ring der automatischen Sicherung, Wiederherstellen)
    fn db_id(&self) -> String;
    /// Pfad der Datenbankdatei
    fn path(&self) -> &std::path::Path;
    /// Konsistente Kopie der Datei nach `target` (`VACUUM INTO`), für das Backup. `target` darf
    /// noch nicht bestehen.
    fn vacuum_into(&self, target: &std::path::Path) -> Result<(), Fault>;
    /// Neuer Anzeigename der Datenbank (`meta.settings`), nur Admins
    fn rename(&self, name: &str) -> Result<(), Fault>;
    /// Einstellungen in der Datenbank (`meta.settings`: Name, Beschreibung, Richtlinie)
    fn db_settings(&self) -> std::collections::HashMap<String, String>;
    /// Setzt nur die genannten Werte, nur Admins
    fn set_db_settings(&self, changes: &[(&'static str, String)]) -> Result<(), Fault>;
    /// Konten ohne die entfernten, nach Benutzername
    fn users(&self) -> Vec<Account>;
    /// Neues Konto mit Startkennwort (Pflichtwechsel bei der ersten Anmeldung), nur Admins
    fn add_user(&self, username: &str, display: &str, role: Role, required: Required, start_pw: &str) -> Result<(), Fault>;
    /// Anzeigename, Rolle, Status, verlangte Faktoren; nur Admins, ein aktiver Admin bleibt
    fn update_user(&self, id: &str, display: &str, role: Role, state: AccountState, required: Required) -> Result<(), Fault>;
    /// Wie `update_user`, aber nur, wenn das Konto noch so ist wie in `seen` (Stand im Dialog):
    /// sonst höbe eine Änderung am Namen die Sperre auf, die ein anderer inzwischen gesetzt hat
    fn update_user_from(&self, seen: &Account, display: &str, role: Role, state: AccountState, required: Required) -> Result<(), Fault> {
        let now = self.users().into_iter().find(|u| u.id == seen.id);
        if !now.is_some_and(|u| (&u.display_name, u.role, u.state, u.required) == (&seen.display_name, seen.role, seen.state, seen.required)) {
            return Err(crate::dbfile::accounts::changed_meanwhile());
        }
        self.update_user(&seen.id, display, role, state, required)
    }
    /// Neues Startkennwort für ein anderes Konto, hebt Schlüsseldatei und OTP auf; nur Admins
    fn reset_password(&self, id: &str, start_pw: &str) -> Result<(), Fault>;
    /// OTP eines Kontos abschalten, nur Admins
    fn reset_user_otp(&self, id: &str) -> Result<(), Fault>;
    /// Gesperrtes Konto endgültig entfernen, liefert den neuen Namen; nur Admins. Hat das Konto
    /// einen persönlichen Bereich, nur mit `discard_personal`: dann wird er samt Inhalt gelöscht
    fn remove_user(&self, id: &str, discard_personal: bool) -> Result<String, Fault>;
    /// Eigenes Kennwort ändern (auch der Pflichtwechsel), Schlüsseldatei bleibt; neuer KEK
    fn change_own_password(&self, old: &crate::dbfile::file::Login, new_password: &str) -> Result<SecretKey, Fault>;
    /// Eigene Schlüsseldatei einrichten oder entfernen (`None`); neuer KEK und, wenn der eigene
    /// persönliche Bereich dabei einen neuen Schlüssel bekam, sein neuer Wiederherstellungscode
    fn set_own_keyfile(&self, current: &crate::dbfile::file::Login, keyfile: Option<Vec<u8>>) -> Result<(SecretKey, Option<String>), Fault>;
    /// Eigenes OTP einrichten oder abschalten (`None`); mit `server_pub` auch für den Server verpackt
    fn set_own_otp(&self, current: &crate::dbfile::file::Login, secret: Option<&str>, server_pub: Option<&[u8]>) -> Result<(), Fault>;
    /// Darf das eigene Konto in diesem Ordner ändern? Rolle und, im geschützten Bereich, Ring
    /// (Nicht-Administratoren mit "darf ändern")
    fn can_edit_in(&self, folder_id: &str) -> bool;
    /// Geschützter Ordner, unter dessen Schlüssel der Ordner liegt (er selbst eingeschlossen);
    /// `None` heißt Datenbankschlüssel
    fn scope_of(&self, folder_id: &str) -> Option<String>;
    /// Ebene im Baum: Wurzel 0, oberste Ebene 1
    fn depth_of(&self, folder_id: &str) -> usize;
    /// Schutz und Mitglieder eines Ordners, `None` für einen unbekannten. Prüft keine Rechte (auch
    /// ohne Ring), die Rolle prüft der Aufrufer
    fn folder_access(&self, folder_id: &str) -> Option<crate::dbfile::rings::FolderAccess>;
    /// Ordner schützen für `members` (Konto-ID, darf ändern) oder mit `restricted = false` für alle
    /// freigeben; Administratoren sind immer Mitglied. Nur Admins, bis zur 3. Ebene
    fn set_folder_access(&self, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault>;
    /// Wie `set_folder_access`, aber nur, wenn Schutz und Mitglieder noch so sind wie in `seen`
    /// (Stand im Dialog): sonst bekäme ein inzwischen entzogenes Konto den Zugriff zurück
    fn set_folder_access_from(&self, seen: &Option<crate::dbfile::rings::FolderAccess>, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault> {
        if self.folder_access(folder_id) != *seen {
            return Err(crate::dbfile::accounts::changed_meanwhile());
        }
        self.set_folder_access(folder_id, restricted, members)
    }
    /// Was das erste Schützen mit Gruppeneinträgen außerhalb macht: wandern mit oder bleiben für alle
    fn protect_preview(&self, folder_id: &str) -> crate::dbfile::rings::ProtectPreview;
    /// Konten aus allen geschützten Ordnern nehmen und deren Schlüssel erneuern, soweit es geht
    // Sperren und Herabstufen entziehen über `update_user`, bisher nur Tests
    #[allow(dead_code)]
    fn revoke_users(&self, ids: &[String]) -> Result<(), Fault>;
    /// Vorgemerkte Ordnerschlüssel erneuern, soweit es jetzt geht: Zahl der noch offenen und je
    /// gescheitertem Ordner der Grund (auch im Logbuch)
    fn retry_pending_rekey(&self) -> Result<(usize, Vec<String>), Fault>;
    /// Zahl der Ordner, deren Schlüssel nach einem Entzug noch erneuert werden muss
    fn pending_rekey(&self) -> usize;
    /// Datenbankschlüssel erneuern (nur Administratoren): vorgemerkte Ordnerschlüssel zuerst
    /// (`DbKeyReport.pending` nennt die, die nicht gingen), dann alles unter dem Datenbankschlüssel
    /// neu versiegeln und den neuen Schlüssel an die aktiven Konten zustellen
    fn rotate_db_key(&self) -> Result<crate::dbfile::dbkey::DbKeyReport, Fault>;
    /// Ist das Konto `id` nicht durch ein Erneuern ausgesperrt (`wrapped_key` nicht leer, nicht entfernt)?
    /// Gesperrte Konten verlieren den Zugang beim Erneuern und brauchen ein neues Kennwort
    fn holds_db_key(&self, id: &str) -> bool;
    /// Ließe sich ein vorgemerkter Ordnerschlüssel jetzt erneuern?
    // Der Server-Speicher fragt die Datei direkt, bisher nur Tests
    #[allow(dead_code)]
    fn pending_rekey_ready(&self) -> bool;
    /// Ordner samt Teilbaum unter `new_parent` hängen (Sortierung `sort`), bei einem Wechsel des
    /// Bereichs neu versiegelt; geschützte Ordner und Teilbäume mit solchen bleiben, wo sie sind.
    /// Liefert die Namen der Zuordnungen, die außerhalb des neuen Bereichs lagen und wegfielen
    fn move_folder(&self, id: &str, new_parent: &str, sort: i64) -> Result<Vec<String>, Fault>;
    /// Verbindung in `new_folder`; eigene Zugangsdaten und Einstellungen ziehen mit. Rückgabe wie
    /// `move_folder`
    fn move_connection(&self, id: &str, new_folder: &str, sort: i64) -> Result<Vec<String>, Fault>;
    /// Darf das eigene Konto den Ordner löschen? Nicht mit Ordnern darunter, die es nicht sieht
    fn check_delete_folder(&self, id: &str) -> Result<(), Fault>;
    /// Ist der neueste Signierschlüssel des eigenen Kontos von ihm selbst bestätigt (eigener
    /// Kennwortwechsel oder Gründungskonto) und kein Pflichtwechsel offen? Erst dann gibt es den
    /// persönlichen Bereich
    fn own_key(&self) -> bool;
    /// ID des eigenen, lesbaren persönlichen Bereichs
    fn personal_area(&self) -> Option<String>;
    /// Eigener persönlicher Bereich: keiner, offen oder gesperrt (wiederherstellbar?)
    fn personal_state(&self) -> crate::dbfile::personal::PersonalState;
    /// Liegt der Ordner im eigenen persönlichen Bereich?
    // Die Oberfläche fragt `App::in_personal`, bisher nur Tests
    #[allow(dead_code)]
    fn in_personal(&self, folder_id: &str) -> bool;
    /// Besitzer des persönlichen Bereichs, in dem der Ordner liegt; `None` im Team
    fn owner_of(&self, folder_id: &str) -> Option<String>;
    /// Legt den eigenen persönlichen Bereich an (höchstens einer, erst mit `own_key`), liefert
    /// den Wiederherstellungscode zum einmaligen Anzeigen (die ID: `personal_area`)
    fn create_personal_area(&self) -> Result<String, Fault>;
    /// Benutzt das Konto eine Schlüsseldatei, deren Hash in dieser Sitzung unbekannt ist
    /// (gemerkter Kontoschlüssel)? Dann vor dem Anlegen `confirm_own_keyfile`
    fn needs_keyfile_confirm(&self) -> bool;
    /// Kennwort und Schlüsseldatei prüfen und die Schlüsseldatei für diese Sitzung merken;
    /// schreibt nichts in die Datei
    fn confirm_own_keyfile(&self, login: &crate::dbfile::file::Login) -> Result<(), Fault>;
    /// Gesperrten eigenen Bereich (nach einem Reset) mit der Schlüsseldatei (Hash wie bei der
    /// Anmeldung) wieder öffnen; erst nach dem eigenen Kennwortwechsel. Ersetzt das die Bindung an
    /// eine Schlüsseldatei, mit neuem Schlüssel und neuem Code, der dann zurückkommt
    fn restore_personal_area(&self, keyfile: &[u8]) -> Result<Option<String>, Fault>;
    /// Wie `restore_personal_area`, mit dem Wiederherstellungscode
    fn restore_personal_area_with_code(&self, code: &str) -> Result<Option<String>, Fault>;
    /// Neuer Wiederherstellungscode für den eigenen offenen Bereich, mit neuem Schlüssel des
    /// Bereichs (der alte Code öffnet nur noch ältere Kopien); liefert ihn zum einmaligen Anzeigen
    fn new_recovery_code(&self) -> Result<String, Fault>;
    /// Eigenen gesperrten Bereich samt Inhalt verwerfen (etwa ohne Wiederherstellung), danach
    /// lässt sich ein neuer anlegen; nie einen offenen
    fn discard_own_personal_area(&self) -> Result<(), Fault>;
    /// Eingerichteter Notfallschlüssel (Fingerabdruck, bestätigt, Unterzeichner); `None`, solange
    /// keiner eingerichtet ist
    fn escrow_info(&self) -> Option<crate::dbfile::escrow::EscrowInfo>;
    /// Notfallschlüssel aus der Notfalldatei `new_file` einrichten oder wechseln (dann mit der
    /// bisherigen `old_file`), nur Administratoren; der eigene Bereich wird gleich mit hinterlegt
    fn set_escrow(&self, new_file: &[u8], old_file: Option<&[u8]>) -> Result<(), Fault>;
    /// Eingerichteten Notfallschlüssel neu unterschreiben, mit seiner Notfalldatei `current_file`
    fn confirm_escrow(&self, current_file: &[u8]) -> Result<(), Fault>;
    /// Hinterlegen des eigenen Bereichs nachholen, nur wenn es fehlt oder veraltet ist; `true`:
    /// geschrieben
    fn catch_up_escrow(&self) -> Result<bool, Fault>;
    /// Persönlichen Bereich des gesperrten Kontos `user_id` mit der Notfalldatei `escrow_file`
    /// übernehmen (nur Administratoren): wird ein geschützter Ordner der Administratoren mit neuem
    /// Schlüssel; liefert die Ordner-ID
    fn takeover_personal_area(&self, user_id: &str, escrow_file: &[u8]) -> Result<String, Fault>;
    /// Benutzernamen gesperrter Konten, deren Bereich für den eingerichteten Notfallschlüssel
    /// hinterlegt ist (vor dem Wechseln: deren Übernahme braucht die bisherige Datei)
    fn escrow_waiting(&self) -> Vec<String>;
    /// Superadmin-Eintrag (Konto-ID, gültig, Generation); `None`, solange keiner aktiviert ist
    fn superadmin_info(&self) -> Option<crate::dbfile::superadmin::SuperadminInfo>;
    /// Konto `superadmin` mit Kennwort und Schlüsseldatei (Hash) anlegen, mit der aktuellen
    /// Notfalldatei `escrow_file` (nur Administratoren, nur ohne vorhandenen Eintrag)
    fn activate_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault>;
    /// Neues Kennwort und neue Schlüsseldatei (Hash) für den Superadmin, mit der aktuellen
    /// Notfalldatei `escrow_file` (nur Administratoren); OTP fällt weg
    fn reset_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault>;
    /// Eigene persönliche Einstellungen (Favoriten); leer, wenn es keine lesbare eigene Zeile gibt
    fn own_prefs(&self) -> crate::dbfile::prefs::Prefs;
    /// Verbindung `conn_id` zu den eigenen Favoriten hinzufügen oder entfernen, ohne
    /// Protokolleintrag; schreibt nur, wenn sich etwas ändert
    fn set_favorite(&self, conn_id: &str, on: bool) -> Result<(), Fault>;
    /// Eigene persönliche Einstellungen im Ganzen ändern: `change` bekommt die gelesene Zeile und
    /// liefert, ob sich etwas geändert hat; nur dann wird geschrieben, ohne Protokolleintrag.
    fn update_prefs(&self, change: &mut dyn FnMut(&mut crate::dbfile::prefs::Prefs) -> bool) -> Result<(), Fault>;
}

impl dyn Store {
    pub fn get_config<T: serde::de::DeserializeOwned + Default>(&self, protocol: Protocol) -> T {
        self.get_config_blob(protocol).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn set_config<T: serde::Serialize>(&self, protocol: Protocol, v: &T) -> Result<(), Fault> {
        self.set_config_blob(protocol, serde_json::to_vec(v).unwrap_or_default())
    }
}

/// Platzhalter, solange keine Datenbank geöffnet ist (Start, Anmeldung, nach Datei > Schließen):
/// liest leer, Schreiben schlägt fehl oder fällt weg.
pub struct Empty;

fn no_db() -> String {
    crate::i18n::t("Keine Datenbank geöffnet.", "No database open.").into()
}

impl Store for Empty {
    fn location(&self) -> String {
        String::new()
    }

    fn get_config_blob(&self, _: Protocol) -> Option<Vec<u8>> {
        None
    }

    fn set_config_blob(&self, _: Protocol, _: Vec<u8>) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn get_setting(&self, _: &str) -> Option<String> {
        None
    }

    fn set_setting(&self, _: &str, _: &str) {}

    fn all_settings(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn load_folders(&self) -> Vec<Folder> {
        Vec::new()
    }

    fn save_folder(&self, _: &Folder) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn set_folder_expanded(&self, _: &str, _: bool) {}

    fn local_flag(&self, _: &str) -> bool {
        false
    }

    fn load_connections(&self) -> Vec<Connection> {
        Vec::new()
    }

    fn save_connection(&self, _: &Connection) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn purge_deleted(&self) -> Result<usize, Fault> {
        Err(no_db().into())
    }

    fn delete_connection_hard(&self, _: &str) -> Result<usize, Fault> {
        Err(no_db().into())
    }

    fn load_credentials(&self) -> Vec<Credential> {
        Vec::new()
    }

    fn save_credential(&self, _: &Credential) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn delete_credential(&self, _: &str) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn load_settings(&self) -> Vec<SettingProfile> {
        Vec::new()
    }

    fn save_setting_profile(&self, _: &SettingProfile) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn delete_setting_profile(&self, _: &str) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn load_apps(&self) -> Vec<ExtApp> {
        Vec::new()
    }

    fn save_app(&self, _: &ExtApp) -> Result<i64, Fault> {
        Err(no_db().into())
    }

    fn delete_app(&self, _: i64) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn load_keyseqs(&self) -> Vec<KeySequence> {
        Vec::new()
    }

    fn save_keyseq(&self, _: &KeySequence) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn delete_keyseq(&self, _: &str) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn load_icons(&self) -> Vec<IconRow> {
        Vec::new()
    }

    fn save_icon(&self, _: &IconRow) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn delete_icon(&self, _: &str) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn log(&self, _: &str, _: &str, _: &str) {}

    fn load_log(&self, _: &str, _: &str) -> Vec<LogEntry> {
        Vec::new()
    }

    fn delete_log_range(&self, _: &str, _: &str) -> usize {
        0
    }

    fn delete_log_all(&self) -> usize {
        0
    }

    fn prune_log(&self, _: i64) {}

    fn enabled_plugins(&self) -> Vec<String> {
        Vec::new()
    }

    fn set_enabled_plugins(&self, _: &[String]) {}

    fn checkpoint(&self) {}

    fn begin_group(&self) -> Result<(), Fault> {
        Err(no_db().into())
    }

    fn end_group(&self, _: bool) -> Result<(), Fault> {
        Ok(())
    }

    fn changed_elsewhere(&self) -> bool {
        false
    }
}
