//! Fehler mit Art. Entschieden wird nur nach `Fault::kind`, nie nach dem Text: der ist zum Lesen da
//! und steht schon in der eingestellten Sprache. Wo es nichts zu entscheiden gibt, bleibt es bei
//! `Result<_, String>`; ein `Fault` wird dort mit `?` zu seinem Text.

use crate::i18n::t;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Nur Text, niemand unterscheidet danach
    Other,

    // Anmeldung
    /// Benutzername, Kennwort oder Schlüsseldatei falsch, auch ein gemerkter Schlüssel, der nicht passt
    BadLogin,
    /// Konto mit Schlüsseldatei, aber keine angegeben
    NeedKeyfile,
    Blocked,
    Paused,
    /// Kein Code eingegeben: die Anmeldung fragt danach
    NeedOtp,
    BadOtp,
    /// Code schon benutzt oder zu viele falsche: es fehlt nur ein neuer, Kennwort und Schlüssel stimmen
    OtpSpent,
    /// Bestätigung mit dem Kennwort an einem offenen Konto gescheitert
    WrongPassword,

    // Datei
    /// Schlüssel des Kontos passt nicht zur Datei
    KeyMismatch,
    /// Beschädigt oder manipuliert
    Tampered,
    NotDb,
    /// Fehlt, gerade gesperrt oder nicht zugänglich: sagt nichts über Konto oder Inhalt
    Unavailable,

    // Server
    /// Nicht erreicht, oder unter der Adresse antwortet kein Remoteject-Server
    Offline,
    /// Zertifikat unbekannt, mit seinem Fingerabdruck. Gesendet wurde nichts.
    UnknownCert(String),
    /// Anderes Zertifikat als das gespeicherte. Gesendet wurde nichts.
    ChangedCert,
    /// Schon vorher offline: nur lesend geöffnet, es wurde nichts versucht
    ReadOnly,
    /// Inzwischen von jemand anderem geändert, gespeichert wurde nichts
    Changed,
    /// Die Prüfung des Servers hat den Upload abgelehnt
    Rejected,
    /// 404
    NotFound,
    /// Jemand anderes speichert gerade
    Held(String),
    /// Der Server sperrt für dieses Konto eine Minute lang nicht
    Barred,
}

impl Kind {
    /// Wird die Datei aus inhaltlichen Gründen abgelehnt (Konto, Schlüssel, manipuliert)? Anders als
    /// bei einer kaputten oder gerade nicht lesbaren Datei hilft dann kein erneutes Holen.
    pub fn is_refusal(&self) -> bool {
        matches!(self, Kind::BadLogin | Kind::NeedKeyfile | Kind::Blocked | Kind::Paused | Kind::KeyMismatch | Kind::Tampered)
    }

    /// Hat der Client das Zertifikat abgelehnt? Für eine Datenbank mit Cache-Kopie heißt das: der
    /// eigene Server ist nicht erreichbar, unter der Adresse meldet sich ein anderer (etwa ohne VPN der
    /// Webserver des Hosters).
    pub fn is_cert(&self) -> bool {
        matches!(self, Kind::UnknownCert(_) | Kind::ChangedCert)
    }

    /// Ist der eigene Server nicht erreichbar? Gilt nur für eine Datenbank, die schon eine Cache-Kopie
    /// hat; beim ersten Öffnen bleibt ein unbekanntes Zertifikat eine Frage.
    pub fn is_unreachable(&self) -> bool {
        *self == Kind::Offline || self.is_cert()
    }

    /// Kam sicher nichts beim Server an, oder hat er es sicher abgelehnt?
    pub fn nothing_sent(&self) -> bool {
        self.is_refusal() || matches!(self, Kind::ReadOnly | Kind::WrongPassword | Kind::Changed | Kind::Rejected)
    }

