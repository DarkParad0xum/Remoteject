//! Start von PuTTY und VNC:
//! PuTTY bekommt ein temporäres Profil `rdp_<guid>` unter HKCU\Software\SimonTatham\PuTTY\Sessions,
//! VNC eine Optionsdatei `<guid>.vnc`.

use crate::model::*;

pub const PUTTY_SESSIONS: &str = "Software\\SimonTatham\\PuTTY\\Sessions";

/// Gespeicherte PuTTY-Profile (für die Profil-Auswahl), URL-dekodiert.
pub fn putty_profiles() -> Vec<String> {
    let mut out = crate::winutil::reg_subkeys(PUTTY_SESSIONS);
    out.retain(|s| !s.starts_with("rdp_"));
    out.iter().map(|s| url_decode(s)).collect()
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Protokolldatei mit eingesetztem Host und Namen.
pub fn log_file(p: &PuttySettings, spec_name: &str, host: &str) -> String {
    p.log_file.replace("%hostname%", host).replace("%target%", host).replace("%name%", spec_name)
}

/// Schreibt das temporäre Profil und gibt dessen Namen zurück.
pub fn create_putty_profile(p: &PuttySettings, spec_name: &str, host: &str, key_file: &str) -> Option<String> {
    let name = format!("rdp_{}", uuid::Uuid::new_v4());
    let key = format!("{PUTTY_SESSIONS}\\{name}");
    use crate::winutil::{reg_write_dword as dw, reg_write_string as sz};
    let log_file = log_file(p, spec_name, host);
    let ok = sz(&key, "HostName", host);
    if !ok {
        return None;
    }
    dw(&key, "LogType", p.log_mode as u32);
    // Anhängen 0, Überschreiben 1, Nachfragen -1 (PuTTY LGXF_APN/LGXF_OVR/LGXF_ASK)
    dw(&key, "LogFileClash", match p.log_exists { 0 => 0, 1 => 1, _ => u32::MAX });
    sz(&key, "LogFileName", &log_file);
    dw(&key, "SSHLogOmitPasswords", p.log_omit_password as u32);
    dw(&key, "SSHLogOmitData", p.log_omit_data as u32);
    dw(&key, "LogFlush", p.log_flush as u32);
    sz(&key, "Protocol", p.proto.reg());
    dw(&key, "PortNumber", p.port as u32);
    dw(&key, "SshProt", p.ssh_version as u32);
    dw(&key, "Compression", p.compression as u32);
    sz(&key, "Font", &p.font);
    dw(&key, "FontIsBold", p.font_bold as u32);
    dw(&key, "FontHeight", p.font_size as u32);
    dw(&key, "FontCharSet", 0);
    dw(&key, "FontQuality", p.font_quality as u32);
    dw(&key, "FontVTMode", 4);
    dw(&key, "HideMousePtr", p.hide_mouse as u32);
    dw(&key, "BlinkCur", p.cursor_blink as u32);
    dw(&key, "CurType", p.cursor_type as u32);
    dw(&key, "AutoWrapMode", p.auto_wrap as u32);
    dw(&key, "DECOriginMode", p.dec_origin as u32);
    dw(&key, "CRImpliesLF", p.cr_implies_lf as u32);
    dw(&key, "LFImpliesCR", p.lf_implies_cr as u32);
    dw(&key, "BCE", p.bce as u32);
    dw(&key, "BlinkText", p.blink_text as u32);
    sz(&key, "Answerback", &p.answerback);
    dw(&key, "LocalEcho", p.local_echo as u32);
    dw(&key, "LocalEdit", p.local_edit as u32);
    sz(&key, "Printer", &p.printer);
    dw(&key, "BackspaceIsDelete", p.backspace as u32);
    dw(&key, "RXVTHomeEnd", p.home_end as u32);
    // Werte in der Datenbank: ESCn 0, Linux 1, Xterm R6 2, VT400 4, VT100+ 5, SCO 6; PuTTY erwartet 0..5
    let fk = match p.function_keys { 4 => 3, 5 => 4, 6 => 5, v => v as u32 };
    dw(&key, "LinuxFunctionKeys", fk);
    dw(&key, "ApplicationCursorKeys", p.app_cursor_keys as u32);
    if p.keypad == 2 {
        dw(&key, "ApplicationKeypad", 0);
        dw(&key, "NetHackKeypad", 1);
    } else {
        dw(&key, "ApplicationKeypad", p.keypad as u32);
        dw(&key, "NetHackKeypad", 0);
    }
    dw(&key, "ComposeKey", p.altgr_compose as u32);
    dw(&key, "CtrlAltKeys", p.ctrl_alt_differs as u32);
    dw(&key, "ANSIColour", p.ansi_colours as u32);
    dw(&key, "Xterm256Colour", p.xterm256 as u32);
    dw(&key, "BoldAsColour", p.bold_colour as u32);
    dw(&key, "TryPalette", p.logical_palette as u32);
    dw(&key, "UseSystemColours", p.system_colours as u32);
    for (i, c) in p.colours.iter().enumerate().take(22) {
        sz(&key, &format!("Colour{i}"), &format!("{},{},{}", c[0], c[1], c[2]));
    }
    dw(&key, "X11Forward", p.x11_forward as u32);
    dw(&key, "AgentFwd", p.agent_forward as u32);
    dw(&key, "PingInterval", p.keepalive);
    if !p.local_forwards.trim().is_empty() {
        let fw: Vec<String> = p.local_forwards.split([';', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(putty_forward).collect();
        sz(&key, "PortForwardings", &fw.join(","));
    }
    if !key_file.is_empty() {
        sz(&key, "PublicKeyFile", key_file);
    }
    Some(name)
}

/// Lokale Weiterleitung `[Adresse:]Port:Ziel:Port` (wie `ssh -L`) für das PuTTY-Profil:
/// "8080:ziel:80" wird "L8080=ziel:80". IPv6 steht in Klammern.
fn putty_forward(f: &str) -> String {
    let mut depth = 0i32;
    let parts: Vec<&str> = f
        .split(|c: char| {
            depth += (c == '[') as i32 - (c == ']') as i32;
            c == ':' && depth <= 0
        })
        .collect();
    match parts[..] {
        // `*` und leer heißen bei ssh "alle Adressen", PuTTY kennt nur die Adresse
        [bind, lp, host, port] => format!("L{}:{lp}={host}:{port}", if matches!(bind, "" | "*") { "0.0.0.0" } else { bind }),
        [lp, _, ..] => format!("L{lp}={}", &f[lp.len() + 1..]),
        _ => f.to_string(),
    }
}

pub fn remove_putty_profile(name: &str) {
    if name.starts_with("rdp_") {
        crate::winutil::reg_delete_tree(&format!("{PUTTY_SESSIONS}\\{name}"));
    }
}

/// Endung der Temp-Datei (ohne Punkt). Sie kommt aus der Datenbank: nur eine schlichte, mit einem
/// Pfad darin landete der Schlüssel sonst woanders.
fn key_ext(ext: &str) -> &str {
    let e = ext.trim_start_matches('.');
    if !e.is_empty() && e.len() <= 10 && e.bytes().all(|b| b.is_ascii_alphanumeric()) {
        e
    } else {
        "ppk"
    }
}

/// Nur für den eigenen Benutzer lesbar; Reste nach einem Absturz räumt `term::key::sweep_once` weg.
#[cfg(windows)]
fn write_key(bytes: &[u8], ext: &str) -> Option<std::path::PathBuf> {
    crate::term::key::private_temp(bytes, ext).ok()
}

#[cfg(not(windows))]
fn write_key(bytes: &[u8], ext: &str) -> Option<std::path::PathBuf> {
    let p = crate::winutil::temp_dir().join(format!("{}.{ext}", uuid::Uuid::new_v4()));
    std::fs::write(&p, bytes).ok().map(|_| p)
}

/// SSH-Schlüssel aus der Datenbank in eine Temp-Datei schreiben.
pub fn ssh_key_path(extra: &CredentialExtra) -> (String, Option<std::path::PathBuf>) {
    if extra.ssh_key_embedded && !extra.ssh_key_data.is_empty() {
        if let Some(bytes) = crate::app::base64_decode(&extra.ssh_key_data) {
            if let Some(p) = write_key(&bytes, key_ext(&extra.ssh_key_ext)) {
                return (p.display().to_string(), Some(p));
            }
        }
        return (String::new(), None);
    }
    (extra.ssh_key.clone(), None)
}

/// Kennwort im Format der VNC-Viewer für `.vnc`-Dateien: die ersten 8 Byte, mit Nullen aufgefüllt,
/// DES-verschlüsselt mit dem festen VNC-Schlüssel, als 16 Hex-Zeichen (UltraVNC vncEncryptPasswd,
/// TightVNC VncPassCrypt). Das ist kein Schutz, nur das Format, das die Viewer erwarten.
pub fn vnc_password_hex(password: &str) -> String {
    // Fester Schlüssel der VNC-Viewer {23, 82, 107, 6, 35, 78, 88, 7}; d3des liest die Bits jedes
    // Bytes andersherum, im Standard-DES ist es daher e84ad660c4721ae0
    const KEY: [u8; 8] = [0xe8, 0x4a, 0xd6, 0x60, 0xc4, 0x72, 0x1a, 0xe0];
    let mut block = [0u8; 8];
    for (d, s) in block.iter_mut().zip(password.as_bytes()) {
        *d = *s;
    }
    des_encrypt(KEY, block).iter().map(|b| format!("{b:02x}")).collect()
}

/// Ein Block DES (FIPS 46), nur für das VNC-Kennwortformat.
pub(crate) fn des_encrypt(key: [u8; 8], block: [u8; 8]) -> [u8; 8] {
    const IP: [u8; 64] = [
        58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61,
        53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
    ];
    const FP: [u8; 64] = [
        40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27, 34,
        2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
    ];
    const E: [u8; 48] = [
        32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
    ];
    const P: [u8; 32] = [16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25];
    const PC1: [u8; 56] = [
        57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29,
        21, 13, 5, 28, 20, 12, 4,
    ];
    const PC2: [u8; 48] = [
        14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
    ];
    const SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
    const S: [[u8; 64]; 8] = [
        [
            14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5,
            11, 3, 14, 10, 0, 6, 13,
        ],
        [
            15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2,
            11, 6, 7, 12, 0, 5, 14, 9,
        ],
        [
            10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7,
            4, 15, 14, 3, 11, 5, 2, 12,
        ],
        [
            7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8,
            9, 4, 5, 11, 12, 7, 2, 14,
        ],
        [
            2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13,
            6, 15, 0, 9, 10, 4, 5, 3,
        ],
        [
            12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10,
            11, 14, 1, 7, 6, 0, 8, 13,
        ],
        [
            4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7,
            9, 5, 0, 15, 14, 2, 3, 12,
        ],
        [
            13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13,
            15, 12, 9, 0, 3, 5, 6, 11,
        ],
    ];
    // Bit `pos` (1 = höchstes) aus einem Wert mit `width` Bits nach der Tabelle umsortieren
    fn permute(input: u64, width: u32, table: &[u8]) -> u64 {
        table.iter().fold(0u64, |acc, &pos| (acc << 1) | ((input >> (width - pos as u32)) & 1))
    }
    let k = permute(u64::from_be_bytes(key), 64, &PC1);
    let (mut c, mut d) = ((k >> 28) & 0x0fff_ffff, k & 0x0fff_ffff);
    let mut subkeys = [0u64; 16];
    for (i, sk) in subkeys.iter_mut().enumerate() {
        let n = SHIFTS[i];
        c = ((c << n) | (c >> (28 - n))) & 0x0fff_ffff;
        d = ((d << n) | (d >> (28 - n))) & 0x0fff_ffff;
        *sk = permute((c << 28) | d, 56, &PC2);
    }
    let x = permute(u64::from_be_bytes(block), 64, &IP);
    let (mut l, mut r) = (x >> 32, x & 0xffff_ffff);
    for sk in subkeys {
        let e = permute(r, 32, &E) ^ sk;
        let mut f = 0u64;
        for (i, sbox) in S.iter().enumerate() {
            let six = (e >> (42 - 6 * i)) & 0x3f;
            let row = ((six & 0x20) >> 4) | (six & 1);
            let col = (six >> 1) & 0x0f;
            f = (f << 4) | sbox[(row * 16 + col) as usize] as u64;
        }
        let next = l ^ permute(f, 32, &P);
        l = r;
        r = next;
    }
    permute((r << 32) | l, 64, &FP).to_be_bytes()
}

/// Optionsdatei für TightVNC/UltraVNC (CRLF).
/// `password_hex`: Kennwort im VNC-Format (`vnc_password_hex`) unter `[connection]`, so lesen es
/// UltraVNC (`-config`) und TightVNC (`-optionsfile`); nur für Leser, sonst `None` wie bisher.
pub fn vnc_options_file(v: &VncSettings, host: &str, password_hex: Option<&str>) -> String {
    let mut l: Vec<String> = vec!["[connection]".into(), format!("host={host}")];
    match password_hex {
        // UltraVNC liest die Datei nur mit einem Port ungleich 0 (ClientConnection::LoadConnection)
        Some(pw) => {
            l.push(format!("port={}", if v.port == 0 { 5900 } else { v.port }));
            l.push(format!("password={pw}"));
        }
        None => l.push(format!("port={}", v.port)),
    }
    l.push("[options]".into());
    let b = |x: bool| if x { "1" } else { "0" };
    match v.app {
        VncApp::TightVnc => {
            if v.tight_encoding == 0 {
                l.push("use_encoding_1=1".into());
            } else {
                l.push("use_encoding_1=0".into());
                l.push(format!("preferred_encoding={}", v.tight_encoding));
            }
            l.push(format!("viewonly={}", b(v.view_only)));
            l.push(format!("8bit={}", b(v.colors256)));
        }
        VncApp::UltraVnc => {
            l.push(format!("viewonly={}", b(v.view_only)));
            l.push(format!("8bit={}", v.ultra_colors));
        }
    }
    l.push(format!("shared={}", b(v.shared)));
    l.push(format!("disableclipboard={}", b(v.disable_clipboard)));
    l.push(format!("swapmouse={}", b(v.swap_mouse)));
    if v.app == VncApp::TightVnc {
        l.push(format!("localcursor={}", v.cursor_type));
        l.push(format!("local_cursor_shape={}", v.cursor_type));
    }
    let (shape, noremote) = match v.cursor_tracking {
        1 => (0, 1),
        2 => (1, 1),
        _ => (0, 0),
    };
    l.push(format!("cursorshape={shape}"));
    l.push(format!("noremotecursor={noremote}"));
    l.push(format!("quality={}", if v.custom_quality { v.quality as i32 } else { -1 }));
    l.push(format!("compresslevel={}", if v.custom_compression { v.compression as i32 } else { -1 }));
    if v.app == VncApp::UltraVnc {
        l.push(format!("directx={}", b(v.ultra_directx)));
        l.push(format!("showtoolbar={}", b(v.ultra_toolbar)));
        l.push(format!("AutoScaling={}", b(v.auto_scaling)));
    }
    l.push("fullscreen=0".into());
    l.push("fitwindow=1".into());
    l.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DES wie im Standard (FIPS 46, Beispiel mit Schlüssel 133457799BBCDFF1) und das VNC-Format,
    /// gegengeprüft mit .NET (System.Security.Cryptography.DES, Schlüssel e84ad660c4721ae0).
    #[test]
    fn vnc_password_matches_des() {
        let c = des_encrypt([0x13, 0x34, 0x57, 0x79, 0x9b, 0xbc, 0xdf, 0xf1], [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        assert_eq!(c, [0x85, 0xe8, 0x13, 0x54, 0x0f, 0x0a, 0xb4, 0x05]);
        for (pw, hex) in [("password", "dbd83cfd727a1458"), ("geheim-123", "fc0d16ad7bbd8ec0"), ("demodemo", "e01df31b18bfd593"), ("a", "d8d1e367e1d17646"), ("12345678", "f0e43164f6c2e373")] {
            assert_eq!(vnc_password_hex(pw), hex, "{pw}");
        }
    }

    #[test]
    fn local_forwards_for_putty() {
        for (ssh, putty) in [
            ("8080:ziel:80", "L8080=ziel:80"),
            ("127.0.0.1:8080:ziel:80", "L127.0.0.1:8080=ziel:80"),
            ("[::1]:8080:[2001:db8::5]:80", "L[::1]:8080=[2001:db8::5]:80"),
            ("8080:[2001:db8::5]:80", "L8080=[2001:db8::5]:80"),
            ("*:8080:ziel:80", "L0.0.0.0:8080=ziel:80"),
        ] {
            assert_eq!(putty_forward(ssh), putty);
        }
    }

    /// Ein `%` vor einem Umlaut im Profilnamen (Registry) darf nicht abstürzen.
    #[test]
    fn url_decode_survives_umlauts() {
        for (a, b) in [("a%20b", "a b"), ("%ä", "%ä"), ("%1ä", "%1ä"), ("%", "%"), ("%2", "%2"), ("x%41", "xA")] {
            assert_eq!(url_decode(a), b, "{a}");
        }
    }

    /// Die Endung kommt aus der Datenbank: kein Pfad, die Datei liegt im Temp-Ordner und nur der
    /// eigene Benutzer liest sie.
    #[cfg(windows)]
    #[test]
    fn key_file_stays_in_temp() {
        // Der Temp-Ordner hängt am Datenordner, den andere Tests umstellen
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!([".ppk", "pem", "", "/../../x.exe", ".a\\b", ".ä"].map(key_ext), ["ppk", "pem", "ppk", "ppk", "ppk", "ppk"]);
        let p = write_key(b"geheim", key_ext("/../../x")).unwrap();
        assert_eq!(p.parent().unwrap(), crate::winutil::temp_dir());
        assert_eq!(p.extension().unwrap(), "ppk");
        assert_eq!(std::fs::read(&p).unwrap(), b"geheim");
        use crate::sshkeys::files::KeyFs;
        assert_eq!(crate::sshkeys::files::WinFs.others_can_read(&p), Some(false));
        std::fs::remove_file(&p).unwrap();
    }
}
