//! Eingebauter VNC-Viewer: noVNC in WebView2 (`assets/vnc/vnc.js`) über eine lokale Brücke
//! (`bridge.rs`). Ein `VncTab` gehört zu einer Sitzung (`session.rs`) und hält deren Ablauf: die
//! Seite meldet Ereignisse über IPC, Aufträge gehen als Skript zurück. Was den Benutzer oder die
//! Liste der Fingerabdrücke braucht, steht als [`Question`] an und wird von `dialogs::vnc`
//! beantwortet; bis dahin geht es nicht weiter. Das Kennwort bekommt die Seite erst auf Anfrage.

pub mod askpass;
mod assets;
pub mod bridge;
#[cfg(test)]
mod livetest;
pub mod ssh;
#[cfg(test)]
pub mod sshserver;
#[cfg(test)]
pub mod testserver;
mod ws;

use crate::i18n::{t, tf};
use crate::model::VncSettings;
use crate::session::LaunchSpec;
use crate::web::{js_str, wake, Pane};
use crate::winutil::Hwnd;
use bridge::{Bridge, End};
use ssh::{brief, Ask, Desk, Reply, SshRoute, Tunnel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

/// Längster Text, der über die Zwischenablage geht, in Zeichen (ebenso in `vnc.js`).
pub const MAX_CLIP: usize = 1024 * 1024;
/// Die Brücke ist zu Ende, die Seite meldet sich aber nicht mehr (abgestürzt): so lange warten.
const PAGE_SILENT: Duration = Duration::from_secs(3);

/// Längste Meldung der Seite: `MAX_CLIP` Zeichen, in JSON jedes mit höchstens sechs Byte.
const MAX_MESSAGE: usize = MAX_CLIP * 6 + 1024;
/// Anmeldearten, bei denen das Kennwort nicht lesbar übers Netz geht: VNC-Kennwort (2, Antwort auf
/// eine Aufgabe), RSA-AES (6), XVP (22, wie 2), Apple (30), MS-Logon II (113). Alle anderen gelten als
/// offen, auch unbekannte: VeNCrypt Plain (256) und Tight-Unix-Logon (129) schicken es im Klartext.
const PROTECTED: [i64; 5] = [2, 6, 22, 30, 113];

/// Meldung der Seite anhängen. Von der Zwischenablage zählt nur das neueste Stück: der Server kann
/// schneller schicken, als die Oberfläche abholt.
fn enqueue(q: &mut Vec<String>, msg: String) {
    const CLIP: &str = r#"{"t":"clip","#;
    if msg.len() > MAX_MESSAGE {
        return;
    }
    if msg.starts_with(CLIP) {
        q.retain(|m| !m.starts_with(CLIP));
    }
    q.push(msg);
}

/// Meldung der Seite
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum PageMsg {
    Ready,
    Connect,
    /// `scheme`: gewählte Anmeldeart (Nummer wie in noVNC)
    Credentials {
        types: Vec<String>,
        #[serde(default)]
        scheme: Option<i64>,
    },
    Verify { key: String },
    Security { reason: String },
    Disconnect { clean: bool, why: String },
    /// `ext`: der Server kann die erweiterte Zwischenablage, der Text ist dann schon richtig
    Clip { text: String, ext: bool },
    Focus { on: bool },
    Error { why: String },
}

/// Fingerabdruck des RSA-Schlüssels, mit dem sich ein Server ausweist (Anmeldeart RSA-AES).
#[derive(Clone, Debug, PartialEq)]
pub struct Fingerprint {
    /// SHA-256, wie beim Server der Datenbank; dieser Wert wird gemerkt und verglichen
    pub full: String,
    /// Kurzform, wie RealVNC, TigerVNC und noVNC sie anzeigen (8 Byte SHA-1), nur zum Vergleichen
    pub short: String,
}

impl Fingerprint {
    fn of(key: &[u8]) -> Self {
        use sha1::Digest;
        let hex = |d: &[u8], sep: &str, up: bool| d.iter().map(|b| if up { format!("{b:02X}") } else { format!("{b:02x}") }).collect::<Vec<_>>().join(sep);
        Fingerprint { full: format!("SHA256:{}", hex(&sha2::Sha256::digest(key), ":", true)), short: hex(&sha1::Sha1::digest(key)[..8], "-", false) }
    }
}

/// Text aus der alten Zwischenablage-Nachricht, wenn er in Wahrheit UTF-8 ist. Vorgesehen ist dort
/// Latin-1, so liest ihn noVNC (je Byte ein Zeichen); Krfb schickt UTF-8 und kürzt ihn auf die Zahl
/// seiner Zeichen. Ein dabei zerschnittenes letztes Zeichen fällt weg, aber nur, wenn davor schon
/// ein ganzes Mehrbytezeichen steht: ein einzelnes "ß" am Ende ist Latin-1. `None`: Text wie er ist.
fn cut_text_utf8(text: &str) -> Option<String> {
    let bytes = text.chars().map(|c| u8::try_from(c as u32)).collect::<Result<Vec<u8>, _>>().ok()?;
    let good = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    (!good.is_ascii()).then(|| good.to_string())
}

/// Worauf die Sitzung wartet.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Der Server weist sich mit diesem Schlüssel aus
    Key(Fingerprint),
    /// Der Server verlangt eine Anmeldung. `open`: sie ginge lesbar übers Netz, erst fragen
    Credentials { user: bool, password: bool, open: bool },
    /// Der SSH-Tunnel dorthin fragt etwas; noVNC kommt erst danach zu Wort
    Ssh(Ask),
    /// Verbunden, ohne dass der Server sich ausgewiesen hat: nur ein Thema, wenn er es früher tat
    Unverified,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Connected,
    /// Mit Grund, wenn es ein Fehler war
    Closed(Option<Fault>),
}

