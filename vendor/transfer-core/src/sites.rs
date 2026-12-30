//! Ziel einer Verbindung.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnType {
    Ftp,
    FtpImplicit,
    FtpAuthSsl,
    FtpAuthTls,
    #[default]
    Sftp,
    /// WebDAV über HTTP bzw. HTTPS (src/dav.rs).
    WebDav,
    WebDavs,
}

impl ConnType {
    pub fn is_dav(self) -> bool {
        matches!(self, ConnType::WebDav | ConnType::WebDavs)
    }
}

#[derive(Clone, PartialEq)]
pub struct Site {
    pub kind: ConnType,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub anonymous: bool,
    pub remote_path: String,
    /// 1 normal, 0 anonym
    pub login_type: u8,
    pub key_file: String,
    /// Passphrase der Schlüsseldatei, getrennt vom Passwort (leer: Passwort wird versucht).
    pub key_pass: String,
    /// `Some(false)`: aktiver Modus, `None`: Vorgabe
    pub passive: Option<bool>,
    /// WebDAV: Pfad der Wurzel auf dem Server (endet mit `/`), etwa /remote.php/dav/files/name/.
    pub dav_root: String,
    pub dav_translate_f: bool,
    pub dav_full_destination: bool,
    pub dav_mkcol_no_slash: bool,
    pub dav_no_props: bool,
}

/// Ohne Kennwörter, damit sie nie über `{:?}` in ein Protokoll geraten.
impl std::fmt::Debug for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Site({:?}, {}:{})", self.kind, self.host, self.port)
    }
}

impl Default for Site {
    fn default() -> Self {
        Site {
            kind: ConnType::Ftp,
            host: String::new(),
            port: 21,
            user: String::new(),
            pass: String::new(),
            anonymous: false,
            remote_path: String::new(),
            login_type: 1,
            key_file: String::new(),
            key_pass: String::new(),
            passive: None,
            dav_root: "/".into(),
            dav_translate_f: true,
            dav_full_destination: true,
            dav_mkcol_no_slash: true,
            dav_no_props: false,
        }
    }
}

impl Site {
    pub fn conn_type(&self) -> ConnType {
        self.kind
    }

    pub fn set_conn_type(&mut self, t: ConnType) {
        self.kind = t;
    }

    pub fn passive(&self) -> Option<bool> {
        self.passive
    }
}
