//! "OTP anzeigen" (Kontextmenü einer Verbindung, Werkzeugleiste): Karte im Infobereich unter dem
//! Baum (`infopanel`) mit dem aktuellen Code aus den wirksamen Zugangsdaten der Verbindung, der
//! Restzeit und einem Knopf zum Kopieren. Für den Fall, dass die Anmeldeseite den eingetragenen
//! Code nicht nimmt und man ihn von Hand braucht; die Sitzung daneben bleibt sichtbar.

use crate::app::App;
use crate::i18n::t;

/// TOTP-Geheimnis der wirksamen Zugangsdaten einer Verbindung, falls es ein gültiges gibt.
pub fn secret_of(app: &App, conn_id: &str) -> Option<String> {
    let c = app.conn(conn_id)?;
    let cred = app.effective_credential(c)?;
    let s = cred.extra.otp_secret.trim().to_string();
    crate::otp::Totp::parse(&s).ok().map(|_| s)
}

/// Code mit Leerzeichen in der Mitte, wie Authenticator-Apps ihn zeigen ("123 456").
pub fn grouped(code: &str) -> String {
    let n = code.chars().count();
    if n < 6 {
        return code.to_string();
    }
    let half = n / 2;
    let (a, b): (String, String) = (code.chars().take(half).collect(), code.chars().skip(half).collect());
    format!("{a} {b}")
}

/// Foto (REMOTEJECT_DIALOG=otp): legt in der Demo eine Webseite mit OTP-Geheimnis an und zeigt ihre Karte.
pub fn demo(app: &mut App) {
    use crate::model::{Connection, Credential, Protocol, ROOT_FOLDER};
    let mut cr = Credential::new(Protocol::Web, false);
    cr.extra.otp_secret = "JBSWY3DPEHPK3PXP".into();
    let mut c = Connection::new(ROOT_FOLDER, Protocol::Web);
    c.name = "Portal".into();
    c.target = "https://portal.example.invalid".into();
    c.credential = Some(cr.id.clone());
    let id = c.id.clone();
    app.save_cred(cr);
    app.save_conn(c);
    open(app, &id);
}

/// Karte im Infobereich unter dem Baum öffnen (je Verbindung höchstens eine); ohne OTP eine Meldung.
pub fn open(app: &mut App, conn_id: &str) {
    if secret_of(app, conn_id).is_none() {
        app.error(t("OTP anzeigen", "Show OTP"), t("Für diese Verbindung ist kein OTP-Geheimnis hinterlegt.", "No OTP secret is stored for this connection."));
        return;
    }
    let name = app.conn(conn_id).map(|c| c.name.clone()).unwrap_or_default();
    crate::infopanel::show(app, crate::infopanel::InfoCard::Otp { conn_id: conn_id.to_string(), name, copied: None });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_grouped() {
        assert_eq!(grouped("123456"), "123 456");
        assert_eq!(grouped("12345678"), "1234 5678");
        assert_eq!(grouped("1234567"), "123 4567");
    }
}
