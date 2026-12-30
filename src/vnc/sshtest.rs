//! Tests zu `ssh.rs`. Die mit `real_ssh` starten das ssh.exe dieses Rechners gegen den Testserver
//! (`sshserver.rs`) auf 127.0.0.1, mit eigener known_hosts und ohne Konfiguration, Agent und
//! Schlüssel des Benutzers. Ohne ssh.exe werden sie übersprungen.

use super::super::bridge::tests::{assert_threads_gone, frame, open_ws, wait_end};
use super::super::bridge::{Bridge, End};
use super::super::sshserver::{Config, Login, TestSsh};
use super::*;
use std::io::Write;
use std::net::TcpListener;

const PW: &str = "geheim Ü€\"1";

fn no_wake() {}

fn tunnel(v: VncSettings) -> Tunnel {
    Tunnel::of(&VncSettings { ssh_tunnel: true, ..v }, "srv1", 5901).unwrap()
}

fn has_pair(a: &[String], x: &str, y: &str) -> bool {
    a.windows(2).any(|w| w[0] == x && w[1] == y)
}

#[test]
fn target_depends_on_the_ssh_host() {
    assert!(Tunnel::of(&VncSettings::default(), "srv1", 5900).is_none());
    for own in ["", " SRV1 "] {
        let x = tunnel(VncSettings { ssh_host: own.into(), ssh_port: 0, ..Default::default() });
        assert_eq!((x.host.to_lowercase().as_str(), x.port, &x.target), ("srv1", 22, &("127.0.0.1".to_string(), 5901)));
    }
    let x = tunnel(VncSettings { ssh_host: "sprung".into(), ssh_port: 2222, ..Default::default() });
    assert_eq!((x.name().as_str(), &x.target), ("sprung:2222", &("srv1".to_string(), 5901)));
    let x = Tunnel::of(&VncSettings { ssh_tunnel: true, ssh_host: "sprung".into(), ..Default::default() }, "[fe80::1]", 5900).unwrap();
    assert!(has_pair(&x.args().unwrap(), "-W", "[fe80::1]:5900"));
}

#[test]
fn arguments_are_complete_and_without_secrets() {
    let a = tunnel(VncSettings { ssh_user: "tester".into(), ssh_password: PW.into(), ssh_port: 2222, ..Default::default() }).args().unwrap();
    assert!(has_pair(&a, "-l", "tester") && has_pair(&a, "-p", "2222") && has_pair(&a, "-W", "127.0.0.1:5901") && has_pair(&a, "--", "srv1"));
    assert!(a.iter().any(|x| x.starts_with("PreferredAuthentications=password,")));
    assert!(!a.iter().any(|x| x.contains("geheim")));
    let a = tunnel(VncSettings::default()).args().unwrap();
    assert!(!a.iter().any(|x| x == "-l" || x == "-p" || x == "-i" || x.starts_with("PreferredAuthentications")));
    // Nur die Shell des Terminals schaltet das Escape-Zeichen ab, der Tunnel bleibt unverändert
    assert!(!a.iter().any(|x| x.starts_with("EscapeChar")));
}

/// Ältere kennen nicht alle `COMMON_OPTIONS` und brechen daran ab.
#[test]
fn old_ssh_is_refused() {
    let check = |v| check_version(Path::new("C:/x/ssh.exe"), v);
    for v in [(7, 7, 2, 1), (8, 1, 0, 1), (8, 6, 0, 1)] {
        let e = check(Some(v)).unwrap_err();
        assert!(e.contains("8.7") && e.contains(&format!("{}.{}", v.0, v.1)) && !e.contains("Tunnel"), "{e}");
    }
    assert!([Some((8, 7, 0, 0)), Some((9, 5, 6, 5)), Some((10, 0, 0, 0)), None].into_iter().all(|v| check(v).is_ok()));
}

#[test]
fn encrypted_the_whole_way_only_to_the_ssh_server_itself() {
    let way = |ssh: &str, host: &str| Tunnel::of(&VncSettings { ssh_tunnel: true, ssh_host: ssh.into(), ..Default::default() }, host, 5900).unwrap().whole_way();
    assert!(way("", "srv1") && way("SRV1", "srv1") && way("sprung", "127.0.0.1") && way("sprung", "localhost") && way("sprung", "[::1]"));
    assert!(!way("sprung", "srv1") && !way("sprung", "192.0.2.1"));
}

