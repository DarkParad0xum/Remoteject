//! Ablauf eines Tabs gegen Server auf 127.0.0.1: SFTP aus `transfer_core::sftp::testsrv` immer, echte
//! Server (`src/transfer/testserver`) mit `REMOTEJECT_TRANSFER_LIVE=1` und `--ignored`.

use super::*;
use crate::session::LaunchSpec;

/// SFTP-Port des Containers. Ist 42022 belegt: Container mit `-p 127.0.0.1:<port>:42022` starten.
pub fn ssh_port() -> u16 {
    std::env::var("REMOTEJECT_TRANSFER_SSH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(42022)
}

struct T {
    tab: TransferTab,
    dir: PathBuf,
}

impl Drop for T {
    fn drop(&mut self) {
        self.tab.close();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn spec(port: u16, user: &str, password: &str, s: TransferSettings) -> LaunchSpec {
    LaunchSpec {
        conn_id: "test".into(),
        name: "Test".into(),
        host: format!("127.0.0.1:{port}"),
        protocol: s.proto.protocol(),
        settings: ProtoSettings::Transfer(s),
        username: user.into(),
        password: password.into(),
        domain: String::new(),
        cred_extra: Default::default(),
        tab_size: (1000, 700),
        rdp_cfg: Default::default(),
        vnc_cfg: Default::default(),
        putty_cfg: Default::default(),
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

fn tab(name: &str, spec: &LaunchSpec) -> T {
    let dir = std::env::temp_dir().join(format!("rdpm-transfer-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("lokal")).unwrap();
    let mut tab = TransferTab::pending(spec, &egui::Context::default()).unwrap();
    tab.known_hosts = dir.join("known_hosts");
    // Nicht im Datenordner: den tauschen andere Tests im selben Prozess aus
    tab.work = Some(dir.join("work"));
    tab.prepare(None, Some(&dir.join("lokal").display().to_string()));
    T { tab, dir }
}

impl T {
    fn until(&mut self, what: &str, mut ok: impl FnMut(&mut TransferTab) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            self.tab.poll();
            if ok(&mut self.tab) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{what}: {:?}, Meldungen {:?}, Protokoll {:#?}", self.tab.phase, self.tab.messages, self.tab.log);
    }

    fn connect(&mut self) {
        self.until("Verbinden", |t| {
            if matches!(t.question, Some(Question::Trust { .. })) {
                t.trust();
            }
            t.connected() && !t.remote.loading && !t.remote.path.is_empty()
        });
        self.until("lokaler Ordner", |t| !t.local.loading);
    }

    fn settled(&mut self) {
        self.until("Warteschlange", |t| t.running.is_none() && !t.queue.iter().any(|i| i.state == ItemState::Waiting));
        self.until("Ansicht", |t| !t.remote.loading && !t.local.loading);
    }

    /// Dateiaktion auf dem Server abwarten
    fn listed(&mut self, what: &str, name: &str, there: bool) {
        self.until(what, |t| !t.remote.loading && t.remote.entries.iter().any(|e| e.name == name) == there);
        assert!(self.tab.messages.is_empty(), "{what}: {:?}", self.tab.messages);
    }

    fn remote(&self, name: &str) -> FileEntry {
        self.tab.remote.entries.iter().find(|e| e.name == name).cloned().unwrap_or_else(|| panic!("{name} fehlt"))
    }

    fn local(&self, name: &str) -> PathBuf {
        self.dir.join("lokal").join(name)
    }
}

/// Neuer Server: erst die Frage nach dem Schlüssel, danach ohne Frage, bei anderem Schlüssel Warnung
#[test]
fn host_key_is_asked_once_and_a_change_warns() {
    let (port, fp, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("key", &spec(port, "pat", "pw", Default::default()));
    t.until("Frage", |t| t.question.is_some());
    match &t.tab.question {
        Some(Question::Trust { req, changed }) => {
            assert!(!changed);
            assert!(req.fingerprint.contains(&fp) || req.host_key.as_ref().is_some_and(|k| k.sha256 == fp), "{} {fp}", req.fingerprint);
        }
        _ => panic!("keine Frage nach dem Schlüssel"),
    }
    assert!(!t.tab.known_hosts.exists(), "vor dem Ja wird nichts gemerkt");
    t.tab.trust();
    t.connect();
    // Neu verbinden mit leerem Gedächtnis der Sitzung: jetzt gilt known_hosts
    t.tab.once.clear();
    t.tab.reconnect();
    t.until("Wieder verbunden", |t| {
        assert!(t.question.is_none(), "zweimal gefragt");
        t.connected()
    });
    // Derselbe Host und Port mit anderem Schlüssel
    let (other, _, _files) = transfer_core::sftp::testsrv::start();
    let text = std::fs::read_to_string(&t.tab.known_hosts).unwrap().replace(&port.to_string(), &other.to_string());
    std::fs::write(&t.tab.known_hosts, text).unwrap();
    t.tab.once.clear();
    t.tab.port = other;
    t.tab.reconnect();
    t.until("Warnung", |t| t.question.is_some());
    assert!(matches!(t.tab.question, Some(Question::Trust { changed: true, .. })));
}

#[test]
fn download_asks_for_existing_files() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("down", &spec(port, "pat", "pw", Default::default()));
    t.connect();
    assert_eq!(t.tab.remote.path, "/d");
    std::fs::write(t.local("b.txt"), "anderer Inhalt").unwrap();
    let all = t.tab.remote.entries.to_vec();
    t.tab.transfer(Side::Remote, &all, None);
    t.until("Frage", |t| matches!(t.question, Some(Question::Exists { .. })));
    assert_eq!(std::fs::read(t.local("a.txt")).unwrap(), b"hallo");
    t.tab.answer_exists(Act::Skip, false);
    t.settled();
    assert_eq!(std::fs::read(t.local("b.txt")).unwrap(), b"anderer Inhalt");
    let states: Vec<ItemState> = t.tab.queue.iter().map(|i| i.state.clone()).collect();
    assert_eq!(states, [ItemState::Done, ItemState::Skipped]);
    assert!(matches!(t.tab.xfer, Xfer::Ready(_)), "eigene Verbindung zum Übertragen");
    // Die Liste links zeigt das Neue
    assert!(t.tab.local.entries.iter().any(|e| e.name == "a.txt"));
    // "Für alle" gilt bis die Warteschlange leer ist, danach wird wieder gefragt
    t.tab.transfer(Side::Remote, &all, None);
    t.until("Frage", |t| matches!(t.question, Some(Question::Exists { .. })));
    t.tab.answer_exists(Act::Overwrite, true);
    t.settled();
    assert_eq!(std::fs::read(t.local("b.txt")).unwrap(), b"hallo");
    assert_eq!(t.tab.exists_all, None);
}

/// Angehalten startet nichts, entfernt ist entfernt, geschlossen fragt das Programm nach
#[test]
fn paused_queue_waits_and_counts_as_unfinished() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("pause", &spec(port, "pat", "pw", Default::default()));
    t.connect();
    assert_eq!(t.tab.unfinished(), None);
    t.tab.set_paused(true);
    let all = t.tab.remote.entries.to_vec();
    t.tab.transfer(Side::Remote, &all, None);
    // Derselbe Auftrag steht nicht doppelt
    t.tab.transfer(Side::Remote, &all, None);
    assert_eq!(t.tab.queue.len(), 2);
    for _ in 0..20 {
        t.tab.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(t.tab.queue.iter().all(|i| i.state == ItemState::Waiting));
    assert!(t.tab.unfinished().is_some());
    let first = t.tab.queue[0].id;
    t.tab.drop_items(&[first]);
    t.tab.set_paused(false);
    t.settled();
    assert_eq!(t.tab.queue.len(), 1);
    assert!(!t.local("a.txt").exists() && t.local("b.txt").exists());
    t.tab.close();
    assert_eq!(t.tab.poll(), [Step::Ended { text: None }]);
    assert_eq!(t.tab.poll(), []);
}

/// Reißt die Verbindung zum Übertragen ab, kommt das Ende des Auftrags womöglich nie an: ihr Empfänger
/// ist dann schon weg. Der Abriss gibt den Auftrag deshalb selbst frei.
#[test]
fn a_break_frees_the_running_job() {
    let mut t = tab("abriss", &spec(1, "pat", "pw", Default::default()));
    t.tab.push(Direction::Upload, t.dir.join("x"), "/x".into(), false, 5, None);
    let id = t.tab.queue[0].id;
    let run = |t: &mut T| {
        t.tab.queue[0].state = ItemState::Running;
        t.tab.running = Some(id);
    };
    run(&mut t);
    t.tab.xfer_event(Event::Disconnected);
    assert_eq!((t.tab.running, &t.tab.queue[0].state), (None, &ItemState::Waiting));
    // Das Ende kommt doch noch: es zählt nicht als zweiter Fehlversuch, auch nicht nach dem
    // Neuverbinden einer gemeinsamen Verbindung
    t.tab.xfer = Xfer::Shared;
    t.tab.job_event(Event::JobDone { id, ok: false, msg: "weg".into() });
    assert_eq!((t.tab.queue[0].tries, &t.tab.queue[0].state), (1, &ItemState::Waiting));
    // Mehr als zwei Abrisse beim selben Auftrag sind kein Zufall mehr
    for _ in 0..2 {
        run(&mut t);
        t.tab.xfer = Xfer::None;
        t.tab.xfer_event(Event::Disconnected);
    }
    assert!(matches!(t.tab.queue[0].state, ItemState::Failed(_)));
}

/// "Übergeordnetes Verzeichnis": Ziel je Seite, Doppelklick geht hoch, ganz oben fehlt die Zeile
#[test]
fn parent_row_leads_up() {
    let mut t = tab("darueber", &spec(1, "pat", "pw", Default::default()));
    t.tab.remote.path = "/var/www".into();
    assert_eq!(t.tab.parent_dir(Side::Remote).as_deref(), Some("/var"));
    assert_eq!(remote::remote_move_target("/var/www", "/var", "a"), "/var/a");
    assert_eq!(remote::remote_move_target("/var", "/", "a"), "/a");
    t.tab.remote.path = "/".into();
    assert_eq!(t.tab.parent_dir(Side::Remote), None);
    t.tab.local.path = r"C:\".into();
    assert_eq!(t.tab.parent_dir(Side::Local).as_deref(), Some(""));
    t.tab.local.path.clear();
    assert_eq!(t.tab.parent_dir(Side::Local), None);

    // Datei in den Ordner darüber ziehen, dann per Doppelklick hinterher
    let deep = t.dir.join("lokal").join("tief");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("a.txt"), "a").unwrap();
    t.tab.go(Side::Local, &deep.display().to_string());
    t.until("Ordner", |t| !t.local.loading && t.local.entries.len() == 1);
    let up = t.tab.parent_dir(Side::Local).unwrap();
    t.tab.move_into(Side::Local, vec!["a.txt".into()], &up);
    t.until("Verschieben", |t| t.local.entries.is_empty());
    assert!(t.local("a.txt").is_file());

    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx, "");
    let mut frame = |t: &mut T, time: f64, events: Vec<egui::Event>| {
        ctx.enable_accesskit();
        let r = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(r), time: Some(time), events, ..Default::default() }, |ui| {
            t.tab.show(ui, r, &crate::theme::LIGHT, true, true, 0);
        });
        out.textures_delta.clear();
        let nodes = out.platform_output.accesskit_update.map(|u| u.nodes).unwrap_or_default();
        nodes.iter().filter(|(_, n)| n.label().or(n.value()) == Some("Übergeordnetes Verzeichnis") || n.label().or(n.value()) == Some("Parent directory")).filter_map(|(_, n)| n.bounds()).map(|b| egui::pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0)).collect::<Vec<_>>()
    };
    let mut at = Vec::new();
    for i in 0..4 {
        at = frame(&mut t, i as f64, vec![]);
    }
    assert_eq!(at.len(), 1, "rechts ist die Wurzel offen");
    let button = |pressed| egui::Event::PointerButton { pos: at[0], button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    frame(&mut t, 10.0, vec![egui::Event::PointerMoved(at[0])]);
    frame(&mut t, 10.02, vec![button(true)]);
    frame(&mut t, 10.04, vec![button(false)]);
    assert!(t.tab.local.on_parent());
    frame(&mut t, 10.1, vec![button(true)]);
    frame(&mut t, 10.12, vec![button(false)]);
    t.until("hoch", |t| !t.local.loading && t.local.path.ends_with("lokal"));
    assert!(t.tab.local.selected.contains("tief"), "verlassener Ordner ist gewählt");
}

/// Strg+P: Terminal im offenen Ordner, mit derselben Anmeldung wie die Dateien
#[test]
fn terminal_starts_in_the_open_folder() {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx, "");
    let mut s = spec(2222, "pat", "pw", Default::default());
    s.conn_id = "FILES-abc".into();
    s.cred_extra.ssh_key = r"C:\k\id".into();
    let mut tab = TransferTab::demo(&s, &ctx).unwrap();
    let keys = egui::Event::Key { key: egui::Key::P, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::CTRL };
    let mut asked = false;
    let r = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(r), events: vec![keys], ..Default::default() }, |ui| {
        asked |= tab.show(ui, r, &crate::theme::LIGHT, true, true, 0).iter().any(|a| matches!(a, view::Action::Terminal));
    });
    out.textures_delta.clear();
    assert!(asked);

    let look = PuttySettings { font: "Cascadia Mono".into(), builtin: Some(false), ..Default::default() };
    let t = tab.shell_spec(look.clone()).unwrap();
    assert_eq!((t.conn_id.as_str(), t.host.as_str(), t.start_dir.as_str(), t.username.as_str()), ("SHELL-abc", "127.0.0.1", "/var/www/html", "pat"));
    assert!(matches!(&t.settings, ProtoSettings::Putty(p) if p.port == 2222 && p.uses_builtin() && p.font == "Cascadia Mono"));
    assert!(!t.cred_extra.ssh_key.is_empty());
    // Selbst eingegebene Anmeldung ersetzt die hinterlegte samt Schlüssel
    (tab.typed, tab.user, tab.password) = (true, "root".into(), zeroize::Zeroizing::new("neu".into()));
    let t = tab.shell_spec(look.clone()).unwrap();
    assert_eq!((t.username.as_str(), t.password.as_str(), t.cred_extra.ssh_key.as_str()), ("root", "neu", ""));
    tab.settings.proto = TransferProto::Ftps;
    assert!(tab.shell_spec(look).is_none());
}

/// Datei bearbeiten: holen, nach dem Speichern fragen, "nicht jetzt" fragt erst beim nächsten Stand
#[test]
fn edited_file_is_offered_for_upload() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("edit", &spec(port, "pat", "pw", Default::default()));
    t.connect();
    let a = t.remote("a.txt");
    t.tab.edit_outside(Side::Remote, &a);
    t.settled();
    let local = t.tab.edits[0].local.clone();
    assert_eq!(std::fs::read(&local).unwrap(), b"hallo");
    assert!(t.tab.question.is_none());
    std::fs::write(&local, "hallo zusammen").unwrap();
    assert!(t.tab.unfinished().is_some(), "ungespeicherte Änderung zählt beim Schließen");
    t.until("Frage", |t| matches!(t.question, Some(Question::Upload { .. })));
    t.tab.answer_upload(false, false);
    assert_eq!(t.tab.unfinished(), None);
    let work = t.tab.work.clone().unwrap();
    t.tab.close();
    assert!(!work.exists(), "Zwischendateien verschwinden mit dem Tab");
}

