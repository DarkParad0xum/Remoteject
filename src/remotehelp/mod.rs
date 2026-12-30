//! Abschnitt "Remotehilfe" im Verbindungsbaum: Computer aus OUs (`ad`), wer daran angemeldet ist
//! (`who`), Remoteunterstützung anbieten (`plugins::msra`), Zeilen im Baum (`tree`). Computer und
//! Benutzer stehen nur im Speicher, im Logbuch nur der Name des PCs beim Verbinden.

pub mod ad;
pub mod tree;
pub mod who;

use crate::app::App;
use crate::i18n::{t, tf};
use crate::wts::WtsCred;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use who::{Ask, Probe, Seen};

/// So oft werden die Computer aus dem AD neu gelesen, nach einem Fehler früher
const RELOAD: Duration = Duration::from_secs(1800);
const RETRY: Duration = Duration::from_secs(300);
/// So viele Sekunden gilt, wer an einem PC angemeldet ist, danach wird neu gefragt: ab Werk und was sich einstellen lässt
const EVERY: u32 = 60;
pub const EVERY_RANGE: std::ops::RangeInclusive<u32> = 30..=3600;
/// Mit hinterlegtem Konto: so frisch muss die Liste aus dem AD sein, bevor die PCs gefragt werden
const CHECKED: Duration = Duration::from_secs(60);
/// Zugeklappter Abschnitt und aufgeklappte Ordner, lokal wie bei RustDesk
const COLLAPSED: &str = "~remotehelp-collapsed";
const FOLDER_OPEN: &str = "~remotehelp-ou:";

pub fn title() -> &'static str {
    t("Remotehilfe", "Remote help")
}

/// AD-Konto für PCs außerhalb der Domäne, je Konto versiegelt in `user_prefs`. Leer: die Windows-Anmeldung.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    /// `FIRMA\anna`, `anna@firma.local` oder nur `anna`
    pub user: String,
    pub password: String,
    /// Domänencontroller, Name oder IP, mehrere mit Komma; leer: aus dem DNS
    #[serde(skip_serializing_if = "String::is_empty")]
    pub server: String,
}

/// Ohne Kennwort, damit es in keiner Ausgabe mit `{:?}` landet.
impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("user", &self.user).field("password", &if self.password.is_empty() { "" } else { "***" }).field("server", &self.server).finish()
    }
}

impl Account {
    pub fn complete(&self) -> bool {
        !self.user.trim().is_empty() && !self.password.is_empty()
    }

    /// Anmeldedaten fürs Netz, `None` ohne vollständiges Konto. Ein Name ohne Domäne gehört zur Domäne der ersten OU.
    pub fn cred(&self, ou: &str) -> Option<WtsCred> {
        let user = self.user.trim();
        let domain = if user.contains(['\\', '@']) { String::new() } else { ad::ous(ou).first().map(|o| ad::domain(o)).unwrap_or_default() };
        self.complete().then(|| WtsCred { user: user.to_string(), domain, password: self.password.clone() })
    }
}

/// Computer aus dem AD.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Pc {
    pub name: String,
    /// dNSHostName, darf fehlen
    pub host: String,
    pub description: String,
    pub os: String,
    /// Tag der letzten Anmeldung an der Domäne; das AD führt ihn nur auf etwa zwei Wochen genau
    pub last_seen: String,
    /// Ordner im Baum (`ad::folder`)
    pub folder: String,
}

impl Pc {
    fn target(&self) -> &str {
        if self.host.is_empty() { &self.name } else { &self.host }
    }
}

/// Ordner im Baum mit seinen Computern.
#[derive(Default)]
pub struct Group {
    pub name: String,
    pub pcs: Vec<Pc>,
}

type List = Arc<dyn Fn(&str, &Account) -> Result<ad::Loaded, ad::Failed> + Send + Sync>;

/// Woher alles kommt; Tests setzen eigene, damit sie nie AD, PCs oder msra anfassen.
#[derive(Clone)]
struct Source {
    list: List,
    ask: Ask,
    offer: fn(&mut App, &str, &str, Option<&WtsCred>),
}