/// Nichts davon darf als Option, als anderes Ziel oder als Platzhalter bei ssh ankommen.
#[test]
fn dangerous_values_are_refused() {
    let v = VncSettings::default;
    for h in ["-oProxyCommand=calc", "a b", "x@y", "ssh://x", "a\nb", "a;b", "a%h", "-"] {
        assert!(tunnel(VncSettings { ssh_host: h.into(), ..v() }).args().is_err(), "{h}");
        let x = Tunnel::of(&VncSettings { ssh_tunnel: true, ssh_host: "sprung".into(), ..v() }, h, 5900).unwrap();
        assert!(x.args().is_err(), "Ziel {h}");
    }
    for u in ["-l", "-oProxyCommand=calc", "a\nb", "a;b", "a|b", "a`b", "$(a)", "a&b", "a'b", "a\"b", "a b", "a>b", "a%r", "dom\\"] {
        assert!(tunnel(VncSettings { ssh_user: u.into(), ..v() }).args().is_err(), "{u}");
    }
    for u in ["tester", "DOM\\max.muster", "max@dom.example", "svc_backup-1", "müller"] {
        assert!(has_pair(&tunnel(VncSettings { ssh_user: u.into(), ..v() }).args().unwrap(), "-l", u), "{u}");
    }
    for k in ["-x", "C:/%h/id", "C:/${HOME}/id", "C:/gibt/es/nicht"] {
        assert!(tunnel(VncSettings { ssh_key_file: k.into(), ..v() }).args().is_err(), "{k}");
    }
    assert!(tunnel(VncSettings { ssh_key_file: "C:/x/key.ppk".into(), ..v() }).args().unwrap_err().contains("PuTTYgen"));
}

/// Das hinterlegte Kennwort passt nur zur Frage nach dem Kennwort, die Passphrase nur zum eigenen
/// Schlüssel.
#[test]
fn stored_password_only_for_its_question() {
    let pw = tunnel(VncSettings { ssh_password: "x".into(), ..Default::default() });
    for p in ["tester@srv1's password: ", "(tester@srv1) Password: ", "(tester@srv1) Passwort: ", "(a@b) Password for tester: "] {
        assert!(pw.stored_fits(p), "{p}");
    }
    for p in [
        "(tester@srv1) Verification code: ",
        "(tester@srv1) New password: ",
        "tester@srv1's old password: ",
        "Enter passphrase for key 'C:\\x': ",
        "The authenticity of host",
        "(a@b) Password: \nand code: ",
    ] {
        assert!(!pw.stored_fits(p), "{p}");
    }
    assert!(!tunnel(VncSettings::default()).stored_fits("tester@srv1's password: "), "ohne Kennwort");
    let key = tunnel(VncSettings { ssh_password: "x".into(), ssh_key_file: "C:\\Keys\\id_test".into(), ..Default::default() });
    assert!(key.stored_fits("Enter passphrase for key 'C:/keys/id_test': ") && key.stored_fits("Enter passphrase for key 'C:\\Keys\\id_test': "));
    for p in ["Enter passphrase for key 'C:\\Keys\\id_andere': ", "Enter passphrase for key 'C:\\Keys': ", "tester@srv1's password: ", "(tester@srv1) Password: "] {
        assert!(!key.stored_fits(p), "{p}");
    }
    let long = format!("C:\\{}\\id", "x".repeat(120));
    let key = tunnel(VncSettings { ssh_password: "x".into(), ssh_key_file: long.clone(), ..Default::default() });
    assert!(key.stored_fits(&format!("Enter passphrase for key '{}': ", &long[..100])));
}

#[test]
fn questions_are_told_apart() {
    let k = |prompt: &str, hint: &str| kind(&Request { prompt: prompt.into(), hint: hint.into(), pid: 0 });
    let host = "The authenticity of host 'x (1.2.3.4)' can't be established.\n...\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";
    assert_eq!(k(host, ""), AskKind::HostKey);
    assert_eq!(k("Add key x to agent?", "confirm"), AskKind::Confirm);
    assert_eq!(k("Accept updated hostkeys? (yes/no): ", ""), AskKind::Confirm);
    assert_eq!(k(&format!("(a@b) {host}"), ""), AskKind::Secret, "vom Server nachgemacht");
    assert_eq!(k("a@b's password: ", ""), AskKind::Secret);
    assert_eq!(clean("(a@b) \u{1b}[31mrot\u{202e}x\r\nzwei \n"), "(a@b) [31mrotx\nzwei");
}

