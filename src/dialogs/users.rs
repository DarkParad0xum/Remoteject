//! Sicherheit > Benutzerverwaltung (nur Administratoren): links die Konten nach Rolle, rechts die Übersicht oder das
//! gewählte Konto. Felder gelten mit OK oder Anwenden, Zurücksetzen, Übernehmen und Entfernen sofort nach Rückfrage.

use crate::app::{natural_cmp, App, DialogView};
use crate::dbfile::file::{Account, AccountState, Required, Role};
use crate::dialogs::groups::{Answer, AskSave};
use crate::dialogs::options::field;
use crate::dialogs::who_sees::{self, Access};
use crate::fault::Fault;
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::ui_util;
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Ui};
use frameject::settings::{self as frame, TreeRow};
use std::cell::Cell;
use std::rc::Rc;

/// Sicherheit > Benutzerverwaltung, nur für Administratoren (sonst passiert nichts).
pub fn open_users(app: &mut App) {
    if can_manage_users(app) {
        let mut d = UsersDlg::new(app);
        if let Some(r) = app.db.remote() {
            d.logins = Logins::Loading(r.last_logins(&app.ctx));
        }
        app.open_dialog(Box::new(d));
    }
}

/// Letzte Anmeldungen in der Benutzerverwaltung.
pub enum Logins {
    Unknown,
    Loading(std::sync::mpsc::Receiver<Result<Option<crate::server::client::LastLogins>, Fault>>),
    /// `None`: der Server ist älter und zeichnet sie nicht auf
    Known(Option<crate::server::client::LastLogins>),
    Failed(String),
}

impl Logins {
    /// Eingetroffene Antwort übernehmen.
    fn update(&mut self) {
        let Logins::Loading(rx) = self else { return };
        *self = match rx.try_recv() {
            Ok(Ok(l)) => Logins::Known(l),
            Ok(Err(e)) => Logins::Failed(e.text),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Logins::Unknown,
        };
    }

    /// Text der Zelle und Hinweis dazu.
    fn cell(&self, id: &str) -> (String, String) {
        let none = |why: &str| ("-".to_string(), why.to_string());
        match self {
            Logins::Unknown => none(""),
            Logins::Loading(_) => ("…".into(), String::new()),
            Logins::Failed(e) => none(e),
            Logins::Known(None) => none(t("Dafür braucht der Server eine neuere Version.", "This needs a newer version of the server.")),
            Logins::Known(Some(l)) => match l.get(id).and_then(|s| chrono::DateTime::from_timestamp(*s, 0)) {
                Some(at) => (at.with_timezone(&chrono::Local).format(&crate::i18n::date_time_format("%H:%M")).to_string(), String::new()),
                None => (
                    t("nicht erfasst", "not recorded").into(),
                    t("Keine Anmeldung, seit der Server sie aufzeichnet.", "No sign-in since the server started recording them.").into(),
                ),
            },
        }
    }
}

/// Darf das angemeldete Konto "Benutzerverwaltung" öffnen?
pub fn can_manage_users(app: &App) -> bool {
    app.db_ready() && app.db.file().is_some_and(|f| f.me().role == Role::Admin)
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=users`): zu den Konten der Demo (`seed_demo`) zwei mit
/// Startkennwort, eines davon ausgewählt. Wie `open_users` nur für Administratoren, sonst passiert
/// nichts.
pub fn demo_users(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        let pw = crate::dbfile::accounts::generate_start_password();
        let _ = ops.add_user(crate::i18n::sample("gast", "guest"), t("Gast", "Guest"), Role::Reader, Required { otp: true, keyfile: false }, &pw);
        let _ = ops.add_user(crate::i18n::sample("technik", "engineering"), t("Technik", "Engineering"), Role::Editor, Required::default(), &pw);
    }
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.users.iter().find(|u| u.username == crate::i18n::sample("gast", "guest")).map(|u| u.id.clone()) {
        d.select(&id);
    }
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=whosees`): was `leser` der Demo sieht, mit ein paar Ordnern mehr.
pub fn demo_who_sees(app: &mut App) {
    for (name, subs) in [(t("Kunden", "Customers"), ["Nord", "Süd"]), (t("Netzwerk", "Network"), ["Switches", "WLAN"])] {
        let f = crate::model::Folder::new(crate::model::ROOT_FOLDER, name);
        app.save_folder(f.clone());
        for s in subs {
            app.save_folder(crate::model::Folder::new(&f.id, s));
        }
    }
    if let Some(u) = app.db.file().and_then(|o| o.users().into_iter().find(|u| u.username == crate::app::demo_reader())) {
        let d = crate::dialogs::who_sees::WhoSeesDlg::new(app, &u);
        app.open_dialog(Box::new(d));
    }
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=userslogins`): Benutzerverwaltung wie am Server, mit erfundenen
/// letzten Anmeldungen.
pub fn demo_users_logins(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        let _ = ops.add_user(crate::i18n::sample("gast", "guest"), t("Gast", "Guest"), Role::Reader, Required { otp: true, keyfile: true }, &crate::dbfile::accounts::generate_start_password());
    }
    let mut d = UsersDlg::new(app);
    d.file_only = false;
    let now = chrono::Utc::now().timestamp();
    let ago = |name: &str| ["admin", crate::app::demo_editor()].iter().position(|n| *n == name).map(|i| now - 400 - i as i64 * 1_200_000);
    d.logins = Logins::Known(Some(d.users.iter().filter_map(|u| Some((u.id.clone(), ago(&u.username)?))).collect()));
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=usersdiscard`): `leser` der Demo gesperrt und ausgewählt, die
/// Rückfrage zum Verwerfen seines persönlichen Bereichs offen. Nur für Administratoren.
pub fn demo_users_discard(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        if let Some(u) = ops.users().into_iter().find(|u| u.username == crate::app::demo_reader()) {
            let _ = ops.update_user(&u.id, &u.display_name, u.role, AccountState::Blocked, u.required);
        }
    }
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.users.iter().find(|u| u.username == crate::app::demo_reader()).map(|u| u.id.clone()) {
        d.select(&id);
        d.confirm_discard = Some(id);
    }
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=takeover`): Notfallschlüssel in der Demo eingerichtet (die Datei
/// wird nirgends abgelegt), `leser` gesperrt und ausgewählt, nach "Persönlichen Bereich
/// übernehmen…" die Rückfrage offen. Nur für Administratoren.
pub fn demo_users_takeover(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        if ops.escrow_info().is_none() {
            let _ = ops.set_escrow(&crate::dbfile::escrow::new_escrow_file(), None);
        }
        if let Some(u) = ops.users().into_iter().find(|u| u.username == crate::app::demo_reader()) {
            let _ = ops.update_user(&u.id, &u.display_name, u.role, AccountState::Blocked, u.required);
        }
    }
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.users.iter().find(|u| u.username == crate::app::demo_reader()).map(|u| u.id.clone()) {
        d.select(&id);
        d.ask_takeover(app);
    }
    app.open_dialog(Box::new(d));
}

/// Knopf bei gesperrten Konten mit persönlichem Bereich.
pub fn takeover_label() -> &'static str {
    t("Persönlichen Bereich übernehmen…", "Take over personal area…")
}

/// Text der Rückfrage vor dem Übernehmen.
pub fn takeover_confirm_text(username: &str) -> String {
    tf(
        "Der Bereich von \"{}\" wird ein geschützter Ordner für die Administratoren, mit neuem Schlüssel. Danach lässt sich das Konto ohne Verwerfen entfernen. Gebraucht wird die Notfalldatei aus dem Tresor. Die Übernahme steht im Protokoll und lässt sich nicht rückgängig machen.",
        "The area of \"{}\" becomes a protected folder for the administrators, with a new key. The account can then be removed without discarding. This needs the emergency key file from the vault. The takeover is recorded in the audit log and cannot be undone.",
        &[username],
    )
}

/// Übernehmen ohne eingerichteten Notfallschlüssel.
pub fn no_escrow_text() -> &'static str {
    t(
        "Es ist kein Notfallschlüssel eingerichtet (Sicherheit > Notfallschlüssel). Ohne ihn lässt sich kein persönlicher Bereich übernehmen.",
        "No emergency key is set up (Security > Emergency key). Without it no personal area can be taken over.",
    )
}

fn takeover_hint() -> &'static str {
    t(
        "Mit der Notfalldatei der Firma (Sicherheit > Notfallschlüssel). Der Bereich wird ein geschützter Ordner für die Administratoren.",
        "With the company's emergency key file (Security > Emergency key). The area becomes a protected folder for the administrators.",
    )
}

/// Bildschirmfoto (REMOTEJECT_DIALOG=rekeydboffer): leser der Demo im Dialog gesperrt und gespeichert,
/// darunter das Angebot, den Datenbankschlüssel zu erneuern. Nur für Administratoren.
pub fn demo_users_offer(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.users.iter().find(|u| u.username == crate::app::demo_reader()).map(|u| u.id.clone()) {
        d.select(&id);
        d.e_state = AccountState::Blocked;
        d.save(app);
    }
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=userspause`): `bearbeiter` der Demo pausiert, beim `leser` der
/// Status "Pausiert" gewählt, noch nicht gespeichert. Nur für Administratoren.
pub fn demo_users_pause(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        if let Some(u) = ops.users().into_iter().find(|u| u.username == crate::app::demo_editor()) {
            let _ = ops.update_user(&u.id, &u.display_name, u.role, AccountState::Paused, u.required);
        }
    }
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.users.iter().find(|u| u.username == crate::app::demo_reader()).map(|u| u.id.clone()) {
        d.select(&id);
        d.e_state = AccountState::Paused;
    }
    app.open_dialog(Box::new(d));
}