/// Der Editor des Tabs `n`, geändert und gespeichert
fn save_as(t: &mut T, n: usize, text: &str) -> bool {
    let mut ed = t.tab.editors.remove(n);
    ed.text = text.into();
    assert!(ed.modified());
    let ok = t.tab.save_editor(&mut ed);
    assert_eq!(ed.modified(), !ok);
    t.tab.editors.insert(n, ed);
    ok
}

fn close_editor(t: &mut T) {
    let ed = t.tab.editors.remove(0);
    t.tab.editor_closed(&ed);
}

/// Holt die Datei vom Server noch einmal und gibt ihren Inhalt zurück
fn on_server(t: &mut T, name: &str) -> Vec<u8> {
    let _ = std::fs::remove_file(t.local(name));
    let e = t.remote(name);
    t.tab.transfer(Side::Remote, &[e], None);
    t.settled();
    std::fs::read(t.local(name)).unwrap()
}

/// Der Server lehnt das Hochladen ab (der Testserver liest nur): der Editor sagt es, und der Text geht
/// auch nach dem Schließen nicht verloren
#[test]
fn rejected_upload_keeps_the_text() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("editor", &spec(port, "pat", "pw", Default::default()));
    t.connect();
    let a = t.remote("a.txt");
    t.tab.edit(Side::Remote, &a);
    t.settled();
    assert_eq!(t.tab.editors.len(), 1, "{:?}", t.tab.messages);
    assert_eq!((t.tab.editors[0].text.as_str(), t.tab.editors[0].title.as_str()), ("hallo", "a.txt"));
    // Noch einmal: derselbe Editor
    t.tab.edit(Side::Remote, &a);
    t.settled();
    assert_eq!((t.tab.editors.len(), t.tab.unfinished()), (1, None));
    t.tab.editors[0].text = "x".into();
    assert!(t.tab.unfinished().is_some_and(|s| s.contains("a.txt")), "ungespeicherter Text zählt beim Schließen");
    assert!(save_as(&mut t, 0, "abgelehnt"));
    t.settled();
    let id = t.tab.editors[0].edit().unwrap();
    assert_eq!(t.tab.sending(id).map(|s| s.0), Some(true));
    assert_eq!(t.tab.messages.len(), 1);
    close_editor(&mut t);
    assert!(t.tab.unfinished().is_some());
    t.tab.edit(Side::Remote, &a);
    t.settled();
    assert_eq!(t.tab.editors[0].text, "abgelehnt");
    assert!(t.tab.question.is_none(), "im Editor wird nicht gefragt");
}