#[test]
fn errors_are_explained() {
    let x = tunnel(VncSettings { ssh_host: "sprung".into(), ..Default::default() });
    let e = |s: &str, up| explain(s, up, &x);
    // Netzfehler: ein neuer Versuch kann gelingen
    let net = |s: &str, up| e(s, up).1.then(|| e(s, up).0).expect("Netzfehler");
    let fin = |s: &str, up| (!e(s, up).1).then(|| e(s, up).0).expect("endgültig");
    let changed = fin("@@@@\n@  WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!  @\n@@@@\nThe fingerprint for the ED25519 key sent by the remote host is\nSHA256:NEU.\nPlease contact your system administrator.\nOffending ED25519 key in C:\\Users\\x/.ssh/known_hosts:7\nHost key verification failed.\n", false);
    assert!(changed.contains("SHA256:NEU\n") && changed.contains("C:\\Users\\x/.ssh/known_hosts:7") && changed.contains("abgebrochen"), "{changed}");
    let denied = fin("Warning: Permanently added 'x' (ED25519) to the list of known hosts.\nPermission denied, please try again.\ntester@sprung: Permission denied (publickey,password).\n", false);
    assert!(denied.contains("Anmeldung abgelehnt") && denied.ends_with("abgelehnt.\ntester@sprung: Permission denied (publickey,password)."), "{denied}");
    assert!(net("ssh: connect to host sprung port 22: Connection refused", false).contains("nicht erreichbar"));
    assert!(net("banner exchange: Connection to UNKNOWN port -1: Connection refused", false).contains("nicht erreichbar"));
    assert!(net("ssh: Could not resolve hostname sprung: x", false).contains("auflösen"));
    assert!(fin("channel 0: open failed: administratively prohibited: open failed\nstdio forwarding failed", false).contains("AllowTcpForwarding"));
    assert!(net("channel 0: open failed: connect failed: Connection refused\nstdio forwarding failed", false).contains("srv1:5901"));
    assert!(fin("ssh_askpass: posix_spawnp: No such file\nHost key verification failed.", false).contains("nicht nach der Anmeldung fragen"));
    let key = fin("Willkommen\nLoad key \"C:\\x\": bad permissions\nnoch was\na@b: Permission denied (publickey).\n", false);
    assert!(key.ends_with("abgelehnt.\nLoad key \"C:\\x\": bad permissions\na@b: Permission denied (publickey)."), "{key}");
    assert!(fin("Received disconnect from 192.0.2.1 port 22:2: Too many authentication failures\nDisconnected from 192.0.2.1 port 22", false).contains("abgelehnt"));
    assert!(fin("Unable to negotiate with 192.0.2.1 port 22: no matching host key type found. Their offer: ssh-rsa", false).contains("ssh-rsa"));
    assert!(net("client_loop: send disconnect: Connection reset", true).contains("ist abgebrochen") && net("", false).contains("gescheitert"));
}

// ---- Echtes ssh.exe ---------------------------------------------------------------------

fn no_ssh() -> bool {
    let missing = find_exe().is_err();
    if missing {
        eprintln!("ohne ssh.exe übersprungen");
    }
    missing
}

