//! Computer aus einer oder mehreren OUs aus dem AD lesen, nur lesend über PowerShell wie `plugins::msra`.

use super::{Account, Pc};
use crate::i18n::{t, tf};
use crate::plugins::{json_rows, jstr, powershell_env, ps_quote};

/// Ergebnis: die Computer und, wenn einzelne OUs nicht lesbar waren, welche und warum.
#[derive(Default)]
pub struct Loaded {
    pub pcs: Vec<Pc>,
    pub note: Option<String>,
}

/// Warum nichts gelesen wurde. `denied`: das AD hat die Anmeldung abgelehnt, ein weiterer Versuch mit demselben
/// Kennwort brächte das Konto der Sperre näher.
#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub text: String,
    pub denied: bool,
}

/// Abgelehnte Anmeldungen: falsches Kennwort, eingeschränkt, Zeit, PC, abgelaufen, gesperrt, muss geändert werden, dazu die
/// Antwort auf eine Abfrage ganz ohne Anmeldung.
const DENIED: [u32; 11] = [0x8007_052E, 0x8007_052F, 0x8007_0530, 0x8007_0531, 0x8007_0532, 0x8007_0533, 0x8007_0569, 0x8007_0701, 0x8007_0773, 0x8007_0775, 0x8007_2020];
/// Kein Domänencontroller gefunden oder erreichbar
const NO_DC: [u32; 3] = [0x8007_054B, 0x8007_203A, 0x8007_06BA];

/// OUs aus der Eingabe, getrennt mit Komma, Semikolon oder Zeilenumbruch. Ein DN endet mit seinen
/// `DC=`-Teilen, danach beginnt der nächste. "LDAP://" davor fällt weg.
pub fn ous(input: &str) -> Vec<String> {
    let is_dc = |p: &str| p.get(..3).is_some_and(|x| x.eq_ignore_ascii_case("DC="));
    let mut out: Vec<Vec<&str>> = Vec::new();
    let mut hard = false;
    for (part, sep) in split(input) {
        let part = part.get(..7).filter(|p| p.eq_ignore_ascii_case("LDAP://")).map_or(part, |_| part[7..].trim());
        if !part.is_empty() {
            match out.last_mut().filter(|v| !v.last().is_some_and(|p| is_dc(p)) || (is_dc(part) && !hard)) {
                Some(v) => v.push(part),
                None => out.push(vec![part]),
            }
            hard = false;
        }
        hard |= sep != ',';
    }
    let mut v: Vec<String> = Vec::new();
    for ou in out.into_iter().map(|p| p.join(",")) {
        if !v.iter().any(|x| x.eq_ignore_ascii_case(&ou)) {
            v.push(ou);
        }
    }
    v
}

/// So steht die Eingabe in der Datenbank und im Feld: je OU eine Zeile.
pub fn clean(input: &str) -> String {
    ous(input).join("\n")
}

/// Teile samt dem Trennzeichen danach, noch maskiert; ein maskiertes Zeichen trennt nicht.
fn split(s: &str) -> Vec<(&str, char)> {
    let (mut v, mut from, mut esc) = (Vec::new(), 0, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if esc => esc = false,
            '\\' => esc = true,
            ',' | ';' | '\n' | '\r' => {
                v.push((s[from..i].trim(), c));
                from = i + 1;
            }
            _ => {}
        }
    }
    v.push((s[from..].trim(), ','));
    v
}

/// Teile eines DN, noch maskiert.
fn parts(dn: &str) -> Vec<&str> {
    split(dn).into_iter().map(|p| p.0).collect()
}

/// Wert eines Teils: "OU=A\,B" wird "A,B", "\0A" ein Zeichen.
fn value(part: &str) -> String {
    let s = part.split_once('=').map_or(part, |p| p.1);
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let Some((h, l)) = b.get(i + 2).and_then(|l| Some((hex(b[i + 1])?, hex(*l)?))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
            i += 1;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Ordner eines Computers: der Weg unter der eingetragenen OU ("Laptops / Vertrieb"), direkt darin ihr
/// Name. Bei mehreren OUs steht deren Name immer davor (`many`).
fn folder(dn: &str, base: &str, many: bool) -> String {
    let (all, base) = (parts(dn), parts(base));
    let inner = all.len().saturating_sub(base.len()).max(1);
    let mut names: Vec<String> = all[1..inner].iter().map(|p| value(p)).collect();
    if many || names.is_empty() {
        names.push(value(base[0]));
    }
    names.reverse();
    names.join(" / ")
}

/// DNS-Name der Domäne aus den `DC=`-Teilen; leer, wenn er kein Hostname wäre.
pub fn domain(ou: &str) -> String {
    let dcs: Vec<String> = parts(ou).into_iter().filter(|p| p.get(..3).is_some_and(|x| x.eq_ignore_ascii_case("DC="))).map(value).collect();
    let name = dcs.join(".");
    if name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)) { name } else { String::new() }
}

