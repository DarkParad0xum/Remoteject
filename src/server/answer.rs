//! Fehlerantworten des Remoteject-Servers (`err` in server/src/lib.rs) als `Fault`: nach der Kennung
//! `id`, bei einem Server bis 1.6.6 nach dem Anfang seines Textes. Der einzige Ort, der Texte des Servers
//! vergleicht.

use crate::fault::{Fault, Kind};
use crate::i18n::{lang, t, tf, Lang};

struct Known {
    id: &'static str,
    /// Anfang des Textes vom Server
    de: &'static str,
    en: &'static str,
    kind: Kind,
}

const fn k(id: &'static str, kind: Kind, de: &'static str, en: &'static str) -> Known {
    Known { id, de, en, kind }
}

const KNOWN: &[Known] = &[
    // Arten mit eigenem Text (`Kind`), der englische steht dort
    k("bad_login", Kind::BadLogin, "Benutzername, Kennwort oder Schlüsseldatei ist falsch.", ""),
    k("blocked", Kind::Blocked, "Dieses Benutzerkonto ist gesperrt.", ""),
    k("paused", Kind::Paused, "Dieses Benutzerkonto ist pausiert.", ""),
    k("need_otp", Kind::NeedOtp, "OTP_NOETIG", ""),
    k("bad_otp", Kind::BadOtp, "Der OTP-Code stimmt nicht.", ""),
    k("otp_used", Kind::OtpSpent, "Dieser OTP-Code wurde schon benutzt.", "This OTP code has already been used. Please wait for the next one."),
    k("otp_locked", Kind::OtpSpent, "Zu viele falsche OTP-Codes.", "Too many wrong OTP codes. Please wait up to 5 minutes."),
    // Der Grund danach kommt in der Sprache des Servers (`KEEPS_REASON`)
    k("rejected", Kind::Rejected, "Vom Server abgelehnt", "Rejected by the server"),
    k("not_accepted", Kind::Other, "Datenbank nicht angenommen", "Database not accepted"),
    k("no_db", Kind::NotFound, "Diese Datenbank gibt es auf dem Server nicht.", "This database does not exist on the server."),
    k("no_address", Kind::NotFound, "Unbekannte Adresse.", "Unknown address."),
    k("no_action", Kind::NotFound, "Unbekannte Aktion.", "Unknown action."),
    k("bad_name", Kind::Other, "Ungültiger Datenbankname (erlaubt: Buchstaben, Ziffern, - und _).", "Invalid database name (allowed: letters, digits, - and _)."),
    k("too_many_tries", Kind::Other, "Zu viele Versuche.", "Too many attempts. Please wait a minute."),
    k("too_many_logins", Kind::Other, "Zu viele Anmeldeversuche.", "Too many sign-in attempts. Please wait a minute."),
    k("bad_init_token", Kind::Other, "Einrichtungscode stimmt nicht.", "The setup code is wrong."),
    k("db_exists", Kind::Other, "Diese Datenbank gibt es auf dem Server schon.", "This database already exists on the server."),
    k("bad_revision", Kind::Other, "Ungültige Revision.", "Invalid revision."),
    k("not_logged_in", Kind::Other, "Nicht angemeldet.", "Not logged in."),
    k("login_expired", Kind::Other, "Anmeldung abgelaufen, bitte erneut versuchen.", "The sign-in has expired, please try again."),
    k("session_ended", Kind::Other, "Anmeldung abgelaufen (Kennwort geändert oder zurückgesetzt).", "The sign-in has expired (password changed or reset)."),
    k(
        "otp_unreadable",
        Kind::Other,
        "Die OTP-Daten am Server sind nicht lesbar.",
        "The OTP data on the server cannot be read. An administrator has to reset OTP for this account.",
    ),
    k(
        "otp_other_key",
        Kind::Other,
        "Der OTP-Code lässt sich am Server nicht prüfen",
        "The server cannot check the OTP code (server key changed). The operator of the server has to run 'remoteject-server --otp-reset' once (see the manual of the server).",
    ),
    k("admins_only", Kind::Other, "Nur für Administratoren.", "Administrators only."),
    k("version_gone", Kind::Other, "Diese Fassung gibt es nicht mehr.", "This version no longer exists."),
    k("client_gone", Kind::Other, "Diese Programmdatei liegt nicht auf dem Server.", "This program file is not on the server."),
    k("no_lock", Kind::Other, "Ohne Sperre kein Hochladen.", "No upload without the lock. Please try again."),
    k("stale", Kind::Other, "Die Datenbank wurde inzwischen geändert.", "The database was changed in the meantime. Please reload."),
    k("upload_running", Kind::Other, "Für diese Datenbank läuft schon ein Hochladen.", "An upload for this database is already running. Please try again."),
    k("busy", Kind::Other, "Zu viele gleichzeitige Verbindungen.", "Too many connections at the same time."),
];

