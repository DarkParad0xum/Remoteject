//! Die Einstellungen des Servers als Formular: aus der conf lesen, prüfen, nur Geändertes zurückschreiben. Ein leeres Feld heißt
//! Vorgabe, in der Datei ist die Zeile dann abgeschaltet.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;

use frameject::i18n::{t, tf};
use remoteject_server::conf::{self, Change};
use remoteject_server::home::Home;
use remoteject_server::{Config, DEFAULT_KEEP, DEFAULT_LISTEN, DEFAULT_MAX_UPLOAD_MB, DEFAULT_PER_IP, INIT_TOKEN_LEN, MAX_PER_IP, MAX_UPLOAD_MB};

pub const LISTEN: &str = "REMOTEJECT_LISTEN";
pub const TLS: &str = "REMOTEJECT_TLS";
pub const HOSTNAME: &str = "REMOTEJECT_HOSTNAME";
pub const CERT: &str = "REMOTEJECT_TLS_CERT";
pub const KEY: &str = "REMOTEJECT_TLS_KEY";
pub const KEEP: &str = "REMOTEJECT_KEEP";
pub const PER_IP: &str = "REMOTEJECT_PER_IP";
pub const MAX_UPLOAD: &str = "REMOTEJECT_MAX_UPLOAD_MB";
pub const INIT_TOKEN: &str = "REMOTEJECT_INIT_TOKEN";
pub const DATA: &str = "REMOTEJECT_DATA";
pub const PROXY: &str = "REMOTEJECT_TRUSTED_PROXY";
pub const LANG: &str = "REMOTEJECT_LANG";
pub const CLIENT: &str = "REMOTEJECT_CLIENT";

/// Alle Einstellungen mit dem Wert, der abgeschaltet in der Datei steht.
const ALL: [(&str, &str); 13] = [
    (LISTEN, DEFAULT_LISTEN),
    (TLS, "auto"),
    (HOSTNAME, "remoteject.example.com"),
    (CERT, "cert.pem"),
    (KEY, "key.pem"),
    (KEEP, "50"),
    (PER_IP, "100"),
    (MAX_UPLOAD, "128"),
    (INIT_TOKEN, ""),
    (DATA, "data"),
    (PROXY, ""),
    (LANG, if remoteject_server::edition::ENGLISH { "en" } else { "de" }),
    (CLIENT, ""),
];

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Form {
    values: BTreeMap<&'static str, String>,
    /// `REMOTEJECT_LISTEN` in zwei Feldern
    pub address: String,
    pub port: String,
}

/// Was an einem Feld nicht stimmt.
#[derive(Clone, PartialEq, Debug)]
pub struct Problem {
    pub text: String,
    /// So nähme der Server den Wert nicht an oder startete gar nicht
    pub blocks: bool,
}

fn wrong(text: impl Into<String>) -> Option<Problem> {
    Some(Problem { text: text.into(), blocks: true })
}

impl Form {
    /// Aus dem Inhalt der conf. Es zählt, was auch beim Start zählt: die letzte Zeile, der heutige Name vor dem früheren.
    pub fn read(text: &str) -> Form {
        let vars: BTreeMap<String, String> = conf::parse(text).0.into_iter().collect();
        Form::from(|k| vars.get(k).cloned())
    }

    /// Was wirklich gilt: ohne Dienst gehen Umgebungsvariablen (`env`) den Werten hier vor.
    pub fn below(&self, env: impl Fn(&str) -> Option<String>) -> Form {
        Form::from(|k| remoteject_server::with_former(k, &env).or_else(|| ALL.iter().any(|(n, _)| *n == k).then(|| self.value(k))))
    }