/// `server` steht mit im Pfad, sonst fände ein PC, der nicht in der Domäne ist, keinen Domänencontroller. Benutzer und Kennwort
/// kommen aus der Umgebung. Nach einer abgelehnten Anmeldung ist Schluss, nicht je OU ein Versuch.
fn script(ous: &[String], server: impl Fn(&str) -> String) -> String {
    // `/` trennt im Pfad den Server ab, im DN muss es maskiert sein
    let path = |ou: &String| {
        let server = Some(server(&domain(ou))).filter(|d| !d.is_empty()).map(|d| d + "/").unwrap_or_default();
        ps_quote(&format!("LDAP://{server}{}", ou.replace("\\/", "/").replace('/', "\\/")))
    };
    let paths: Vec<String> = ous.iter().map(path).collect();
    let denied = DENIED.map(|c| (c as i32).to_string()).join(",");
    format!(
        "function P($x, [string]$n) {{ $v = $x.Properties[$n]; if ($v -and $v.Count -gt 0) {{ $v[0] }} else {{ $null }} }}\n\
         $i = -1; $stop = $false\n\
         $r = @(foreach ($p in @({})) {{ $i++; if ($stop) {{ break }}; try {{\n\
           $e = if ($env:REMOTEJECT_AD_USER) {{ New-Object DirectoryServices.DirectoryEntry($p, $env:REMOTEJECT_AD_USER, $env:REMOTEJECT_AD_PASS, 'Secure,Sealing,Signing') }} else {{ New-Object DirectoryServices.DirectoryEntry($p) }}\n\
           $e.RefreshCache()\n\
           $s = New-Object DirectoryServices.DirectorySearcher($e)\n\
           $s.Filter = '(&(objectCategory=computer)(operatingSystem=Windows*)(!(userAccountControl:1.2.840.113556.1.4.803:=2)))'\n\
           $s.PageSize = 1000; $s.ClientTimeout = [TimeSpan]::FromSeconds(30)\n\
           foreach ($n in 'name','dNSHostName','description','operatingSystem','lastLogonTimestamp','distinguishedName') {{ [void]$s.PropertiesToLoad.Add($n) }}\n\
           foreach ($x in $s.FindAll()) {{\n\
             $ll = P $x 'lastlogontimestamp'\n\
             $lls = if ($ll) {{ [DateTime]::FromFileTime([long]$ll).ToString('dd.MM.yyyy') }} else {{ '' }}\n\
             [pscustomobject]@{{ i = \"$i\"; n = [string](P $x 'name'); h = [string](P $x 'dnshostname'); d = [string](P $x 'description'); os = [string](P $x 'operatingsystem'); ll = $lls; dn = [string](P $x 'distinguishedname') }} }}\n\
           }} catch {{ $m = $_.Exception; while ($m.InnerException) {{ $m = $m.InnerException }}; $stop = @({denied}) -contains $m.HResult; [pscustomobject]@{{ i = \"$i\"; err = [string]$m.Message; c = [string]$m.HResult }} }} }})\n\
         ConvertTo-Json -InputObject $r -Compress",
        paths.join(",")
    )
}