/// Bildschirmfoto (`REMOTEJECT_DIALOG=superadminusers`): Notfallschlüssel in der Demo eingerichtet und
/// der Superadmin aktiviert (Notfalldatei und Schlüsseldatei werden nirgends abgelegt), in Benutzer
/// und Rollen ausgewählt. Nur für Administratoren.
pub fn demo_users_superadmin(app: &mut App) {
    if !can_manage_users(app) {
        return;
    }
    if let Some(ops) = app.db.file() {
        if ops.superadmin_info().is_none() {
            let escrow = crate::dbfile::escrow::new_escrow_file();
            let _ = ops.set_escrow(&escrow, None);
            let pw = crate::dbfile::accounts::generate_start_password();
            let _ = ops.activate_superadmin(&escrow, &pw, &crate::dbfile::crypto::random_bytes(32));
        }
    }
    app.reload_all();
    let mut d = UsersDlg::new(app);
    if let Some(id) = d.superadmin.clone() {
        d.select(&id);
    }
    app.open_dialog(Box::new(d));
}

/// Hinweis bei ausgewähltem Superadmin, dessen Felder gesperrt sind.
pub fn superadmin_hint() -> &'static str {
    t(
        "Das Notfallkonto der Firma. Ändern nur über Sicherheit > Superadmin neu einrichten… mit der Notfalldatei.",
        "The company's emergency account. Change it only via Security > Set up superadmin again… with the emergency key file.",
    )
}

/// Status eines Kontos für die Liste: Text, Farbe (`None` = normal), Zusätze.
fn account_state(u: &Account, pal: &crate::theme::Palette) -> (&'static str, Option<Color32>, String) {
    let (text, color) = if u.state == AccountState::Blocked {
        (u.state.label(), Some(pal.danger))
    } else if u.state == AccountState::Paused {
        (u.state.label(), Some(pal.warn))
    } else if u.must_change {
        (t("muss Kennwort ändern", "must change password"), Some(pal.warn))
    } else {
        (u.state.label(), None)
    };
    let mut extra = String::new();
    if u.uses_keyfile {
        extra += &format!(" · {}", t("Schlüsseldatei", "key file"));
    }
    if u.otp {
        extra += " · OTP";
    }
    let missing = missing_factors(u);
    if !missing.is_empty() {
        extra += &format!(" · {} {}", t("fehlt:", "missing:"), missing.join(", "));
    }
    (text, color, extra)
}

/// Was rechts steht.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    All,
    Role(Role),
    User(String),
}

/// Wohin es geht, sobald ungespeicherte Änderungen geklärt sind.
#[derive(Clone)]
enum Next {
    Show(Place),
    New,
    Close,
}

enum Press {
    Ok,
    Apply,
    Cancel,
}

/// Benutzerverwaltung: Konten im Baum, das gewählte zum Bearbeiten, neues Konto mit
/// Startkennwort (einmal in der Meldung angezeigt, nirgends gespeichert).
pub struct UsersDlg {
    pub users: Vec<Account>,
    pub sel: Option<String>,
    at: Place,
    /// Rechts stehen die Felder für ein neues Konto (`n_*`)
    pub is_new: bool,
    closed: Vec<Role>,
    search: String,
    /// Benutzernamen des neuen Kontos fokussieren
    focus: bool,
    /// Offene Rückfrage zu ungespeicherten Änderungen
    ask: Option<(Next, Rc<Cell<Option<Answer>>>)>,
    /// Die Meldung nennt ein Startkennwort: sie bleibt auch beim Wechsel auf ein anderes Konto
    keep_info: bool,
    /// Ordner mit dem Zugriff des gewählten Kontos, beim ersten Zeichnen ermittelt
    sees: Option<Vec<who_sees::Row>>,
    pub e_display: String,
    pub e_role: Role,
    pub e_state: AccountState,
    pub e_required: Required,
    /// Rückfrage "Kennwort zurücksetzen?" für dieses Konto offen
    pub confirm_reset: Option<String>,
    /// Rückfrage "OTP zurücksetzen?" für dieses Konto offen
    pub confirm_otp: Option<String>,
    /// Rückfrage "Konto entfernen" für dieses Konto offen
    pub confirm_remove: Option<String>,
    /// Danach, bei einem Konto mit persönlichem Bereich: Rückfrage "Bereich verwerfen?" offen
    pub confirm_discard: Option<String>,
    /// Rückfrage "Persönlichen Bereich übernehmen?" für dieses Konto offen
    pub confirm_takeover: Option<String>,
    pub n_user: String,
    pub n_display: String,
    pub n_role: Role,
    pub n_required: Required,
    /// Startkennwort des neuen Kontos, mit "Neu" neu erzeugt
    pub n_pw: String,
    pub info: Option<String>,
    pub error: Option<String>,
    /// Datenbankdatei ohne Server: Hinweis, dass weitere Konten erst nach dem Umzug benutzbar sind
    pub file_only: bool,
    /// Letzte Anmeldungen vom Server (Spalte nur dort)
    pub logins: Logins,
    /// Ordner, deren Schlüssel nach einem Entzug noch erneuert werden muss
    pub pending_rekey: usize,
    /// Gründe aus dem letzten Versuch, sie zu erneuern (je Ordner einer)
    pub rekey_reasons: Vec<String>,
    /// Angebot, den Datenbankschlüssel zu erneuern, nach dem Sperren oder Entfernen eines Kontos: die erste Zeile
    pub offer: Option<String>,
    /// Das Konto, auf das sich das Angebot bezieht (beim Sperren)
    offer_id: Option<String>,
    my_id: String,
    /// Konto-ID des Superadmin bei gültigem Eintrag (seine Zeile ist gesperrt); neu mit der Liste,
    /// nicht je Bild (die Gültigkeit kostet eine Signaturprüfung)
    pub superadmin: Option<String>,
}

impl UsersDlg {
    pub fn new(app: &App) -> Self {
        let ops = app.db.file();
        UsersDlg {
            users: ops.map(|f| f.users()).unwrap_or_default(),
            sel: None,
            at: Place::All,
            is_new: false,
            closed: Vec::new(),
            search: String::new(),
            focus: false,
            ask: None,
            keep_info: false,
            sees: None,
            e_display: String::new(),
            e_role: Role::Reader,
            e_state: AccountState::Active,
            e_required: Required::default(),
            confirm_reset: None,
            confirm_otp: None,
            confirm_remove: None,
            confirm_discard: None,
            confirm_takeover: None,
            n_user: String::new(),
            n_display: String::new(),
            n_role: Role::Reader,
            n_required: Required::default(),
            n_pw: crate::dbfile::accounts::generate_start_password(),
            info: None,
            error: None,
            file_only: app.db.remote().is_none(),
            logins: Logins::Unknown,
            pending_rekey: ops.map(|f| f.pending_rekey()).unwrap_or(0),
            rekey_reasons: Vec::new(),
            offer: None,
            offer_id: None,
            my_id: ops.map(|f| f.me().id).unwrap_or_default(),
            superadmin: protected_superadmin(app),
        }
    }

    /// "Jetzt erneuern": vorgemerkte Ordnerschlüssel erneuern, soweit es geht; was nicht geht,
    /// nennt der Hinweis mit Grund.
    pub fn retry_rekey(&mut self, app: &mut App) {
        let res = Self::ops(app).and_then(|o| o.retry_pending_rekey());
        match res {
            Ok((open, reasons)) => {
                self.pending_rekey = open;
                self.rekey_reasons = reasons;
                self.error = None;
                app.reload_all();
            }
            Err(e) => self.error = Some(e.text),
        }
    }

    /// Konto `id` auswählen: seine Werte in die Felder.
    pub fn select(&mut self, id: &str) {
        self.is_new = false;
        self.sees = None;
        let Some(u) = self.users.iter().find(|u| u.id == id) else {
            self.sel = None;
            self.at = Place::All;
            return;
        };
        self.sel = Some(u.id.clone());
        self.at = Place::User(u.id.clone());
        self.e_display = u.display_name.clone();
        self.e_role = u.role;
        self.e_state = u.state;
        self.e_required = u.required;
        self.confirm_reset = None;
        self.confirm_otp = None;
        self.confirm_remove = None;
        self.confirm_discard = None;
        self.confirm_takeover = None;
    }