pub fn test_dir(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("rdpm-ssh-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Argumente für Testläufe: nichts aus dem Profil des Benutzers lesen oder dorthin schreiben.
pub fn isolated(dir: &Path) -> Vec<String> {
    let known = format!("UserKnownHostsFile={}", dir.join("known_hosts").display().to_string().replace('\\', "/"));
    ["-F", "NUL", "-o", &known, "-o", "GlobalKnownHostsFile=NUL", "-o", "IdentityAgent=none", "-o", "IdentityFile=none"].map(String::from).to_vec()
}

/// Eine unsichere Konfiguration des Benutzers ändert an den wichtigen Werten nichts. `ssh -G`
/// gibt die geltenden aus, ohne zu verbinden.
#[test]
fn real_ssh_insecure_user_config_is_overruled() {
    if no_ssh() {
        return;
    }
    let dir = test_dir("conf");
    let conf = dir.join("config");
    let bad = "Host *\n StrictHostKeyChecking no\n UserKnownHostsFile NUL\n NoHostAuthenticationForLocalhost yes\n VerifyHostKeyDNS yes\n UpdateHostKeys yes\n BatchMode yes\n ForwardAgent yes\n ForwardX11 yes\n PermitLocalCommand yes\n LocalCommand calc\n RemoteCommand calc\n LocalForward 5999 localhost:1\n AddKeysToAgent yes\n ControlMaster auto\n ControlPath x\n LogLevel QUIET\n StdinNull yes\n ForkAfterAuthentication yes\n GSSAPIDelegateCredentials yes\n Port 2222\n KnownHostsCommand C:/x.exe\n HostName echt.example.invalid\n";
    std::fs::write(&conf, bad).unwrap();
    let get = |args: Vec<String>| {
        let o = Command::new(find_exe().unwrap()).arg("-G").arg("-F").arg(&conf).args(args).creation_flags(CREATE_NO_WINDOW).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_lowercase()).collect::<Vec<_>>()
    };
    let plain = get(vec!["srv1".into()]);
    assert!(plain.contains(&"stricthostkeychecking false".into()) && plain.contains(&"batchmode yes".into()), "Gegenprobe: {plain:#?}");
    let ours = get(tunnel(VncSettings { ssh_user: "tester".into(), ..Default::default() }).args().unwrap());
    for want in [
        "stricthostkeychecking ask",
        "nohostauthenticationforlocalhost no",
        "verifyhostkeydns false",
        "updatehostkeys false",
        "batchmode no",
        "forwardagent no",
        "forwardx11 no",
        "permitlocalcommand no",
        "addkeystoagent false",
        "controlmaster false",
        "loglevel info",
        "stdinnull no",
        "forkafterauthentication no",
        "clearallforwardings yes",
        "gssapidelegatecredentials no",
        // Port aus der Konfiguration, solange keiner eingestellt ist
        "port 2222",
        "user tester",
        // Aliasnamen gelten weiter
        "hostname echt.example.invalid",
    ] {
        assert!(ours.iter().any(|l| l == want), "{want} fehlt: {ours:#?}");
    }
    // ssh setzt den Benutzerordner ein
    assert!(ours.iter().any(|l| l.starts_with("userknownhostsfile ") && l.contains("/.ssh/known_hosts ") && l.ends_with("/.ssh/known_hosts2")), "{ours:#?}");
    for never in ["remotecommand calc", "controlpath x", "knownhostscommand c:/x.exe", "userknownhostsfile nul"] {
        assert!(!ours.iter().any(|l| l == never), "{never}");
    }
    let own = get(tunnel(VncSettings { ssh_port: 2022, ..Default::default() }).args().unwrap());
    assert!(own.iter().any(|l| l == "port 2022"), "eingestellter Port geht vor");
    let _ = std::fs::remove_dir_all(dir);
}

/// VNC-Server, wie ihn der Tunnel sieht: meldet sich und gibt zurück, was er bekommt.
fn echo() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = c.write_all(b"RFB 003.008\n");
                let mut buf = [0u8; 65536];
                while let Ok(n @ 1..) = c.read(&mut buf) {
                    if buf[..n].ends_with(b"ENDE") || c.write_all(&buf[..n]).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

struct Run {
    dir: PathBuf,
    desk: Desk,
    route: SshRoute,
    stop: Stop,
}

impl Run {
    fn new(srv: &TestSsh, vnc: u16, v: VncSettings) -> Run {
        let (dir, desk) = (test_dir("run"), Desk::default());
        let v = VncSettings { ssh_tunnel: true, ssh_port: srv.port, ssh_user: "tester".into(), ..v };
        let mut route = SshRoute::new(Tunnel::of(&v, "127.0.0.1", vnc).unwrap(), desk.clone(), no_wake);
        route.first = isolated(&dir);
        Run { dir, desk, route, stop: Stop::default() }
    }

    /// Verbindet und beantwortet die Fragen der Reihe nach, danach wird abgelehnt. Gibt die Fragen,
    /// die ersten Bytes und die Verbindung zurück.
    fn go(&self, answers: &[&str]) -> (Vec<Ask>, std::io::Result<Vec<u8>>, Link) {
        let mut link = self.route.open(&self.stop).expect("Start");
        let (tx, rx) = mpsc::channel();
        let (asked, got) = std::thread::scope(|s| {
            let read = &mut link.read;
            s.spawn(move || {
                let mut b = vec![0u8; 12];
                let r = read.read(&mut b);
                let _ = tx.send(r.map(|n| b[..n].to_vec()));
            });
            let (mut asked, mut answers) = (Vec::new(), answers.iter());
            let until = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some((a, reply)) = self.desk.take() {
                    asked.push(a);
                    if let Some(x) = answers.next() {
                        let _ = reply.send(Zeroizing::new(x.to_string()));
                    }
                }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(r) => return (asked, r),
                    Err(_) if Instant::now() > until => {
                        self.stop.trigger();
                        panic!("ssh antwortet nicht, Fragen: {asked:?}");
                    }
                    Err(_) => {}
                }
            }
        });
        (asked, got, link)
    }

    fn known(&self) -> String {
        std::fs::read_to_string(self.dir.join("known_hosts")).unwrap_or_default()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop.trigger();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn kinds(a: &[Ask]) -> Vec<(AskKind, bool)> {
    a.iter().map(|a| (a.kind, a.again)).collect()
}

/// Einstellungen mit hinterlegtem Kennwort
fn stored(pw: &str) -> VncSettings {
    VncSettings { ssh_password: pw.into(), ..Default::default() }
}

/// Erstes Mal: der Schlüssel des Servers wird erfragt, das Kennwort kommt aus den Einstellungen.
/// Danach fließen Bytes, auch viele, und beim zweiten Mal fragt niemand mehr.
#[test]
fn real_ssh_password_and_bytes() {
    if no_ssh() {
        return;
    }
    let srv = TestSsh::start(Config { banner: "Willkommen\n".into(), ..Config::new(Login::Password(PW.into())) });
    let vnc = echo();
    let run = Run::new(&srv, vnc, stored(PW));
    let (asked, got, mut link) = run.go(&["yes"]);
    assert_eq!(got.unwrap(), b"RFB 003.008\n");
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false)]);
    assert!(asked[0].text.contains("SHA256:") && asked[0].text.contains("127.0.0.1"), "{asked:?}");
    {
        let log = srv.log.lock().unwrap();
        assert_eq!((log.user.as_str(), log.tried.as_slice(), log.targets.as_slice()), ("tester", &[PW.to_string()][..], &[("127.0.0.1".to_string(), vnc as u32)][..]));
    }
    assert_eq!(run.known().lines().count(), 1);

    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(31) >> 5) as u8).collect();
    let sent = data.clone();
    let Link { read, write } = &mut link;
    std::thread::scope(|s| {
        s.spawn(move || write.write_all(&sent).unwrap());
        let mut back = vec![0; data.len()];
        read.read_exact(&mut back).unwrap();
        assert!(back == data, "Bytes unverändert");
    });
    link.write.write_all(b"ENDE").unwrap();
    assert_eq!(link.read.read(&mut [0u8; 8]).unwrap(), 0, "VNC-Server schließt: sauberes Ende");

    let (asked, got, _link) = run.go(&[]);
    assert!(asked.is_empty() && got.is_ok(), "{asked:?}");
}