/// `user`: das hinterlegte AD-Konto, leer für die Windows-Anmeldung.
fn parse(json: &str, ous: &[String], user: &str) -> Result<Loaded, Failed> {
    let mut l = Loaded::default();
    let mut notes = Vec::new();
    let mut denied = false;
    let mut known = std::collections::HashSet::new();
    for m in &json_rows(json) {
        let Some(ou) = jstr(m, "i").parse::<usize>().ok().and_then(|i| ous.get(i)) else { continue };
        if m.contains_key("err") {
            let (said, code) = (jstr(m, "err").trim().to_string(), jstr(m, "c").parse::<i32>().unwrap_or(0) as u32);
            if DENIED.contains(&code) {
                denied = true;
                notes = vec![refused(&said, user)];
                break;
            }
            let text = if NO_DC.contains(&code) { no_dc(&domain(ou), &said) } else { format!("{ou}: {said}") };
            if !notes.contains(&text) {
                notes.push(text);
            }
            continue;
        }
        let name = jstr(m, "n");
        // Liegt eine OU in einer anderen, kommt der Computer zweimal
        if !name.is_empty() && known.insert(name.to_lowercase()) {
            l.pcs.push(Pc { name, host: jstr(m, "h"), description: jstr(m, "d").trim().to_string(), os: jstr(m, "os"), last_seen: jstr(m, "ll"), folder: folder(&jstr(m, "dn"), ou, ous.len() > 1) });
        }
    }
    l.note = (!notes.is_empty()).then(|| notes.join("\n"));
    match l.note {
        // Mit einem hinterlegten Konto gilt eine Ablehnung für alles, sonst liefe der nächste Versuch wieder dagegen
        Some(text) if l.pcs.is_empty() || (denied && !user.is_empty()) => Err(Failed { text, denied }),
        note => Ok(Loaded { note, ..l }),
    }
}

/// Das AD nimmt die Anmeldung nicht: was zu tun ist, dahinter die Meldung von Windows.
fn refused(said: &str, user: &str) -> String {
    let page = t("Optionen > Einstellungen > Programme > Remotehilfe", "Options > Settings > Programs > Remote help");
    if user.is_empty() {
        tf("Das AD nimmt die Windows-Anmeldung dieses PCs nicht an. Ist er nicht in der Domäne, trag unter {} dein AD-Konto ein. ({})", "AD does not accept the Windows sign-in of this PC. If it is not in the domain, enter your AD account under {}. ({})", &[page, said])
    } else {
        tf("Das AD lehnt das Konto {} ab: {} Bitte unter {} neu eintragen. Bis dahin fragt Remoteject nicht weiter, damit das Konto nicht gesperrt wird.", "AD rejects the account {}: {} Please enter it again under {}. Until then Remoteject stops asking so the account does not get locked.", &[user, said, page])
    }
}

/// Domänencontroller einer Domäne aus dem DNS, der bevorzugte zuerst.
#[cfg(windows)]
fn controllers(domain: &str) -> Vec<String> {
    use windows_sys::Win32::NetworkManagement::Dns::{DnsFree, DnsFreeRecordList, DnsQuery_W, DNS_QUERY_STANDARD, DNS_RECORDA, DNS_RECORDW, DNS_TYPE_SRV};
    let name = crate::winutil::wide(&format!("_ldap._tcp.dc._msdcs.{domain}"));
    let mut first: *mut DNS_RECORDA = std::ptr::null_mut();
    let mut v: Vec<(u16, u16, String)> = Vec::new();
    unsafe {
        if DnsQuery_W(name.as_ptr(), DNS_TYPE_SRV, DNS_QUERY_STANDARD, std::ptr::null_mut(), &mut first, std::ptr::null_mut()) != 0 {
            return Vec::new();
        }
        let mut r = first as *const DNS_RECORDW;
        while let Some(rec) = r.as_ref() {
            if rec.wType == DNS_TYPE_SRV && !rec.Data.SRV.pNameTarget.is_null() {
                let (srv, mut n) = (rec.Data.SRV, 0);
                while *srv.pNameTarget.add(n) != 0 {
                    n += 1;
                }
                let host = String::from_utf16_lossy(std::slice::from_raw_parts(srv.pNameTarget, n)).trim_end_matches('.').to_string();
                v.push((srv.wPriority, u16::MAX - srv.wWeight, host));
            }
            r = rec.pNext;
        }
        DnsFree(first as *const _, DnsFreeRecordList);
    }
    v.sort();
    v.into_iter().map(|x| x.2).filter(|h| super::valid_host(h)).collect()
}

#[cfg(not(windows))]
fn controllers(_domain: &str) -> Vec<String> {
    Vec::new()
}

/// Erster Domänencontroller, der auf dem LDAP-Port antwortet: aus `fixed` (Name oder IP, mehrere mit Komma), sonst aus dem DNS.
fn controller(domain: &str, fixed: &str) -> Option<String> {
    use std::net::{TcpStream, ToSocketAddrs};
    let named: Vec<String> = fixed.split([',', ';', ' ']).map(str::trim).filter(|h| super::valid_host(h)).map(String::from).collect();
    let answers = |h: &String| (h.as_str(), 389).to_socket_addrs().is_ok_and(|mut a| a.any(|a| TcpStream::connect_timeout(&a, std::time::Duration::from_secs(2)).is_ok()));
    let hosts = if fixed.trim().is_empty() { controllers(domain) } else { named };
    hosts.into_iter().find(answers)
}

