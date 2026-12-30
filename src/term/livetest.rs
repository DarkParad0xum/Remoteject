//! Praxistest des eingebauten Terminals mit dem echten ssh.exe gegen den Testserver
//! (`vnc::sshserver`) auf 127.0.0.1, nur auf Zuruf:
//! `cargo test --bin Remoteject term_live -- --ignored --test-threads=1`
//! Isoliert wie `vnc::sshtest`: eigene known_hosts, keine ssh-Konfiguration, kein Agent, nichts aus
//! dem Profil. Askpass ist das Testprogramm selbst (mit der fertigen exe: `REMOTEJECT_ASKPASS_EXE`).

use super::session::Shell;
use super::tab::{TermQuestion, TermStep, TermTab};
use crate::model::*;
use crate::session::LaunchSpec;
use crate::vnc::ssh::tests::{isolated, test_dir};
use crate::vnc::ssh::{find_exe, AskKind};
use crate::vnc::sshserver::{Config, Login, TestSsh, PROMPT};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PW: &str = "geheim Ü\"7";
const PASS: &str = "test-pass-1";

fn spec(port: u16, password: &str, extra: CredentialExtra) -> LaunchSpec {
    let mut s = super::tab::tests::spec("tester");
    s.host = "127.0.0.1".into();
    s.settings = ProtoSettings::Putty(PuttySettings { port, builtin: Some(true), ..Default::default() });
    s.password = password.into();
    s.cred_extra = extra;
    s
}

/// Text im Terminal samt Zurückscrollen (Leerzeichen am Zeilenende fallen weg)
fn screen(shell: &Shell) -> String {
    let term = shell.term();
    let g = term.grid();
    term.bounds_to_string(Point::new(g.topmost_line(), Column(0)), Point::new(g.bottommost_line(), g.last_column()))
}

/// `poll`, bis `done` zutrifft; sammelt die Schritte. Fragen nach dem Hostschlüssel beantwortet
/// `answer` (gezählt), jede andere Frage ist ein Fehler.
struct Drive {
    tab: TermTab,
    steps: Vec<TermStep>,
    host_keys: usize,
}

impl Drive {
    fn until(&mut self, what: &str, done: impl Fn(&Drive) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            self.steps.extend(self.tab.poll());
            match self.tab.question().cloned() {
                Some(TermQuestion::Ssh(a)) if a.kind == AskKind::HostKey => {
                    assert!(a.text.contains("SHA256:") && a.text.contains("127.0.0.1"), "{a:?}");
                    self.host_keys += 1;
                    self.tab.answer_ssh("yes");
                }
                Some(q) => panic!("unerwartete Frage {q:?}, Bild:\n{}", self.text()),
                None => {}
            }
            if done(self) {
                return;
            }
            assert!(Instant::now() < end, "{what}: Zeit abgelaufen, Schritte {:?}, Bild:\n{}", self.steps, self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn text(&self) -> String {
        self.tab.shell().map(screen).unwrap_or_default()
    }

    fn ended(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, TermStep::Ended { .. }))
    }
}

/// `n`-te Anmeldung an `srv`: startet die Sitzung, beantwortet beim ersten Mal die Frage nach dem
/// Hostschlüssel und wartet auf den Prompt.
fn connect(srv: &TestSsh, spec: &LaunchSpec, dir: &Path, n: usize) -> Drive {
    let mut tab = TermTab::pending(spec, dir).expect("eingebautes Terminal");
    tab.first = isolated(dir);
    let mut d = Drive { tab, steps: Vec::new(), host_keys: 0 };
    d.until("Prompt", |d| d.ended() || d.text().contains(PROMPT.trim_end()));
    assert_eq!(d.steps, [TermStep::Connected], "Bild:\n{}", d.text());
    assert_eq!(d.host_keys, usize::from(n == 1), "nur beim ersten Mal eine Frage nach dem Hostschlüssel");
    assert!(d.tab.question().is_none());
    let log = srv.log.lock().unwrap();
    assert_eq!((log.user.as_str(), log.signed_in, log.shells), ("tester", n, n));
    // Startgröße des Terminals kommt mit `pty-req`
    assert_eq!(log.pty, Some((80, 24)), "Bild:\n{}", d.text());
    d
}

/// Größe ändern, tippen, `exit`: sauberes Ende.
fn use_and_exit(srv: &TestSsh, d: &mut Drive) {
    d.tab.shell().unwrap().resize(100, 30);
    d.until("window-change", |_| srv.log.lock().unwrap().resized.contains(&(100, 30)));

    d.tab.shell().unwrap().write(b"echo hallo\r");
    d.until("Echo", |d| d.text().contains(&format!("{PROMPT}echo hallo")) && d.text().matches(PROMPT.trim_end()).count() >= 2);
    d.tab.shell().unwrap().write(b"exit\r");
    d.until("Ende", Drive::ended);
    assert_eq!(d.steps.last(), Some(&TermStep::Ended { clean: true, text: None }), "Bild:\n{}", d.text());
    assert_eq!(srv.log.lock().unwrap().lines, ["echo hallo", "exit"]);
}

/// Testordner, verschwindet auch nach einem Fehlschlag
struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn known_hosts(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("known_hosts")).unwrap_or_default()
}