#[derive(Debug, PartialEq)]
pub struct Fault {
    pub text: String,
    /// Netz oder Server weg: automatisches Wiederverbinden darf es weiter versuchen. Sonst ändert ein
    /// neuer Versuch nichts (Anmeldung abgelehnt, anderer Schlüssel, falsch eingerichtet)
    pub retry: bool,
}

impl Fault {
    pub fn last(text: String) -> Fault {
        Fault { text, retry: false }
    }
    fn net(text: String) -> Fault {
        Fault { text, retry: true }
    }
}

pub struct VncTab {
    /// Unterscheidet die Verbindungen einer Sitzung ("Neu verbinden"), für offene Dialoge
    pub serial: u64,
    pub pane: Pane,
    bridge: Option<Bridge>,
    inbox: Arc<Mutex<Vec<String>>>,
    host: String,
    port: u16,
    settings: VncSettings,
    view_only: bool,
    started: bool,
    connected: bool,
    /// Vom Benutzer geschlossen, der nächste `poll` meldet das Ende
    closing: bool,
    /// Der Server ist bestätigt, oder er hat sich noch nie ausgewiesen
    trusted: bool,
    question: Option<Question>,
    /// Fragen des SSH-Tunnels und wohin die Antwort auf die offene geht
    desk: Desk,
    reply: Option<Reply>,
    /// Stand von `App::dialog_stand`, zu dem die Frage zuletzt gestellt wurde: Sperren schließt
    /// Dialoge, danach wird neu gefragt
    pub asked: Option<(u64, u64)>,
    /// Die Seite hat ein Kennwort bekommen
    signed_in: bool,
    /// Absage des Servers bei der Anmeldung (leer, wenn er keinen Grund nennt)
    refused: Option<String>,
    /// Die Seite hat den Tastaturfokus
    focused: bool,
    /// Text vom Server, der noch in die Zwischenablage soll
    clip_in: Option<String>,
    /// Der Server hat UTF-8 in der alten Nachricht geschickt, also liest er sie auch so
    server_utf8: bool,
    /// Stand der Zwischenablage, der schon beim Server ist oder von ihm kam
    clip_seq: Option<u32>,
    /// Praxistest: `SshRoute::first`
    #[cfg(test)]
    pub ssh_first: Vec<String>,
    /// Aufträge an die Seite, solange es im Test keine gibt
    #[cfg(test)]
    pub sent: Vec<String>,
}

impl VncTab {
    /// Sitzung ohne Ansicht; die entsteht mit `ensure`. `None`, wenn die Verbindung nicht über den
    /// eingebauten Viewer läuft.
    pub fn pending(spec: &LaunchSpec) -> Option<Self> {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let crate::model::ProtoSettings::Vnc(v) = &spec.settings else { return None };
        if !v.builtin {
            return None;
        }
        Some(VncTab {
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            pane: Pane::default(),
            bridge: None,
            inbox: Default::default(),
            host: spec.host.trim().to_string(),
            port: if v.port == 0 { 5900 } else { v.port },
            settings: v.clone(),
            view_only: v.view_only,
            started: false,
            connected: false,
            closing: false,
            trusted: false,
            question: None,
            desk: Desk::default(),
            reply: None,
            asked: None,
            signed_in: false,
            refused: None,
            focused: false,
            clip_in: None,
            server_utf8: false,
            clip_seq: None,
            #[cfg(test)]
            ssh_first: Vec::new(),
            #[cfg(test)]
            sent: Vec::new(),
        })
    }

    /// Schlüssel der Fingerabdrücke in `databases.json` (`Registry::vnc_hosts`), auch zum Anzeigen.
    /// Durch einen Tunnel ist es der Server, den der SSH-Server unter diesem Namen erreicht.
    pub fn host_id(&self) -> String {
        let id = format!("{}:{}", self.host.to_lowercase(), self.port);
        match self.tunnel() {
            Some(t) => format!("{id} (SSH {})", t.id()),
            None => id,
        }
    }