/// Falsches hinterlegtes Kennwort: genau einmal geschickt, dann fragt der Dialog.
#[test]
fn real_ssh_wrong_stored_password_is_used_once() {
    if no_ssh() {
        return;
    }
    let srv = TestSsh::start(Config::new(Login::Password(PW.into())));
    let run = Run::new(&srv, echo(), stored("alt"));
    let (asked, got, _l) = run.go(&["yes", "auch falsch", PW]);
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false), (AskKind::Secret, true), (AskKind::Secret, true)]);
    assert_eq!(srv.log.lock().unwrap().tried, ["alt", "auch falsch", PW]);
}

#[test]
fn real_ssh_rejected_key_and_denied_login() {
    if no_ssh() {
        return;
    }
    let srv = TestSsh::start(Config::new(Login::Password(PW.into())));
    let run = Run::new(&srv, echo(), VncSettings::default());
    let (asked, got, _l) = run.go(&[]);
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false)]);
    assert!(got.unwrap_err().to_string().contains("nicht bestätigt"));
    assert!(run.known().is_empty() && srv.log.lock().unwrap().tried.is_empty(), "nichts gemerkt, nichts geschickt");
    let (asked, got, _l) = run.go(&["yes", "a", "b", "c", "d"]);
    assert_eq!(asked.len(), 4, "{asked:?}");
    let e = got.unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "kein neuer Versuch");
    let e = e.to_string();
    assert!(e.contains("Anmeldung abgelehnt") && e.contains("Permission denied (password)"), "{e}");
}

