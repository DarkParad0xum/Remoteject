//! Ziehen aus dem Fenster heraus in den Explorer, auf den Desktop oder in andere Programme (OLE
//! Drag-and-Drop). egui/winit können Dateien nur empfangen, deshalb übernimmt hier Windows, sobald
//! ein Ziehen aus der Dateiliste das Fenster verlässt. Übergeben werden echte Pfade (CF_HDROP),
//! das Ziel kopiert sie selbst. Dateien vom Server kommen erst beim Loslassen in einen
//! Zwischenordner (`Source::Later`).

use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::rc::Rc;
use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_NOTIMPL, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, POINT, S_OK};
use windows::Win32::System::Com::{IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{DoDragDrop, IDropSource, IDropSource_Impl, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{SHCreateStdEnumFmtEtc, DROPFILES};
use windows_core::{implement, BOOL, HRESULT};

/// Mehr holt das Ziehen in den Explorer nicht: solange steht die Oberfläche. Größeres geht über den
/// Ordner links.
pub const LIMIT: u64 = 50 << 20;

/// Woher die Pfade kommen
pub enum Source {
    /// Lokale Dateien: sofort da
    Ready(Vec<PathBuf>),
    /// Remote: erst beim Loslassen holen (Download in einen Zwischenordner)
    Later(Box<dyn FnOnce() -> Result<Vec<PathBuf>, String>>),
}

/// Ausgang eines Ziehens
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Dropped,
    Cancelled,
    /// Das Holen beim Loslassen ist gescheitert (zu groß, Verbindung weg ...)
    Failed(String),
}

struct State {
    source: Option<Source>,
    paths: Option<Result<Vec<PathBuf>, String>>,
}

impl State {
    /// Pfade, beim ersten Aufruf geholt, danach gemerkt.
    fn paths(&mut self) -> Result<Vec<PathBuf>, String> {
        if self.paths.is_none() {
            self.paths = Some(match self.source.take() {
                Some(Source::Ready(p)) => Ok(p),
                Some(Source::Later(f)) => f(),
                None => Err(String::new()),
            });
        }
        self.paths.clone().unwrap_or_else(|| Err(String::new()))
    }
}

/// "Preferred DropEffect": dem Ziel Kopieren vorschlagen, nie Verschieben.
fn preferred_effect_format() -> u16 {
    let name: Vec<u16> = "Preferred DropEffect".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(name.as_ptr()) as u16 }
}

fn format(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// Speicherblock mit `bytes`, wie ihn die Zwischenablage und OLE erwarten.
fn global(bytes: &[u8]) -> windows_core::Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

/// DROPFILES-Kopf und danach die Pfade als UTF-16, jeder mit Null, am Ende eine zweite Null.
fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let head = std::mem::size_of::<DROPFILES>();
    let df = DROPFILES { pFiles: head as u32, pt: POINT::default(), fNC: false.into(), fWide: true.into() };
    let mut out = unsafe { std::slice::from_raw_parts(&df as *const DROPFILES as *const u8, head) }.to_vec();
    for p in paths {
        for c in p.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)) {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out.extend_from_slice(&[0, 0]);
    out
}

#[implement(IDataObject)]
struct Files {
    state: Rc<RefCell<State>>,
    effect_cf: u16,
}

impl Files {
    fn wanted(&self, f: &FORMATETC) -> Option<u16> {
        let ok = f.tymed & TYMED_HGLOBAL.0 as u32 != 0 && f.dwAspect == DVASPECT_CONTENT.0;
        [CF_HDROP.0, self.effect_cf].into_iter().find(|cf| ok && *cf == f.cfFormat)
    }
}

impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows_core::Result<STGMEDIUM> {
        let f = unsafe { pformatetcin.as_ref() }.ok_or(windows_core::Error::from(DV_E_FORMATETC))?;
        let bytes = match self.wanted(f) {
            Some(cf) if cf == CF_HDROP.0 => {
                let paths = self.state.borrow_mut().paths().map_err(|_| windows_core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                hdrop_bytes(&paths)
            }
            Some(_) => DROPEFFECT_COPY.0.to_le_bytes().to_vec(),
            None => return Err(DV_E_FORMATETC.into()),
        };
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global(&bytes)? }, pUnkForRelease: ManuallyDrop::new(None) })
    }

    fn GetDataHere(&self, _f: *const FORMATETC, _m: *mut STGMEDIUM) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        match unsafe { pformatetc.as_ref() }.and_then(|f| self.wanted(f)) {
            Some(_) => S_OK,
            None => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _i: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(o) = unsafe { out.as_mut() } {
            o.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(&self, _f: *const FORMATETC, _m: *const STGMEDIUM, _r: BOOL) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dir: u32) -> windows_core::Result<IEnumFORMATETC> {
        if dir != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[format(CF_HDROP.0), format(self.effect_cf)]) }
    }

    fn DAdvise(&self, _f: *const FORMATETC, _a: u32, _s: windows_core::Ref<IAdviseSink>) -> windows_core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _c: u32) -> windows_core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> windows_core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct Drag;

impl IDropSource_Impl for Drag_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _e: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Liegt der Mauszeiger über einem anderen Fenster als `main` (oder über keinem)?
pub fn cursor_outside(main: isize) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, GetCursorPos, WindowFromPoint, GA_ROOT};
    if main == 0 {
        return false;
    }
    let mut p = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut p) == 0 {
            return false;
        }
        let w = WindowFromPoint(p);
        w.is_null() || GetAncestor(w, GA_ROOT) as isize != main
    }
}

/// Nach dem Ziehen ein "linke Taste los" an das Hauptfenster: Windows hat das echte selbst
/// verbraucht, winit/egui hielten die Taste sonst für gedrückt.
pub fn release_button(main: isize) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_LBUTTONUP};
    if main == 0 {
        return;
    }
    let mut p = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut p);
        ScreenToClient(main as _, &mut p);
        let lp = ((p.y as u16 as u32) << 16 | p.x as u16 as u32) as isize;
        PostMessageW(main as _, WM_LBUTTONUP, 0, lp);
    }
}

/// Zwischenordner dieses Laufs für Remote-Einträge
pub fn own_dir() -> PathBuf {
    crate::winutil::temp_dir().join(format!("rdpm-drag-{}", std::process::id()))
}

/// Zwischenordner anderer Läufe, älter als ein Tag, wegräumen. Der eigene bleibt bis zum Beenden:
/// der Explorer kopiert oft erst nach dem Loslassen.
pub fn clean_old(base: &std::path::Path, own: &str) {
    let day = std::time::Duration::from_secs(24 * 3600);
    let Ok(rd) = std::fs::read_dir(base) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // Zum Bearbeiten geholte Dateien eines abgestürzten Laufs ("transfer-<pid>-<tab>")
        if let Some(pid) = name.strip_prefix("transfer-").and_then(|r| r.split('-').next()).and_then(|p| p.parse().ok()) {
            if !crate::winutil::process_alive(pid) {
                let _ = std::fs::remove_dir_all(e.path());
            }
            continue;
        }
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > day);
        if name.starts_with("rdpm-drag-") && name != own && old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn data_object(source: Source) -> (IDataObject, Rc<RefCell<State>>) {
    let state = Rc::new(RefCell::new(State { source: Some(source), paths: None }));
    (Files { state: state.clone(), effect_cf: preferred_effect_format() }.into(), state)
}