    /// Brücke starten und Ansicht anlegen, beim ersten Aufruf.
    pub fn ensure(&mut self, host: Hwnd) -> Result<(), String> {
        if self.pane.exists() || self.closing {
            return Ok(());
        }
        let bridge = Bridge::start(self.route(), bridge::PAGE_TIMEOUT, wake)?;
        let inbox = self.inbox.clone();
        self.pane = Pane::local_page(host, bridge.url(), move |msg| {
            if let Ok(mut q) = inbox.lock() {
                enqueue(&mut q, msg);
            }
            wake();
        })?;
        self.bridge = Some(bridge);
        Ok(())
    }

    fn tunnel(&self) -> Option<Tunnel> {
        Tunnel::of(&self.settings, &self.host, self.port)
    }

    fn route(&self) -> Box<dyn bridge::Route> {
        match self.tunnel() {
            Some(t) => {
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut route = SshRoute::new(t, self.desk.clone(), wake);
                #[cfg(test)]
                route.first.clone_from(&self.ssh_first);
                Box::new(route)
            }
            None => Box::new(bridge::TcpRoute { host: self.host.clone(), port: self.port }),
        }
    }

    /// SSH-Server des Tunnels, für Dialoge
    pub fn ssh_name(&self) -> String {
        self.tunnel().map(|t| t.name()).unwrap_or_default()
    }

    /// Auftrag an die Seite, nur solange die Ansicht wirklich die eigene Seite zeigt.
    fn script(&mut self, js: String) {
        #[cfg(test)]
        if !self.pane.exists() {
            self.sent.push(js);
            return;
        }
        if self.bridge.as_ref().is_some_and(|b| self.pane.url().as_deref() == Some(b.url())) {
            self.pane.script(&format!("window.rdpmVnc.{js}"));
        }
    }

    /// Meldungen der Seite und das Ende der Brücke verarbeiten.
    pub fn poll(&mut self) -> Vec<Step> {
        if self.closing {
            return vec![Step::Closed(None)];
        }
        if let Some((ask, reply)) = self.desk.take() {
            self.reply = Some(reply);
            self.ask(Question::Ssh(ask));
        }
        let mut steps = Vec::new();
        let msgs: Vec<String> = self.inbox.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        for m in msgs {
            let Ok(m) = serde_json::from_str::<PageMsg>(&m) else { continue };
            steps.extend(self.handle(m));
            if matches!(steps.last(), Some(Step::Closed(_))) {
                return steps;
            }
        }
        // Die Seite meldet das Ende selbst; tut sie es nicht, ist sie weg
        if self.bridge.as_ref().and_then(|b| b.end()).is_some_and(|(_, ago)| ago > PAGE_SILENT) {
            steps.push(Step::Closed(self.reason(false, "").or_else(|| Some(Fault::last(t("Die VNC-Ansicht antwortet nicht mehr.", "The VNC view no longer responds.").into())))));
        }
        steps
    }

    fn handle(&mut self, m: PageMsg) -> Option<Step> {
        match m {
            PageMsg::Ready if !self.started => {
                self.started = true;
                let s = &self.settings;
                let opts = serde_json::json!({
                    "shared": s.shared,
                    "scale": s.ultra_directx,
                    "resize": s.resize_server,
                    "quality": s.custom_quality.then_some(s.quality.min(9)),
                    "compression": s.custom_compression.then_some(s.compression.min(9)),
                    "viewOnly": self.view_only,
                    "clipboard": !s.disable_clipboard,
                });
                self.script(format!("start({opts})"));
            }
            PageMsg::Ready => {}
            PageMsg::Connect if !self.connected => {
                self.connected = true;
                if !self.trusted {
                    self.ask(Question::Unverified);
                }
                return Some(Step::Connected);
            }
            PageMsg::Connect => {}
            PageMsg::Credentials { types, scheme } => {
                let has = |k: &str| types.iter().any(|t| t == k);
                let hidden = scheme.is_some_and(|s| PROTECTED.contains(&s)) || self.tunnel().is_some_and(|t| t.whole_way());
                self.ask(Question::Credentials { user: has("username"), password: has("password"), open: !hidden });
            }
            PageMsg::Verify { key } => {
                use base64::Engine;
                match base64::engine::general_purpose::STANDARD.decode(key) {
                    Ok(k) if !k.is_empty() => self.ask(Question::Key(Fingerprint::of(&k))),
                    _ => return Some(Step::Closed(Some(Fault::last(t("Der VNC-Server weist sich auf eine unbekannte Art aus.", "The VNC server identifies itself in an unknown way.").into())))),
                }
            }
            PageMsg::Security { reason } => self.refused = Some(brief(&reason)),
            PageMsg::Disconnect { clean, why } => return Some(Step::Closed(self.reason(clean, &brief(&why)))),
            PageMsg::Clip { .. } if self.settings.disable_clipboard => {}
            PageMsg::Clip { text, ext } => {
                let utf8 = cut_text_utf8(&text).filter(|_| !ext);
                self.server_utf8 |= utf8.is_some();
                self.clip_in = Some(utf8.unwrap_or(text)).filter(|t| t.len() <= MAX_CLIP * 4);
            }
            PageMsg::Focus { on } => self.focused = on,
            // Vor dem Verbinden bliebe die Anmeldung sonst still stehen, danach ist es harmlos
            PageMsg::Error { why } if !self.connected => return Some(Step::Closed(Some(Fault::last(tf("Fehler in der VNC-Ansicht ({}).", "Error in the VNC view ({}).", &[&brief(&why)]))))),
            PageMsg::Error { .. } => {}
        }
        None
    }