/// Anderer Schlüssel als gemerkt: keine Frage, kein Kennwort, Abbruch mit Erklärung.
#[test]
fn real_ssh_changed_host_key_stops() {
    if no_ssh() {
        return;
    }
    let cfg = Config::new(Login::Password(PW.into()));
    let srv = TestSsh::start(cfg.clone());
    let port = srv.port;
    let run = Run::new(&srv, echo(), stored(PW));
    assert!(run.go(&["yes"]).1.is_ok());
    let before = run.known();
    drop(srv);
    std::thread::sleep(Duration::from_millis(100));
    let srv = TestSsh::start_on(port, Config { seed: 8, ..cfg });
    let (asked, got, _l) = run.go(&["yes", PW]);
    assert!(asked.is_empty(), "{asked:?}");
    let e = got.unwrap_err().to_string();
    assert!(e.contains("anderen Schlüssel") && e.contains("SHA256:") && e.contains("known_hosts:1"), "{e}");
    assert!(srv.log.lock().unwrap().tried.is_empty() && run.known() == before);
}

/// Zweiter Faktor: das Kennwort kommt aus den Einstellungen, der Code vom Benutzer.
#[test]
fn real_ssh_second_factor() {
    if no_ssh() {
        return;
    }
    let srv = TestSsh::start(Config::new(Login::Interactive(vec![("Password: ".into(), PW.into()), ("Code \"x\" \\\": ".into(), "123456".into())])));
    let run = Run::new(&srv, echo(), stored(PW));
    let (asked, got, _l) = run.go(&["yes", "123456"]);
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false), (AskKind::Secret, false)]);
    assert_eq!(asked[1].text, "(tester@127.0.0.1) Code \"x\" \\\":");
}

