use super::tree::Line;
use super::who::User;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

/// Was statt msra gestartet worden wäre: Ziel und Name fürs Logbuch
static OFFERED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn fake_offer(_: &mut App, target: &str, name: &str, _: Option<&WtsCred>) {
    OFFERED.lock().unwrap().push((target.into(), name.into()));
}

fn pc(folder: &str, name: &str) -> Pc {
    Pc { name: name.into(), host: format!("{}.firma.test", name.to_lowercase()), description: format!("Platz {name}"), folder: folder.into(), ..Pc::default() }
}

fn seen(users: &[&str]) -> Seen {
    Seen { online: true, users: Some(users.iter().enumerate().map(|(i, u)| User { domain: "FIRMA".into(), name: u.to_string(), session: i as u32 + 1 }).collect()) }
}

/// Quelle mit drei Computern; gezählt werden die Abfragen im AD und an den PCs.
fn source(ad: &Arc<AtomicUsize>, asked: &Arc<Mutex<Vec<String>>>) -> Source {
    let (a, q) = (ad.clone(), asked.clone());
    Source {
        list: Arc::new(move |ou, _| {
            a.fetch_add(1, SeqCst);
            match ou {
                "OU=kaputt" => Err(ad::Failed { text: "Das Objekt gibt es nicht.".into(), denied: false }),
                _ => Ok(ad::Loaded { pcs: vec![pc("Laptops", "NB-10"), pc("Laptops", "NB-9"), pc("Clients", "PC-1")], note: None }),
            }
        }),
        ask: Arc::new(move |host, _| {
            q.lock().unwrap().push(host.to_string());
            match host {
                "nb-9.firma.test" => seen(&["max.mustermann"]),
                "nb-10.firma.test" => Seen { online: false, users: None },
                _ => seen(&[]),
            }
        }),
        offer: fake_offer,
    }
}

fn poll_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < until, "{what}: {:?}", app.remotehelp.error);
        poll(app);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn texts(app: &mut App) -> Vec<(bool, String)> {
    app.new_dialogs.drain(..).filter_map(|mut d| d.as_any()?.downcast_mut::<crate::app::MsgBox>().map(|m| (m.yes_no, m.text.clone()))).collect()
}

