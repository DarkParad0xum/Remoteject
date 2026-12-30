//! ssh-Befehl für die Shell im Terminal-Tab: wie beim Tunnel (`vnc::ssh`), aber ohne `-W`, mit
//! Terminal (`-t`) und ohne Kommando. Prüfungen von Host, Benutzer und Schlüsselpfad sind dieselben.

use crate::i18n::{t, tf};
use crate::vnc::ssh::{clean, find_exe, host_ok, key_chars_ok, user_ok, COMMON_OPTIONS};
use std::path::PathBuf;

/// Anmeldung für eine Shell. Das Kennwort geht nie hierher, es antwortet nur auf Fragen (Askpass).
pub struct ShellLogin {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_file: String,
    pub compression: bool,
    pub keepalive: u32,
    /// Ordner, in dem die Shell beginnt, leer: Heimatordner
    pub dir: String,
}

fn invalid(what: &str, value: &str) -> String {
    tf("SSH-Terminal: {} \"{}\" ist nicht erlaubt.", "SSH terminal: {} \"{}\" is not allowed.", &[what, &clean(value)])
}

/// Befehl für den Server: in den Ordner wechseln und dort die Shell des Kontos starten. Der Name steht
/// in einfachen Anführungszeichen, darin deutet keine Shell etwas. Gibt es den Ordner nicht mehr,
/// bleibt die Shell im Heimatordner. Für Windows-Server (`/C:/...`) gibt es keinen gemeinsamen Befehl.
fn shell_in(dir: &str) -> Option<String> {
    let windows = dir.as_bytes().get(2) == Some(&b':');
    if !dir.starts_with('/') || windows || dir.chars().any(char::is_control) {
        return None;
    }
    Some(format!("cd '{}'; exec $SHELL -l", dir.replace('\'', r"'\''")))
}

impl ShellLogin {
    pub fn args(&self) -> Result<Vec<String>, String> {
        // IPv6 steht in Verbindungen auch in Klammern, ssh will die Adresse ohne
        let host = self.host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(&self.host);
        if !host_ok(host) {
            return Err(invalid(t("Host", "host"), &self.host));
        }
        if !user_ok(&self.user) {
            return Err(invalid(t("Benutzer", "user"), &self.user));
        }
        // Dieselben Optionen wie beim Tunnel (`ServerAliveInterval` kommt aus den Einstellungen)
        let mut a: Vec<String> = Vec::new();
        for o in COMMON_OPTIONS {
            a.extend(["-o".into(), (*o).into()]);
        }
        let alive = if self.keepalive > 0 { self.keepalive } else { 15 };
        a.extend(["-o".into(), format!("ServerAliveInterval={alive}"), "-t".into()]);
        // Nur die Shell: eingefügtes "\n~." trennt sonst die Sitzung (der Tunnel hat kein Terminal)
        a.extend(["-o".into(), "EscapeChar=none".into()]);
        let auth = |v: &str| ["-o".to_string(), format!("PreferredAuthentications={v}")];
        if !self.key_file.is_empty() {
            self.check_key()?;
            a.extend(["-o".into(), "IdentitiesOnly=yes".into(), "-i".into(), self.key_file.clone()]);
            a.extend(auth("publickey,keyboard-interactive,password"));
        } else {
            // Sonst fragt ssh erst nach der Passphrase eines Schlüssels aus ~/.ssh
            a.extend(auth("password,keyboard-interactive,publickey"));
        }
        if !self.user.is_empty() {
            a.extend(["-l".into(), self.user.clone()]);
        }
        // Sonst verlöre ein Aliasname seinen Port aus der Konfiguration
        if self.port != 22 {
            a.extend(["-p".into(), self.port.to_string()]);
        }
        if self.compression {
            a.push("-C".into());
        }
        a.extend(["--".into(), host.to_string()]);
        a.extend(shell_in(&self.dir));
        Ok(a)
    }

    fn check_key(&self) -> Result<(), String> {
        let f = &self.key_file;
        if !key_chars_ok(f) {
            return Err(invalid(t("Schlüsseldatei", "key file"), f));
        }
        Ok(())
    }
}