/// Schlüsseldatei mit Passphrase aus den Einstellungen; eine falsche geht nie an den Server.
#[test]
fn real_ssh_key_file_with_passphrase() {
    use base64::Engine;
    if no_ssh() {
        return;
    }
    let dir = test_dir("key");
    let key = dir.join("id test");
    let made = Command::new(find_exe().unwrap().with_file_name("ssh-keygen.exe"))
        .args(["-q", "-t", "ed25519", "-N", "phrase1", "-C", "test", "-f"])
        .arg(&key)
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    assert!(made.is_ok_and(|s| s.success()));
    let public = std::fs::read_to_string(dir.join("id test.pub")).unwrap();
    let blob = base64::engine::general_purpose::STANDARD.decode(public.split(' ').nth(1).unwrap()).unwrap();
    let srv = TestSsh::start(Config::new(Login::Key(blob)));
    let v = |pw: &str| VncSettings { ssh_key_file: key.display().to_string(), ..stored(pw) };
    let run = Run::new(&srv, echo(), v("phrase1"));
    let (asked, got, _l) = run.go(&["yes"]);
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false)]);
    let run = Run::new(&srv, echo(), v("falsch"));
    let (asked, got, _l) = run.go(&["yes", "phrase1"]);
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(kinds(&asked), [(AskKind::HostKey, false), (AskKind::Secret, true)]);
    assert!(srv.log.lock().unwrap().tried.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn real_ssh_forwarding_problems() {
    if no_ssh() {
        return;
    }
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    for (forward, want) in [(false, "AllowTcpForwarding"), (true, "kein VNC-Server")] {
        let srv = TestSsh::start(Config { forward, ..Config::new(Login::Password(PW.into())) });
        let e = Run::new(&srv, closed, stored(PW)).go(&["yes"]).1.unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }
    let srv = TestSsh::start(Config::new(Login::Password(PW.into())));
    let run = Run::new(&srv, echo(), stored(PW));
    let (_, got, mut link) = run.go(&["yes"]);
    assert!(got.is_ok());
    srv.kick();
    let e = link.read.read(&mut [0u8; 8]).unwrap_err().to_string();
    assert!(e.contains("SSH-Verbindung") && e.contains("abgebrochen"), "{e}");
}

/// Über die Brücke: endet sie, sind ssh und der fragende Hilfsprozess weg und alle Threads fertig,
/// auch mitten in einer Frage.
#[test]
fn real_ssh_dies_with_the_session() {
    if no_ssh() {
        return;
    }
    let srv = TestSsh::start(Config::new(Login::Password(PW.into())));
    for answered in [false, true] {
        let Run { route, desk, .. } = &Run::new(&srv, echo(), stored(PW));
        let copy = SshRoute { first: route.first.clone(), started: route.started.clone(), ..SshRoute::new(route.tunnel.clone(), desk.clone(), no_wake) };
        let b = Bridge::start(Box::new(copy), Duration::from_secs(10), no_wake).unwrap();
        let mut ws = open_ws(&b);
        let until = Instant::now() + Duration::from_secs(20);
        let reply = loop {
            if let Some((_, r)) = desk.take() {
                break r;
            }
            assert!(Instant::now() < until, "keine Frage");
            std::thread::sleep(Duration::from_millis(10));
        };
        let ssh = route.started.load(Ordering::SeqCst);
        let family = || processes().into_iter().filter(|(id, parent)| *id == ssh || *parent == ssh).count();
        // Dazu kommt das conhost.exe, das Windows dem ssh ohne Fenster mitgibt
        assert!(family() >= 2, "ssh und der fragende Hilfsprozess");
        if answered {
            reply.send(Zeroizing::new("yes".into())).unwrap();
            assert_eq!(frame(&mut ws), (2, b"RFB 003.008\n".to_vec()));
        }
        assert!(b.end().is_none());
        assert_threads_gone(b);
        let until = Instant::now() + Duration::from_secs(3);
        while family() > 0 {
            assert!(Instant::now() < until, "ssh läuft weiter");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// ssh.exe lässt sich nicht starten (gesperrt, beschädigt): der Grund kommt an, nichts bleibt zurück.
#[test]
fn failed_start_is_explained() {
    let dir = test_dir("start");
    let exe = dir.join("ssh.exe");
    std::fs::write(&exe, b"kein Programm").unwrap();
    let v = VncSettings { ssh_tunnel: true, ..Default::default() };
    let route = SshRoute { exe: Some(exe), ..SshRoute::new(Tunnel::of(&v, "127.0.0.1", 5900).unwrap(), Desk::default(), no_wake) };
    let b = Bridge::start(Box::new(route), Duration::from_secs(10), no_wake).unwrap();
    let mut ws = open_ws(&b);
    let End::Failed(e) = wait_end(&b) else { panic!("Grund erwartet") };
    assert!(e.contains("lässt sich nicht starten"), "{e}");
    assert_eq!(frame(&mut ws).0, 8, "die Ansicht wird verabschiedet");
    assert_threads_gone(b);
    let _ = std::fs::remove_dir_all(dir);
}

/// Ein Fehler von ssh kommt als Ende der Brücke beim Benutzer an.
#[test]
fn real_ssh_error_reaches_the_bridge() {
    if no_ssh() {
        return;
    }
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let dir = test_dir("err");
    let v = VncSettings { ssh_tunnel: true, ssh_port: port, ..Default::default() };
    let route = SshRoute { first: isolated(&dir), ..SshRoute::new(Tunnel::of(&v, "127.0.0.1", 5900).unwrap(), Desk::default(), no_wake) };
    let b = Bridge::start(Box::new(route), Duration::from_secs(10), no_wake).unwrap();
    let _ws = open_ws(&b);
    let End::Lost(e) = wait_end(&b) else { panic!("Netzfehler erwartet") };
    assert!(e.contains("SSH-Server 127.0.0.1") && e.contains(&port.to_string()) && e.contains("refused"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn job_takes_process_by_pid() {
    let job = Job::new().unwrap();
    let mut child = Command::new("cmd").args(["/c", "ping", "-n", "30", "127.0.0.1"]).stdout(Stdio::null()).creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn().unwrap();
    let pid = child.id();
    assert!(!job.contains(pid));
    let added = job.add_pid(pid);
    if added.is_ok() {
        assert!(job.contains(pid));
    }
    job.kill();
    let ended = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        child.try_wait().ok().flatten().is_some()
    });
    let _ = child.kill();
    added.unwrap();
    assert!(ended, "kill beendet den Prozess");
}