    /// Warum die Verbindung endete; `None`, wenn es kein Fehler war.
    fn reason(&self, clean: bool, why: &str) -> Option<Fault> {
        let end = self.bridge.as_ref().and_then(|b| b.end()).map(|(e, _)| e);
        match end {
            Some(End::Failed(e)) => return Some(Fault::last(e)),
            Some(End::Lost(e)) => return Some(Fault::net(e)),
            _ => {}
        }
        if let Some(r) = &self.refused {
            let text = if self.signed_in {
                t("Der VNC-Server hat die Anmeldung abgelehnt. Meist stimmt das Kennwort nicht.", "The VNC server refused the sign-in. Usually the password is wrong.")
            } else {
                t("Der VNC-Server hat die Anmeldung abgelehnt.", "The VNC server refused the sign-in.")
            };
            return Some(Fault::last(if r.is_empty() { text.into() } else { format!("{text}\n{r}") }));
        }
        if clean && self.connected {
            return None;
        }
        // noVNC: "Failed when connecting: Unsupported security types (types: 19)"
        let detail = why.split_once(": ").map(|(_, d)| d).unwrap_or(why).trim();
        let text = if detail.starts_with("Unsupported security types") {
            t("Der VNC-Server verlangt eine Anmeldeart, die der eingebaute Viewer nicht kennt.", "The VNC server requires a sign-in type the built-in viewer does not know.")
        } else if self.connected {
            t("Die VNC-Verbindung ist abgebrochen.", "The VNC connection was lost.")
        } else {
            t("Der VNC-Server hat die Verbindung vor dem Ende der Anmeldung geschlossen.", "The VNC server closed the connection before the sign-in was complete.")
        };
        // Nur ein geschlossener Anschluss ist das Netz, sonst verstehen sich Server und Ansicht nicht
        Some(if detail.is_empty() || detail.starts_with("Connection closed") {
            Fault::net(text.into())
        } else {
            Fault { text: format!("{text}\n{detail}"), retry: self.connected }
        })
    }

    // ---- Fragen ----------------------------------------------------------------

    fn ask(&mut self, q: Question) {
        self.question = Some(q);
        self.asked = None;
    }

    pub fn question(&self) -> Option<&Question> {
        self.question.as_ref()
    }

    /// Der Server ist bestätigt (Schlüssel angenommen oder ohne Ausweis trotzdem gewollt).
    pub fn trust(&mut self) {
        self.trusted = true;
        self.asked = None;
        match self.question {
            Some(Question::Key(_)) => {
                self.question = None;
                self.script("approve()".into());
            }
            Some(Question::Unverified) => self.question = None,
            _ => {}
        }
    }

    pub fn trusted(&self) -> bool {
        self.trusted
    }

    /// Der Benutzer nimmt hin, dass die Anmeldung lesbar übers Netz geht, nur für diese Verbindung.
    pub fn accept_open(&mut self) {
        if let Some(Question::Credentials { open, .. }) = &mut self.question {
            *open = false;
            self.asked = None;
        }
    }

    /// Anmeldung an die Seite geben. Nur als Antwort auf ihre Frage, nur an einen Server, der nicht
    /// mehr fraglich ist, und nicht ungefragt im Klartext.
    pub fn send_credentials(&mut self, user: &str, password: &str) {
        if self.trusted && matches!(self.question, Some(Question::Credentials { open: false, .. })) {
            self.question = None;
            self.signed_in = true;
            self.script(format!("credentials({},{})", js_str(user), js_str(password)));
        }
    }

    /// Antwort auf die Frage des SSH-Tunnels. Abgelehnt wird mit dem Ende der Sitzung.
    pub fn answer_ssh(&mut self, text: &str) {
        if !matches!(self.question, Some(Question::Ssh(_))) {
            return;
        }
        self.question = None;
        if let Some(r) = self.reply.take() {
            let _ = r.send(Zeroizing::new(text.to_string()));
        }
    }

    // ---- Bedienung -------------------------------------------------------------

    /// Vom Benutzer getrennt: Ansicht und Brücke gleich weg, das Ende meldet der nächste `poll`.
    pub fn close(&mut self) {
        self.closing = true;
        self.question = None;
        self.reply = None;
        self.bridge = None;
        self.pane = Pane::default();
    }