/// Eingebauter Editor an echten Servern: Speichern lädt ohne Frage hoch, danach bleibt nichts liegen
#[test]
#[ignore]
fn transfer_live_editor() {
    assert!(std::env::var_os("REMOTEJECT_TRANSFER_LIVE").is_some(), "Container starten, siehe src/transfer/testserver");
    for (proto, port, dir) in [(TransferProto::Sftp, ssh_port(), ""), (TransferProto::Ftpes, 42021, ""), (TransferProto::WebDav, 42080, "/dav")] {
        let mut set = TransferSettings::default();
        set.set_proto(proto);
        set.dav_root = dir.into();
        let mut t = tab(&format!("live-editor-{proto:?}"), &spec(port, "test", "nur-ein-Test-1", set));
        t.connect();
        let name = format!("editor-{proto:?}.conf");
        std::fs::write(t.local(&name), "hallo\n").unwrap();
        let path = t.local(&name);
        t.tab.upload_paths(&[path], None);
        t.until("hochgeladen", |t| matches!(t.question, Some(Question::Exists { .. })) || t.running.is_none() && !t.queue.iter().any(|i| i.state == ItemState::Waiting));
        if t.tab.question.is_some() {
            t.tab.answer_exists(Act::Overwrite, false);
        }
        t.settled();
        t.listed("da", &name, true);
        let a = t.remote(&name);
        let open = |t: &mut T| {
            t.tab.edit(Side::Remote, &a);
            t.settled();
            assert_eq!(t.tab.editors.len(), 1, "{proto:?} {:?}", t.tab.messages);
        };

        // Dreimal schnell hintereinander: oben liegt der letzte Stand
        open(&mut t);
        let id = t.tab.editors[0].edit().unwrap();
        for text in ["eins\n".repeat(200_000), "zwei zwei".into(), "drei\nÄ".into()] {
            assert!(save_as(&mut t, 0, &text));
            assert!(t.tab.unfinished().is_some());
            t.tab.poll();
        }
        t.settled();
        assert!(t.tab.question.is_none());
        assert_eq!(t.tab.sending(id).map(|s| s.0), Some(false), "{proto:?} {:?}", t.tab.messages);
        assert_eq!(t.tab.unfinished(), None);
        assert_eq!(on_server(&mut t, &name), "drei\nÄ".as_bytes(), "{proto:?}");

        // Speichern und gleich schließen: hochgeladen wird trotzdem, dann aufgeräumt
        let local = t.tab.edits[0].local.clone();
        assert!(save_as(&mut t, 0, "gleich zu"));
        close_editor(&mut t);
        assert_eq!(t.tab.edits.len(), 1);
        t.settled();
        assert!(t.tab.edits.is_empty() && !local.exists());
        assert_eq!(on_server(&mut t, &name), b"gleich zu", "{proto:?}");

        // Aus der Warteschlange genommen, bevor es losging: der Text bleibt
        open(&mut t);
        t.tab.paused = true;
        assert!(save_as(&mut t, 0, "nicht angekommen"));
        let up = t.tab.queue.last().unwrap().id;
        t.tab.drop_items(&[up]);
        close_editor(&mut t);
        assert!(t.tab.unfinished().is_some());
        t.tab.paused = false;
        open(&mut t);
        assert_eq!(t.tab.editors[0].text, "nicht angekommen");
        assert!(save_as(&mut t, 0, "jetzt aber"));
        t.settled();
        assert_eq!(on_server(&mut t, &name), b"jetzt aber", "{proto:?}");

        // Ohne Verbindung gespeichert: nach dem Neuverbinden geht es hoch
        t.tab.stop_handles();
        t.tab.phase = Phase::Ended(None);
        assert!(save_as(&mut t, 0, "unterwegs"));
        let id = t.tab.editors[0].edit().unwrap();
        assert_eq!(t.tab.sending(id).map(|s| s.0), Some(true));
        t.tab.reconnect();
        t.connect();
        t.settled();
        assert_eq!(on_server(&mut t, &name), b"unterwegs", "{proto:?}");
        assert_eq!(t.tab.unfinished(), None);
    }
}