    /// Steht rechts etwas, das noch nicht gespeichert ist?
    pub fn dirty(&self) -> bool {
        if self.is_new {
            return !self.n_user.trim().is_empty() || !self.n_display.trim().is_empty();
        }
        self.selected().is_some_and(|u| self.e_display != u.display_name || self.e_role != u.role || self.e_state != u.state || self.e_required != u.required)
    }

    /// "Neu": leere Felder, die Rolle aus dem Baum, sonst Leser.
    fn start_new(&mut self) {
        self.n_role = if let Place::Role(r) = self.at { r } else { Role::Reader };
        self.sel = None;
        self.at = Place::Role(self.n_role);
        self.is_new = true;
        self.focus = true;
        self.search.clear();
        self.n_user.clear();
        self.n_display.clear();
        self.n_required = Required::default();
        self.n_pw = crate::dbfile::accounts::generate_start_password();
    }

    /// Weiter ohne Rückfrage. `false`: das Fenster schließt.
    fn go(&mut self, next: Next) -> bool {
        self.error = None;
        if !self.keep_info {
            self.info = None;
        }
        match next {
            Next::Show(Place::User(id)) => self.select(&id),
            Next::Show(place) => {
                self.is_new = false;
                self.sel = None;
                self.at = place;
            }
            Next::New => self.start_new(),
            Next::Close => return false,
        }
        true
    }

    /// Weiter, vorher nach ungespeicherten Änderungen fragen.
    fn go_or_ask(&mut self, app: &mut App, next: Next) -> bool {
        if matches!(&next, Next::Show(p) if *p == self.at && !self.is_new) {
            return true;
        }
        if !self.dirty() {
            return self.go(next);
        }
        let text = match self.selected() {
            Some(u) => tf("\"{}\" hat ungespeicherte Änderungen.", "\"{}\" has unsaved changes.", &[&u.username]),
            None => t("Der neue Benutzer ist noch nicht angelegt.", "The new user has not been created yet.").to_string(),
        };
        let answer = Rc::new(Cell::new(None));
        app.open_dialog(Box::new(AskSave { text, answer: answer.clone() }));
        self.ask = Some((next, answer));
        true
    }

    /// Anlegen oder speichern, danach weiter. Das Fenster bleibt offen, solange es ein Startkennwort oder das
    /// Angebot zum Erneuern des Datenbankschlüssels zeigt.
    fn apply_then(&mut self, app: &mut App, next: Option<Next>) -> bool {
        let (new, offer) = (self.is_new, self.offer.clone());
        if new {
            self.add_user(app);
        } else {
            self.save(app);
        }
        let hold = new || (self.offer.is_some() && self.offer != offer);
        match next {
            _ if self.error.is_some() => true,
            None => true,
            Some(Next::Close) if hold => true,
            Some(next) => self.go(next),
        }
    }

    fn selected(&self) -> Option<&Account> {
        self.sel.as_ref().and_then(|s| self.users.iter().find(|u| &u.id == s))
    }

    /// Ergebnis einer Aktion zeigen, die Liste neu laden und die Auswahl behalten.
    fn done(&mut self, app: &App, res: Result<String, Fault>) {
        // Die Gründe gehören zum letzten "Jetzt erneuern"; nach jeder anderen Aktion sind sie überholt
        self.pending_rekey = app.db.file().map(|f| f.pending_rekey()).unwrap_or(0);
        self.rekey_reasons.clear();
        self.keep_info = false;
        match res {
            Ok(m) => {
                self.error = None;
                self.info = Some(m);
                self.users = app.db.file().map(|f| f.users()).unwrap_or_default();
                self.superadmin = protected_superadmin(app);
                if let Some(s) = self.sel.clone() {
                    self.select(&s);
                }
            }
            Err(e) => {
                self.info = None;
                // Ein anderer war schneller: seinen Stand zeigen, darauf baut der nächste Versuch auf
                if e.kind == crate::fault::Kind::Changed {
                    self.users = app.db.file().map(|f| f.users()).unwrap_or_default();
                    if let Some(s) = self.sel.clone() {
                        self.select(&s);
                    }
                }
                self.error = Some(e.text);
            }
        }
    }

    fn ops(app: &App) -> Result<&dyn crate::store::FileOps, Fault> {
        app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").into())
    }

    /// "Anwenden": die Felder des gewählten Kontos speichern.
    pub fn save(&mut self, app: &mut App) {
        let Some(u) = self.selected().cloned() else { return };
        // Das eigene Konto bleibt aktiv
        let state = if u.id == self.my_id { AccountState::Active } else { self.e_state };
        let res = Self::ops(app).and_then(|o| o.update_user_from(&u, &self.e_display, self.e_role, state, self.e_required)).map(|_| t("Gespeichert.", "Saved.").to_string());
        let res_ok = res.is_ok();
        let blocked = res_ok && u.state != AccountState::Blocked && state == AccountState::Blocked;
        // Rolle und Freigaben wirken auf den Baum (eigenes Konto) und auf die Rechte im Fenster
        if res_ok {
            app.reload_all();
        }
        self.done(app, res);
        // Der Zugang des Kontos zum alten Schlüssel bleibt, bis ein Administrator ihn erneuert
        if blocked {
            self.offer = Some(tf("Konto {} ist gesperrt.", "Account {} is blocked.", &[&u.username]));
            self.offer_id = Some(u.id.clone());
        } else if res_ok && state != AccountState::Blocked && self.offer_id.as_deref() == Some(u.id.as_str()) {
            // Wieder aktiv oder pausiert ohne Erneuern: das Angebot gälte nicht mehr
            self.offer = None;
            self.offer_id = None;
        }
    }

    /// "Kennwort zurücksetzen…": erst die Rückfrage (`reset_confirm_text`).
    pub fn ask_reset(&mut self) {
        self.confirm_reset = self.selected().filter(|u| u.id != self.my_id).map(|u| u.id.clone());
    }

    /// "Zurücksetzen" nach der Rückfrage: neues Startkennwort erzeugen und einmal anzeigen.
    pub fn reset_password(&mut self, app: &mut App) {
        let Some(u) = self.selected().cloned() else { return };
        if u.id == self.my_id {
            return self.done(app, Err(t("Das eigene Kennwort bitte unter Sicherheit > Eigenes Kennwort ändern.", "Please change your own password under Security > Change own password.").into()));
        }
        if self.confirm_reset.as_deref() != Some(u.id.as_str()) {
            return;
        }
        self.confirm_reset = None;
        let pw = crate::dbfile::accounts::generate_start_password();
        let res = Self::ops(app).and_then(|o| o.reset_password(&u.id, &pw)).map(|_| {
            tf(
                "Kennwort von \"{}\" zurückgesetzt. Neues Startkennwort: {} (Schlüsseldatei und OTP des Kontos sind aufgehoben, bei der nächsten Anmeldung muss es geändert werden).",
                "Password of \"{}\" reset. New start password: {} (key file and OTP of the account are cleared, it must be changed at the next sign-in).",
                &[&u.username, &pw],
            )
        });
        self.done(app, res);
        self.keep_info = self.info.is_some();
    }

    /// "OTP zurücksetzen…": erst die Rückfrage.
    pub fn ask_reset_otp(&mut self) {
        self.confirm_otp = self.selected().filter(|u| u.id != self.my_id && u.otp).map(|u| u.id.clone());
    }

    /// OTP abschalten nach der Rückfrage (etwa bei verlorenem Handy).
    pub fn reset_otp(&mut self, app: &mut App) {
        let Some(u) = self.selected().cloned() else { return };
        if self.confirm_otp.as_deref() != Some(u.id.as_str()) {
            return;
        }
        self.confirm_otp = None;
        let res = Self::ops(app).and_then(|o| o.reset_user_otp(&u.id)).map(|_| {
            t(
                "OTP für dieses Konto abgeschaltet. Es lässt sich unter Sicherheit > Anmeldung absichern neu einrichten.",
                "OTP turned off for this account. It can be set up again under Security > Secure sign-in.",
            )
            .to_string()
        });
        self.done(app, res);
    }

    /// "Konto entfernen…": erst die Rückfrage, nur für gesperrte Konten.
    pub fn ask_remove(&mut self) {
        if let Some(u) = self.selected().filter(|u| u.state == AccountState::Blocked && u.id != self.my_id) {
            self.confirm_remove = Some(u.id.clone());
            self.confirm_takeover = None;
        }
    }

    /// "Endgültig entfernen" nach der Rückfrage. Hat das Konto einen persönlichen Bereich, folgt
    /// erst die Rückfrage, ob er verworfen wird (`answer_discard`).
    pub fn remove(&mut self, app: &mut App) {
        let Some(u) = self.selected().cloned() else { return };
        if u.state != AccountState::Blocked {
            return self.done(app, Err(t("Nur gesperrte Konten lassen sich entfernen.", "Only blocked accounts can be removed.").into()));
        }
        if self.confirm_remove.as_deref() != Some(u.id.as_str()) {
            return;
        }
        self.confirm_remove = None;
        if u.has_area {
            self.confirm_discard = Some(u.id.clone());
            return;
        }
        self.finish_remove(app, &u, false);
    }