    fn from(get: impl Fn(&str) -> Option<String>) -> Form {
        let mut values: BTreeMap<&'static str, String> = ALL.iter().map(|(k, _)| (*k, remoteject_server::with_former(k, &get).unwrap_or_default())).collect();
        // Groß- und Kleinschreibung und Nebenformen, die der Server auch nimmt
        let tls = match values[TLS].to_lowercase().as_str() {
            "off" | "http" => "off",
            "files" => "files",
            _ => "",
        };
        values.insert(TLS, tls.into());
        let lang = values[LANG].to_lowercase();
        values.insert(LANG, ["de", "en"].into_iter().find(|l| lang.starts_with(l)).unwrap_or_default().into());
        let (address, port) = match values[LISTEN].rsplit_once(':') {
            Some((a, p)) => (a.trim_start_matches('[').trim_end_matches(']').to_string(), p.to_string()),
            None => (values[LISTEN].clone(), String::new()),
        };
        Form { values, address, port }
    }

    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", |v| v.trim())
    }

    pub fn field(&mut self, name: &'static str) -> &mut String {
        self.values.entry(name).or_default()
    }

    /// Wert für die Datei, leer: Vorgabe.
    pub fn value(&self, name: &str) -> String {
        if name != LISTEN {
            return self.get(name).into();
        }
        let (a, p) = (self.address.trim(), self.port.trim());
        if a.is_empty() && p.is_empty() {
            return String::new();
        }
        let (a0, p0) = DEFAULT_LISTEN.rsplit_once(':').unwrap_or((DEFAULT_LISTEN, ""));
        let (a, p) = (if a.is_empty() { a0 } else { a }, if p.is_empty() { p0 } else { p });
        if a.contains(':') { format!("[{a}]:{p}") } else { format!("{a}:{p}") }
    }

    /// Adresse und Port, wie sie gelten.
    pub fn listen(&self) -> String {
        Some(self.value(LISTEN)).filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_LISTEN.into())
    }

    /// Namen der Einstellungen, die anders sind als in `saved`.
    pub fn changed(&self, saved: &Form) -> Vec<&'static str> {
        ALL.iter().map(|(k, _)| *k).filter(|k| self.value(k) != saved.value(k)).collect()
    }

    /// `text` mit allem, was gegenüber `saved` geändert ist. Der Rest der Datei bleibt, wie er ist.
    pub fn write(&self, text: &str, saved: &Form) -> String {
        let changed = self.changed(saved);
        let values: Vec<(&str, String, &str)> = ALL.iter().filter(|(k, _)| changed.contains(k)).map(|(k, example)| (*k, self.value(k), *example)).collect();
        conf::edit(text, &values.iter().map(|(name, value, example)| Change { name, value, example }).collect::<Vec<_>>())
    }

    /// Was an dieser Einstellung nicht stimmt. Bei den Zertifikatsdateien steht es am Zertifikat.
    pub fn problem(&self, name: &str, home: &Home) -> Option<Problem> {
        let v = self.get(name);
        if v.chars().any(char::is_control) {
            return wrong(t("Darin steckt ein unzulässiges Zeichen.", "It contains a character that is not allowed."));
        }
        let number = |range: std::ops::RangeInclusive<u64>| !v.is_empty() && !v.parse::<u64>().is_ok_and(|n| range.contains(&n));
        match name {
            LISTEN => {
                let (a, p) = (self.address.trim(), self.port.trim());
                if !a.is_empty() && a.parse::<IpAddr>().is_err() && !is_host(a) {
                    return wrong(t("Das ist weder eine IP-Adresse noch ein Rechnername.", "This is neither an IP address nor a host name."));
                }
                if !p.is_empty() && !p.parse::<u16>().is_ok_and(|n| n > 0) {
                    return wrong(t("Der Port ist eine Zahl von 1 bis 65535.", "The port is a number from 1 to 65535."));
                }
                None
            }
            HOSTNAME if !v.is_empty() && v.parse::<IpAddr>().is_err() && !is_host(v) => wrong(t("Erlaubt sind Buchstaben ohne Umlaute, Ziffern, Punkt und Bindestrich.", "Allowed are the letters a to z, digits, dots and hyphens.")),
            CERT if self.get(TLS) == "files" => {
                let file = |name, standard: &str| home.folder.join(Some(self.get(name)).filter(|v| !v.is_empty()).unwrap_or(standard));
                remoteject_server::check_cert(&file(CERT, "cert.pem"), &file(KEY, "key.pem")).err().and_then(wrong)
            }
            KEEP if number(0..=1_000_000) => wrong(t("Hier gehört eine Zahl hin, 0 hebt nichts auf.", "This has to be a number, 0 keeps nothing.")),
            PER_IP if number(1..=MAX_PER_IP as u64) => wrong(tf("Hier gehört eine Zahl von 1 bis {} hin.", "This has to be a number from 1 to {}.", &[&MAX_PER_IP.to_string()])),
            MAX_UPLOAD if number(1..=MAX_UPLOAD_MB) => wrong(tf("Hier gehört eine Zahl von 1 bis {} hin.", "This has to be a number from 1 to {}.", &[&MAX_UPLOAD_MB.to_string()])),
            INIT_TOKEN if !remoteject_server::code_works(v) => wrong(t("Umlaute und andere Sonderzeichen außerhalb von ASCII nimmt das Programm darin nicht an.", "The program does not accept characters outside of ASCII here, such as umlauts.")),
            INIT_TOKEN if !v.is_empty() && v.chars().count() < INIT_TOKEN_LEN => {
                Some(Problem { text: tf("Kürzer als {} Zeichen lässt er sich leichter erraten.", "With less than {} characters it is easier to guess.", &[&INIT_TOKEN_LEN.to_string()]), blocks: false })
            }
            PROXY => {
                let bad: Vec<&str> = v.split(',').map(str::trim).filter(|p| !p.is_empty() && !Config::notes(|k| (k == PROXY).then(|| p.to_string())).is_empty()).collect();
                (!bad.is_empty()).then(|| Problem { text: tf("Weder IP-Adresse noch Netz: {}", "Neither an IP address nor a network: {}", &[&bad.join(", ")]), blocks: true })
            }
            _ => None,
        }
    }

    /// Fingerabdruck, mit dem sich der Server melden wird. `None`: ohne TLS, oder das Zertifikat entsteht erst noch.
    pub fn fingerprint(&self, home: &Home) -> Option<String> {
        match self.get(TLS) {
            "off" => None,
            "files" => {
                let file = |name, standard: &str| home.folder.join(Some(self.get(name)).filter(|v| !v.is_empty()).unwrap_or(standard));
                remoteject_server::check_cert(&file(CERT, "cert.pem"), &file(KEY, "key.pem")).ok()
            }
            _ => remoteject_server::stored_fingerprint(&home.data(self.get(DATA))),
        }
    }

    /// Was vor dem Speichern zu bedenken ist, weil es den PCs den Zugang nimmt.
    pub fn warnings(&self, saved: &Form, home: &Home) -> Vec<String> {
        let mut out = vec![];
        let (data, old) = (home.data(self.get(DATA)), home.data(saved.get(DATA)));
        if data != old && has_databases(&old) && !has_databases(&data) {
            out.push(tf(
                "In {} liegen keine Datenbanken. Der Server beginnt dort leer, die vorhandenen in {} ziehen nicht von selbst um.",
                "There are no databases in {}. The server starts empty there, the existing ones in {} do not move by themselves.",
                &[&data.display().to_string(), &old.display().to_string()],
            ));
        }
        let (before, after) = (saved.fingerprint(home), self.fingerprint(home));
        if self.get(TLS) == "off" && saved.get(TLS) != "off" {
            out.push(
                t(
                    "Ohne TLS überträgt der Server unverschlüsselt. Das ist nur hinter einem Reverse-Proxy richtig, der selbst HTTPS macht.",
                    "Without TLS the server transfers everything unencrypted. This is only right behind a reverse proxy that does HTTPS itself.",
                )
                .into(),
            );
        }
        if before.is_some() && before != after {
            out.push(
                t(
                    "Der Server meldet sich danach mit einem anderen Zertifikat. PCs, die sich den bisherigen Fingerabdruck gemerkt haben, verbinden sich erst wieder, wenn er dort von Hand gelöscht ist (Anleitung, ZERTIFIKATWECHSEL).",
                    "After that the server uses a different certificate. PCs that remember the current fingerprint do not connect again until it is deleted there by hand (manual, section on changing the certificate).",
                )
                .into(),
            );
        }
        out
    }
}

