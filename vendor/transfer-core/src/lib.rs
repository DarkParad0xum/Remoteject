//! SFTP, FTP, FTPS und WebDAV: Verbindungen, Listen und Übertragungen ohne Oberfläche.
//! Je Sitzung ein Thread ([`remote::spawn`]), Befehle über [`remote::Cmd`], Antworten über
//! [`remote::Event`]. Herkunft und Abweichungen: HERKUNFT.txt.

pub mod algos;
pub mod charset;
pub mod compare;
pub mod dav;
pub mod exists;
pub mod files;
pub mod ftp;
pub mod i18n;
pub mod net;
pub mod proxy;
pub mod remote;
pub mod sftp;
pub mod sites;
pub mod skip;
pub mod sshkeys;
