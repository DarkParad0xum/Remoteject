//! Dateien des eingebauten VNC-Viewers, alle in der exe: die eigene Seite (`assets/vnc`) und der
//! unveränderte noVNC-Kern (`vendor/novnc`, Herkunft und Lizenz dort in HERKUNFT.txt).

macro_rules! novnc {
    ($($file:literal,)*) => {
        &[$((concat!("novnc/", $file), include_bytes!(concat!("../../vendor/novnc/", $file)) as &[u8]),)*]
    };
}

/// Eigene Seite; "" ist die Seite selbst.
const PAGE: &[(&str, &[u8])] = &[
    ("", include_bytes!("../../assets/vnc/vnc.html")),
    ("vnc.css", include_bytes!("../../assets/vnc/vnc.css")),
    ("vnc.js", include_bytes!("../../assets/vnc/vnc.js")),
    ("log.js", include_bytes!("../../assets/vnc/log.js")),
];

const NOVNC: &[(&str, &[u8])] = novnc![
    "core/base64.js",
    "core/crypto/aes.js",
    "core/crypto/bigint.js",
    "core/crypto/crypto.js",
    "core/crypto/des.js",
    "core/crypto/dh.js",
    "core/crypto/md5.js",
    "core/crypto/rsa.js",
    "core/decoders/copyrect.js",
    "core/decoders/h264.js",
    "core/decoders/hextile.js",
    "core/decoders/jpeg.js",
    "core/decoders/raw.js",
    "core/decoders/rre.js",
    "core/decoders/tight.js",
    "core/decoders/tightpng.js",
    "core/decoders/zlib.js",
    "core/decoders/zrle.js",
    "core/deflator.js",
    "core/display.js",
    "core/encodings.js",
    "core/inflator.js",
    "core/input/domkeytable.js",
    "core/input/fixedkeys.js",
    "core/input/gesturehandler.js",
    "core/input/keyboard.js",
    "core/input/keysym.js",
    "core/input/keysymdef.js",
    "core/input/util.js",
    "core/input/vkeys.js",
    "core/input/xtscancodes.js",
    "core/ra2.js",
    "core/rfb.js",
    "core/util/browser.js",
    "core/util/cursor.js",
    "core/util/element.js",
    "core/util/events.js",
    "core/util/eventtarget.js",
    "core/util/int.js",
    "core/util/logging.js",
    "core/util/strings.js",
    "core/websock.js",
    "vendor/pako/lib/utils/common.js",
    "vendor/pako/lib/zlib/adler32.js",
    "vendor/pako/lib/zlib/constants.js",
    "vendor/pako/lib/zlib/crc32.js",
    "vendor/pako/lib/zlib/deflate.js",
    "vendor/pako/lib/zlib/gzheader.js",
    "vendor/pako/lib/zlib/inffast.js",
    "vendor/pako/lib/zlib/inflate.js",
    "vendor/pako/lib/zlib/inftrees.js",
    "vendor/pako/lib/zlib/messages.js",
    "vendor/pako/lib/zlib/trees.js",
    "vendor/pako/lib/zlib/zstream.js",
];

/// Inhalt und Content-Type zu einem Pfad hinter dem Token.
pub fn find(path: &str) -> Option<(&'static [u8], &'static str)> {
    let (_, body) = PAGE.iter().chain(NOVNC).find(|(p, _)| *p == path)?;
    let mime = match path.rsplit_once('.').map(|(_, e)| e) {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        _ => "text/html; charset=utf-8",
    };
    Some((body, mime))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Jeder statische Import führt zu einer eingebetteten Datei: sonst bliebe die Seite still leer.
    #[test]
    fn every_import_is_embedded() {
        let mut seen = 0;
        for (path, body) in PAGE.iter().chain(NOVNC).filter(|(p, _)| p.ends_with(".js")) {
            let dir: Vec<&str> = path.split('/').collect();
            let dir = &dir[..dir.len() - 1];
            for line in std::str::from_utf8(body).expect("UTF-8").lines() {
                let l = line.trim_start();
                if !(l.starts_with("import ") || l.starts_with("export ") || l.starts_with("} from")) {
                    continue;
                }
                let Some(target) = l.split(['"', '\'']).nth(1).filter(|t| t.starts_with('.')) else { continue };
                let mut full: Vec<&str> = dir.to_vec();
                for part in target.split('/') {
                    match part {
                        "." => {}
                        ".." => {
                            full.pop().expect("nicht über die Wurzel hinaus");
                        }
                        p => full.push(p),
                    }
                }
                let full = full.join("/");
                assert!(find(&full).is_some(), "{path} braucht {full}");
                seen += 1;
            }
        }
        assert!(seen > 50, "nur {seen} Importe gefunden");
    }

    #[test]
    fn types_and_unknown_paths() {
        assert!(find("").unwrap().1.starts_with("text/html"));
        assert!(find("novnc/core/rfb.js").unwrap().1.starts_with("text/javascript"));
        assert!(find("vnc.css").unwrap().1.starts_with("text/css"));
        for p in ["index.html", "novnc/core/../core/rfb.js", "novnc/HERKUNFT.txt", "/", "vnc.js?x"] {
            assert!(find(p).is_none(), "{p}");
        }
    }
}