impl Default for Source {
    fn default() -> Self {
        Source { list: Arc::new(ad::list), ask: Arc::new(who::ask), offer: crate::plugins::msra::offer_as }
    }
}

/// Stand des Abschnitts, nur im Speicher.
#[derive(Default)]
pub struct State {
    pub groups: Vec<Group>,
    pub error: Option<String>,
    /// OUs, für die der Stand gilt; andere leeren alles
    ou: Option<String>,
    /// Konto, für das der Stand gilt; ein anderes leert ebenso alles
    account: Account,
    /// Das AD hat die Anmeldung abgelehnt: nichts mehr von selbst, sonst sperrte sich das Konto. Auch bei der
    /// Windows-Anmeldung: heißt das lokale Konto wie das im AD, zählen dessen Fehlversuche
    denied: bool,
    /// Die letzte Abfrage im AD ist gescheitert, die nächste kommt erst nach `RETRY`
    failed: bool,
    /// Letzte gelungene Abfrage im AD
    listed: Option<Instant>,
    rx: Option<Receiver<Result<ad::Loaded, ad::Failed>>>,
    next: Option<Instant>,
    pub collapsed: bool,
    open: HashSet<String>,
    seen: HashMap<String, (Instant, Seen)>,
    asked: HashSet<String>,
    probe: Probe,
    /// PC, der gerade fürs Verbinden frisch gefragt wird
    connecting: Option<(Pc, Receiver<Seen>)>,
    /// Name des markierten PCs; gilt nur, solange im Baum sonst nichts ausgewählt ist
    pub selected: Option<String>,
    source: Source,
    /// Foto mit erfundenen Computern: keine Abfragen
    demo: bool,
}

impl State {
    pub fn loading(&self) -> bool {
        self.rx.is_some()
    }

    fn status(&self, pc: &Pc) -> Option<&Seen> {
        self.seen.get(&pc.name).map(|s| &s.1)
    }

    /// Erreichbar und jemand angemeldet, der die Anfrage sieht und zustimmen kann.
    pub fn ready(&self, pc: &Pc) -> bool {
        self.status(pc).is_some_and(|s| s.online && s.users.as_ref().is_some_and(|u| !u.is_empty()))
    }

    /// Name im Baum: `benutzer@PC`, ohne angemeldeten Benutzer der PC. Bei mehreren ihre Zahl.
    pub fn label(&self, pc: &Pc) -> String {
        match self.status(pc).and_then(|s| s.users.as_deref()).unwrap_or_default() {
            [] => pc.name.clone(),
            [u] => format!("{}@{}", u.name, pc.name),
            [u, rest @ ..] => format!("{} +{}@{}", u.name, rest.len(), pc.name),
        }
    }

    /// Passt der PC zum Suchtext `q` (klein, ohne Rand)?
    fn matches(&self, pc: &Pc, q: &str) -> bool {
        let has = |s: &str| s.to_lowercase().contains(q);
        has(&self.label(pc)) || has(&pc.description) || self.status(pc).and_then(|s| s.users.as_ref()).is_some_and(|v| v.iter().any(|u| has(&u.name)))
    }

    fn pc(&self, name: &str) -> Option<&Pc> {
        self.groups.iter().flat_map(|g| &g.pcs).find(|p| p.name == name)
    }

    fn set_pcs(&mut self, mut pcs: Vec<Pc>) {
        pcs.sort_by(|a, b| crate::app::natural_cmp(&a.folder, &b.folder).then_with(|| crate::app::natural_cmp(&a.name, &b.name)));
        let known: HashSet<&str> = pcs.iter().map(|p| p.name.as_str()).collect();
        self.seen.retain(|k, _| known.contains(k.as_str()));
        self.groups.clear();
        for pc in pcs {
            match self.groups.last_mut().filter(|g| g.name == pc.folder) {
                Some(g) => g.pcs.push(pc),
                None => self.groups.push(Group { name: pc.folder.clone(), pcs: vec![pc] }),
            }
        }
    }
}