    /// Fester Text, wo die Art allein genügt.
    fn text(&self) -> &'static str {
        match self {
            Kind::BadLogin => t("Benutzername, Kennwort oder Schlüsseldatei ist falsch.", "User name, password or key file is wrong."),
            Kind::NeedKeyfile => t("Für dieses Konto ist zusätzlich die Schlüsseldatei nötig.", "This account additionally needs its key file."),
            Kind::Blocked => t("Dieses Benutzerkonto ist gesperrt. Bitte an einen Administrator wenden.", "This user account is blocked. Please contact an administrator."),
            Kind::Paused => t("Dieses Benutzerkonto ist pausiert. Bitte an einen Administrator wenden.", "This user account is paused. Please contact an administrator."),
            Kind::NeedOtp => t("Bitte den OTP-Code eingeben.", "Please enter the OTP code."),
            Kind::BadOtp => t("Der OTP-Code stimmt nicht.", "The OTP code is wrong."),
            Kind::WrongPassword => t("Das Kennwort stimmt nicht.", "The password is wrong."),
            Kind::KeyMismatch => t(
                "Der Datenbankschlüssel des Kontos passt nicht zur Datei. Bitte eine Sicherung prüfen.",
                "The database key of the account does not match the file. Please check a backup.",
            ),
            Kind::NotDb => t("Das ist keine Datenbank von Remoteject.", "This is not a database of Remoteject."),
            Kind::ReadOnly => t("Der Server ist nicht erreichbar. Die Datenbank ist nur lesend geöffnet.", "The server cannot be reached. The database is open read-only."),
            Kind::Changed => t(
                "Die Datenbank wurde zwischenzeitlich geändert. Der neue Stand ist geladen, bitte die Änderung nochmal machen.",
                "The database was changed in the meantime. The new state is loaded, please make the change again.",
            ),
            // Die Minute ist `LOCK_BAR` in server/src/lib.rs
            Kind::Barred => t(
                "Die letzte Sperre dieses Kontos ist abgelaufen, ohne freigegeben zu werden. Speichern geht in einer Minute wieder.",
                "The last lock of this account expired without being released. Saving works again in one minute.",
            ),
            // Diese Arten gibt es nur mit eigenem Text (`Fault::new`)
            Kind::Other
            | Kind::OtpSpent
            | Kind::Tampered
            | Kind::Unavailable
            | Kind::Offline
            | Kind::UnknownCert(_)
            | Kind::ChangedCert
            | Kind::Rejected
            | Kind::NotFound
            | Kind::Held(_) => t("Unbekannter Fehler.", "Unknown error."),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: Kind,
    pub text: String,
    /// Ein erneuter Versuch hilft nicht: Konto oder Zertifikat abgelehnt, Stand darf nicht übernommen
    /// werden. Sonst geht es vorüber (Netz, 500, Datei gerade nicht schreibbar).
    pub fatal: bool,
}

impl Fault {
    pub fn new(kind: Kind, text: impl Into<String>) -> Fault {
        Fault { fatal: kind.is_refusal() || kind.is_cert(), kind, text: text.into() }
    }

    pub fn fatal(mut self, on: bool) -> Fault {
        self.fatal = on;
        self
    }

    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Dieselbe Art mit anderem Text.
    pub fn with_text(self, text: impl Into<String>) -> Fault {
        Fault { text: text.into(), ..self }
    }
}

impl From<Kind> for Fault {
    fn from(kind: Kind) -> Fault {
        let text = kind.text();
        Fault::new(kind, text)
    }
}

impl From<String> for Fault {
    fn from(text: String) -> Fault {
        Fault::new(Kind::Other, text)
    }
}

impl From<&str> for Fault {
    fn from(text: &str) -> Fault {
        Fault::new(Kind::Other, text)
    }
}

impl From<Fault> for String {
    fn from(f: Fault) -> String {
        f.text
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Zum Anzeigen und Schreiben ins Logbuch wie ein Text.
impl std::ops::Deref for Fault {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
impl PartialEq<Kind> for Fault {
    fn eq(&self, k: &Kind) -> bool {
        self.kind == *k
    }
}

#[cfg(test)]
impl PartialEq<&str> for Fault {
    fn eq(&self, s: &&str) -> bool {
        self.text == *s
    }
}

#[cfg(test)]
impl PartialEq<String> for Fault {
    fn eq(&self, s: &String) -> bool {
        self.text == *s
    }
}