/// Übergibt das Ziehen an Windows und kehrt erst nach dem Loslassen zurück. Muss im Thread des
/// Fensters laufen (dort hat winit OLE schon eingerichtet).
pub fn run(source: Source) -> Outcome {
    let (data, state) = data_object(source);
    let drop_source: IDropSource = Drag.into();
    let mut effect = DROPEFFECT_NONE;
    let hr = unsafe { DoDragDrop(&data, &drop_source, DROPEFFECT_COPY, &mut effect) };
    if let Some(Err(e)) = state.borrow().paths.clone() {
        return Outcome::Failed(e);
    }
    if hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE {
        Outcome::Dropped
    } else {
        Outcome::Cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_drag_folders_of_other_runs_are_removed() {
        let base = std::env::temp_dir().join(format!("rdpm-dragclean-{}", std::process::id()));
        let mk = |name: &str, age_h: u64| {
            let d = base.join(name);
            std::fs::create_dir_all(d.join("1")).unwrap();
            std::fs::write(d.join("1").join("x.sh"), "x").unwrap();
            let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_h * 3600);
            use std::os::windows::fs::OpenOptionsExt;
            // Ordner lassen sich unter Windows nur mit FILE_FLAG_BACKUP_SEMANTICS öffnen
            std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(&d).unwrap().set_modified(t).unwrap();
        };
        mk("rdpm-drag-111", 48);
        mk("rdpm-drag-222", 1);
        mk("rdpm-drag-333", 48);
        mk("anderes", 48);
        clean_old(&base, "rdpm-drag-333");
        let left: Vec<String> = std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        assert_eq!(left, ["anderes", "rdpm-drag-222", "rdpm-drag-333"], "alt und fremd weg, jung, eigen und Fremdes bleiben");
        let _ = std::fs::remove_dir_all(&base);
    }
    use windows::Win32::System::Ole::ReleaseStgMedium;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    /// Liest eine HDROP so aus, wie es der Explorer tut.
    fn dropped(data: &IDataObject) -> windows_core::Result<Vec<String>> {
        let mut m = unsafe { data.GetData(&format(CF_HDROP.0))? };
        let h = HDROP(unsafe { m.u.hGlobal.0 });
        let n = unsafe { DragQueryFileW(h, u32::MAX, None) };
        let names = (0..n)
            .map(|i| {
                let mut buf = vec![0u16; 1024];
                let len = unsafe { DragQueryFileW(h, i, Some(&mut buf)) } as usize;
                String::from_utf16_lossy(&buf[..len])
            })
            .collect();
        unsafe { ReleaseStgMedium(&mut m) };
        Ok(names)
    }

    #[test]
    fn local_paths_reach_the_target_as_a_file_list() {
        let (data, _) = data_object(Source::Ready(vec![PathBuf::from(r"C:\daten\a.sh"), PathBuf::from(r"C:\daten\Ordner mit Ä")]));
        assert_eq!(unsafe { data.QueryGetData(&format(CF_HDROP.0)) }, S_OK);
        assert_eq!(dropped(&data).unwrap(), [r"C:\daten\a.sh", r"C:\daten\Ordner mit Ä"]);
    }

    #[test]
    fn remote_files_are_fetched_once_and_only_on_drop() {
        let calls = Rc::new(RefCell::new(0));
        let c = calls.clone();
        let (data, _) = data_object(Source::Later(Box::new(move || {
            *c.borrow_mut() += 1;
            Ok(vec![PathBuf::from(r"C:\tmp\x.txt")])
        })));
        assert_eq!(unsafe { data.QueryGetData(&format(CF_HDROP.0)) }, S_OK, "Nachfrage beim Überfahren lädt nichts");
        assert_eq!(*calls.borrow(), 0);
        assert_eq!(dropped(&data).unwrap(), [r"C:\tmp\x.txt"]);
        assert_eq!(dropped(&data).unwrap(), [r"C:\tmp\x.txt"]);
        assert_eq!(*calls.borrow(), 1, "nur einmal laden");
    }

    #[test]
    fn a_failed_fetch_keeps_its_reason() {
        let (data, state) = data_object(Source::Later(Box::new(|| Err("zu groß".to_string()))));
        assert!(dropped(&data).is_err());
        assert_eq!(state.borrow().paths, Some(Err("zu groß".to_string())));
    }

    #[test]
    fn the_target_is_asked_to_copy_not_move() {
        let (data, _) = data_object(Source::Ready(vec![PathBuf::from(r"C:\a")]));
        let cf = preferred_effect_format();
        let mut m = unsafe { data.GetData(&format(cf)).unwrap() };
        let v = unsafe {
            let p = GlobalLock(m.u.hGlobal) as *const u32;
            let v = *p;
            let _ = GlobalUnlock(m.u.hGlobal);
            v
        };
        unsafe { ReleaseStgMedium(&mut m) };
        assert_eq!(v, DROPEFFECT_COPY.0);
        assert_eq!(unsafe { data.QueryGetData(&format(1)) }, DV_E_FORMATETC, "Text gibt es nicht");
    }

    #[test]
    fn drop_source_follows_the_mouse_button_and_escape() {
        let s: IDropSource = Drag.into();
        unsafe {
            assert_eq!(s.QueryContinueDrag(false.into(), MK_LBUTTON), S_OK);
            assert_eq!(s.QueryContinueDrag(false.into(), MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
            assert_eq!(s.QueryContinueDrag(true.into(), MK_LBUTTON), DRAGDROP_S_CANCEL);
        }
    }
}