/// `ssh.exe`, oder warum es keinen gibt.
pub fn ssh_ready() -> Result<PathBuf, String> {
    find_exe()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vnc::askpass::Request;
    use crate::vnc::ssh::{processes, AskKind, Desk, Stored};
    use std::sync::atomic::AtomicU32;
    use std::sync::Arc;
    use zeroize::Zeroizing;

    fn login(host: &str) -> ShellLogin {
        ShellLogin { host: host.into(), port: 22, user: "root".into(), key_file: String::new(), compression: false, keepalive: 0, dir: String::new() }
    }

    fn has(a: &[String], pair: &[&str]) -> bool {
        a.windows(pair.len()).any(|w| w.iter().zip(pair).all(|(x, y)| x == y))
    }

    #[test]
    fn shell_args_basic() {
        let a = login("srv1").args().unwrap();
        assert!(a.contains(&"-t".to_string()));
        assert!(!a.contains(&"-W".to_string()));
        for o in ["RemoteCommand=none", "StrictHostKeyChecking=ask", "ServerAliveInterval=15", "EscapeChar=none"] {
            assert!(has(&a, &["-o", o]), "{o}");
        }
        assert!(has(&a, &["-l", "root"]));
        assert!(has(&a, &["-o", "PreferredAuthentications=password,keyboard-interactive,publickey"]));
        assert!(!a.contains(&"-p".to_string()) && !a.contains(&"-C".to_string()));
        assert_eq!(a[a.len() - 2..], ["--", "srv1"]);
    }

    #[test]
    fn shell_args_port_key_compression() {
        let l = ShellLogin { port: 2222, key_file: "C:\\k\\id".into(), compression: true, keepalive: 30, ..login("srv1") };
        let a = l.args().unwrap();
        assert!(has(&a, &["-p", "2222"]) && has(&a, &["-i", "C:\\k\\id"]) && has(&a, &["-o", "IdentitiesOnly=yes"]));
        assert!(a.contains(&"-C".to_string()));
        assert!(has(&a, &["-o", "ServerAliveInterval=30"]));
        assert!(has(&a, &["-o", "PreferredAuthentications=publickey,keyboard-interactive,password"]));
    }

    #[test]
    fn shell_starts_in_the_folder() {
        let last = |dir: &str| ShellLogin { dir: dir.into(), ..login("srv1") }.args().unwrap().pop().unwrap();
        assert_eq!(last("/var/www/Büro 1"), "cd '/var/www/Büro 1'; exec $SHELL -l");
        assert_eq!(last("/tmp/a'; reboot; '$(id)"), r"cd '/tmp/a'\''; reboot; '\''$(id)'; exec $SHELL -l");
        for d in ["", "/C:/Users", "rel", "/a\nb"] {
            assert_eq!(last(d), "srv1", "{d:?}");
        }
    }

    /// IPv6 steht in der Verbindung mit oder ohne Klammern
    #[test]
    fn shell_args_ipv6() {
        for h in ["[2001:db8::5]", "2001:db8::5"] {
            assert_eq!(login(h).args().unwrap().last().unwrap(), "2001:db8::5");
        }
    }

    #[test]
    fn shell_args_refuse_bad_input() {
        for h in ["-oProxyCommand=x", "a b", ""] {
            assert!(login(h).args().is_err(), "Host {h}");
        }
        for u in ["a;b", "-l"] {
            assert!(ShellLogin { user: u.into(), ..login("srv1") }.args().is_err(), "Benutzer {u}");
        }
        assert!(ShellLogin { key_file: "-x".into(), ..login("srv1") }.args().is_err());
    }

    #[test]
    fn stored_password_answers_once_with_umlauts() {
        let pw = "Pässwort \"1\" x";
        let me = std::process::id();
        let parent = processes().into_iter().find(|(p, _)| *p == me).map(|(_, pp)| pp).expect("eigener Prozess");
        let desk = Desk::default();
        let stored = Stored::single(Zeroizing::new(pw.to_string()), String::new());
        let mut answer = crate::vnc::ssh::askpass_answerer(stored, desk.clone(), || {}, Arc::new(AtomicU32::new(parent)), || false);
        let req = move || Request { prompt: "(root@srv1) Password:".into(), hint: String::new(), pid: me };
        let first = answer(req());
        assert!(first.as_ref().is_some_and(|a| a.as_str() == pw), "erste Antwort ist das hinterlegte Kennwort");
        // Die zweite gleiche Frage geht an den Benutzer (Desk), die Antwort von dort kommt zurück
        let waiter = std::thread::spawn(move || {
            let r = answer(req());
            r.is_some_and(|a| a.as_str() == "vom Desk")
        });
        let (ask, reply) = loop {
            if let Some(x) = desk.take() {
                break x;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(ask.kind == AskKind::Secret && ask.again, "wiederholte Frage geht an den Desk");
        reply.send(Zeroizing::new("vom Desk".to_string())).unwrap();
        assert!(waiter.join().unwrap(), "Antwort kam vom Desk, nicht das Kennwort");
    }

    /// Passphrase der Schlüsseldatei und Kennwort des Servers: jedes beantwortet nur seine Frage,
    /// jedes einmal; die Passphrase geht nie auf die Kennwortfrage
    #[test]
    fn passphrase_and_password_answer_their_own_question() {
        let me = std::process::id();
        let parent = processes().into_iter().find(|(p, _)| *p == me).map(|(_, pp)| pp).expect("eigener Prozess");
        let key = "C:\\Temp\\rdpm-key-0123";
        let answers = |password: &str| {
            let stored = Stored { password: Zeroizing::new(password.into()), key_file: key.into(), passphrase: Zeroizing::new("einmal-pp".into()) };
            crate::vnc::ssh::askpass_answerer(stored, Desk::default(), || {}, Arc::new(AtomicU32::new(parent)), || true)
        };
        let req = |prompt: &str| Request { prompt: prompt.into(), hint: String::new(), pid: me };
        let mut a = answers("server-pw");
        assert_eq!(a(req("(root@srv1) Password:")).as_deref().map(String::as_str), Some("server-pw"));
        assert_eq!(a(req(&format!("Enter passphrase for key '{key}': "))).as_deref().map(String::as_str), Some("einmal-pp"));
        // Beide verbraucht: weitere Fragen gehen an den Benutzer (hier gleich abgelehnt)
        assert!(a(req(&format!("Enter passphrase for key '{key}': "))).is_none());
        assert!(a(req("(root@srv1) Password:")).is_none());
        // Ohne Kennwort für den Server bekommt die Kennwortfrage nichts, auch nicht die Passphrase
        let mut a = answers("");
        assert!(a(req("(root@srv1) Password:")).is_none());
        assert!(a(req("Enter passphrase for key 'C:\\anderer\\key': ")).is_none(), "nur für die eigene Datei");
    }
}
