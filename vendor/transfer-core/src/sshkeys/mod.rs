//! Hostschlüssel prüfen und merken (`known_hosts`).

pub mod config;
pub mod files;
pub mod known_hosts;
pub mod openssh;

/// Zufall für Erzeugen und Verschlüsseln
pub fn rng() -> rand::rngs::ThreadRng {
    rand::rng()
}