/// Vorgaben, grau im leeren Feld.
pub fn standard(name: &str) -> String {
    match name {
        KEEP => DEFAULT_KEEP.to_string(),
        PER_IP => DEFAULT_PER_IP.to_string(),
        MAX_UPLOAD => DEFAULT_MAX_UPLOAD_MB.to_string(),
        HOSTNAME => remoteject_server::DEFAULT_HOSTNAME.into(),
        CLIENT => "client".into(),
        _ => ALL.iter().find(|(k, _)| *k == name).map_or("", |(_, v)| v).into(),
    }
}

fn is_host(s: &str) -> bool {
    s.len() <= 253 && s.split('.').all(|p| (1..=63).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !p.starts_with('-') && !p.ends_with('-'))
}

fn has_databases(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "rdpdb")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::tests::folder;

    fn with(name: &'static str, value: &str) -> Form {
        let mut f = Form::read("");
        *f.field(name) = value.into();
        f
    }

    /// Jede Einstellung, die der Server kennt, hat ein Feld: die Vorlage und die Anleitung nennen sie alle.
    #[test]
    fn every_setting_has_a_field() {
        let names = |text: &str| {
            let mut v: Vec<String> = text.match_indices("REMOTEJECT_").map(|(i, _)| text[i..].chars().take_while(|c| c.is_ascii_uppercase() || *c == '_').collect()).filter(|n| n != "REMOTEJECT_" && n != "REMOTEJECT_NAME").collect();
            v.sort();
            v.dedup();
            v
        };
        let template = Home::beside(Path::new(".")).template();
        for n in names(&template).into_iter().chain(names(include_str!("../../../LIESMICH-SERVER.txt"))) {
            assert!(ALL.iter().any(|(k, _)| *k == n), "{n} fehlt in der Verwaltung");
        }
        // Abgeschaltet steht in der Datei derselbe Wert wie in der Vorlage
        for (k, v) in ALL.iter().filter(|(k, _)| *k != CLIENT) {
            assert!(template.contains(&format!("\r\n#{k}={v}\r\n")), "{k}={v}");
        }
    }

    #[test]
    fn environment_wins_over_the_file() {
        let f = Form::read("REMOTEJECT_KEEP=7\nREMOTEJECT_LISTEN=127.0.0.1:9000\nREMOTEJECT_TLS=files\n");
        let env = |k: &str| [("REMOTEJECT_LISTEN", "[::1]:9443"), ("REMOTEJECT_TLS", "HTTP")].iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        let now = f.below(env);
        assert_eq!((now.listen().as_str(), now.get(TLS), now.get(KEEP)), ("[::1]:9443", "off", "7"));
        assert_eq!(f.below(|_| None), f, "ohne Umgebung bleibt alles");
    }

    #[test]
    fn reads_what_the_server_would_take() {
        let f = Form::read("REMOTEJECT_KEEP=1\nREMOTEJECT_KEEP=7\nREMOTEJECT_TLS=HTTP\nREMOTEJECT_LANG=en-US\nREMOTEJECT_LISTEN=[::1]:9000\n");
        assert_eq!((f.get(KEEP), f.get(TLS), f.get(LANG), f.address.as_str(), f.port.as_str()), ("7", "off", "en", "::1", "9000"));
        assert_eq!(f.value(LISTEN), "[::1]:9000");
        assert_eq!(f.listen(), "[::1]:9000");
        assert_eq!(Form::read("").listen(), DEFAULT_LISTEN);
        if let Some(p) = remoteject_server::edition::FORMER_PREFIX {
            assert_eq!(Form::read(&format!("{p}KEEP=3")).get(KEEP), "3");
            assert_eq!(Form::read(&format!("{p}KEEP=3\nREMOTEJECT_KEEP=4")).get(KEEP), "4");
        }
    }

    #[test]
    fn writes_only_what_changed() {
        let text = "# meins\r\nREMOTEJECT_TLS=HTTP\r\n#REMOTEJECT_KEEP=50\r\nREMOTEJECT_PER_IP=5\r\n";
        let saved = Form::read(text);
        assert_eq!(saved.write(text, &saved), text);
        let mut f = saved.clone();
        *f.field(KEEP) = " 9 ".into();
        *f.field(PER_IP) = String::new();
        f.port = "9443".into();
        assert_eq!(f.changed(&saved), [LISTEN, KEEP, PER_IP]);
        let out = f.write(text, &saved);
        assert_eq!(out, "# meins\r\nREMOTEJECT_TLS=HTTP\r\nREMOTEJECT_KEEP=9\r\n#REMOTEJECT_PER_IP=100\r\nREMOTEJECT_LISTEN=0.0.0.0:9443\r\n");
        assert!(Form::read(&out).changed(&f).is_empty(), "liest sich gleich zurück");
    }

    /// Was das Formular durchlässt, nimmt auch der Server ohne Hinweis.
    #[test]
    fn accepted_values_are_fine_for_the_server() {
        let home = Home::beside(Path::new("gibt-es-nicht"));
        let mut accepted = 0;
        for (name, values) in [
            (KEEP, vec!["0", "50", "-1", "x", "1.5", "99999999999999999999"]),
            (PER_IP, vec!["1", "1000", "0", "1001", "x"]),
            (MAX_UPLOAD, vec!["1", "512", "0", "513", "1 MB"]),
            (PROXY, vec!["10.0.0.5", "172.16.0.0/12, ::1", "proxy", "10.0.0.0/33", "10.0.0.5,,"]),
            (INIT_TOKEN, vec!["0123456789abcdef", "kurz"]),
            (TLS, vec!["", "off"]),
        ] {
            for v in values {
                let notes = Config::notes(|k| (k == name).then(|| v.to_string()));
                assert_eq!(with(name, v).problem(name, &home).is_none(), notes.is_empty(), "{name}={v}: {notes:?}");
                accepted += notes.is_empty() as usize;
            }
        }
        assert!(accepted > 8);
    }

    #[test]
    fn addresses_and_names() {
        let home = Home::beside(Path::new("."));
        let listen = |a: &str, p: &str| Form { address: a.into(), port: p.into(), ..Form::read("") }.problem(LISTEN, &home).is_none();
        assert!(listen("", "") && listen("0.0.0.0", "443") && listen("::", "8444") && listen("localhost", ""));
        assert!(!listen("http://x", "") && !listen("", "0") && !listen("", "70000") && !listen("a b", "1"));
        let host = |h: &str| with(HOSTNAME, h).problem(HOSTNAME, &home).is_none();
        assert!(host("") && host("remoteject.example.com") && host("10.0.0.5"));
        assert!(!host("büro.example.com") && !host("a..b") && !host("https://x"));
        assert!(!with(INIT_TOKEN, "kurz").problem(INIT_TOKEN, &home).unwrap().blocks, "nur ein Hinweis");
        assert!(with(INIT_TOKEN, "schlüssel-lang-genug-xyz").problem(INIT_TOKEN, &home).unwrap().blocks, "geht nicht in die Kopfzeile");
    }

    #[test]
    fn warns_before_it_hurts() {
        let d = folder("warn");
        let home = Home::beside(&d);
        let saved = Form::read("");
        assert!(with(TLS, "off").warnings(&saved, &home).len() == 1, "noch kein Zertifikat, das jemand kennt");
        std::fs::create_dir_all(d.join("data")).unwrap();
        assert!(with(DATA, "neu").warnings(&saved, &home).is_empty(), "noch keine Datenbank");
        std::fs::write(d.join("data").join("team.rdpdb"), "").unwrap();
        // der Server legt sein Zertifikat beim ersten Start an
        let cfg = Config { listen: "127.0.0.1:0".into(), data_dir: d.join("data"), init_token: "x".repeat(20), ..Config::from_vars(|_| None) };
        let fp = remoteject_server::start(cfg).unwrap().fingerprint.clone().unwrap();
        assert_eq!(saved.fingerprint(&home), Some(fp.clone()));
        assert!(saved.warnings(&saved, &home).is_empty());
        assert_eq!(with(TLS, "off").warnings(&saved, &home).len(), 2);
        assert_eq!(with(DATA, "neu").warnings(&saved, &home).len(), 2, "leer und mit neuem Zertifikat");
        assert!(with(HOSTNAME, "x.example.com").warnings(&saved, &home).is_empty(), "das vorhandene Zertifikat bleibt");
        // dasselbe Zertifikat als Dateien
        let mut f = with(TLS, "files");
        assert!(f.problem(CERT, &home).is_some_and(|p| p.blocks), "Dateien fehlen");
        *f.field(CERT) = "data/server-cert.pem".into();
        *f.field(KEY) = "data/server-key.pem".into();
        assert_eq!(f.problem(CERT, &home), None);
        assert_eq!((f.fingerprint(&home), f.warnings(&saved, &home)), (Some(fp), vec![]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
