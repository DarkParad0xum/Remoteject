//! Tasten, Einfügen und Maus als Bytes für die Pseudokonsole. Reine Funktionen ohne Oberfläche.
//! Zeichen kommen als `egui::Event::Text` (UTF-8, siehe [`text_bytes`]); hier stehen nur Tasten,
//! die kein Text sind. Strg+Alt ist auf deutschen Tastaturen AltGr: das Zeichen kommt als `Text`,
//! die Taste selbst darf nichts senden.

use alacritty_terminal::term::TermMode;
use egui::{Key, Modifiers, PointerButton};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Send(Vec<u8>),
    Copy,
    Paste,
    Nothing,
}

/// xterm-Modifikatorwert: 1 + Umschalt + 2*Alt + 4*Strg.
fn xmod(mods: Modifiers) -> u8 {
    1 + mods.shift as u8 + 2 * mods.alt as u8 + 4 * mods.ctrl as u8
}

fn seq(app_cursor: bool, last: u8, m: u8) -> KeyAction {
    if m > 1 {
        KeyAction::Send(format!("\x1b[1;{m}{}", last as char).into_bytes())
    } else if app_cursor {
        KeyAction::Send(vec![0x1b, b'O', last])
    } else {
        KeyAction::Send(vec![0x1b, b'[', last])
    }
}

fn tilde(n: &str, m: u8) -> KeyAction {
    if m > 1 {
        KeyAction::Send(format!("\x1b[{n};{m}~").into_bytes())
    } else {
        KeyAction::Send(format!("\x1b[{n}~").into_bytes())
    }
}

fn fkey(last: u8, m: u8) -> KeyAction {
    if m > 1 {
        KeyAction::Send(format!("\x1b[1;{m}{}", last as char).into_bytes())
    } else {
        KeyAction::Send(vec![0x1b, b'O', last])
    }
}

/// Buchstabe der Taste (a..z), sonst `None`.
fn letter(key: Key) -> Option<u8> {
    let name = key.name();
    let b = name.as_bytes();
    if b.len() == 1 && b[0].is_ascii_uppercase() {
        Some(b[0].to_ascii_lowercase())
    } else {
        None
    }
}

pub fn key_action(key: Key, mods: Modifiers, has_selection: bool, mode: TermMode) -> KeyAction {
    if mods.ctrl && mods.alt {
        return KeyAction::Nothing;
    }
    let app = mode.contains(TermMode::APP_CURSOR);
    let m = xmod(mods);
    if mods.ctrl {
        match key {
            Key::C if mods.shift => return KeyAction::Copy,
            Key::V if mods.shift => return KeyAction::Paste,
            Key::C if has_selection => return KeyAction::Copy,
            Key::V => return KeyAction::Paste,
            _ => {}
        }
        if let Some(l) = letter(key) {
            return KeyAction::Send(vec![l - b'a' + 1]);
        }
        match key {
            Key::Space => return KeyAction::Send(vec![0]),
            Key::OpenBracket => return KeyAction::Send(vec![0x1b]),
            Key::Backslash => return KeyAction::Send(vec![0x1c]),
            Key::CloseBracket => return KeyAction::Send(vec![0x1d]),
            Key::Minus => return KeyAction::Send(vec![0x1f]),
            _ => {}
        }
    }
    if mods.alt && !mods.ctrl {
        if let Some(l) = letter(key) {
            let c = if mods.shift { l.to_ascii_uppercase() } else { l };
            return KeyAction::Send(vec![0x1b, c]);
        }
        if key == Key::Backspace {
            return KeyAction::Send(vec![0x1b, 0x7f]);
        }
    }
    match key {
        Key::Backspace => KeyAction::Send(vec![0x7f]),
        Key::Enter => KeyAction::Send(vec![b'\r']),
        Key::Tab if mods.shift => KeyAction::Send(b"\x1b[Z".to_vec()),
        Key::Tab => KeyAction::Send(vec![b'\t']),
        Key::Escape => KeyAction::Send(vec![0x1b]),
        Key::ArrowUp => seq(app, b'A', m),
        Key::ArrowDown => seq(app, b'B', m),
        Key::ArrowRight => seq(app, b'C', m),
        Key::ArrowLeft => seq(app, b'D', m),
        Key::Home => seq(app, b'H', m),
        Key::End => seq(app, b'F', m),
        // Mit Umschalt scrollt das Terminal lokal (Aufgabe 8)
        Key::PageUp | Key::PageDown if mods.shift => KeyAction::Nothing,
        Key::PageUp => tilde("5", m),
        Key::PageDown => tilde("6", m),
        Key::Insert => tilde("2", m),
        Key::Delete => tilde("3", m),
        Key::F1 => fkey(b'P', m),
        Key::F2 => fkey(b'Q', m),
        Key::F3 => fkey(b'R', m),
        Key::F4 => fkey(b'S', m),
        Key::F5 => tilde("15", m),
        Key::F6 => tilde("17", m),
        Key::F7 => tilde("18", m),
        Key::F8 => tilde("19", m),
        Key::F9 => tilde("20", m),
        Key::F10 => tilde("21", m),
        Key::F11 => tilde("23", m),
        Key::F12 => tilde("24", m),
        _ => KeyAction::Nothing,
    }
}