    /// Antwort auf "Persönlichen Bereich verwerfen?": Ja entfernt das Konto samt Bereich, Nein
    /// bricht das Entfernen ab (Konto und Bereich bleiben, nur ein Vermerk in der Statuszeile).
    /// Ohne Verwerfen lehnt auch der Speicher das Entfernen ab.
    pub fn answer_discard(&mut self, app: &mut App, discard: bool) {
        let Some(u) = self.selected().cloned() else { return };
        if self.confirm_discard.as_deref() != Some(u.id.as_str()) {
            return;
        }
        self.confirm_discard = None;
        if !discard {
            self.error = None;
            self.info = None;
            app.set_status(
                "Info",
                &tf(
                    "Konto \"{}\" nicht entfernt, sein persönlicher Bereich bleibt.",
                    "Account \"{}\" not removed, its personal area stays.",
                    &[&u.username],
                ),
            );
            return;
        }
        self.finish_remove(app, &u, true);
    }

    fn finish_remove(&mut self, app: &mut App, u: &Account, discard: bool) {
        // Vorher fragen: danach gibt es das Konto nicht mehr. Ein schon ausgesperrtes braucht kein Angebot
        let holds = Self::ops(app).is_ok_and(|o| o.holds_db_key(&u.id));
        let res = Self::ops(app)
            .and_then(|o| o.remove_user(&u.id, discard))
            .map(|n| tf("Konto entfernt (jetzt \"{}\"). Der Benutzername ist wieder frei.", "Account removed (now \"{}\"). The user name is free again.", &[&n]));
        let removed = res.is_ok();
        if removed {
            self.sel = None;
            self.at = Place::All;
        }
        self.done(app, res);
        if removed && holds {
            self.offer = Some(tf("Konto {} ist entfernt.", "Account {} is removed.", &[&u.username]));
            self.offer_id = None;
        }
    }

    /// "Persönlichen Bereich übernehmen…": erst die Rückfrage (`confirm_takeover`), denn die
    /// Übernahme lässt sich nicht rückgängig machen. Ist kein Notfallschlüssel eingerichtet, gleich
    /// der Hinweis darauf statt der Rückfrage.
    pub fn ask_takeover(&mut self, app: &App) {
        let Some(u) = self.selected().filter(|u| u.state == AccountState::Blocked && u.has_area && u.id != self.my_id).cloned() else { return };
        self.confirm_remove = None;
        if Self::ops(app).map_or(true, |o| o.escrow_info().is_none()) {
            self.confirm_takeover = None;
            return self.done(app, Err(no_escrow_text().into()));
        }
        self.error = None;
        self.info = None;
        self.confirm_takeover = Some(u.id);
    }

    /// "Übernehmen…" in der Rückfrage: Notfalldatei wählen, dann `take_over`. Ohne
    /// Notfallschlüssel erst gar keine Dateiauswahl.
    fn pick_takeover(&mut self, app: &mut App) {
        let Some(u) = self.selected().cloned() else { return };
        if self.confirm_takeover.as_deref() != Some(u.id.as_str()) {
            return;
        }
        self.confirm_takeover = None;
        if Self::ops(app).map_or(true, |o| o.escrow_info().is_none()) {
            return self.done(app, Err(no_escrow_text().into()));
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title(t("Notfalldatei wählen", "Choose emergency key file"))
            .add_filter(t("Notfalldatei (*.rdpmkey)", "Emergency key file (*.rdpmkey)"), &["rdpmkey"])
            .pick_file()
        else {
            return;
        };
        self.take_over(app, &path);
    }

    /// Persönlichen Bereich des ausgewählten gesperrten Kontos mit der Notfalldatei `path`
    /// übernehmen. Ergebnis im Dialog und in der Statuszeile, danach den Baum neu laden.
    pub fn take_over(&mut self, app: &mut App, path: &std::path::Path) {
        let Some(u) = self.selected().cloned() else { return };
        let res = std::fs::read(path)
            .map_err(|e| tf("Die Datei {} lässt sich nicht lesen: {}", "The file {} cannot be read: {}", &[&path.display().to_string(), &e.to_string()]).into())
            .and_then(|bytes| Self::ops(app).and_then(|o| o.takeover_personal_area(&u.id, &bytes)));
        let res = match res {
            Ok(id) => {
                app.reload_all();
                let name = app.folder(&id).map(|f| f.title().to_string()).unwrap_or_default();
                Ok(tf(
                    "Persönlichen Bereich von \"{}\" übernommen: jetzt der geschützte Ordner \"{}\" der Administratoren. Das Konto lässt sich nun ohne Verwerfen entfernen.",
                    "Personal area of \"{}\" taken over: now the protected folder \"{}\" of the administrators. The account can now be removed without discarding.",
                    &[&u.username, &name],
                ))
            }
            Err(e) => Err(e),
        };
        match &res {
            Ok(m) => app.set_status("Info", m),
            Err(e) => app.set_status("Warning", e),
        }
        self.done(app, res);
    }

    /// "Jetzt erneuern" im Angebot: Datenbankschlüssel erneuern, das Ergebnis steht wie jede andere
    /// Meldung im Dialog.
    pub fn renew_db_key(&mut self, app: &mut App) {
        self.offer = None;
        // Betrifft kein einzelnes Konto: was gerade in den Feldern steht, bleibt
        let draft = self.dirty().then(|| (self.e_display.clone(), self.e_role, self.e_state, self.e_required));
        let res = crate::dialogs::rekey_db::run(app);
        self.done(app, res.map_err(Fault::from));
        if let Some(d) = draft.filter(|_| self.sel.is_some()) {
            (self.e_display, self.e_role, self.e_state, self.e_required) = d;
        }
    }

    /// "Anlegen": die Meldung nennt das Startkennwort einmal, danach ist das neue Konto gewählt.
    pub fn add_user(&mut self, app: &mut App) {
        let name = self.n_user.trim().to_string();
        if name.is_empty() {
            return self.done(app, Err(t("Der Benutzername fehlt.", "The user name is missing.").into()));
        }
        let display = if self.n_display.trim().is_empty() { name.clone() } else { self.n_display.trim().to_string() };
        let pw = self.n_pw.clone();
        let res = Self::ops(app).and_then(|o| o.add_user(&name, &display, self.n_role, self.n_required, &pw)).map(|_| {
            tf(
                "Benutzer \"{}\" angelegt. Startkennwort: {} (bitte auf sicherem Weg weitergeben, bei der ersten Anmeldung muss es geändert werden).",
                "User \"{}\" created. Start password: {} (please pass it on securely, it must be changed at the first sign-in).",
                &[&name, &pw],
            )
        });
        let created = res.is_ok();
        if created {
            self.n_user.clear();
            self.n_display.clear();
            self.n_role = Role::Reader;
            self.n_required = Required::default();
            self.n_pw = crate::dbfile::accounts::generate_start_password();
        }
        self.done(app, res);
        if created {
            self.keep_info = true;
            if let Some(id) = self.users.iter().find(|u| u.username.eq_ignore_ascii_case(&name)).map(|u| u.id.clone()) {
                self.select(&id);
            }
        }
    }
}

/// Konto-ID des Superadmin, wenn sein Eintrag gilt (nur dann ist er geschützt).
fn protected_superadmin(app: &App) -> Option<String> {
    app.db.file().and_then(|f| f.superadmin_info()).filter(|i| i.valid).map(|i| i.id)
}

#[derive(Clone, Copy)]
enum UserAct {
    WhoSees,
    Rekey,
    OfferRenew,
    OfferLater,
    AskReset,
    Reset,
    CancelReset,
    AskResetOtp,
    ResetOtp,
    CancelResetOtp,
    AskRemove,
    Remove,
    CancelRemove,
    Discard(bool),
    AskTakeOver,
    TakeOver,
    CancelTakeOver,
}

/// Zum Angebot nach dem Sperren: was "Später" heißt.
pub fn later_hint() -> &'static str {
    t(
        "\"Später\": Das Konto bleibt gesperrt und lässt sich ohne neues Kennwort wieder aktivieren, solange niemand den Schlüssel erneuert.",
        "\"Later\": The account stays blocked and can be activated again without a new password as long as nobody renews the key.",
    )
}

/// Auswahl des Status
fn state_combo(ui: &mut egui::Ui, id: &str, state: &mut AccountState) {
    let name = |s: AccountState| match s {
        AccountState::Active => t("Aktiv", "Active"),
        AccountState::Paused => t("Pausiert", "Paused"),
        AccountState::Blocked => t("Gesperrt", "Blocked"),
    };
    let opts: Vec<(AccountState, String)> = AccountState::ALL.into_iter().map(|s| (s, name(s).to_string())).collect();
    crate::ui_util::combo(ui, id, 190.0, state, &opts);
}