/// Dateien dieses PCs: speichern direkt, ohne Warteschlange; fremde Änderungen überschreibt erst das
/// zweite Speichern
#[test]
fn local_files_in_the_editor() {
    let mut t = tab("editor-lokal", &spec(1, "pat", "pw", Default::default()));
    std::fs::write(t.local("notiz.ini"), b"[a]\r\nb=\xFC\r\n").unwrap();
    std::fs::write(t.local("bild"), b"\x89PNG\0\0").unwrap();
    let file = |n: &str| FileEntry { name: n.into(), size: 9, ..Default::default() };
    let open = |t: &mut T, n: &str| {
        t.until("lokaler Ordner", |t| { t.poll_local(); !t.local.loading && !t.local.path.is_empty() });
        t.tab.edit(Side::Local, &file(n));
        t.until("gelesen", |t| { t.poll_local(); t.loading.is_empty() });
    };
    open(&mut t, "bild");
    assert_eq!((t.tab.editors.len(), t.tab.messages.len()), (0, 1), "kein Text");
    t.tab.messages.clear();
    open(&mut t, "notiz.ini");
    open(&mut t, "notiz.ini");
    assert_eq!(t.tab.editors.len(), 1);
    assert_eq!(t.tab.editors[0].text, "[a]\nb=ü\n");
    assert!(save_as(&mut t, 0, "[a]\nb=ä\n"));
    assert_eq!(std::fs::read(t.local("notiz.ini")).unwrap(), b"[a]\r\nb=\xE4\r\n");
    assert!(!save_as(&mut t, 0, "✓"), "gibt es in Windows-1252 nicht");
    assert_eq!(std::fs::read(t.local("notiz.ini")).unwrap(), b"[a]\r\nb=\xE4\r\n");
    std::fs::write(t.local("notiz.ini"), "von woanders").unwrap();
    assert!(!save_as(&mut t, 0, "neu"));
    assert_eq!(std::fs::read(t.local("notiz.ini")).unwrap(), b"von woanders");
    assert!(save_as(&mut t, 0, "neu"));
    assert_eq!(std::fs::read(t.local("notiz.ini")).unwrap(), b"neu");
    assert!(t.tab.queue.is_empty() && t.tab.edits.is_empty());
}