    pub fn connected(&self) -> bool {
        self.connected
    }

    pub fn view_only(&self) -> bool {
        self.view_only
    }

    pub fn set_view_only(&mut self, on: bool) {
        self.view_only = on;
        self.script(format!("viewOnly({on})"));
    }

    pub fn ctrl_alt_del(&mut self) {
        self.script("ctrlAltDel()".into());
    }

    /// Zwischenablage abgleichen, einmal je Bild. `active`: der Tab ist sichtbar und nimmt Eingaben
    /// an. Ohne Fokus in der Sitzung wird nichts übertragen und nichts nachgeholt, was der Server
    /// inzwischen geschickt hat.
    pub fn sync_clipboard(&mut self, active: bool) {
        let incoming = self.clip_in.take();
        if !active || !self.focused || !self.connected || self.question.is_some() || self.settings.disable_clipboard {
            return;
        }
        if let Some(text) = incoming {
            if board::write(&text.replace("\r\n", "\n").replace('\n', "\r\n")) {
                self.clip_seq = Some(board::seq());
            }
            return;
        }
        if self.view_only || self.clip_seq == Some(board::seq()) {
            return;
        }
        let seq = board::seq();
        // Gerade von einem anderen Programm belegt: beim nächsten Mal
        let Ok(text) = board::read() else { return };
        self.clip_seq = Some(seq);
        if let Some(text) = text.map(|t| t.replace("\r\n", "\n")).filter(|t| !t.is_empty() && t.chars().count() <= MAX_CLIP) {
            let utf8 = self.server_utf8 || self.settings.clipboard_utf8;
            self.script(format!("clip({},{utf8})", js_str(&text)));
        }
    }

    #[cfg(test)]
    pub fn settings_mut(&mut self) -> &mut VncSettings {
        &mut self.settings
    }

    /// Frage des SSH-Tunnels im Test
    #[cfg(test)]
    pub fn ssh_asks(&self, ask: Ask) -> std::sync::mpsc::Receiver<Zeroizing<String>> {
        self.desk.put(ask)
    }

    /// Meldung der Seite im Test
    #[cfg(test)]
    pub fn page(&mut self, json: &str) {
        self.inbox.lock().unwrap().push(json.to_string());
    }
}

#[cfg(not(test))]
mod board {
    pub fn seq() -> u32 {
        crate::winutil::clipboard_seq()
    }
    pub fn read() -> Result<Option<String>, ()> {
        crate::winutil::clipboard_read()
    }
    pub fn write(text: &str) -> bool {
        crate::winutil::clipboard_write(text)
    }
}

/// Tests fassen die echte Zwischenablage nicht an.
#[cfg(test)]
pub mod board {
    use std::cell::RefCell;
    thread_local! {
        static BOARD: RefCell<(u32, String)> = const { RefCell::new((1, String::new())) };
    }
    pub fn seq() -> u32 {
        BOARD.with(|b| b.borrow().0)
    }
    pub fn read() -> Result<Option<String>, ()> {
        Ok(BOARD.with(|b| Some(b.borrow().1.clone())))
    }
    pub fn write(text: &str) -> bool {
        BOARD.with(|b| {
            let mut b = b.borrow_mut();
            *b = (b.0 + 1, text.to_string());
        });
        true
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::model::*;

    pub fn spec(v: VncSettings) -> LaunchSpec {
        LaunchSpec {
            conn_id: "c1".into(),
            name: "Server".into(),
            host: "SRV1".into(),
            protocol: Protocol::Vnc,
            settings: ProtoSettings::Vnc(v),
            username: String::new(),
            password: "geheim".into(),
            domain: String::new(),
            cred_extra: CredentialExtra::default(),
            tab_size: (800, 600),
            rdp_cfg: RdpConfig::default(),
            vnc_cfg: VncConfig::default(),
            putty_cfg: PuttyConfig::default(),
            hyperv_vm: None,
            mac: String::new(),
            description: String::new(),
            extra: Vec::new(),
            conn_extra: Vec::new(),
            has_cred: true,
            may_reveal: true,
            start_dir: String::new(),
        }
    }

    fn tab(v: VncSettings) -> VncTab {
        VncTab::pending(&spec(v)).expect("eingebaut")
    }

    fn say(v: &mut VncTab, json: &str) -> Vec<Step> {
        v.page(json);
        v.poll()
    }

    #[test]
    fn only_builtin_connections() {
        assert!(VncTab::pending(&spec(VncSettings { builtin: false, ..Default::default() })).is_none());
        assert_eq!(tab(VncSettings { port: 0, ..Default::default() }).host_id(), "srv1:5900");
        assert_eq!(tab(VncSettings { port: 5901, ..Default::default() }).host_id(), "srv1:5901");
        // Durch einen Tunnel ist "srv1" von dort aus gesehen und womöglich ein anderer Rechner
        let ssh = |host: &str, port| tab(VncSettings { port: 5901, ssh_tunnel: true, ssh_host: host.into(), ssh_port: port, ..Default::default() }).host_id();
        let ids = [ssh("Sprung", 22), ssh("sprung", 2222), ssh("", 22), "srv1:5901".to_string()];
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4, "{ids:?}");
        assert_eq!(ids[0], ssh("sprung", 0));
    }