/// Was der gewählte Status bedeutet, vor dem Speichern. Nur wenn er sich ändert.
pub fn state_hint(role: Role, old: AccountState, new: AccountState) -> Option<&'static str> {
    Some(match new {
        _ if new == old => return None,
        AccountState::Paused if old == AccountState::Active => t(
            "Keine Anmeldung mehr, bis du das Konto wieder aktivierst. Kennwort, OTP und Freigaben bleiben. Kein Schutz vor jemandem, dem du nicht mehr traust: die Kopie der Datenbank auf seinem PC bleibt lesbar. Dafür \"Gesperrt\" nehmen.",
            "No sign-in until you activate the account again. Password, OTP and access rights stay. This does not protect against someone you no longer trust: the copy of the database on their PC stays readable. Use \"Blocked\" for that.",
        ),
        AccountState::Blocked => t(
            "Keine Anmeldung mehr, und das Konto verliert alle Freigaben in geschützten Ordnern. Danach kannst du den Datenbankschlüssel erneuern.",
            "No sign-in any more, and the account loses all access rights in protected folders. Afterwards you can renew the database key.",
        ),
        _ if old == AccountState::Blocked && role == Role::Admin => t(
            "Als Administrator bekommt das Konto die geschützten Ordner zurück, auf die du selbst Zugriff hast.",
            "As an administrator the account gets back the protected folders you have access to yourself.",
        ),
        _ if old == AccountState::Blocked => t(
            "Die Freigaben in geschützten Ordnern sind seit dem Sperren weg und müssen neu vergeben werden.",
            "The access rights in protected folders are gone since the account was blocked and must be granted again.",
        ),
        _ => return None,
    })
}

/// Was die gewählte Rolle an den geschützten Ordnern ändert, vor dem Speichern. Nur wenn sie sich
/// ändert (`FileOps::update_user`).
pub fn role_hint(old: Role, new: Role) -> Option<&'static str> {
    Some(match new {
        _ if new == old => return None,
        Role::Admin => t(
            "Als Administrator bekommt das Konto alle geschützten Ordner, auf die du selbst Zugriff hast, und darf Benutzer verwalten.",
            "As an administrator the account gets all protected folders you have access to yourself and may manage users.",
        ),
        _ if old == Role::Admin => t(
            "Das Konto verliert alle Freigaben in geschützten Ordnern. Was es weiter sehen soll, muss danach neu freigegeben werden.",
            "The account loses all access rights in protected folders. What it should still see must be granted again afterwards.",
        ),
        Role::Reader => t(
            "Das Konto darf nur noch lesen, auch in geschützten Ordnern mit \"darf ändern\". Ausgenommen ist sein persönlicher Bereich.",
            "The account may only read from now on, also in protected folders with \"may edit\". Its personal area is not affected.",
        ),
        _ => return None,
    })
}

/// Rückfrage vor dem Zurücksetzen des Kennworts: was dem Konto verloren geht.
pub fn reset_confirm_text(u: &Account) -> String {
    let mut s = tf(
        "\"{}\" bekommt ein neues Startkennwort, das bisherige Kennwort gilt sofort nicht mehr. Schlüsseldatei und OTP des Kontos fallen weg, ebenso Freigaben an geschützten Ordnern, die du selbst nicht öffnen kannst.",
        "\"{}\" gets a new start password, the previous password stops working at once. The key file and OTP of the account are cleared, and so are access rights to protected folders you cannot open yourself.",
        &[&u.username],
    );
    if u.has_area {
        s += "\n\n";
        s += t(
            "Der persönliche Bereich des Kontos ist danach gesperrt. Öffnen kann ihn nur der Besitzer, mit seinem Wiederherstellungscode oder der Schlüsseldatei, an die der Bereich gebunden ist. Hat er beides nicht, bleibt höchstens die Übernahme mit dem Notfallschlüssel, falls dafür hinterlegt, sonst ist der Inhalt verloren. Bitte vorher nachfragen.",
            "The personal area of the account is locked afterwards. Only its owner can open it, with the recovery code or the key file the area is bound to. Without either of them only a takeover with the emergency key is left, if the area is stored for it, otherwise the content is lost. Please ask first.",
        );
    }
    s
}

/// Auswahl der Rolle
fn role_combo(ui: &mut egui::Ui, id: &str, role: &mut Role) {
    let opts: Vec<(Role, String)> = [Role::Admin, Role::Editor, Role::Reader].into_iter().map(|r| (r, r.label().to_string())).collect();
    crate::ui_util::combo(ui, id, 190.0, role, &opts);
}

/// Name einer Rolle über ihren Konten.
fn role_plural(role: Role) -> &'static str {
    match role {
        Role::Admin => t("Administratoren", "Administrators"),
        Role::Editor => t("Bearbeiter", "Editors"),
        Role::Reader => t("Leser", "Readers"),
    }
}

/// Was eine Rolle darf.
fn role_text(role: Role) -> &'static str {
    match role {
        Role::Admin => t("Darf alles, auch Einstellungen ändern, Ordner schützen und Benutzer verwalten.", "May do everything, including changing settings, protecting folders and managing users."),
        Role::Editor => t("Legt Ordner und Verbindungen an, ändert und löscht sie. In geschützten Ordnern nur mit Freigabe.", "Creates, changes and deletes folders and connections. In protected folders only with access rights."),
        Role::Reader => t("Sieht und startet Verbindungen. Ändern nur im eigenen persönlichen Bereich.", "Sees and starts connections. May only change things in the own personal area."),
    }
}

const ROLES: [Role; 3] = [Role::Admin, Role::Editor, Role::Reader];

/// Was dem Konto von seiner Pflicht noch fehlt.
fn missing_factors(u: &Account) -> Vec<&'static str> {
    [(u.required.otp && !u.otp, "OTP"), (u.required.keyfile && !u.uses_keyfile, t("Schlüsseldatei", "key file"))].into_iter().filter(|f| f.0).map(|f| f.1).collect()
}

/// Zusatz hinter dem Namen im Baum: nur, was vom gewöhnlichen aktiven Konto abweicht.
fn tree_note(u: &Account, pal: &crate::theme::Palette) -> (String, Color32) {
    let missing = missing_factors(u);
    match u.state {
        AccountState::Blocked => (u.state.label().into(), pal.danger),
        AccountState::Paused => (u.state.label().into(), pal.warn),
        AccountState::Active if u.must_change => (t("Startkennwort", "start password").into(), pal.warn),
        AccountState::Active if !missing.is_empty() => (format!("{} {}", t("fehlt:", "missing:"), missing.join(", ")), pal.warn),
        AccountState::Active => (String::new(), pal.text),
    }
}

fn weak(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).weak()).wrap());
}

const SIZE: egui::Vec2 = vec2(940.0, 640.0);
const MIN_SIZE: egui::Vec2 = vec2(720.0, 400.0);
const TREE_W: f32 = 236.0;
/// Abstand der Zeilen in der Übersicht
const ROW_GAP: f32 = 4.0;

impl UsersDlg {
    /// Der Baum links: Übersicht, darunter die Rollen mit ihren Konten.
    fn tree(&mut self, ui: &mut Ui, r: Rect, pal: &crate::theme::Palette) -> Option<Next> {
        let query = self.search.trim().to_lowercase();
        let mut next = None;
        frame::tree(ui, r, |ui| {
            let mut found = false;
            if query.is_empty() {
                let row = TreeRow { title: t("Übersicht", "Overview"), icon: &Glyph::Overview, indent: frame::ARROW, selected: self.at == Place::All && !self.is_new, open: None };
                if frame::tree_row(ui, &row).0.clicked() {
                    next = Some(Next::Show(Place::All));
                }
                found = true;
            }
            for role in ROLES {
                let title = role_plural(role);
                let all = title.to_lowercase().contains(&query);
                let mut rows: Vec<&Account> = self.users.iter().filter(|u| u.role == role && (all || u.username.to_lowercase().contains(&query) || u.display_name.to_lowercase().contains(&query))).collect();
                rows.sort_by(|a, b| natural_cmp(&a.username, &b.username));
                let fresh = self.is_new && self.n_role == role && query.is_empty();
                if rows.is_empty() && !all {
                    continue;
                }
                found = true;
                let open = !query.is_empty() || !self.closed.contains(&role);
                let row = TreeRow { title, icon: &Glyph::Users, indent: frame::ARROW, selected: self.at == Place::Role(role) && !self.is_new, open: (fresh || !rows.is_empty()).then_some(open) };
                let (resp, toggle) = frame::tree_row(ui, &row);
                if toggle {
                    match self.closed.iter().position(|c| *c == role) {
                        Some(i) => drop(self.closed.remove(i)),
                        None => self.closed.push(role),
                    }
                } else if resp.clicked() {
                    next = Some(Next::Show(Place::Role(role)));
                }
                if !open {
                    continue;
                }
                let indent = 2.0 * frame::ARROW + 4.0;
                for u in rows {
                    let (note, color) = tree_note(u, pal);
                    let selected = !self.is_new && self.sel.as_deref() == Some(u.id.as_str());
                    let resp = frame::tree_row_note(ui, &TreeRow { title: &u.username, icon: &Glyph::User, indent, selected, open: None }, &note, color).0;
                    if resp.clicked() {
                        next = Some(Next::Show(Place::User(u.id.clone())));
                    }
                    if u.display_name != u.username {
                        resp.on_hover_text(&u.display_name);
                    }
                }
                if fresh {
                    let name = if self.n_user.trim().is_empty() { t("(neu)", "(new)") } else { self.n_user.trim() };
                    frame::tree_row(ui, &TreeRow { title: name, icon: &Glyph::User, indent, selected: true, open: None });
                }
            }
            if !found {
                frame::nothing_found(ui);
            }
        });
        next
    }