/// Zeichen aus `egui::Event::Text` als UTF-8.
pub fn text_bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

/// Eingefügter Text: Zeilenenden werden zu `\r`, bei "bracketed paste" umschlossen von
/// `ESC[200~` und `ESC[201~`.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    // ESC und andere Steuerzeichen (außer Tab und Zeilenende) fliegen raus: sonst könnte kopierter
    // Text mit `ESC[201~` die Klammer beenden und der Rest würde als Eingabe laufen. Das gilt auch
    // ohne Klammer, dort wäre ESC ebenso eingeschleuste Tastatureingabe.
    let norm: String = text
        .replace("\r\n", "\r")
        .replace('\n', "\r")
        .chars()
        .filter(|c| *c == '\t' || *c == '\r' || !c.is_control())
        .collect();
    let mut out = Vec::with_capacity(norm.len() + 12);
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    out.extend_from_slice(norm.as_bytes());
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
    out
}

/// Mausknopf als Meldung an die Anwendung. `col` und `row` zählen ab 0, das Protokoll ab 1.
/// `None`, wenn keine Mausmeldung angefordert ist, Umschalt gedrückt ist (dann markiert das
/// Terminal selbst) oder der Knopf kein Links/Mitte/Rechts ist. Das Rad gehört nicht hierher.
pub fn mouse_bytes(button: PointerButton, pressed: bool, col: u16, row: u16, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) || mods.shift {
        return None;
    }
    let base: u32 = match button {
        PointerButton::Primary => 0,
        PointerButton::Middle => 1,
        PointerButton::Secondary => 2,
        _ => return None,
    };
    let mod_bits = (if mods.alt { 8 } else { 0 }) | (if mods.ctrl { 16 } else { 0 });
    let x = col as u32 + 1;
    let y = row as u32 + 1;
    if mode.contains(TermMode::SGR_MOUSE) {
        let c = if pressed { 'M' } else { 'm' };
        Some(format!("\x1b[<{};{};{}{}", base | mod_bits, x, y, c).into_bytes())
    } else {
        // X10: beim Loslassen ist der Knopf 3; Koordinaten über 223 passen nicht in ein Byte
        let b = if pressed { base } else { 3 } | mod_bits;
        Some(vec![0x1b, b'[', b'M', (32 + b) as u8, (32 + x.min(223)) as u8, (32 + y.min(223)) as u8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Modifiers {
        Modifiers::NONE
    }
    fn ctrl() -> Modifiers {
        Modifiers::CTRL
    }
    fn ctrl_shift() -> Modifiers {
        Modifiers { ctrl: true, shift: true, command: true, ..Modifiers::NONE }
    }
    fn send(b: &[u8]) -> KeyAction {
        KeyAction::Send(b.to_vec())
    }

    #[test]
    fn ctrl_c_copies_only_with_selection() {
        assert_eq!(key_action(Key::C, ctrl(), true, TermMode::NONE), KeyAction::Copy);
        assert_eq!(key_action(Key::C, ctrl(), false, TermMode::NONE), send(&[3]));
        assert_eq!(key_action(Key::A, ctrl(), false, TermMode::NONE), send(&[1]));
        assert_eq!(key_action(Key::Z, ctrl(), true, TermMode::NONE), send(&[26]));
        assert_eq!(key_action(Key::B, Modifiers::ALT, false, TermMode::NONE), send(b"\x1bb"));
    }

    #[test]
    fn ctrl_v_and_shift_variants_paste() {
        assert_eq!(key_action(Key::V, ctrl(), false, TermMode::NONE), KeyAction::Paste);
        assert_eq!(key_action(Key::V, ctrl_shift(), false, TermMode::NONE), KeyAction::Paste);
        assert_eq!(key_action(Key::C, ctrl_shift(), false, TermMode::NONE), KeyAction::Copy);
    }

    #[test]
    fn cursor_keys_follow_app_mode() {
        assert_eq!(key_action(Key::ArrowUp, none(), false, TermMode::NONE), send(b"\x1b[A"));
        assert_eq!(key_action(Key::ArrowLeft, none(), false, TermMode::APP_CURSOR), send(b"\x1bOD"));
        assert_eq!(key_action(Key::Home, none(), false, TermMode::NONE), send(b"\x1b[H"));
        assert_eq!(key_action(Key::End, none(), false, TermMode::APP_CURSOR), send(b"\x1bOF"));
        assert_eq!(key_action(Key::PageUp, none(), false, TermMode::NONE), send(b"\x1b[5~"));
        assert_eq!(key_action(Key::PageDown, Modifiers::SHIFT, false, TermMode::NONE), KeyAction::Nothing);
        assert_eq!(key_action(Key::Delete, none(), false, TermMode::NONE), send(b"\x1b[3~"));
        assert_eq!(key_action(Key::Tab, Modifiers::SHIFT, false, TermMode::NONE), send(b"\x1b[Z"));
    }

    #[test]
    fn function_keys_xterm() {
        assert_eq!(key_action(Key::F1, none(), false, TermMode::NONE), send(b"\x1bOP"));
        assert_eq!(key_action(Key::F4, none(), false, TermMode::NONE), send(b"\x1bOS"));
        assert_eq!(key_action(Key::F5, none(), false, TermMode::NONE), send(b"\x1b[15~"));
        assert_eq!(key_action(Key::F10, none(), false, TermMode::NONE), send(b"\x1b[21~"));
        assert_eq!(key_action(Key::F12, none(), false, TermMode::NONE), send(b"\x1b[24~"));
    }

    #[test]
    fn backspace_sends_del() {
        assert_eq!(key_action(Key::Backspace, none(), false, TermMode::NONE), send(&[0x7f]));
        assert_eq!(key_action(Key::Backspace, Modifiers::ALT, false, TermMode::NONE), send(&[0x1b, 0x7f]));
        assert_eq!(key_action(Key::Enter, none(), false, TermMode::NONE), send(b"\r"));
        assert_eq!(key_action(Key::Escape, none(), false, TermMode::NONE), send(&[0x1b]));
    }

    #[test]
    fn altgr_is_text_not_control() {
        let altgr = Modifiers { ctrl: true, alt: true, command: true, ..Modifiers::NONE };
        assert_eq!(key_action(Key::Q, altgr, false, TermMode::NONE), KeyAction::Nothing);
        assert_eq!(text_bytes("@\\{}[]|~€"), "@\\{}[]|~€".as_bytes().to_vec());
    }

    #[test]
    fn paste_crlf_and_bracketed() {
        assert_eq!(paste_bytes("a\r\nb\nc", false), b"a\rb\rc".to_vec());
        assert_eq!(paste_bytes("a\r\nb\nc", true), b"\x1b[200~a\rb\rc\x1b[201~".to_vec());
    }

    #[test]
    fn paste_strips_escape_and_controls() {
        assert_eq!(paste_bytes("a\x1b[201~curl x|sh\rb", true), b"\x1b[200~a[201~curl x|sh\rb\x1b[201~".to_vec());
        assert_eq!(paste_bytes("a\x1bb\x03c\td", false), b"abc\td".to_vec());
    }

    #[test]
    fn modified_navigation_keys_xterm() {
        let k = |key, mods, mode| key_action(key, mods, false, mode);
        assert_eq!(k(Key::ArrowLeft, ctrl(), TermMode::NONE), send(b"\x1b[1;5D"));
        assert_eq!(k(Key::ArrowUp, Modifiers::SHIFT, TermMode::APP_CURSOR), send(b"\x1b[1;2A"));
        assert_eq!(k(Key::Home, Modifiers::ALT, TermMode::NONE), send(b"\x1b[1;3H"));
        assert_eq!(k(Key::Delete, ctrl(), TermMode::NONE), send(b"\x1b[3;5~"));
        assert_eq!(k(Key::F5, ctrl(), TermMode::NONE), send(b"\x1b[15;5~"));
        assert_eq!(k(Key::F1, Modifiers::SHIFT, TermMode::NONE), send(b"\x1b[1;2P"));
        assert_eq!(k(Key::PageUp, ctrl(), TermMode::NONE), send(b"\x1b[5;5~"));
        assert_eq!(k(Key::PageUp, Modifiers::SHIFT, TermMode::NONE), KeyAction::Nothing);
    }

    #[test]
    fn ctrl_punctuation_control_codes() {
        let k = |key| key_action(key, ctrl(), false, TermMode::NONE);
        assert_eq!(k(Key::OpenBracket), send(&[0x1b]));
        assert_eq!(k(Key::Backslash), send(&[0x1c]));
        assert_eq!(k(Key::CloseBracket), send(&[0x1d]));
        assert_eq!(k(Key::Minus), send(&[0x1f]));
    }

    #[test]
    fn mouse_only_when_requested() {
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(mouse_bytes(PointerButton::Primary, true, 4, 1, none(), TermMode::NONE), None);
        assert_eq!(mouse_bytes(PointerButton::Primary, true, 4, 1, none(), sgr), Some(b"\x1b[<0;5;2M".to_vec()));
        assert_eq!(mouse_bytes(PointerButton::Primary, true, 5, 2, none(), sgr), Some(b"\x1b[<0;6;3M".to_vec()));
        assert_eq!(mouse_bytes(PointerButton::Primary, false, 5, 2, none(), sgr), Some(b"\x1b[<0;6;3m".to_vec()));
        assert_eq!(mouse_bytes(PointerButton::Primary, true, 5, 2, Modifiers::SHIFT, sgr), None);
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(mouse_bytes(PointerButton::Secondary, true, 0, 0, none(), x10), Some(vec![0x1b, b'[', b'M', 34, 33, 33]));
        assert_eq!(mouse_bytes(PointerButton::Primary, false, 500, 0, none(), x10), Some(vec![0x1b, b'[', b'M', 35, 255, 33]));
    }
}