/// Ganzer Ablauf: erst mit OU und eingeblendet wird gelesen, PCs nur in offenen Ordnern gefragt,
/// Ausblenden vergisst alles, ein Fehler lässt den letzten Stand stehen.
#[test]
fn loads_asks_and_forgets() {
    let (_g, mut app) = crate::testutil::demo_app("remotehilfe", None);
    app.set_cfg_bool("RestoreFolderState", false);
    let (ad, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    app.remotehelp.source = source(&ad, &asked);
    poll(&mut app);
    assert!(!visible(&app) && tree::lines(&app).is_empty(), "ab Werk aus");
    app.set_cfg_bool("ShowRemoteHelp", true);
    poll(&mut app);
    assert_eq!(tree::lines(&app), [Line::Head], "ohne OU nur der Hinweis");
    assert_eq!(ad.load(SeqCst), 0);
    app.remotehelp_ou = "OU=PCs,DC=firma,DC=test".into();
    poll_until(&mut app, "Liste", |a| !a.remotehelp.groups.is_empty());
    let names: Vec<_> = app.remotehelp.groups.iter().map(|g| (g.name.as_str(), g.pcs.iter().map(|p| p.name.as_str()).collect::<Vec<_>>())).collect();
    assert_eq!(names, [("Clients", vec!["PC-1"]), ("Laptops", vec!["NB-9", "NB-10"])]);
    assert_eq!(tree::lines(&app), [Line::Head, Line::Group(0, false, false), Line::Group(1, false, true)]);
    for _ in 0..5 {
        poll(&mut app);
    }
    assert!(asked.lock().unwrap().is_empty(), "zugeklappt wird niemand gefragt");
    toggle(&mut app, Some("Laptops"));
    poll_until(&mut app, "Antworten", |a| a.remotehelp.seen.len() == 2);
    for _ in 0..5 {
        poll(&mut app);
    }
    let mut q = asked.lock().unwrap().clone();
    q.sort();
    assert_eq!(q, ["nb-10.firma.test", "nb-9.firma.test"], "jeder genau einmal");
    let s = &app.remotehelp;
    let labels: Vec<_> = s.groups[1].pcs.iter().map(|p| s.label(p)).collect();
    assert_eq!(labels, ["max.mustermann@NB-9", "NB-10"]);
    assert!(s.ready(&s.groups[1].pcs[0]) && !s.ready(&s.groups[1].pcs[1]));
    assert!(tree::hint(s, &s.groups[1].pcs[0]).contains("FIRMA\\max.mustermann"));
    // Suche: Benutzer, Beschreibung, benutzer@pc
    for (search, n) in [("Mustermann", 1), ("max.mustermann@nb", 1), ("platz pc", 1), ("nb-", 2), ("gibtsnicht", 0)] {
        app.search = search.into();
        assert_eq!(tree::lines(&app).iter().filter(|l| matches!(l, Line::Pc(..))).count(), n, "{search}");
    }
    app.search.clear();
    // Aktualisieren liest und fragt neu, der alte Stand bleibt so lange stehen
    refresh(&mut app);
    poll(&mut app);
    assert_eq!(app.remotehelp.seen.len(), 2);
    poll_until(&mut app, "Aktualisieren", |_| asked.lock().unwrap().len() == 4 && ad.load(SeqCst) == 2);
    // Andere OU: nichts vom alten Stand. Der Fehler steht am Warnzeichen und einmal ohne Grund im Logbuch
    app.remotehelp_ou = "OU=kaputt".into();
    poll_until(&mut app, "Fehler", |a| a.remotehelp.error.is_some());
    assert!(app.remotehelp.groups.is_empty() && app.remotehelp.seen.is_empty());
    app.set_cfg_bool("ShowRemoteHelp", false);
    poll(&mut app);
    assert!(app.remotehelp.ou.is_none() && app.remotehelp.error.is_none() && tree::lines(&app).is_empty());
    let log = format!("{:?}", app.db.load_log("0000", "9999").iter().map(|e| e.message.clone()).collect::<Vec<_>>());
    assert!(!log.contains("mustermann") && !log.contains("nb-9") && !log.contains("NB-9"), "{log}");
}

/// Verbinden fragt frisch: genau ein Benutzer geht direkt an seine Sitzung, sonst wählt Windows.
#[test]
fn connects_to_fresh_session() {
    let (_g, mut app) = crate::testutil::demo_app("remotehilfe-verbinden", None);
    app.set_cfg_bool("ShowRemoteHelp", true);
    app.remotehelp_ou = "OU=PCs,DC=firma,DC=test".into();
    let (ad, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    app.remotehelp.source = source(&ad, &asked);
    OFFERED.lock().unwrap().clear();
    poll_until(&mut app, "Liste", |a| !a.remotehelp.groups.is_empty());
    let run = |app: &mut App, name: &str| {
        connect(app, name);
        poll_until(app, name, |a| a.remotehelp.connecting.is_none());
        (std::mem::take(&mut *OFFERED.lock().unwrap()), texts(app))
    };
    let (offered, said) = run(&mut app, "NB-9");
    assert_eq!(offered, [("nb-9.firma.test FIRMA\\max.mustermann:1".to_string(), "NB-9".to_string())]);
    assert!(said.is_empty());
    let (offered, said) = run(&mut app, "NB-10");
    assert!(offered.is_empty() && said.len() == 1 && !said[0].0 && said[0].1.contains("NB-10"), "{said:?}");
    // Niemand angemeldet: nur nach Rückfrage
    let (offered, said) = run(&mut app, "PC-1");
    assert!(offered.is_empty() && said.len() == 1 && said[0].0, "{said:?}");
    connect(&mut app, "GIBTSNICHT");
    assert!(app.remotehelp.connecting.is_none());
}

#[test]
fn account_belongs_to_the_domain() {
    let ou = "OU=PCs,DC=firma,DC=test\nOU=Laptops,DC=andere,DC=test";
    let cred = |user: &str, password: &str| Account { user: user.into(), password: password.into(), ..Account::default() }.cred(ou).map(|c| (c.user, c.domain, c.password));
    assert_eq!(cred(" anna ", " p "), Some(("anna".into(), "firma.test".into(), " p ".into())));
    assert_eq!(cred("FIRMA\\anna", "p").unwrap().1, "");
    assert_eq!(cred("anna@firma.test", "p").unwrap().1, "");
    assert_eq!((cred("anna", ""), cred(" ", "p")), (None, None), "halb eingetragen gilt die Windows-Anmeldung");
}

/// Das Konto geht an AD und PCs. Lehnt das AD es ab, wird kein PC mehr gefragt und nichts von selbst wiederholt, bis das
/// Konto geändert ist oder jemand Aktualisieren wählt.
#[test]
fn denied_account_stops_everything() {
    let (_g, mut app) = crate::testutil::demo_app("remotehilfe-konto", None);
    app.set_cfg_bool("RestoreFolderState", false);
    app.set_cfg_bool("ShowRemoteHelp", true);
    app.remotehelp_ou = "OU=PCs,DC=firma,DC=test".into();
    // Kennwort, das das AD gerade annimmt
    let valid = Arc::new(Mutex::new("alt".to_string()));
    let (ad, pcs) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::new(Mutex::new(Vec::<String>::new())));
    let (v, a, p) = (valid.clone(), ad.clone(), pcs.clone());
    app.remotehelp.source = Source {
        list: Arc::new(move |_, c| {
            let pw = c.password.clone();
            a.lock().unwrap().push(pw.clone());
            if pw != *v.lock().unwrap() {
                return Err(ad::Failed { text: "abgelehnt".into(), denied: true });
            }
            Ok(ad::Loaded { pcs: vec![pc("Laptops", "NB-9"), pc("Laptops", "NB-10")], note: None })
        }),
        ask: Arc::new(move |_, c| {
            p.lock().unwrap().push(c.map(|c| c.password.clone()).unwrap_or_default());
            seen(&["max.mustermann"])
        }),
        offer: fake_offer,
    };
    app.set_remotehelp(Account { user: "FIRMA\\anna".into(), password: "alt".into(), ..Account::default() }).unwrap();
    poll_until(&mut app, "Liste", |a| !a.remotehelp.groups.is_empty());
    toggle(&mut app, Some("Laptops"));
    poll_until(&mut app, "Antworten", |a| a.remotehelp.seen.len() == 2);
    assert_eq!((ad.lock().unwrap().clone(), pcs.lock().unwrap().clone()), (vec!["alt".to_string()], vec!["alt".to_string(); 2]));
    // Kennwort im AD geändert, die Antworten der PCs sind alt: erst fragt eine Abfrage das AD, kein PC
    *valid.lock().unwrap() = "neu".into();
    let old = Instant::now().checked_sub(Duration::from_secs(app.remotehelp_secs.into())).expect("Rechner läuft lange genug");
    app.remotehelp.listed = Some(old);
    app.remotehelp.seen.values_mut().for_each(|v| v.0 = old);
    poll_until(&mut app, "Ablehnung", |a| a.remotehelp.denied);
    for _ in 0..20 {
        poll(&mut app);
        std::thread::sleep(Duration::from_millis(2));
    }
    connect(&mut app, "NB-9");
    assert!(app.remotehelp.connecting.is_none() && texts(&mut app).iter().any(|t| t.1 == "abgelehnt"));
    assert_eq!((ad.lock().unwrap().len(), pcs.lock().unwrap().len()), (2, 2), "nach der Ablehnung kein weiterer Versuch");
    assert!(app.remotehelp.rx.is_none() && !app.remotehelp.groups.is_empty(), "der letzte Stand bleibt stehen");
    // Aktualisieren ist genau ein Versuch, auch wenn die letzte gelungene Abfrage noch frisch wäre
    app.remotehelp.listed = Some(Instant::now());
    refresh(&mut app);
    poll_until(&mut app, "ein Versuch", |a| ad.lock().unwrap().len() == 3 && a.remotehelp.rx.is_none());
    for _ in 0..20 {
        poll(&mut app);
    }
    assert_eq!((ad.lock().unwrap().len(), pcs.lock().unwrap().len()), (3, 2));
    // Neues Kennwort: alles von vorn
    app.set_remotehelp(Account { user: "FIRMA\\anna".into(), password: "neu".into(), ..Account::default() }).unwrap();
    poll_until(&mut app, "neues Konto", |a| !a.remotehelp.denied && !a.remotehelp.groups.is_empty() && a.remotehelp.error.is_none());
    app.set_remotehelp(Account::default()).unwrap();
    assert!(app.prefs.remotehelp.is_none());
    // Auch die Windows-Anmeldung wird nach einer Ablehnung nicht wiederholt, auch nicht nach `RETRY`
    let n = ad.lock().unwrap().len();
    poll_until(&mut app, "Windows-Anmeldung", |a| a.remotehelp.denied);
    app.remotehelp.next = Some(Instant::now());
    for _ in 0..20 {
        poll(&mut app);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(ad.lock().unwrap().len(), n + 1);
    let log = format!("{:?}", app.db.load_log("0000", "9999").iter().map(|e| e.message.clone()).collect::<Vec<_>>());
    assert!(!log.contains("anna"), "{log}");
}

#[test]
fn targets_are_safe() {
    let h = "pc-1.firma.test";
    assert_eq!(offer_target(h, &seen(&["a", "b"])), h, "mehrere: Windows fragt");
    assert_eq!(offer_target(h, &Seen { online: true, users: None }), h, "ohne Recht auf die Sitzungen");
    assert_eq!(offer_target(h, &seen(&["x\" /y"])), h);
    assert_eq!(offer_target(h, &seen(&["max muster"])), "pc-1.firma.test \"FIRMA\\max muster:1\"");
    assert!(valid_host(h) && valid_host("PC_1"));
    for bad in ["", "-x", "/offerRA", "pc 1", "pc\"1", "pc;1", "\\\\pc"] {
        assert!(!valid_host(bad), "{bad:?}");
    }
    let s = State { seen: [("PC-1".to_string(), (Instant::now(), seen(&["a", "b", "c"])))].into(), ..State::default() };
    assert_eq!(s.label(&pc("", "PC-1")), "a +2@PC-1");
}

/// Grün nur, wenn jemand die Anfrage sehen kann: nicht bei niemand, nicht lesbar, nicht erreichbar oder noch offen.
#[test]
fn ready_needs_somebody_signed_in() {
    let user = who::User { domain: "FIRMA".into(), name: "anna".into(), session: 1 };
    let mut s = State::default();
    for (i, (online, users, want)) in [(true, Some(vec![user.clone()]), true), (true, Some(vec![]), false), (true, None, false), (false, None, false), (false, Some(vec![user]), false)].into_iter().enumerate() {
        let pc = Pc { name: format!("PC-{i}"), ..Pc::default() };
        assert!(!s.ready(&pc), "noch nicht gefragt");
        s.seen.insert(pc.name.clone(), (Instant::now(), Seen { online, users }));
        assert_eq!(s.ready(&pc), want, "{i}");
    }
}

#[test]
fn interval_from_the_settings() {
    for (stored, want) in [("", 60), ("abc", 60), ("-5", 60), ("0", 30), ("30", 30), (" 90 ", 90), ("99999", 3600)] {
        assert_eq!(every(Some(&stored.to_string())), want, "{stored:?}");
    }
    assert_eq!(every(None), 60);
}

/// Neu gefragt wird erst nach dem eingestellten Abstand, ein kürzerer gilt sofort.
#[test]
fn asks_again_after_the_interval() {
    let (_g, mut app) = crate::testutil::demo_app("remotehilfe-takt", None);
    app.set_cfg_bool("RestoreFolderState", false);
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    app.remotehelp.source = Source {
        list: Arc::new(|_, _| Ok(ad::Loaded { pcs: vec![pc("Clients", "PC-1")], note: None })),
        ask: Arc::new(move |_, _| {
            n.fetch_add(1, SeqCst);
            seen(&["anna"])
        }),
        offer: fake_offer,
    };
    app.set_cfg_bool("ShowRemoteHelp", true);
    app.remotehelp_ou = "OU=PCs,DC=firma,DC=test".into();
    app.remotehelp_secs = 300;
    poll_until(&mut app, "Liste", |a| !a.remotehelp.groups.is_empty());
    toggle(&mut app, Some("Clients"));
    poll_until(&mut app, "Antwort", |a| a.remotehelp.seen.len() == 1);
    let old = Instant::now().checked_sub(Duration::from_secs(100)).expect("Rechner läuft lange genug");
    app.remotehelp.seen.get_mut("PC-1").unwrap().0 = old;
    for _ in 0..5 {
        poll(&mut app);
    }
    assert_eq!((asked.load(SeqCst), app.remotehelp.seen["PC-1"].0), (1, old), "noch frisch genug");
    app.remotehelp_secs = 90;
    poll_until(&mut app, "neu gefragt", |a| a.remotehelp.seen["PC-1"].0 != old);
    assert_eq!(asked.load(SeqCst), 2);
}