fn no_dc(domain: &str, said: &str) -> String {
    tf("Kein Domänencontroller für {} erreichbar, steht die Verbindung ins Firmennetz (VPN)? {}", "No domain controller reachable for {}, is the connection to the company network (VPN) up? {}", &[domain, said]).trim().to_string()
}

/// Aktive Windows-Computer aus den OUs der Eingabe, auch aus den OUs darunter. Ohne vollständiges Konto mit der
/// Windows-Anmeldung.
pub fn list(input: &str, account: &Account) -> Result<Loaded, Failed> {
    let (ous, cred, fixed) = (ous(input), account.cred(input), account.server.trim());
    // Ein leerer oder freier Text läse sonst die ganze Domäne oder einen fremden Server
    let ok = |ou: &String| {
        let p = parts(ou);
        p.iter().all(|p| p.contains('=')) && p.last().is_some_and(|p| p.to_ascii_uppercase().starts_with("DC="))
    };
    let other = |text: String| Failed { text, denied: false };
    if ous.is_empty() || !ous.iter().all(ok) {
        let bad = ous.iter().find(|o| !ok(o)).map(|o| format!("{o}\n")).unwrap_or_default();
        return Err(other(format!("{bad}{}", t("Eine OU muss als DN eingetragen sein, etwa OU=Computer,DC=firma,DC=local.", "An OU must be entered as a DN, for example OU=Computers,DC=company,DC=local."))));
    }
    let user = cred.as_ref().map(|c| if c.domain.is_empty() { c.user.clone() } else { format!("{}\\{}", c.domain, c.user) }).unwrap_or_default();
    let env = cred.as_ref().map(|c| vec![("REMOTEJECT_AD_USER", user.as_str()), ("REMOTEJECT_AD_PASS", c.password.as_str())]).unwrap_or_default();
    // Mit einem hinterlegten Konto muss es ein bestimmter Domänencontroller sein: nur mit dem Namen der Domäne lehnt Windows
    // auf einem PC außerhalb die Anmeldung selbst ab ("Kennwort falsch"), das AD wird nie gefragt
    let mut dcs = std::collections::HashMap::new();
    if cred.is_some() || !fixed.is_empty() {
        for d in ous.iter().map(|o| domain(o)) {
            if !dcs.contains_key(&d) {
                let dc = controller(&d, fixed).ok_or_else(|| {
                    other(match fixed {
                        "" => no_dc(&d, t("Du kannst ihn auch unter Einstellungen > Programme > Remotehilfe eintragen.", "You can also enter it under Settings > Programs > Remote help.")),
                        f => tf("Der eingetragene Domänencontroller {} antwortet nicht (Port 389). Stimmt der Name oder die IP, und steht die Verbindung ins Firmennetz (VPN)?", "The domain controller {} you entered does not answer (port 389). Is the name or IP correct, and is the connection to the company network (VPN) up?", &[f]),
                    })
                })?;
                dcs.insert(d, dc);
            }
        }
    }
    let script = script(&ous, |d| dcs.get(d).cloned().unwrap_or_else(|| d.to_string()));
    parse(&powershell_env(&script, &env).map_err(other)?, &ous, &user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_from_dn() {
        let base = "OU=PCs,OU=Firma,DC=firma,DC=test";
        let f = |dn: &str| folder(dn, base, false);
        assert_eq!(f("CN=PC-1,OU=Laptops,OU=PCs,OU=Firma,DC=firma,DC=test"), "Laptops");
        assert_eq!(f("CN=PC-1,OU=Vertrieb,OU=Laptops,OU=PCs,OU=Firma,DC=firma,DC=test"), "Laptops / Vertrieb");
        assert_eq!(f("CN=PC-1,OU=PCs,OU=Firma,DC=firma,DC=test"), "PCs", "direkt in der OU");
        assert_eq!(folder("CN=PC-1,OU=Laptops,OU=PCs,OU=Firma,DC=firma,DC=test", base, true), "PCs / Laptops");
        assert_eq!(folder("CN=PC-1,OU=PCs,OU=Firma,DC=firma,DC=test", base, true), "PCs");
        assert_eq!(f("CN=PC\\,1,OU=Lager\\, Nord,OU=PCs,OU=Firma,DC=firma,DC=test"), "Lager, Nord");
        assert_eq!(value("OU=M\\C3\\BCnster\\+1"), "Münster+1");
        assert_eq!(folder("", base, false), "PCs", "ohne DN kein Absturz");
        assert_eq!(value("OU=Ende\\"), "Ende\\");
    }

    /// Mehrere OUs, wie man sie eben hintereinander schreibt.
    #[test]
    fn several_ous() {
        let (a, b) = ("OU=Clients,OU=PCs,DC=firma,DC=test", "OU=Laptops,OU=PCs,DC=firma,DC=test");
        for input in [format!("{a}, {b}"), format!("{a},{b}"), format!("{a}\r\n{b}\r\n"), format!("{a};{b}"), format!("LDAP://{a},\n ldap://{b},"), format!("{a}, {b}, {}", a.to_lowercase())] {
            assert_eq!(ous(&input), [a, b], "{input:?}");
            assert_eq!(clean(&clean(&input)), format!("{a}\n{b}"));
        }
        assert_eq!(ous("OU=Clients,\nOU=PCs,DC=firma,DC=test"), ["OU=Clients,OU=PCs,DC=firma,DC=test"], "umbrochen");
        assert_eq!(ous("OU=A\\,B,DC=x"), ["OU=A\\,B,DC=x"]);
        assert_eq!(ous("DC=a,DC=b;DC=c,DC=d"), ["DC=a,DC=b", "DC=c,DC=d"]);
        assert!(ous(" , ;\n").is_empty() && ous("ÜÜÜÜ") == ["ÜÜÜÜ"]);
        for bad in ["", "firma.test", "OU=PCs,firma", "OU=PCs", "OU=A,DC=x;OU=B"] {
            assert!(list(bad, &Account::default()).is_err(), "{bad:?} fragt nie das AD");
        }
        assert!(script(&ous("OU=A/B 'x',DC=firma"), str::to_string).contains("@('LDAP://firma/OU=A\\/B ''x'',DC=firma')"));
    }

    /// Doppelte nur einmal, eine nicht lesbare OU verdirbt die anderen nicht.
    #[test]
    fn rows_from_json() {
        let v = ous("OU=Laptops,DC=firma,DC=test,OU=weg,DC=firma,DC=test");
        let l = parse(
            r#"[{"i":"0","n":"PC-1","h":"pc-1.firma.test","d":" Empfang ","os":"Windows 11 Pro","ll":"01.12.2026","dn":"CN=PC-1,OU=Laptops,DC=firma,DC=test"},{"i":"0","n":"pc-1","dn":"CN=PC-1,OU=Laptops,DC=firma,DC=test"},{"i":"0","n":""},{"i":"1","err":"Gibt es nicht."}]"#,
            &v,
            "",
        )
        .unwrap();
        assert_eq!(l.pcs.len(), 1);
        assert_eq!((l.pcs[0].folder.as_str(), l.pcs[0].description.as_str(), l.pcs[0].host.as_str()), ("Laptops", "Empfang", "pc-1.firma.test"));
        assert_eq!(l.note.as_deref(), Some("OU=weg,DC=firma,DC=test: Gibt es nicht."));
        assert!(parse("[]", &v, "").unwrap().pcs.is_empty());
    }

    /// Abgelehnt, kein Domänencontroller, sonst etwas: jeweils mit dem Weg zur Abhilfe.
    #[test]
    fn failures_say_what_to_do() {
        let v = ous("OU=Clients,DC=firma,DC=test,OU=Laptops,DC=firma,DC=test");
        let row = |i: usize, code: u32, text: &str| format!(r#"{{"i":"{i}","err":"{text}","c":"{}"}}"#, code as i32);
        let pc = r#"{"i":"0","n":"PC-1","dn":"CN=PC-1,OU=Clients,DC=firma,DC=test"}"#;
        let fail = |json: String, user: &str| parse(&format!("[{json}]"), &v, user).err().expect("Fehler");
        let e = fail(row(0, 0x8007_052E, "Falsch."), "");
        assert!(e.denied && e.text.contains("AD-Konto") && e.text.contains("Falsch.") && e.text.contains("Remotehilfe"), "{e:?}");
        let e = fail(row(0, 0x8007_052E, "Falsch."), "FIRMA\\anna");
        assert!(e.denied && e.text.contains("FIRMA\\anna") && e.text.contains("gesperrt"), "{e:?}");
        let e = fail(format!("{},{}", row(0, 0x8007_054B, "Weg."), row(1, 0x8007_054B, "Weg.")), "");
        assert!(!e.denied && e.text.contains("firma.test") && e.text.contains("VPN") && !e.text.contains('\n'), "einmal reicht: {e:?}");
        // Eine Ablehnung nach einer lesbaren OU: mit Konto ist Schluss, mit der Windows-Anmeldung nur ein Hinweis
        assert!(fail(format!("{pc},{}", row(1, 0x8007_0775, "Gesperrt.")), "FIRMA\\anna").denied);
        let l = parse(&format!("[{pc},{}]", row(1, 0x8007_052E, "Falsch.")), &v, "").unwrap();
        assert!(l.pcs.len() == 1 && l.note.is_some());
        assert!(!fail(row(0, 0x8007_2030, "Gibt es nicht."), "FIRMA\\anna").denied);
        assert_eq!((domain("OU=A,DC=firma,dc=test"), domain("OU=A,DC=x/y")), ("firma.test".into(), String::new()));
    }

    #[test]
    fn unknown_domain_has_no_controller() {
        assert_eq!(controller("rdpm-test.invalid", ""), None);
        let ou = "OU=PCs,DC=rdpm-test,DC=invalid";
        let a = Account { user: "anna".into(), password: "x".into(), server: String::new() };
        let e = list(ou, &a).err().expect("kein Domänencontroller");
        assert!(!e.denied && e.text.contains("rdpm-test.invalid") && e.text.contains("VPN") && e.text.contains("Programme"), "{e:?}");
        // Eingetragen gilt nur der, auch ohne Konto; ein unsinniger Name wird nie angesprochen
        for server in ["dc.rdpm-test.invalid", "dc 'x'/y"] {
            let e = list(ou, &Account { server: server.into(), ..Account::default() }).err().expect("antwortet nicht");
            assert!(!e.denied && e.text.contains(server) && e.text.contains("389"), "{e:?}");
        }
    }

    /// Echte Ablehnung mit einem Konto, das es nicht gibt, nur von Hand. Ein Versuch, auch bei mehreren OUs.
    #[test]
    #[ignore]
    fn ad_live_denied() {
        let ou = std::env::var("REMOTEJECT_AD_OU").expect("REMOTEJECT_AD_OU");
        let a = Account { user: std::env::var("REMOTEJECT_AD_WER").unwrap_or("rdpm-gibt-es-nicht".into()), password: "x".into(), server: std::env::var("REMOTEJECT_AD_DC").unwrap_or_default() };
        let e = list(&ou, &a).err().expect("abgelehnt");
        println!("{:?} -> {}", ous(&ou).iter().map(|o| controllers(&domain(o)).len()).collect::<Vec<_>>(), e.text);
        assert!(e.denied && e.text.matches("rdpm-gibt-es-nicht").count() == 1);
    }

    /// Am echten AD, nur von Hand: `REMOTEJECT_AD_OU` nennt die OUs, ausgegeben werden nur Zahlen.
    #[test]
    #[ignore]
    fn ad_live() {
        let ou = std::env::var("REMOTEJECT_AD_OU").expect("REMOTEJECT_AD_OU");
        let l = list(&ou, &Account::default()).unwrap();
        let mut n = std::collections::BTreeMap::new();
        l.pcs.iter().for_each(|p| *n.entry(p.folder.clone()).or_insert(0) += 1);
        println!("{} Computer, {n:?}, Hinweis: {:?}", l.pcs.len(), l.note);
        // Dieselbe Warteschlange wie im Programm
        let (probe, start) = (super::super::who::Probe::default(), std::time::Instant::now());
        let ask: super::super::who::Ask = std::sync::Arc::new(super::super::who::ask);
        probe.add(l.pcs.iter().map(|p| (p.name.clone(), p.target().to_string())).collect(), &ask, None, &egui::Context::default());
        let v: Vec<_> = l.pcs.iter().map(|_| probe.rx.recv_timeout(std::time::Duration::from_secs(120)).expect("Antwort").1).collect();
        let count = |f: &dyn Fn(&super::super::who::Seen) -> bool| v.iter().filter(|s| f(s)).count();
        println!(
            "erreichbar {}, mit Benutzer {}, niemand {}, nicht lesbar {}, {:.1} s",
            count(&|s| s.online),
            count(&|s| s.users.as_ref().is_some_and(|u| !u.is_empty())),
            count(&|s| s.users.as_ref().is_some_and(|u| u.is_empty())),
            count(&|s| s.online && s.users.is_none()),
            start.elapsed().as_secs_f32()
        );
    }
}