    /// Einstellungen gehen beim Start an die Seite, Qualität und Kompression nur, wenn sie gewählt sind.
    #[test]
    fn options_reach_the_page() {
        let mut v = tab(VncSettings { shared: true, view_only: true, custom_quality: true, quality: 7, resize_server: true, ..Default::default() });
        assert!(say(&mut v, r#"{"t":"ready"}"#).is_empty());
        say(&mut v, r#"{"t":"ready"}"#);
        assert_eq!(v.sent.len(), 1, "nur einmal starten");
        let opts: serde_json::Value = serde_json::from_str(v.sent[0].strip_prefix("start(").unwrap().strip_suffix(")").unwrap()).unwrap();
        assert_eq!(opts, serde_json::json!({ "shared": true, "scale": true, "resize": true, "quality": 7, "compression": null, "viewOnly": true, "clipboard": false }));
        assert!(!v.sent[0].contains("geheim"));
    }

    /// Das Kennwort geht erst auf Anfrage an die Seite und nicht an einen fraglichen Server.
    #[test]
    fn password_only_when_asked_and_trusted() {
        let mut v = tab(VncSettings::default());
        say(&mut v, r#"{"t":"ready"}"#);
        v.send_credentials("", "geheim");
        say(&mut v, r#"{"t":"credentials","types":["password"],"scheme":2}"#);
        assert_eq!(v.question(), Some(&Question::Credentials { user: false, password: true, open: false }));
        v.send_credentials("", "geheim");
        assert_eq!(v.sent.len(), 1, "noch nicht bestätigt: {:?}", v.sent.len());
        v.trust();
        assert!(v.question().is_some(), "die Anmeldung steht noch an");
        v.send_credentials("", "a\"b</script>\\");
        assert_eq!(v.sent[1], r#"credentials("","a\"b</script>\\")"#);
        assert!(v.question().is_none());
        v.send_credentials("", "nochmal");
        assert_eq!(v.sent.len(), 2, "nur einmal je Frage");
    }

    #[test]
    fn key_waits_for_the_answer() {
        let mut v = tab(VncSettings::default());
        // "abc": SHA-1 a9993e36..., SHA-256 ba7816bf...
        assert!(say(&mut v, r#"{"t":"verify","key":"YWJj"}"#).is_empty());
        let Some(Question::Key(fp)) = v.question().cloned() else { panic!("Frage erwartet") };
        assert!(fp.full.starts_with("SHA256:BA:78:16:BF:") && fp.full.len() == 7 + 32 * 3 - 1, "{}", fp.full);
        assert_eq!(fp.short, "a9-99-3e-36-47-06-81-6a");
        assert!(v.sent.is_empty(), "ohne Antwort geht es nicht weiter");
        v.trust();
        assert_eq!(v.sent, ["approve()"]);
        assert!(v.question().is_none() && v.trusted());
        assert!(matches!(say(&mut tab(VncSettings::default()), r#"{"t":"verify","key":""}"#)[..], [Step::Closed(Some(_))]), "ohne Schlüssel kein Vertrauen");
    }

    #[test]
    fn connect_and_ways_to_end() {
        let mut v = tab(VncSettings::default());
        v.trust();
        assert_eq!(say(&mut v, r#"{"t":"connect"}"#), [Step::Connected]);
        assert!(v.question().is_none());
        assert_eq!(say(&mut v, r#"{"t":"disconnect","clean":true,"why":""}"#), [Step::Closed(None)]);

        let closed = |msgs: &[&str]| -> String {
            let mut v = tab(VncSettings::default());
            msgs.iter().for_each(|m| v.page(m));
            match v.poll().pop() {
                Some(Step::Closed(Some(e))) => e.text,
                other => panic!("{other:?}"),
            }
        };
        let e = closed(&[r#"{"t":"security","reason":"Authentication failed"}"#, r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: x"}"#]);
        assert!(e.contains("abgelehnt") && !e.contains("Kennwort") && e.ends_with("Authentication failed"), "{e}");
        // Nach einem Kennwort liegt es meist daran; nicht jeder Server nennt einen Grund
        let mut v = tab(VncSettings::default());
        v.trust();
        say(&mut v, r#"{"t":"credentials","types":["password"],"scheme":2}"#);
        v.send_credentials("", "falsch");
        say(&mut v, r#"{"t":"security","reason":""}"#);
        let Some(Step::Closed(Some(Fault { text: e, retry: false }))) = say(&mut v, r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: Security negotiation failed"}"#).pop() else { panic!() };
        assert!(e.contains("Kennwort") && !e.contains("negotiation") && !e.contains("falsch\""), "{e}");
        let e = closed(&[r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: Unsupported security types (types: 19)"}"#]);
        assert!(e.contains("Anmeldeart") && e.contains("types: 19"), "{e}");
        let e = closed(&[r#"{"t":"disconnect","clean":false,"why":"Failed when connecting: Connection closed (code: 1000)"}"#]);
        assert!(e.contains("Anmeldung") && !e.contains("code"), "{e}");
        let e = closed(&[r#"{"t":"connect"}"#, r#"{"t":"disconnect","clean":false,"why":"Failed while connected: Error decoding rect"}"#]);
        assert!(e.contains("abgebrochen") && e.contains("decoding"), "{e}");
        // Texte vom Server: ohne Steuerzeichen, eine Zeile, begrenzt
        let evil = serde_json::json!({ "t": "security", "reason": format!("a\u{1b}[31m\u{202e}b\n\n\nc{}", "x".repeat(5000)) }).to_string();
        let e = closed(&[&evil, r#"{"t":"disconnect","clean":false,"why":""}"#]);
        assert!(e.contains("a[31mb cxxx") && e.chars().count() < 500, "{e}");
        let evil = serde_json::json!({ "t": "disconnect", "clean": false, "why": format!("Failed: b\u{202e}\n{}", "y".repeat(5000)) }).to_string();
        let e = closed(&[&evil]);
        assert!(!e.contains('\u{202e}') && e.chars().count() < 500, "{e}");
        assert!(closed(&[r#"{"t":"error","why":"x is not a function"}"#]).contains("not a function"));
        // Nach dem Verbinden beendet ein Skriptfehler nichts
        let mut v = tab(VncSettings::default());
        assert_eq!(say(&mut v, r#"{"t":"connect"}"#), [Step::Connected]);
        assert!(say(&mut v, r#"{"t":"error","why":"x"}"#).is_empty() && say(&mut v, "kein json").is_empty());
        v.close();
        assert_eq!(v.poll(), [Step::Closed(None)]);
    }

    fn connected(v: VncSettings) -> VncTab {
        let mut v = tab(v);
        v.trust();
        say(&mut v, r#"{"t":"connect"}"#);
        say(&mut v, r#"{"t":"focus","on":true}"#);
        v.sent.clear();
        v
    }

    #[test]
    fn clipboard_both_ways() {
        let mut v = connected(VncSettings { disable_clipboard: false, ..Default::default() });
        board::write("eins\r\nzwei");
        v.sync_clipboard(true);
        v.sync_clipboard(true);
        assert_eq!(v.sent, [r#"clip("eins\nzwei",false)"#], "einmal je Stand");
        say(&mut v, r#"{"t":"clip","text":"vom\nServer","ext":false}"#);
        v.sync_clipboard(true);
        assert_eq!(board::read().unwrap().unwrap(), "vom\r\nServer");
        v.sync_clipboard(true);
        assert_eq!(v.sent.len(), 1, "Text vom Server geht nicht zurück");
        board::write("");
        v.sync_clipboard(true);
        assert_eq!(v.sent.len(), 1, "leer wird nicht geschickt");
    }

    /// Der Server kann schicken, so viel er will: es bleibt beim neuesten Stück, Riesiges und bei
    /// ausgeschalteter Zwischenablage alles fällt weg.
    #[test]
    fn clipboard_from_the_server_does_not_pile_up() {
        let mut q = Vec::new();
        // Genau so fängt die Seite an, daran erkennt `enqueue` die Zwischenablage
        assert!(include_str!("../../assets/vnc/vnc.js").contains("post({ t: 'clip', text: "));
        let clip = |t: &str| format!(r#"{{"t":"clip","text":{},"ext":false}}"#, serde_json::to_string(t).unwrap());
        enqueue(&mut q, r#"{"t":"ready"}"#.into());
        for i in 0..1000 {
            enqueue(&mut q, clip(&format!("Stück {i}")));
        }
        enqueue(&mut q, r#"{"t":"connect"}"#.into());
        enqueue(&mut q, clip(&"x".repeat(MAX_MESSAGE)));
        assert_eq!(q.len(), 3, "{:?}", q.iter().map(String::len).collect::<Vec<_>>());
        assert!(q[1].contains("Stück 999") && q[2].contains("connect"));
        // Das größte erlaubte Stück passt, auch wenn jedes Zeichen maskiert ist
        enqueue(&mut q, clip(&"\u{1}".repeat(MAX_CLIP)));
        assert_eq!(q.iter().filter(|m| m.len() > MAX_CLIP).count(), 1);
        let mut v = connected(VncSettings { disable_clipboard: true, ..Default::default() });
        say(&mut v, &clip("vom Server"));
        assert!(v.clip_in.is_none());
    }

    #[test]
    fn clipboard_only_where_allowed() {
        let on = VncSettings { disable_clipboard: false, ..Default::default() };
        let from_server = r#"{"t":"clip","text":"vom Server","ext":false}"#;
        let silent = |mut v: VncTab, active: bool, why: &str| {
            board::write("lokal");
            say(&mut v, from_server);
            v.sync_clipboard(active);
            v.sync_clipboard(active);
            assert!(v.sent.is_empty(), "zum Server: {why}");
            assert_eq!(board::read().unwrap().unwrap(), "lokal", "vom Server: {why}");
            v
        };
        silent(connected(VncSettings { disable_clipboard: true, ..on.clone() }), true, "Zwischenablage aus");
        let mut v = silent(connected(on.clone()), false, "Tab nicht sichtbar");
        // Wieder sichtbar: der eigene Stand geht hin, der verpasste Text vom Server kommt nicht nach
        v.sync_clipboard(true);
        assert_eq!((v.sent.as_slice(), board::read().unwrap().unwrap()), (&[r#"clip("lokal",false)"#.to_string()][..], "lokal".to_string()));
        let mut v = connected(on.clone());
        say(&mut v, r#"{"t":"focus","on":false}"#);
        silent(v, true, "ohne Fokus");
        let mut v = connected(on.clone());
        v.ask(Question::Unverified);
        silent(v, true, "offene Frage");

        // Nur ansehen: nie zum Server
        let mut v = connected(VncSettings { view_only: true, ..on });
        board::write("lokal 2");
        v.sync_clipboard(true);
        assert!(v.sent.is_empty());
        v.set_view_only(false);
        v.sync_clipboard(true);
        assert_eq!(v.sent, ["viewOnly(false)", r#"clip("lokal 2",false)"#]);
    }

    /// Bytes, wie noVNC sie aus der alten Nachricht liest
    fn latin1(bytes: &[u8]) -> String {
        bytes.iter().map(|b| *b as char).collect()
    }

    #[test]
    fn utf8_in_the_old_clipboard_message() {
        let text = "@\n€\n|\n\\\nä\nö\nü\nß";
        assert_eq!((text.len(), text.chars().count()), (21, 15));
        let cut = |b: &[u8]| cut_text_utf8(&latin1(b));
        assert_eq!(cut(text.as_bytes()).as_deref(), Some(text));
        assert_eq!(cut(&text.as_bytes()[..15]).as_deref(), Some("@\n€\n|\n\\\nä\nö"), "so kürzt Krfb");
        assert_eq!(cut(&text.as_bytes()[..14]).as_deref(), Some("@\n€\n|\n\\\nä\n"), "mitten im ö");
        let emoji = "ä 😀".as_bytes();
        assert_eq!(cut(emoji).as_deref(), Some("ä 😀"));
        for n in 4..emoji.len() {
            assert_eq!(cut(&emoji[..n]).as_deref(), Some("ä "), "{n}");
        }
        // Latin-1 und ASCII bleiben, wie sie sind
        for b in [&b"nur ASCII"[..], b"", b"\xe4 \xf6 \xfc", b"Spa\xdf", b"\xdf", b"\xc3", b"\xe2\x82", b"gr\xfcn \xc3\xa4"] {
            assert_eq!(cut(b), None, "{b:?}");
        }
        assert_eq!(cut_text_utf8("ä€"), None, "schon Unicode");
    }

    /// Zum Server geht UTF-8 erst, wenn er es selbst geschickt hat oder der Haken gesetzt ist.
    #[test]
    fn clipboard_answers_in_the_encoding_of_the_server() {
        let on = VncSettings { disable_clipboard: false, ..Default::default() };
        let clip = |text: &str, ext: bool| serde_json::json!({ "t": "clip", "text": text, "ext": ext }).to_string();
        let send = |v: &mut VncTab| {
            board::write("grün");
            v.sync_clipboard(true);
            v.sent.pop().unwrap()
        };
        let utf8 = latin1("ä€".as_bytes());
        let mut v = connected(on.clone());
        assert_eq!(send(&mut v), r#"clip("grün",false)"#);
        say(&mut v, &clip("ä ö", false));
        v.sync_clipboard(true);
        assert_eq!(board::read().unwrap().unwrap(), "ä ö", "Latin-1");
        assert_eq!(send(&mut v), r#"clip("grün",false)"#);
        say(&mut v, &clip(&utf8, true));
        v.sync_clipboard(true);
        assert_eq!(board::read().unwrap().unwrap(), utf8, "erweiterte Zwischenablage: nie umdeuten");
        assert_eq!(send(&mut v), r#"clip("grün",false)"#);
        say(&mut v, &clip(&utf8, false));
        v.sync_clipboard(true);
        assert_eq!(board::read().unwrap().unwrap(), "ä€");
        assert_eq!(send(&mut v), r#"clip("grün",true)"#);
        assert_eq!(send(&mut connected(VncSettings { clipboard_utf8: true, ..on })), r#"clip("grün",true)"#);
    }
}