    /// Was die ganze Datenbank betrifft, steht über jeder Seite.
    fn notices(&mut self, ui: &mut Ui, pal: &crate::theme::Palette) -> Option<UserAct> {
        let mut act = None;
        if let Some(line) = &self.offer {
            ui_util::group_box(ui, t("Datenbankschlüssel erneuern?", "Renew database key?"), |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(line.as_str()).strong().color(pal.danger));
                ui.add(egui::Label::new(crate::dialogs::rekey_db::confirm_text()).wrap());
                if self.offer_id.is_some() {
                    ui.add_space(4.0);
                    weak(ui, later_hint());
                }
                ui.add_space(6.0);
                ui_util::footer_row(ui, |ui| {
                    let (r, l) = ui_util::main_and_cancel(ui, t("Jetzt erneuern", "Renew now"), true, t("Später", "Later"));
                    if r.clicked() {
                        act = Some(UserAct::OfferRenew);
                    }
                    if l.clicked() {
                        act = Some(UserAct::OfferLater);
                    }
                });
            });
        }
        if self.pending_rekey > 0 {
            ui.add(
                egui::Label::new(
                    RichText::new(tf(
                        "Für {} Ordner wird der Schlüssel erneuert, sobald sich alle Mitglieder einmal angemeldet haben. Pausierte dafür kurz aktivieren.",
                        "For {} folders the key is renewed as soon as all members have signed in once. Activate paused ones briefly for that.",
                        &[&self.pending_rekey.to_string()],
                    ))
                    .color(pal.warn),
                )
                .wrap(),
            );
            if ui.button(t("Jetzt erneuern", "Renew now")).on_hover_text(t("Versucht es sofort und nennt, woran es noch hängt.", "Tries it right away and names what is still missing.")).clicked() {
                act = Some(UserAct::Rekey);
            }
            for r in &self.rekey_reasons {
                weak(ui, r);
            }
        }
        act
    }

    /// Übersicht über alle Konten oder die einer Rolle.
    fn overview(&self, ui: &mut Ui, pal: &crate::theme::Palette, only: Option<Role>) -> Option<Next> {
        let mut next = None;
        match only {
            Some(role) => weak(ui, role_text(role)),
            None => weak(ui, t("Wer was in dieser Datenbank darf. Jede Änderung hier wird protokolliert.", "Who may do what in this database. Every change here is logged.")),
        }
        if self.file_only {
            self.file_note(ui, pal);
        }
        let mut users: Vec<&Account> = self.users.iter().filter(|u| only.is_none_or(|r| u.role == r)).collect();
        users.sort_by(|a, b| natural_cmp(&a.username, &b.username));
        frame::section(ui, &tf("Konten ({})", "Accounts ({})", &[&users.len().to_string()]));
        // Letzte Anmeldung kennt nur ein Server
        let n = if self.file_only { 4 } else { 5 };
        let heads = [t("Benutzername", "User name"), t("Anzeigename", "Display name"), t("Rolle", "Role"), t("Status", "Status"), t("Letzte Anmeldung", "Last sign-in")];
        let cols = crate::tabs::logbook::columns(ui.available_width(), if self.file_only { &[1.0, 1.0, 1.0, 2.6] } else { &[1.05, 1.0, 0.98, 2.55, 1.2] });
        // Alle Zeilen ohne eigenen Rollbalken, gerollt wird die Seite. So weit reichen auch die Spaltenlinien
        let height = users.len().max(1) as f32 * (22.0 + ROW_GAP);
        egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, pal.grid_line)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = ROW_GAP;
            crate::tabs::logbook::table(ui, "users_table", cols, height)
                .vscroll(false)
                .header(24.0, |mut head| {
                    for name in &heads[..n] {
                        head.col(|ui| {
                            crate::tabs::logbook::head_cell(ui, pal, name, None);
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, users.len(), |mut row| {
                        let u = users[row.index()];
                        row.col(|ui| crate::tabs::logbook::text_cell(ui, &u.username));
                        row.col(|ui| crate::tabs::logbook::text_cell(ui, &u.display_name));
                        row.col(|ui| crate::tabs::logbook::text_cell(ui, u.role.label()));
                        row.col(|ui| {
                            let (text, color, extra) = account_state(u, pal);
                            let font = egui::TextStyle::Body.resolve(ui.style());
                            let mut job = egui::text::LayoutJob::default();
                            job.append(text, 0.0, egui::TextFormat::simple(font.clone(), color.unwrap_or(ui.visuals().text_color())));
                            job.append(&extra, 0.0, egui::TextFormat::simple(font, pal.text_weak));
                            ui.add(egui::Label::new(job).selectable(false).truncate());
                        });
                        if !self.file_only {
                            let (text, why) = self.logins.cell(&u.id);
                            row.col(|ui| {
                                let r = ui.add(egui::Label::new(text).selectable(false).truncate());
                                if !why.is_empty() {
                                    r.on_hover_text(why);
                                }
                            });
                        }
                        if row.response().clicked() {
                            next = Some(Next::Show(Place::User(u.id.clone())));
                        }
                    });
                });
        });
        if only.is_none() {
            frame::section(ui, t("Rollen", "Roles"));
            for role in ROLES {
                ui.add(egui::Label::new(format!("{}: {}", role.label(), role_text(role))).wrap());
            }
        }
        next
    }

    fn file_note(&self, ui: &mut Ui, pal: &crate::theme::Palette) {
        let text = t(
            "Diese Datenbank ist eine Datei ohne Server. Weitere Konten sind erst nach dem Umzug auf den Server (Datei > Auf Server umziehen) benutzbar; anlegen geht schon jetzt.",
            "This database is a file without a server. Further accounts can only be used after moving it to the server (File > Move to server); creating them works already.",
        );
        ui.add(egui::Label::new(RichText::new(text).color(pal.warn)).wrap());
    }

    /// Felder für ein neues Konto.
    fn new_page(&mut self, ui: &mut Ui, pal: &crate::theme::Palette) {
        if self.file_only {
            self.file_note(ui, pal);
        }
        frame::section(ui, t("Konto", "Account"));
        let focus = std::mem::take(&mut self.focus);
        field(ui, t("Benutzername", "User name"), |ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.n_user).desired_width(FIELD_W));
            if focus {
                r.request_focus();
            }
        });
        field(ui, t("Anzeigename", "Display name"), |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.n_display).hint_text(self.n_user.trim()).desired_width(FIELD_W));
        });
        field(ui, t("Rolle", "Role"), |ui| role_combo(ui, "users-nrole", &mut self.n_role));
        weak(ui, role_text(self.n_role));
        frame::section(ui, t("Anmeldung", "Sign-in"));
        field(ui, t("Pflicht", "Required"), |ui| {
            ui.checkbox(&mut self.n_required.otp, "OTP");
            ui.checkbox(&mut self.n_required.keyfile, t("Schlüsseldatei", "Key file"));
        });
        field(ui, t("Startkennwort", "Start password"), |ui| {
            ui.label(RichText::new(&self.n_pw).monospace());
            if ui.small_button(t("Anderes", "Another")).on_hover_text(t("Erzeugt ein anderes Startkennwort.", "Creates another start password.")).clicked() {
                self.n_pw = crate::dbfile::accounts::generate_start_password();
            }
        });
        weak(
            ui,
            t(
                "Das Startkennwort bitte auf sicherem Weg weitergeben. Es muss bei der ersten Anmeldung geändert werden, verlangte Faktoren werden direkt danach eingerichtet.",
                "Please pass the start password on securely. It must be changed at the first sign-in, required factors are set up right after.",
            ),
        );
    }

    /// Alles zum gewählten Konto: Konto, Anmeldung, Zugriff, Ausscheiden.
    fn account_page(&mut self, ui: &mut Ui, app: &App, pal: &crate::theme::Palette, u: &Account) -> Option<UserAct> {
        let mut act = None;
        let me = u.id == self.my_id;
        // Der Superadmin bleibt aktiver Administrator; ändern darf ihn nur er selbst
        let is_super = self.superadmin.as_deref() == Some(u.id.as_str());
        let locked = is_super && !me;
        // Was sofort gilt, lädt die Felder neu: erst die Änderungen anwenden
        let dirty = self.dirty();
        let first_apply = dirty.then(|| t("Erst die Änderungen anwenden.", "Apply the changes first."));
        if locked {
            weak(ui, superadmin_hint());
        }
        frame::section(ui, t("Konto", "Account"));
        field(ui, t("Benutzername", "User name"), |ui| {
            ui.label(&u.username);
            if me {
                ui.label(RichText::new(t("(du)", "(you)")).weak());
            }
        });
        field(ui, t("Anzeigename", "Display name"), |ui| {
            ui.add_enabled(!locked, egui::TextEdit::singleline(&mut self.e_display).desired_width(FIELD_W));
        });
        field(ui, t("Rolle", "Role"), |ui| {
            ui.add_enabled_ui(!is_super, |ui| role_combo(ui, "users-erole", &mut self.e_role)).response.on_disabled_hover_text(t("Der Superadmin bleibt immer aktiver Administrator.", "The superadmin always remains an active administrator."));
        });
        if let Some(hint) = role_hint(u.role, self.e_role).filter(|_| !is_super) {
            weak(ui, hint);
        }
        field(ui, t("Status", "Status"), |ui| {
            ui.add_enabled_ui(!me && !is_super, |ui| state_combo(ui, "users-estate", &mut self.e_state)).response.on_disabled_hover_text(if is_super {
                t("Der Superadmin bleibt immer aktiver Administrator.", "The superadmin always remains an active administrator.")
            } else {
                t("Du kannst dich nicht selbst pausieren oder sperren.", "You cannot pause or block yourself.")
            });
        });
        if let Some(hint) = state_hint(self.e_role, u.state, self.e_state).filter(|_| !me && !is_super) {
            weak(ui, hint);
        }
        if !self.file_only {
            let (text, why) = self.logins.cell(&u.id);
            field(ui, t("Letzte Anmeldung", "Last sign-in"), |ui| {
                let r = ui.label(text);
                if !why.is_empty() {
                    r.on_hover_text(why);
                }
            });
        }

        frame::section(ui, t("Anmeldung", "Sign-in"));
        field(ui, t("Pflicht", "Required"), |ui| {
            ui.add_enabled_ui(!locked, |ui| {
                ui.checkbox(&mut self.e_required.otp, "OTP");
                if is_super {
                    // Der Superadmin braucht immer seine Schlüsseldatei: fest angehakt, nicht an `e_required` gebunden
                    let mut fest = true;
                    ui.add_enabled(false, egui::Checkbox::new(&mut fest, t("Schlüsseldatei", "Key file")))
                        .on_disabled_hover_text(t("Der Superadmin meldet sich immer mit seiner Schlüsseldatei an.", "The superadmin always signs in with its key file."));
                } else {
                    ui.checkbox(&mut self.e_required.keyfile, t("Schlüsseldatei", "Key file"));
                }
            });
        });
        field(ui, t("Eingerichtet", "Set up"), |ui| {
            let has: Vec<&str> = [(true, if u.must_change { t("Startkennwort", "start password") } else { t("Kennwort", "password") }), (u.uses_keyfile, t("Schlüsseldatei", "key file")), (u.otp, "OTP")].into_iter().filter(|h| h.0).map(|h| h.1).collect();
            ui.label(has.join(", "));
            let missing = missing_factors(u);
            if !missing.is_empty() {
                ui.label(RichText::new(format!("{} {}", t("fehlt:", "missing:"), missing.join(", "))).color(pal.warn));
            }
        });
        let own_pw = me.then(|| t("Das eigene Kennwort unter Sicherheit > Eigenes Kennwort ändern.", "Change your own password under Security > Change own password."));
        let no_reset = locked.then(superadmin_hint).or(own_pw).or(first_apply);
        ui.horizontal(|ui| {
            let r = ui.add_enabled(no_reset.is_none(), egui::Button::new(t("Kennwort zurücksetzen…", "Reset password…"))).on_hover_text(t("Erzeugt ein neues Startkennwort und hebt Schlüsseldatei und OTP auf.", "Creates a new start password and clears key file and OTP."));
            if ui_util::why(r, no_reset).clicked() {
                act = Some(UserAct::AskReset);
            }
            if u.otp && !me && !locked {
                let r = ui.add_enabled(!dirty, egui::Button::new(t("OTP zurücksetzen…", "Reset OTP…"))).on_hover_text(t("Etwa bei verlorenem Handy.", "For example after losing the phone."));
                if ui_util::why(r, first_apply).clicked() {
                    act = Some(UserAct::AskResetOtp);
                }
            }
        });
        let open = |ask: &Option<String>| ask.as_deref() == Some(u.id.as_str());
        if open(&self.confirm_reset) {
            let (go, back) = (UserAct::Reset, UserAct::CancelReset);
            act = ask_box(ui, pal, t("Kennwort zurücksetzen?", "Reset password?"), &reset_confirm_text(u), &Glyph::Save, t("Zurücksetzen", "Reset"), !dirty, go, back).or(act);
        }
        if open(&self.confirm_otp) {
            let text = tf(
                "\"{}\" meldet sich danach ohne OTP an, bis es neu eingerichtet ist. Ist OTP Pflicht, verlangt es die nächste Anmeldung.",
                "\"{}\" then signs in without OTP until it is set up again. If OTP is required, the next sign-in asks for it.",
                &[&u.username],
            );
            act = ask_box(ui, pal, t("OTP zurücksetzen?", "Reset OTP?"), &text, &Glyph::Save, t("Zurücksetzen", "Reset"), !dirty, UserAct::ResetOtp, UserAct::CancelResetOtp).or(act);
        }

        frame::section(ui, t("Zugriff", "Access"));
        if self.sees.is_none() {
            self.sees = Some(who_sees::rows(app, u));
        }
        let rows = self.sees.as_deref().unwrap_or_default();
        let seen = rows.iter().filter(|r| r.access != Access::None).count();
        ui.horizontal(|ui| {
            ui.label(tf("Sieht {} von {} Ordnern.", "Sees {} of {} folders.", &[&seen.to_string(), &rows.len().to_string()]));
            if ui.button(t("Sichtbare Ordner…", "Visible folders…")).on_hover_text(t("Zeigt, welche Ordner das Konto sieht und ändern darf.", "Shows which folders the account sees and may edit.")).clicked() {
                act = Some(UserAct::WhoSees);
            }
        });
        weak(ui, t("Vergeben werden Rechte am Ordner: Rechtsklick auf den Ordner > \"Rechte am Ordner\".", "Access rights are granted at the folder: right-click the folder > \"Folder permissions\"."));

        if me || is_super {
            return act;
        }
        frame::section(ui, t("Ausscheiden", "Leaving"));
        if u.state != AccountState::Blocked {
            weak(
                ui,
                t(
                    "Verlässt jemand die Firma: oben den Status auf Gesperrt stellen und anwenden. Danach lassen sich hier der persönliche Bereich übernehmen und das Konto entfernen.",
                    "If someone leaves the company: set the status above to Blocked and apply. Afterwards the personal area can be taken over and the account removed here.",
                ),
            );
            return act;
        }
        if open(&self.confirm_discard) {
            let text = tf(
                "\"{}\" hat einen persönlichen Bereich, den ohne die Notfalldatei niemand sonst öffnen kann. Verwerfen löscht ihn samt allen Ordnern, Verbindungen, Anmeldedaten und Einstellungen darin endgültig. Entfernt wird das Konto erst, wenn der Bereich übernommen oder verworfen ist: zum Übernehmen \"Nein\" und dann \"Persönlichen Bereich übernehmen…\".",
                "\"{}\" has a personal area nobody else can open without the emergency key file. Discarding deletes it permanently with all folders, connections, credentials and settings in it. The account is only removed once the area is taken over or discarded: to take it over, \"No\" and then \"Take over personal area…\".",
                &[&u.username],
            );
            ui.label(RichText::new(t("Persönlichen Bereich verwerfen?", "Discard personal area?")).strong().color(pal.danger));
            ui.add(egui::Label::new(RichText::new(text).color(pal.danger)).wrap());
            ui_util::footer_row(ui, |ui| {
                let r = ui_util::button_group(ui, &[(&Glyph::Delete, t("Ja, verwerfen", "Yes, discard"), !dirty), (&Glyph::Cancel, t("Nein", "No"), true)]);
                if r[0].clicked() {
                    act = Some(UserAct::Discard(true));
                }
                if r[1].clicked() {
                    act = Some(UserAct::Discard(false));
                }
            });
        } else if open(&self.confirm_takeover) {
            act = ask_box(ui, pal, t("Persönlichen Bereich übernehmen?", "Take over personal area?"), &takeover_confirm_text(&u.username), &Glyph::Save, t("Übernehmen…", "Take over…"), !dirty, UserAct::TakeOver, UserAct::CancelTakeOver).or(act);
        } else if open(&self.confirm_remove) {
            let text = tf(
                "\"{}\" endgültig entfernen? Der Name wird frei, alle Schlüssel des Kontos werden gelöscht. Das lässt sich nicht rückgängig machen.",
                "Remove \"{}\" permanently? The name becomes free, all keys of the account are deleted. This cannot be undone.",
                &[&u.username],
            );
            act = ask_box(ui, pal, t("Konto entfernen?", "Remove account?"), &text, &Glyph::Delete, t("Endgültig entfernen", "Remove permanently"), !dirty, UserAct::Remove, UserAct::CancelRemove).or(act);
        } else {
            ui.horizontal(|ui| {
                if u.has_area && ui_util::why(ui.add_enabled(!dirty, egui::Button::new(takeover_label())).on_hover_text(takeover_hint()), first_apply).clicked() {
                    act = Some(UserAct::AskTakeOver);
                }
                let r = ui
                    .add_enabled(!dirty, egui::Button::new(t("Konto entfernen…", "Remove account…")))
                    .on_hover_text(t("Der Name wird frei, das Konto lässt sich nie wieder öffnen. Im Protokoll bleibt es erhalten.", "The name becomes free, the account can never be opened again. It stays in the changelog."));
                if ui_util::why(r, first_apply).clicked() {
                    act = Some(UserAct::AskRemove);
                }
            });
        }
        act
    }

    fn run(&mut self, app: &mut App, act: UserAct) {
        match act {
            UserAct::WhoSees => {
                if let Some(u) = self.selected() {
                    let d = who_sees::WhoSeesDlg::new(app, u);
                    app.open_dialog(Box::new(d));
                }
            }
            UserAct::Rekey => self.retry_rekey(app),
            UserAct::OfferRenew => self.renew_db_key(app),
            UserAct::OfferLater => self.offer = None,
            UserAct::AskReset => self.ask_reset(),
            UserAct::CancelReset => self.confirm_reset = None,
            UserAct::Reset => self.reset_password(app),
            UserAct::AskResetOtp => self.ask_reset_otp(),
            UserAct::CancelResetOtp => self.confirm_otp = None,
            UserAct::ResetOtp => self.reset_otp(app),
            UserAct::AskRemove => self.ask_remove(),
            UserAct::Remove => self.remove(app),
            UserAct::CancelRemove => self.confirm_remove = None,
            UserAct::Discard(yes) => self.answer_discard(app, yes),
            UserAct::AskTakeOver => self.ask_takeover(app),
            UserAct::TakeOver => self.pick_takeover(app),
            UserAct::CancelTakeOver => self.confirm_takeover = None,
        }
    }
}