#[test]
fn programs_from_the_server_are_refused() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut t = tab("exe", &spec(port, "pat", "pw", Default::default()));
    t.connect();
    t.tab.edit(Side::Remote, &FileEntry { name: "setup.exe".into(), ..Default::default() });
    assert_eq!(t.tab.messages.len(), 1);
    assert!(t.tab.edits.is_empty() && t.tab.queue.is_empty());
    // Doppelklick auf so etwas überträgt, auf Text öffnet er den Editor
    let is = |n: &str, size| TransferTab::is_text(&FileEntry { name: n.into(), size, ..Default::default() });
    assert!(["a.conf", "Dockerfile", ".htaccess", "nginx.conf.bak", "x.php", ".zip"].iter().all(|n| is(n, 5)));
    assert!(!["setup.exe", "a.ZIP", "b.jpg", "c.pdf"].iter().any(|n| is(n, 5)) && !is("groß.log", text::MAX_BYTES + 1));
}

#[test]
fn missing_login_is_asked_before_connecting() {
    let s = |p| TransferSettings { proto: p, ..Default::default() };
    let ask = |user: &str, pw: &str, set: TransferSettings| matches!(tab("login", &spec(1, user, pw, set)).tab.question, Some(Question::Login { .. }));
    assert!(ask("", "", s(TransferProto::Sftp)));
    assert!(!ask("pat", "", s(TransferProto::Sftp)), "SFTP versucht erst Agent und Schlüssel");
    assert!(ask("pat", "", s(TransferProto::Ftpes)));
    assert!(ask("pat", "", s(TransferProto::WebDavs)));
    assert!(!ask("", "", TransferSettings { anonymous: true, ..s(TransferProto::Ftp) }));
    assert!(ask("", "", TransferSettings { anonymous: true, ..s(TransferProto::Sftp) }), "anonym gibt es bei SFTP nicht");
}