/// Gibt es den Abschnitt (Ansicht > Remotehilfe > Anzeigen, ab Werk aus)? Ohne OU nur die Kopfzeile.
pub fn visible(app: &App) -> bool {
    app.db_ready() && app.cfg_bool("ShowRemoteHelp")
}

/// Ist eine OU eingetragen (Datenbank-Einstellungen)?
pub fn configured(app: &App) -> bool {
    app.remotehelp.demo || !app.remotehelp_ou.is_empty()
}

/// Abstand aus den Datenbank-Einstellungen, ohne lesbaren Wert der ab Werk.
pub fn every(stored: Option<&String>) -> u32 {
    stored.and_then(|v| v.trim().parse().ok()).map_or(EVERY, |n: u32| n.clamp(*EVERY_RANGE.start(), *EVERY_RANGE.end()))
}

/// Einmal je Bild: Antworten abholen, Fälliges starten, nach Sperren, Abmelden, Ausblenden oder
/// mit anderen OUs alles vergessen.
pub fn poll(app: &mut App) {
    if app.remotehelp.demo {
        return;
    }
    let want = (visible(app) && configured(app)).then(|| app.remotehelp_ou.clone());
    let account = want.as_ref().and(app.prefs.remotehelp.clone()).unwrap_or_default();
    if want != app.remotehelp.ou || account != app.remotehelp.account {
        app.remotehelp = State { ou: want.clone(), account, source: app.remotehelp.source.clone(), ..State::default() };
        load_open(app);
    }
    let Some(ou) = want else { return };
    let cred = app.remotehelp.account.cred(&ou);
    poll_connect(app);
    let now = Instant::now();
    let s = &mut app.remotehelp;
    let got = match s.rx.as_ref().map(|rx| rx.try_recv()) {
        Some(Ok(r)) => Some(r),
        Some(Err(TryRecvError::Disconnected)) => Some(Err(ad::Failed { text: t("Die Abfrage ist abgebrochen.", "The query was aborted.").to_string(), denied: false })),
        _ => None,
    };
    if let Some(r) = got {
        s.rx = None;
        s.next = Some(now + if r.is_ok() { RELOAD } else { RETRY });
        s.failed = r.is_err();
        s.denied = r.as_ref().is_err_and(|e| e.denied);
        match r {
            Ok(l) => {
                s.listed = Some(now);
                let none = l.pcs.is_empty().then(|| t("Dort stehen keine aktiven Windows-Computer.", "There are no active Windows computers.").to_string());
                s.error = l.note.or(none);
                s.set_pcs(l.pcs);
                load_open(app);
            }
            // Der letzte Stand bleibt stehen
            Err(e) => {
                if s.error.replace(e.text).is_none() {
                    app.log("Warning", t("Remotehilfe: Computer nicht gelesen, Grund am Warnzeichen im Baum", "Remote help: computers not read, reason at the warning sign in the tree"), "RemoteHelp.List");
                }
            }
        }
    }
    let ctx = app.ctx.clone();
    let fresh = Duration::from_secs(app.remotehelp_secs.into());
    let s = &mut app.remotehelp;
    while let Ok((name, seen)) = s.probe.rx.try_recv() {
        s.asked.remove(&name);
        s.seen.insert(name, (now, seen));
    }
    // Abgelehnt: erst ein geändertes Konto oder Aktualisieren versucht es wieder
    if s.denied && s.next.is_some() {
        return;
    }
    // Nur PCs in aufgeklappten Ordnern werden gefragt
    let mut wake = None;
    let mut due = Vec::new();
    for pc in s.groups.iter().filter(|g| !s.collapsed && s.open.contains(&g.name)).flat_map(|g| &g.pcs) {
        if s.asked.contains(&pc.name) {
            continue;
        }
        match s.seen.get(&pc.name).map(|(at, _)| *at + fresh) {
            Some(at) if at > now => wake = Some(wake.map_or(at, |w: Instant| w.min(at))),
            _ => due.push((pc.name.clone(), pc.target().to_string())),
        }
    }
    // Gilt das Kennwort nicht mehr, merkt es die eine Abfrage im AD und nicht jeder PC einzeln
    let checked = cred.is_none() || (!s.denied && s.listed.is_some_and(|at| now.saturating_duration_since(at) < CHECKED));
    if !due.is_empty() && checked {
        s.asked.extend(due.iter().map(|d| d.0.clone()));
        s.probe.add(due, &s.source.ask, cred.as_ref(), &ctx);
    } else if !due.is_empty() && !s.failed {
        s.next = None;
    }
    if s.rx.is_none() && s.next.is_none_or(|at| at <= now) {
        let (list, account) = (s.source.list.clone(), s.account.clone());
        s.rx = Some(crate::plugins::spawn(&ctx, move || list(&ou, &account)));
    }
    if let Some(at) = s.next.filter(|at| *at > now).into_iter().chain(wake).min() {
        ctx.request_repaint_after(at - now);
    }
}