const FIELD_W: f32 = 260.0;

/// Rückfrage auf der Seite: Überschrift, Text, darunter ausführen und abbrechen.
#[allow(clippy::too_many_arguments)]
fn ask_box(ui: &mut Ui, pal: &crate::theme::Palette, title: &str, text: &str, icon: &Glyph, go: &str, on: bool, yes: UserAct, no: UserAct) -> Option<UserAct> {
    ui.label(RichText::new(title).strong().color(pal.danger));
    ui.add(egui::Label::new(text).wrap());
    let r = ui_util::footer_row(ui, |ui| ui_util::button_group(ui, &[(icon, go, on), (&Glyph::Cancel, t("Abbrechen", "Cancel"), true)]));
    if r[0].clicked() {
        return Some(yes);
    }
    r[1].clicked().then_some(no)
}

impl DialogView for UsersDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        if !can_manage_users(app) {
            return false;
        }
        self.logins.update();
        let pal = app.pal;
        let title = match (self.is_new, &self.at, self.selected()) {
            (true, ..) => t("Neuer Benutzer", "New user").to_string(),
            (_, _, Some(u)) if self.superadmin.as_deref() == Some(u.id.as_str()) => format!("{} ({})", u.username, t("Superadmin", "Superadmin")),
            (_, _, Some(u)) => format!("{} ({}, {})", u.username, u.role.label(), account_state(u, &pal).0),
            (_, Place::Role(r), _) => role_plural(*r).to_string(),
            _ => t("Übersicht", "Overview").to_string(),
        };
        let mut open = true;
        let (mut act, mut next, mut button) = (None, None, None);
        let dirty = self.dirty();
        let win = ui_util::SizedWindow { id: "users-dlg", key: "UsersSize", icon: Glyph::Users, title: t("Benutzerverwaltung", "User management"), size: SIZE, min: MIN_SIZE };
        win.show(ctx, app, &mut open, |ui, size, app| {
            let (all, _) = ui.allocate_exact_size(size, Sense::hover());
            let line = Rect::from_min_max(pos2(all.left(), all.bottom() - frame::BUTTON_H), all.max);
            let mut body = Rect::from_min_max(all.min, pos2(all.right(), line.top() - frame::GAP));
            // Meldungen fest über den Knöpfen: ein Startkennwort steht nur hier und darf nicht aus dem Bild rollen
            let font = egui::TextStyle::Body.resolve(ui.style());
            for (text, color) in [(&self.error, pal.danger), (&self.info, pal.text)] {
                let Some(text) = text else { continue };
                let h = ui.painter().layout(text.clone(), font.clone(), color, body.width() - 20.0).size().y + 12.0;
                let r = Rect::from_min_max(pos2(body.left(), body.bottom() - h), body.max);
                ui.painter().rect(r, 0.0, pal.grid_bg, egui::Stroke::new(1.0, if color == pal.danger { color } else { pal.border }), egui::StrokeKind::Inside);
                frame::area(ui, r.shrink2(vec2(10.0, 6.0))).add(egui::Label::new(RichText::new(text).color(color)).wrap());
                body.max.y = r.top() - frame::GAP;
            }
            let (left, page) = ui_util::split_kept(ui, app, "UsersTree", body, TREE_W);
            frame::search_field(&mut frame::area(ui, Rect::from_min_size(left.min, vec2(left.width(), frame::FIELD_H))), &mut self.search);
            let tree = Rect::from_min_max(pos2(left.left(), left.top() + frame::FIELD_H + frame::GAP), left.max);
            next = self.tree(ui, tree, &pal);
            // Ein neues Angebot beginnt oben, auch wenn weiter unten gerollt war
            let key = ("users-page", self.is_new, format!("{:?}", self.at), self.offer.is_some());
            frame::page_frame(ui, page, &title, key, |ui| {
                act = self.notices(ui, &pal);
                match self.selected().cloned().filter(|_| !self.is_new) {
                    _ if self.is_new => self.new_page(ui, &pal),
                    Some(u) => {
                        // Je Konto eigene Kennungen: sonst holte Strg+Z Text aus dem vorigen Konto zurück
                        let a = ui.push_id(&u.id, |ui| self.account_page(ui, app, &pal, &u)).inner;
                        act = act.take().or(a);
                    }
                    None => {
                        let only = if let Place::Role(r) = &self.at { Some(*r) } else { None };
                        next = self.overview(ui, &pal, only).or(next.take());
                    }
                }
            });
            let named = !self.n_user.trim().is_empty();
            let labels: &[(Glyph, &str, bool)] = &if self.is_new {
                vec![(Glyph::Save, t("Anlegen", "Create"), named), (Glyph::Cancel, t("Abbrechen", "Cancel"), true)]
            } else {
                vec![(Glyph::Save, "OK", true), (Glyph::Cancel, t("Abbrechen", "Cancel"), true), (Glyph::Save, t("Anwenden", "Apply"), dirty)]
            };
            let r = frame::buttons(ui, line, labels, |ui| {
                if ui_util::icon_button_sized(ui, Glyph::New, t("Neu", "New"), !self.is_new, vec2(84.0, frame::BUTTON_H)).clicked() {
                    next = Some(Next::New);
                }
            });
            // Strg+S im obersten Dialog wie in den anderen Dialogen
            let top = ui.memory(|m| m.top_modal_layer()).is_none_or(|l| l == ui.layer_id());
            let key = top && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S));
            if self.is_new {
                ui_util::why(r[0].clone(), ui_util::missing(&[(!named, t("Benutzername", "User name"))]).as_deref());
            } else {
                ui_util::why(r[2].clone(), (!dirty).then(|| t("Nichts geändert.", "Nothing changed.")));
            }
            button = if r[1].clicked() {
                Some(Press::Cancel)
            } else if r[0].clicked() {
                Some(if self.is_new { Press::Apply } else { Press::Ok })
            } else if r.get(2).is_some_and(|r| r.clicked()) || (key && dirty) {
                Some(Press::Apply)
            } else {
                None
            };
        });
        if let Some(act) = act {
            self.run(app, act);
        }
        match button {
            Some(Press::Cancel) => return false,
            Some(Press::Ok) if !dirty => return false,
            Some(Press::Ok) => return self.apply_then(app, Some(Next::Close)),
            Some(Press::Apply) => return self.apply_then(app, None),
            None => {}
        }
        if !open {
            next = Some(Next::Close);
        }
        let mut keep = true;
        if let Some(next) = next.filter(|_| self.ask.is_none()) {
            keep = self.go_or_ask(app, next);
        }
        match self.ask.as_ref().map(|(_, a)| (a.get(), Rc::strong_count(a))) {
            Some((Some(Answer::Save), _)) => {
                let next = self.ask.take().map(|(n, _)| n);
                keep = self.apply_then(app, next);
            }
            Some((Some(Answer::Discard), _)) => {
                if let Some((next, _)) = self.ask.take() {
                    keep = self.go(next);
                }
            }
            Some((Some(Answer::Back), _)) | Some((None, 1)) => self.ask = None,
            _ => {}
        }
        keep
    }

    #[cfg(test)]
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}