/// Kennwort aus den Anmeldedaten: nach dem Hostschlüssel keine Frage mehr.
#[test]
#[ignore]
fn term_live_ssh() {
    find_exe().expect("ssh.exe");
    let tmp = Gone(test_dir("term-live"));
    let dir = tmp.0.clone();
    let srv = TestSsh::start(Config::new(Login::Password(PW.into())));
    let mut d = connect(&srv, &spec(srv.port, PW, CredentialExtra::default()), &dir, 1);
    assert_eq!(srv.log.lock().unwrap().tried, [PW], "hinterlegtes Kennwort, genau einmal");
    use_and_exit(&srv, &mut d);
    assert_eq!(known_hosts(&dir).lines().count(), 1, "Hostschlüssel in der eigenen known_hosts");

    // Zweites Mal: Schlüssel bekannt, keine Frage
    let mut d = connect(&srv, &spec(srv.port, PW, CredentialExtra::default()), &dir, 2);
    d.tab.shell().unwrap().write(b"exit\r");
    d.until("Ende", Drive::ended);
    assert_eq!(d.steps.last(), Some(&TermStep::Ended { clean: true, text: None }));
    drop((d, tmp));
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("term").join("testkeys").join(name)
}

/// Öffentlicher Teil einer `.ppk` (Blob wie in der .pub-Datei)
fn ppk_public(path: &Path) -> Vec<u8> {
    use base64::Engine;
    let text = std::fs::read_to_string(path).unwrap();
    let mut lines = text.lines();
    let n: usize = lines.by_ref().find_map(|l| l.strip_prefix("Public-Lines: ")).unwrap().trim().parse().unwrap();
    let b64: String = lines.take(n).collect();
    base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
}

/// Verschlüsselte `.ppk` mit dem hinterlegten Kennwort als Passphrase: ssh bekommt eine
/// umgewandelte Temp-Datei, fragt nach nichts außer dem Hostschlüssel, die Datei ist danach weg.
#[test]
#[ignore]
fn term_live_ssh_ppk() {
    find_exe().expect("ssh.exe");
    let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = Gone(test_dir("term-live-ppk"));
    let dir = tmp.0.clone();
    // Temp-Datei des Schlüssels im eigenen Datenordner
    std::env::set_var("REMOTEJECT_DATA", &dir);
    let key = fixture("ed25519-pass.ppk");
    let srv = TestSsh::start(Config::new(Login::Key(ppk_public(&key))));
    let extra = CredentialExtra { ssh_key: key.display().to_string(), ..Default::default() };
    let mut d = connect(&srv, &spec(srv.port, PASS, extra), &dir, 1);
    assert!(srv.log.lock().unwrap().tried.is_empty(), "kein Kennwort geschickt");
    let temp = d.tab.key_path().expect("Temp-Datei des Schlüssels");
    assert!(temp.starts_with(dir.join("Temp")) && temp.exists(), "{}", temp.display());
    let text = std::fs::read_to_string(&temp).unwrap();
    assert!(!text.contains("PuTTY"), "umgewandelt");
    assert!(ssh_key::PrivateKey::from_openssh(&text).unwrap().is_encrypted(), "Temp-Datei im Klartext");
    // Angemeldet: die Datei verschwindet kurz danach, die Sitzung läuft weiter
    d.until("Temp-Datei weg", |_| !temp.exists());
    assert!(d.tab.running() && !d.ended());
    use_and_exit(&srv, &mut d);
    assert!(!temp.exists(), "Temp-Datei nach dem Ende weg");
    std::env::remove_var("REMOTEJECT_DATA");
    drop((d, tmp));
}

/// "Terminal in diesem Ordner" gegen eine echte Shell: Container aus `src/transfer/testserver`,
/// `REMOTEJECT_TRANSFER_LIVE=1`.
#[test]
#[ignore]
fn term_transfer_live_folder() {
    if std::env::var_os("REMOTEJECT_TRANSFER_LIVE").is_none() {
        return;
    }
    let tmp = Gone(test_dir("term-folder"));
    let open = |start: &str| {
        let mut s = spec(crate::transfer::livetest::ssh_port(), "nur-ein-Test-1", CredentialExtra::default());
        (s.username, s.start_dir) = ("test".into(), start.into());
        let mut tab = TermTab::pending(&s, &tmp.0).unwrap();
        tab.first = isolated(&tmp.0);
        let mut d = Drive { tab, steps: Vec::new(), host_keys: 0 };
        d.until("Prompt", |d| d.ended() || d.text().contains("test@"));
        assert!(!d.ended(), "{}", d.text());
        d
    };
    let run = |d: &mut Drive, cmd: &str, want: &str| {
        d.tab.shell().unwrap().write(format!("{cmd}\r").as_bytes());
        d.until(cmd, |d| d.text().contains(want));
    };
    let dir = "/tmp/Büro 'x' $HOME";
    let mut d = open("");
    run(&mut d, r"mkdir -p '/tmp/Büro '\''x'\'' $HOME' && echo fer''tig", "fertig");
    let mut d = open(dir);
    run(&mut d, "echo \"[$PWD]\"; shopt login_shell", &format!("[{dir}]"));
    d.until("Anmelde-Shell", |d| d.text().contains("login_shell") && d.text().contains("on"));
    // Den Ordner gibt es nicht mehr: Heimatordner statt Abbruch
    let mut d = open("/tmp/weg");
    run(&mut d, "echo \"[$PWD]\"", "[/home/test]");
}