/// Ein Server, der nicht da ist, endet mit Text, und ein geschlossener Tab meldet genau ein Ende
#[test]
fn unreachable_server_ends_with_text() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut t = tab("weg", &spec(free, "pat", "pw", Default::default()));
    let mut ended = None;
    let start = Instant::now();
    while ended.is_none() && start.elapsed() < Duration::from_secs(20) {
        ended = t.tab.poll().into_iter().find_map(|s| if let Step::Ended { text } = s { Some(text) } else { None });
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ended.flatten().is_some_and(|t| !t.is_empty()));
    assert!(t.tab.failure_text().is_some());
    assert!(t.tab.poll().is_empty(), "das Ende kommt einmal");
}

#[test]
fn files_from_an_ssh_connection() {
    let mut s = spec(1, "root", "pw", Default::default());
    s.conn_id = "abc".into();
    s.host = "srv1".into();
    assert!(files_spec(&s).is_none(), "nur aus SSH");
    let ssh = crate::model::PuttySettings { proto: PuttyProto::Ssh, port: 2222, ..Default::default() };
    s.protocol = Protocol::Putty;
    s.settings = ProtoSettings::Putty(ssh.clone());
    let f = files_spec(&s).unwrap();
    assert_eq!(f.conn_id, "FILES-abc");
    let t = TransferTab::pending(&f, &egui::Context::default()).unwrap();
    assert_eq!((t.host.as_str(), t.port, t.user.as_str()), ("srv1", 2222, "root"));
    s.settings = ProtoSettings::Putty(crate::model::PuttySettings { proto: PuttyProto::Telnet, ..ssh });
    assert!(files_spec(&s).is_none());
}

/// Mit einem Einmalcode im Kennwort gibt es keine zweite Anmeldung: alles läuft über die erste
#[test]
fn one_time_password_uses_one_connection() {
    let (port, _, _files) = transfer_core::sftp::testsrv::start();
    let mut s = spec(port, "pat", "pw", Default::default());
    s.cred_extra.otp_secret = "JBSWY3DPEHPK3PXP".into();
    s.cred_extra.otp_mode = crate::otp::MODE_FIELD + 1;
    let mut t = tab("otp", &s);
    t.connect();
    assert_ne!(*t.tab.password, "pw");
    let all = t.tab.remote.entries.to_vec();
    t.tab.transfer(Side::Remote, &all, None);
    t.settled();
    assert!(matches!(t.tab.xfer, Xfer::Shared));
    assert!(t.tab.queue.iter().all(|i| i.state == ItemState::Done));
    assert!(t.tab.connected() && !t.tab.remote.loading);
}

/// OpenSSH: hinterlegter Schlüssel, falsches Kennwort, gar kein Kennwort
#[test]
#[ignore]
fn transfer_live_logins() {
    assert!(std::env::var_os("REMOTEJECT_TRANSFER_LIVE").is_some());
    let key = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/sshkeys/testdata/wegwerf")).unwrap();
    let mut s = spec(ssh_port(), "test", "dieses Kennwort sieht der Server nie", Default::default());
    s.cred_extra.ssh_key_embedded = true;
    s.cred_extra.ssh_key = "wegwerf".into();
    s.cred_extra.ssh_key_data = crate::app::base64_encode(&key);
    let mut t = tab("live-key", &s);
    t.connect();
    assert!(t.tab.connect_spec().site.pass.is_empty());
    t.tab.close();

    let mut t = tab("live-falsch", &spec(ssh_port(), "test", "falsch", Default::default()));
    t.until("abgelehnt", |t| {
        if matches!(t.question, Some(Question::Trust { .. })) {
            t.trust();
        }
        t.failure_text().is_some()
    });
    t.tab.set_login("test", "nur-ein-Test-1");
    t.tab.reconnect();
    t.connect();
    t.tab.close();

    let mut t = tab("live-ohne", &spec(ssh_port(), "test", "", Default::default()));
    t.until("Frage nach dem Kennwort", |t| {
        if matches!(t.question, Some(Question::Trust { .. })) {
            t.trust();
        }
        matches!(t.question, Some(Question::Login { .. }))
    });
    t.tab.set_login("test", "nur-ein-Test-1");
    t.connect();
}