/// Hinter dem Anfang steht ein Grund.
const KEEPS_REASON: [&str; 2] = ["rejected", "not_accepted"];

/// Antwort mit Fehlerstatus `code`; `v` ist ihr JSON.
pub(super) fn fault(code: u16, v: &serde_json::Value) -> Fault {
    // Konto oder Anmeldung abgelehnt: ein erneuter Versuch hilft nicht, anders als bei 404, 429 oder 500
    let fatal = matches!(code, 401 | 403);
    if code == 423 {
        if v["barred"].as_bool() == Some(true) {
            return Kind::Barred.into();
        }
        if let Some(h) = v["holder"].as_str() {
            return Fault::new(Kind::Held(h.to_string()), tf("Die Datenbank wird gerade von {} gespeichert.", "The database is being saved by {} right now.", &[h]));
        }
    }
    let text = v["error"].as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let known = match v["id"].as_str() {
        Some(id) => KNOWN.iter().find(|x| x.id == id),
        None => KNOWN.iter().find(|x| text.starts_with(x.de)),
    };
    let Some(x) = known else {
        return Fault::new(if code == 404 { Kind::NotFound } else { Kind::Other }, text).fatal(fatal);
    };
    if x.en.is_empty() {
        return Fault::from(x.kind.clone()).fatal(fatal);
    }
    let why = KEEPS_REASON.contains(&x.id).then(|| text.strip_prefix(x.de).or(text.strip_prefix(x.en))).flatten();
    let text = match why {
        Some(why) => format!("{}{why}", t(x.de, x.en)),
        // auf Deutsch steht hier nur der Anfang, der Server hat vielleicht mehr dazu
        None if lang() == Lang::De && text.starts_with(x.de) => text,
        None => t(x.de, x.en).to_string(),
    };
    Fault::new(x.kind.clone(), text).fatal(fatal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Jede Kennung, die der Server schickt, kennt das Programm, mit demselben Text (danach geht es
    /// bei älteren Servern).
    #[test]
    fn knows_what_the_server_sends() {
        let src = include_str!("../../server/src/lib.rs");
        let src = &src[..src.find("mod tests {").unwrap()];
        let mut seen = 0;
        for part in src.split("err(req, ").skip(1) {
            let mut it = part.splitn(3, ", ");
            let (_, Some(id), Some(msg)) = (it.next(), it.next(), it.next()) else { panic!("{part:.60}") };
            let Some(id) = id.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { continue };
            if matches!(id, "internal" | "too_large" | "too_slow" | "same_revision") {
                continue;
            }
            let x = KNOWN.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("{id} fehlt"));
            assert!(msg.trim_start_matches("&tf(").trim_start_matches("t(").starts_with(&format!("\"{}", x.de)), "{id}: {msg:.80}");
            seen += 1;
        }
        assert!(seen >= 24, "{seen}");
    }

    #[test]
    fn by_id_and_by_text() {
        let old = |code, text: &str| fault(code, &json!({ "error": text }));
        let new = |code, id: &str, text: &str| fault(code, &json!({ "error": text, "id": id }));
        // Umformuliert: die Kennung zählt
        assert_eq!(new(401, "bad_otp", "Falscher Code."), Kind::BadOtp);
        assert_eq!(old(401, "Der OTP-Code stimmt nicht."), Kind::BadOtp);
        assert_eq!(old(401, "OTP_NOETIG").text, Fault::from(Kind::NeedOtp).text);
        assert_eq!(old(429, "Zu viele falsche OTP-Codes. Bitte bis zu 5 Minuten warten."), Kind::OtpSpent);
        assert_eq!(old(403, "Vom Server abgelehnt: nein.").kind, Kind::Rejected);
        // Eine Kennung, die dieses Programm noch nicht kennt: der Text des Servers
        let f = new(403, "brandneu", "Vom Server abgelehnt: nein.");
        assert!(f == Kind::Other && f.text == "Vom Server abgelehnt: nein." && f.fatal);
        assert_eq!(old(404, "irgendwas").kind, Kind::NotFound);
        assert!(!old(500, "kaputt").fatal && !old(429, "Zu viele falsche OTP-Codes.").fatal && old(401, "Nicht angemeldet.").fatal);
        assert_eq!(fault(423, &json!({ "barred": true })), Kind::Barred);
        assert_eq!(fault(423, &json!({ "holder": "Pat" })), Kind::Held("Pat".into()));
    }

    #[test]
    fn in_english() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_lang(Lang::En);
        let texts = [(403, "Vom Server abgelehnt: nein."), (429, "Zu viele Versuche. Bitte eine Minute warten."), (401, "Der OTP-Code stimmt nicht."), (500, "disk full")]
            .map(|(c, s)| fault(c, &json!({ "error": s })).text);
        crate::i18n::set_lang(Lang::De);
        assert_eq!(texts, ["Rejected by the server: nein.", "Too many attempts. Please wait a minute.", "The OTP code is wrong.", "disk full"]);
    }
}
