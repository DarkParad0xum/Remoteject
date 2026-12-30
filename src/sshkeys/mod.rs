//! SSH-Schlüssel: Lesen, Erzeugen, Bearbeiten und Umwandeln der Schlüssel in `.ssh`, ohne egui.
//! Die Ansicht dazu ist `tabs::ssh_keys`.

pub(crate) mod config;
pub(crate) mod config_edit;
pub(crate) mod files;
pub(crate) mod keys;
pub(crate) mod known_hosts;
pub(crate) mod openssh;
pub(crate) mod ops;
pub(crate) mod ppk;

/// Zufall des Systems für Erzeugen, Verschlüsseln und Salt. Fehlt er, bricht das Programm ab, wie
/// es jede kryptografische Bibliothek ohne Zufallsquelle täte.
pub(crate) fn rng() -> rand_core_010::UnwrapErr<getrandom_04::SysRng> {
    rand_core_010::UnwrapErr(getrandom_04::SysRng)
}
