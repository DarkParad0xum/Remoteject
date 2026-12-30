//! Externe Anwendungen (Optionen > Externe Anwendungen): Start mit Platzhaltern,
//! optional als Administrator, Warten auf Ende mit Höchstzeit.

use crate::model::ExtApp;
use crate::session::{expand_args, expand_placeholders, LaunchSpec};

/// Braucht die Anwendung das Kennwort (`%password%` in Programm, Parametern oder Ordner)?
pub fn uses_password(a: &ExtApp) -> bool {
    uses_password_in(&a.path, &a.args, &a.working_dir)
}

/// Wie `uses_password`, für Programm, Parameter und Arbeitsordner einzeln (auch Verbindungen der
/// Art Externe Anwendung).
pub fn uses_password_in(program: &str, params: &str, workdir: &str) -> bool {
    [program, params, workdir].iter().any(|s| s.contains("%password%"))
}

/// Meldung, wenn Leser eine Anwendung mit `%password%` starten wollen (Leser-Sperre).
pub fn refused_text(app_name: &str) -> String {
    crate::i18n::tf(
        "\"{}\" braucht das Kennwort (%password%) und startet deshalb für Leser nicht.",
        "\"{}\" needs the password (%password%) and therefore does not start for readers.",
        &[app_name],
    )
}

/// Startet eine externe Anwendung. `blocking_wait`: bei "Warten auf beenden" bis zur
/// Höchstzeit warten (vor dem Verbinden), sonst nur starten.
/// Leser (`spec.may_reveal` aus) starten keine Anwendung mit `%password%`.
pub fn run(a: &ExtApp, spec: &LaunchSpec, blocking_wait: bool) -> Result<u32, String> {
    if !spec.may_reveal && uses_password(a) {
        return Err(refused_text(&a.name));
    }
    let exe = expand_placeholders(&a.path, spec);
    let args = expand_args(&exe, &a.args, spec)?;
    let dir = expand_placeholders(&a.working_dir, spec);
    let pid = crate::winutil::shell_execute(&exe, &args, &dir, a.run_as_admin, true)?;
    if a.wait_for_exit && blocking_wait && pid != 0 {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(a.max_exit_wait.max(0) as u64);
        while crate::winutil::process_alive(pid) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    Ok(pid)
}

/// Einstellungen für eine "integrierte" externe Anwendung als Tab.
pub fn as_settings(a: &ExtApp) -> crate::model::ExtAppSettings {
    crate::model::ExtAppSettings {
        program: a.path.clone(),
        workdir: a.working_dir.clone(),
        params: a.args.clone(),
        integrate: a.integrate,
        min_wait: a.min_wait.max(0) as u32,
        max_wait: a.max_wait.max(1) as u32,
    }
}

/// Platzhalter, die in Parametern erlaubt sind (für Hilfe/Einfügen-Menüs).
pub const PLACEHOLDERS: [&str; 10] = ["%hostname%", "%name%", "%username%", "%password%", "%domain%", "%port%", "%mac%", "%description%", "%id%", "%target%"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    /// Leser starten keine Anwendung, die das Kennwort bekäme (`%password%`), auch nicht vor oder
    /// nach dem Verbinden; die Meldung nennt die Anwendung, nicht das Kennwort.
    #[test]
    fn reader_ext_app_with_password_is_refused() {
        let spec = LaunchSpec {
            conn_id: "c1".into(),
            name: "Server".into(),
            host: "srv1".into(),
            protocol: Protocol::Rdp,
            settings: ProtoSettings::default_for(Protocol::Rdp),
            username: "root".into(),
            password: "geheim-123".into(),
            domain: String::new(),
            cred_extra: CredentialExtra::default(),
            tab_size: (0, 0),
            rdp_cfg: RdpConfig::default(),
            vnc_cfg: VncConfig::default(),
            putty_cfg: PuttyConfig::default(),
            hyperv_vm: None,
            mac: String::new(),
            description: String::new(),
            extra: Vec::new(),
            conn_extra: Vec::new(),
            has_cred: true,
            may_reveal: false,
            start_dir: String::new(),
        };
        for (path, args, dir) in [("tool.exe", "-p %password%", ""), ("%password%.exe", "", ""), ("tool.exe", "", "C:\\%password%")] {
            let a = ExtApp { name: "Werkzeug".into(), path: path.into(), args: args.into(), working_dir: dir.into(), ..Default::default() };
            assert!(uses_password(&a), "{path} {args} {dir}");
            let e = run(&a, &spec, true).expect_err("Leser: nicht gestartet");
            assert!(e.contains("Werkzeug") && !e.contains("geheim"), "{e}");
        }
        let a = ExtApp { name: "Ping".into(), path: "ping.exe".into(), args: "%hostname% -u %username%".into(), ..Default::default() };
        assert!(!uses_password(&a));
    }
}
