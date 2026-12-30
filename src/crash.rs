//! Ordner der Absturzberichte (`frameject::crash`): je Person und PC, nicht der Datenordner (der kann im
//! Netz liegen).

pub use frameject::crash::*;

pub fn folder() -> Option<std::path::PathBuf> {
    crate::dbfile::remember::dir().map(|d| d.join(crate::edition::CRASH_FOLDER))
}