/// Anhalten und Verbindungsabriss mitten in der Datei, je Richtung: danach geht es dort weiter, und
/// der Inhalt stimmt. Der Abriss trifft beide Verbindungen (`docker exec` beendet die Prozesse).
#[test]
#[ignore]
fn transfer_live_interrupted() {
    assert!(std::env::var_os("REMOTEJECT_TRANSFER_LIVE").is_some());
    // Reste eines abgebrochenen Laufs
    let _ = std::process::Command::new("docker").args(["exec", "rdpm-transfer-test", "sh", "-c", "rm -f /home/test/ab-*"]).status();
    let big: Vec<u8> = (0..4_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    for (proto, port) in [(TransferProto::Sftp, ssh_port()), (TransferProto::Ftpes, 42021)] {
        let mut set = TransferSettings::default();
        set.set_proto(proto);
        (set.limit_up, set.limit_down) = (1500, 1500);
        let mut t = tab(&format!("live-ab-{proto:?}"), &spec(port, "test", "nur-ein-Test-1", set));
        t.connect();
        let (name, back) = (format!("ab-{proto:?}.bin"), format!("zurueck-{proto:?}.bin"));
        std::fs::write(t.local(&name), &big).unwrap();
        let (up, down) = (t.local(&name), t.local(&back));
        let remote_file = remote::remote_join(&t.tab.remote.path.clone(), &name);
        for dir in [Direction::Upload, Direction::Download] {
            let local = if dir == Direction::Upload { up.clone() } else { down.clone() };
            t.tab.push(dir, local, remote_file.clone(), false, big.len() as u64, None);
            let i = t.tab.queue.len() - 1;
            t.until("läuft", |t| t.queue[i].done > 500_000);
            t.tab.set_paused(true);
            t.until("angehalten", |t| t.running.is_none());
            assert_eq!(t.tab.queue[i].state, ItemState::Waiting, "{proto:?} {dir:?}");
            t.tab.set_paused(false);
            t.until("weiter", |t| t.queue[i].done > 1_500_000);
            let killed = std::process::Command::new("docker").args(["exec", "rdpm-transfer-test", "pkill", "-9", "-u", "test"]).status().unwrap();
            assert!(killed.success());
            // Beide verbinden sich von selbst neu, spätestens wenn man etwas tut
            t.settled();
            t.tab.refresh(Side::Remote);
            t.until("wieder da", |t| {
                assert_eq!(t.failure_text(), None);
                t.connected() && !t.remote.loading && t.remote.entries.iter().any(|e| e.name == name)
            });
            assert_eq!(t.tab.queue[i].state, ItemState::Done, "{proto:?} {dir:?} {:#?}", t.tab.log);
        }
        assert!(std::fs::read(&down).unwrap() == big, "{proto:?}: Inhalt nach Unterbrechungen");
        t.tab.refresh(Side::Remote);
        t.until("Liste", |t| !t.remote.loading);
        let e = t.remote(&name);
        t.tab.delete(Side::Remote, vec![e]);
        t.listed("Aufräumen", &name, false);
    }
}

/// Alle Protokolle gegen echte Server aus dem Container: Ordner hinauf und herunter, anlegen,
/// umbenennen, bearbeiten, fortsetzen, löschen.
#[test]
#[ignore]
fn transfer_live() {
    assert!(std::env::var_os("REMOTEJECT_TRANSFER_LIVE").is_some(), "Container starten, siehe src/transfer/testserver");
    for (proto, port) in [
        (TransferProto::Sftp, ssh_port()),
        (TransferProto::Ftp, 42021),
        (TransferProto::Ftpes, 42021),
        (TransferProto::Ftps, 42990),
        (TransferProto::WebDav, 42080),
        (TransferProto::WebDavs, 42443),
    ] {
        let start = Instant::now();
        let mut set = TransferSettings::default();
        set.set_proto(proto);
        set.dav_root = if proto.is_dav() { "/dav".into() } else { String::new() };
        let mut t = tab(&format!("live-{proto:?}"), &spec(port, "test", "nur-ein-Test-1", set));
        t.connect();
        let name = format!("lauf-{proto:?}");
        // Reste eines abgebrochenen Laufs
        if t.tab.remote.entries.iter().any(|e| e.name == name) {
            let old = t.remote(&name);
            t.tab.delete(Side::Remote, vec![old]);
            t.listed("Aufräumen", &name, false);
        }
        t.tab.make_dir(Side::Remote, &name);
        t.listed("Ordner anlegen", &name, true);
        t.tab.enter(Side::Remote, &name);
        t.until("Ordner öffnen", |t| !t.remote.loading && t.remote.path.ends_with(&name));

        // Ordner mit Umlauten, leerer Datei und 3 MB hinauf
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        std::fs::create_dir_all(t.local("Büro").join("tief er")).unwrap();
        std::fs::write(t.local("Büro").join("leer.txt"), "").unwrap();
        std::fs::write(t.local("Büro").join("tief er").join("groß.bin"), &big).unwrap();
        let path = t.local("Büro");
        t.tab.upload_paths(&[path], None);
        t.settled();
        assert_eq!(t.tab.queue[0].state, ItemState::Done, "{proto:?} {:#?}", t.tab.log);
        assert!(matches!(t.tab.xfer, Xfer::Ready(_)), "{proto:?}: zweite Verbindung");
        t.listed("Ordner da", "Büro", true);

        // Umbenennen und wieder herunter
        t.tab.rename(Side::Remote, "Büro", "Büro 2");
        t.listed("Umbenennen", "Büro 2", true);
        let e = t.remote("Büro 2");
        t.tab.transfer(Side::Remote, &[e], None);
        t.settled();
        assert_eq!(t.tab.queue[1].state, ItemState::Done, "{proto:?} {:#?}", t.tab.log);
        assert!(std::fs::read(t.local("Büro 2").join("tief er").join("groß.bin")).unwrap() == big, "{proto:?}: Inhalt");
        assert_eq!(std::fs::metadata(t.local("Büro 2").join("leer.txt")).unwrap().len(), 0);

        // Halbe Datei fortsetzen
        std::fs::write(t.local("groß.bin"), &big[..1_000_000]).unwrap();
        t.tab.enter(Side::Remote, "Büro 2/tief er");
        t.until("tiefer Ordner", |t| !t.remote.loading && t.remote.path.ends_with("tief er"));
        let e = t.remote("groß.bin");
        t.tab.transfer(Side::Remote, &[e], None);
        t.until("Frage", |t| matches!(t.question, Some(Question::Exists { .. })));
        t.tab.answer_exists(Act::Resume, false);
        t.settled();
        assert!(std::fs::read(t.local("groß.bin")).unwrap() == big, "{proto:?}: fortgesetzt");

        // Bearbeiten und hochladen
        std::fs::write(t.local("notiz.txt"), "alt").unwrap();
        let path = t.local("notiz.txt");
        t.tab.upload_paths(&[path], None);
        t.settled();
        t.listed("Notiz da", "notiz.txt", true);
        let e = t.remote("notiz.txt");
        t.tab.edit_outside(Side::Remote, &e);
        t.settled();
        let local = t.tab.edits[0].local.clone();
        assert_eq!(std::fs::read(&local).unwrap(), b"alt");
        std::fs::write(&local, "neuer Text").unwrap();
        t.until("Frage", |t| matches!(t.question, Some(Question::Upload { .. })));
        t.tab.answer_upload(true, false);
        t.settled();
        t.until("neue Größe", |t| t.remote.entries.iter().any(|e| e.name == "notiz.txt" && e.size == 10));
        assert_eq!(t.tab.unfinished(), None);

        // Verschieben, Rechte, alles löschen
        t.tab.up(Side::Remote);
        t.until("hoch", |t| !t.remote.loading && t.remote.path.ends_with("Büro 2"));
        assert!(t.tab.remote.selected.contains("tief er"), "verlassener Ordner ist gewählt");
        if !proto.is_dav() {
            let set = |mode, set_mode, gid| Cmd::ChmodTree { items: vec![("leer.txt".into(), false, false)], mode, dir_mode: 0, recurse: false, files: true, dirs: false, set_mode, uid: None, gid };
            t.tab.send(set(0o600, true, None));
            t.until("Rechte", |t| !t.remote.loading && t.remote.entries.iter().any(|e| e.name == "leer.txt" && e.attrib.starts_with("-rw-------")));
            if proto == TransferProto::Sftp {
                // Namen vom Server, dann die Gruppe: dafür reicht, dass das Konto Mitglied ist
                let a = t.tab.accounts().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                assert!(a.users.contains(&("root".into(), 0)) && a.groups.contains(&("www-data".into(), 33)), "{a:?}");
                t.tab.send(set(0, false, Some(33)));
                t.until("Gruppe", |t| !t.remote.loading && t.remote.entries.iter().any(|e| e.name == "leer.txt" && e.group == "www-data" && e.attrib.starts_with("-rw-------")));
                // Verschenken darf nur root, die Meldung nennt die Datei
                t.tab.send(set(0, false, Some(0)));
                t.until("Ablehnung", |t| !t.messages.is_empty());
                let m = std::mem::take(&mut t.tab.messages);
                assert!(m[0].contains("leer.txt: "), "{m:?}");
                t.until("Liste", |t| !t.remote.loading);
            }
        }
        t.tab.move_into(Side::Remote, vec!["leer.txt".into()], "tief er");
        t.listed("Verschieben", "leer.txt", false);
        t.tab.up(Side::Remote);
        t.until("hoch", |t| !t.remote.loading && t.remote.path.ends_with(&name));
        t.tab.up(Side::Remote);
        t.until("hoch", |t| !t.remote.loading && !t.remote.path.ends_with(&name));
        let e = t.remote(&name);
        t.tab.delete(Side::Remote, vec![e]);
        t.listed("Löschen", &name, false);
        eprintln!("{proto:?}: {:.1} s", start.elapsed().as_secs_f32());
    }
}