/// Neu lesen, auch wer angemeldet ist.
pub fn refresh(app: &mut App) {
    let fresh = Duration::from_secs(app.remotehelp_secs.into());
    let s = &mut app.remotehelp;
    if s.demo {
        return;
    }
    s.next = None;
    // Der alte Stand bleibt stehen, bis der neue da ist
    let old = Instant::now().checked_sub(fresh);
    s.seen.values_mut().for_each(|v| v.0 = old.unwrap_or(v.0));
    app.ctx.request_repaint();
}

/// Aufgeklapptes aus der lokalen Ablage. Was in dieser Sitzung geklappt wurde, bleibt auch ohne
/// "Ordnerzustand speichern".
fn load_open(app: &mut App) {
    if !app.cfg_bool("RestoreFolderState") {
        return;
    }
    app.remotehelp.collapsed = app.db.local_flag(COLLAPSED);
    let open = app.remotehelp.groups.iter().map(|g| g.name.clone()).filter(|n| app.db.local_flag(&format!("{FOLDER_OPEN}{n}"))).collect();
    app.remotehelp.open = open;
}

/// Klappt den Abschnitt (`None`) oder einen Ordner um; gemerkt nur mit "Ordnerzustand speichern".
fn toggle(app: &mut App, folder: Option<&str>) {
    let s = &mut app.remotehelp;
    let (key, on) = match folder {
        None => {
            s.collapsed = !s.collapsed;
            (COLLAPSED.to_string(), s.collapsed)
        }
        Some(n) => {
            let on = !s.open.remove(n);
            if on {
                s.open.insert(n.to_string());
            }
            (format!("{FOLDER_OPEN}{n}"), on)
        }
    };
    if app.cfg_bool("RestoreFolderState") && !app.remotehelp.demo {
        app.db.set_folder_expanded(&key, on);
    }
}

// ---- Verbinden --------------------------------------------------------------------------

/// Darf der Name in die Befehlszeile? Er kommt aus dem AD und darf weder ein Schalter sein noch
/// etwas anhängen.
fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() <= 255 && !h.starts_with(['-', '/']) && h.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c))
}

/// Ziel für `msra /offerRA`. Genau ein Benutzer: gleich seine Sitzung, sonst wählt Windows.
fn offer_target(host: &str, seen: &Seen) -> String {
    match seen.users.as_deref() {
        // Der Name kommt vom anderen PC
        Some([u]) if ![&u.domain, &u.name].iter().any(|s| s.contains(|c: char| c == '"' || c.is_control())) => crate::wts::offer_ra_target(host, &u.domain, &u.name, u.session),
        _ => host.to_string(),
    }
}

fn cred(app: &App) -> Option<WtsCred> {
    app.remotehelp.account.cred(app.remotehelp.ou.as_deref().unwrap_or_default())
}

/// Fragt den PC frisch und bietet dann die Remoteunterstützung an (`poll_connect`).
pub fn connect(app: &mut App, name: &str) {
    if app.remotehelp.demo || app.remotehelp.connecting.is_some() {
        return;
    }
    let Some(pc) = app.remotehelp.pc(name).cloned() else { return };
    if !valid_host(pc.target()) {
        return app.error(title(), &tf("Der Name von {} enthält Zeichen, die nicht erlaubt sind.", "The name of {} contains characters that are not allowed.", &[&pc.name]));
    }
    if app.remotehelp.denied {
        let why = app.remotehelp.error.clone().unwrap_or_default();
        return app.error(title(), &why);
    }
    let (ask, host, cred) = (app.remotehelp.source.ask.clone(), pc.target().to_string(), cred(app));
    let rx = crate::plugins::spawn(&app.ctx, move || ask(&host, cred.as_ref()));
    app.remotehelp.connecting = Some((pc, rx));
}

fn poll_connect(app: &mut App) {
    let Some((_, rx)) = &app.remotehelp.connecting else { return };
    let seen = match rx.try_recv() {
        Ok(s) => s,
        Err(TryRecvError::Empty) => return,
        // Die Abfrage ist abgestürzt: Windows sagt selbst, wenn es nicht geht
        Err(TryRecvError::Disconnected) => Seen { online: true, users: None },
    };
    let Some((pc, _)) = app.remotehelp.connecting.take() else { return };
    app.remotehelp.seen.insert(pc.name.clone(), (Instant::now(), seen.clone()));
    if !seen.online {
        return app.error(title(), &tf("{} ist gerade nicht erreichbar.", "{} cannot be reached at the moment.", &[&pc.name]));
    }
    let target = offer_target(pc.target(), &seen);
    let (offer, cred) = (app.remotehelp.source.offer, cred(app));
    if seen.users.as_ref().is_some_and(Vec::is_empty) {
        let text = tf("An {} ist gerade niemand angemeldet, der die Anfrage bestätigen könnte.\n\nTrotzdem anbieten?", "Nobody who could confirm the request is signed in to {} at the moment.\n\nOffer anyway?", &[&pc.name]);
        return app.ask(title(), &text, Box::new(move |app| offer(app, &target, &pc.name, cred.as_ref())));
    }
    offer(app, &target, &pc.name, cred.as_ref());
}

/// Foto (`REMOTEJECT_DIALOG=remotehelp`): erfundene Computer, keine Abfragen.
pub fn demo(app: &mut App) {
    let pc = |folder: &str, name: &str, description: &str| Pc {
        name: name.into(),
        host: format!("{}.firma.test", name.to_lowercase()),
        description: description.into(),
        os: "Windows 11 Enterprise".into(),
        last_seen: "14.12.2026".into(),
        folder: folder.into(),
    };
    let at = Instant::now();
    let seen = |users: &[&str]| (at, Seen { online: true, users: Some(users.iter().enumerate().map(|(i, u)| who::User { domain: "FIRMA".into(), name: u.to_string(), session: i as u32 + 1 }).collect()) });
    app.set_cfg_bool("ShowRemoteHelp", true);
    let mut s = State { demo: true, open: ["Laptops".to_string()].into(), selected: Some("NB-1002".into()), ..State::default() };
    s.set_pcs(vec![
        pc("Clients", "PC-0007", "Empfang"),
        pc("Clients", "PC-0012", "Lager"),
        pc("Laptops", "NB-1001", "Buchhaltung"),
        pc("Laptops", "NB-1002", "Einkauf"),
        pc("Laptops", "NB-1003", "Vertrieb"),
        pc("Laptops", "NB-1004", "Reserve"),
        pc("Laptops / Schulung", "NB-1101", "Schulungsraum"),
    ]);
    s.seen = [
        ("NB-1001".to_string(), seen(&["erika.beispiel"])),
        ("NB-1002".to_string(), seen(&["max.mustermann"])),
        ("NB-1003".to_string(), (at, Seen { online: false, users: None })),
        ("NB-1004".to_string(), seen(&[])),
    ]
    .into();
    app.remotehelp = s;
    app.selected = None;
}

#[cfg(test)]
mod tests;
