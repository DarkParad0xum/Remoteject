//! Plugin "Port Scanner": IPv4-Bereich anpingen, Ports prüfen, Name, MAC und Hersteller ermitteln.

use crate::app::{App, Node, TabView};
use crate::i18n::{t, tf};
use crate::icons::Glyph;
use crate::model::{Connection, Protocol, ROOT_FOLDER};
use crate::ui_util;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

/// Standardports in der Reihenfolge der Spalten: RDP SSH HTTP HTTPS Telnet VNC
const STD_PORTS: [(&str, u16); 6] = [("RDP", 3389), ("SSH", 22), ("HTTP", 80), ("HTTPS", 443), ("Telnet", 23), ("VNC", 5900)];
const MAX_HOSTS: usize = 65_536;
/// 100 Rechner und je Rechner 100 Ports gleichzeitig
const PARALLEL_HOSTS: usize = 100;
const PARALLEL_PORTS: usize = 100;
/// Ping.Send ohne Angabe: 5000 ms
const PING_TIMEOUT_MS: u32 = 5000;

#[derive(Clone, Debug)]
struct HostResult {
    /// Antwort auf den Ping; ohne Antwort steht der Rechner trotzdem in der Liste
    alive: bool,
    ip: Ipv4Addr,
    name: String,
    ports: Vec<u16>,
    mac: String,
    vendor: String,
}

enum ScanMsg {
    Host(HostResult),
    Progress,
    Done,
}

pub struct PortScanTab {
    start_ip: String,
    end_ip: String,
    ports: String,
    std: [bool; 6],
    vendor: bool,
    stop: Option<Arc<AtomicBool>>,
    rx: Option<Receiver<ScanMsg>>,
    results: Vec<HostResult>,
    total: usize,
    done: usize,
    started: bool,
    selected: Option<usize>,
}

impl PortScanTab {
    pub fn new() -> Self {
        let (start_ip, end_ip) = match local_ipv4() {
            Some(ip) => {
                let o = ip.octets();
                (format!("{}.{}.{}.1", o[0], o[1], o[2]), format!("{}.{}.{}.254", o[0], o[1], o[2]))
            }
            None => (String::new(), String::new()),
        };
        Self {
            start_ip,
            end_ip,
            ports: String::new(),
            std: [true, true, false, false, false, false],
            vendor: false,
            stop: None,
            rx: None,
            results: Vec::new(),
            total: 0,
            done: 0,
            started: false,
            selected: None,
        }
    }

    fn running(&self) -> bool {
        self.rx.is_some()
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut finished = false;
        while let Ok(m) = rx.try_recv() {
            match m {
                ScanMsg::Host(h) => {
                    let pos = self.results.partition_point(|r| r.ip < h.ip);
                    if let Some(sel) = self.selected.as_mut() {
                        if *sel >= pos {
                            *sel += 1;
                        }
                    }
                    self.results.insert(pos, h);
                }
                ScanMsg::Progress => self.done += 1,
                ScanMsg::Done => finished = true,
            }
        }
        if finished {
            self.rx = None;
            self.stop = None;
        }
    }

    fn start(&mut self, app: &mut App) {
        let title = "Port Scanner";
        if self.start_ip.trim().is_empty() || self.end_ip.trim().is_empty() {
            app.error(title, t("Bitte Start und End-IP eingeben!", "Please enter start and end IP!"));
            return;
        }
        let (Ok(a), Ok(b)) = (self.start_ip.trim().parse::<Ipv4Addr>(), self.end_ip.trim().parse::<Ipv4Addr>()) else {
            app.error(title, t("Falscher IP Bereich", "Invalid IP range"));
            return;
        };
        let (a, b) = (u32::from(a), u32::from(b));
        if a > b || (b - a) as usize >= MAX_HOSTS {
            app.error(title, t("Falscher IP Bereich", "Invalid IP range"));
            return;
        }
        let mut ports = match parse_ports(&self.ports) {
            Ok(p) => p,
            Err(e) => {
                app.error(title, &e);
                return;
            }
        };
        for (i, (_, p)) in STD_PORTS.iter().enumerate() {
            if self.std[i] {
                ports.push(*p);
            }
        }
        ports.sort_unstable();
        ports.dedup();
        let ips: Vec<Ipv4Addr> = (a..=b).map(Ipv4Addr::from).collect();
        self.total = ips.len();
        self.done = 0;
        self.results.clear();
        self.selected = None;
        self.started = true;
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = Some(stop.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.rx = Some(rx);
        let vendor = self.vendor;
        let ctx = app.ctx.clone();
        app.log("Info", &format!("Port Scanner -> {} - {} ({} Ports)", self.start_ip.trim(), self.end_ip.trim(), ports.len()), "Plugin.PortScanner");
        std::thread::spawn(move || {
            init_winsock();
            let ips = Arc::new(ips);
            let ports = Arc::new(ports);
            let next = Arc::new(AtomicUsize::new(0));
            let workers = PARALLEL_HOSTS.min(ips.len()).max(1);
            let mut handles = Vec::new();
            for _ in 0..workers {
                let (ips, ports, next, stop, tx, ctx) = (ips.clone(), ports.clone(), next.clone(), stop.clone(), tx.clone(), ctx.clone());
                handles.push(std::thread::spawn(move || loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(ip) = ips.get(i).copied() else { break };
                    if let Some(h) = scan_host(ip, &ports, vendor, &stop) {
                        let _ = tx.send(ScanMsg::Host(h));
                    }
                    let _ = tx.send(ScanMsg::Progress);
                    ctx.request_repaint();
                }));
            }
            for h in handles {
                let _ = h.join();
            }
            let _ = tx.send(ScanMsg::Done);
            ctx.request_repaint();
        });
    }

    fn create(&mut self, app: &mut App, h: &HostResult, proto: Protocol) {
        // Legt eine Verbindung in der Wurzel an: nur wer dort ändern darf (die Einträge sind sonst
        // ausgegraut)
        if !app.can_edit_in(ROOT_FOLDER) {
            return;
        }
        let mut c = Connection::new(ROOT_FOLDER, proto);
        c.name = if h.name.is_empty() { h.ip.to_string() } else { h.name.clone() };
        c.target = h.ip.to_string();
        c.mac = h.mac.clone();
        let id = c.id.clone();
        let name = c.name.clone();
        app.save_conn(c);
        app.selected = Some(Node::Conn(id));
        app.log("Info", &format!("{} -> {}", t("Verbindung angelegt", "Connection created"), name), "Plugin.PortScanner");
    }
}

impl Default for PortScanTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabView for PortScanTab {
    fn title(&self) -> String {
        "Port Scanner".to_string()
    }
    fn glyph(&self) -> Glyph {
        Glyph::Search
    }
    fn ui(&mut self, ui: &mut egui::Ui, app: &mut App) {
        self.poll();
        let pal = app.pal;
        // Anlegen (in der Wurzel) nur, wer dort ändern darf (Leser, Datenbank nur lesend: ausgegraut)
        let edit = app.can_edit_in(ROOT_FOLDER);
        let running = self.running();
        let mut action: Option<(usize, u8)> = None;
        egui::Frame::new().inner_margin(egui::Margin::same(8)).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                // Bereich und Ports
                ui.vertical(|ui| {
                    ui.set_width(170.0);
                    ui_util::caption(ui, "Start-IP");
                    ui.add_enabled(!running, egui::TextEdit::singleline(&mut self.start_ip).desired_width(160.0));
                    ui_util::caption(ui, "End-IP");
                    ui.add_enabled(!running, egui::TextEdit::singleline(&mut self.end_ip).desired_width(160.0));
                    ui_util::caption(ui, "Ports");
                    ui.add_enabled(!running, egui::TextEdit::singleline(&mut self.ports).desired_width(160.0).hint_text("1-10,3389"));
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(250.0);
                    ui_util::group_box(ui, t("Standard Ports", "Standard ports"), |ui| {
                        egui::Grid::new("ps_std").num_columns(3).spacing([14.0, 4.0]).show(ui, |ui| {
                            for (i, (n, _)) in STD_PORTS.iter().enumerate() {
                                ui.add_enabled(!running, egui::Checkbox::new(&mut self.std[i], *n));
                                if i % 3 == 2 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                    ui_util::group_box(ui, t("Optionen", "Options"), |ui| {
                        ui.add_enabled(!running, egui::Checkbox::new(&mut self.vendor, t("Hersteller ermitteln", "Determine vendor")));
                    });
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.add_space(14.0);
                    let (g, label) = if running { (Glyph::Cancel, "Stop") } else { (Glyph::Connect, t("Starten", "Start")) };
                    if ui_util::icon_button(ui, g, label, true).clicked() {
                        if running {
                            if let Some(s) = &self.stop {
                                s.store(true, Ordering::Relaxed);
                            }
                        } else {
                            self.start(app);
                        }
                    }
                    ui.add_space(8.0);
                    let status = if !self.started {
                        t("Kein Scan gestartet", "No scan started").to_string()
                    } else if self.running() {
                        let stopping = self.stop.as_ref().map(|s| s.load(Ordering::Relaxed)).unwrap_or(false);
                        format!("{} ({})", if stopping { t("Scan wird beendet", "Stopping scan") } else { t("Scan läuft", "Scan running") }, tf("{} von {} Rechner(n) gescannt", "{} of {} host(s) scanned", &[&self.done.to_string(), &self.total.to_string()]))
                    } else {
                        tf("{} von {} Rechner(n) gescannt", "{} of {} host(s) scanned", &[&self.done.to_string(), &self.total.to_string()])
                    };
                    ui.label(status);
                    if self.started && !self.running() && !self.results.iter().any(|r| r.alive) {
                        ui.weak(t("Keine erreichbaren Rechner gefunden.", "No reachable hosts found."));
                    }
                    if self.running() {
                        let frac = if self.total == 0 { 0.0 } else { self.done as f32 / self.total as f32 };
                        ui.add(egui::ProgressBar::new(frac).desired_width(220.0).desired_height(12.0));
                    }
                });
            });
            ui.add_space(8.0);
            // Ergebnisse
            let fixed = 46.0 * 6.0;
            let cols_main = ui_util::col_widths((ui.available_width() - fixed).max(400.0), &[0.7, 1.6, 1.1, 1.6, 1.2, 1.4]);
            let mut header: Vec<(&str, f32)> = vec![
                (t("Status", "Status"), cols_main[0]),
                ("Name", cols_main[1]),
                ("IP", cols_main[2]),
                (t("Offene Ports", "Open ports"), cols_main[3]),
                ("MAC", cols_main[4]),
                (t("Hersteller", "Vendor"), cols_main[5]),
            ];
            for (n, _) in STD_PORTS {
                header.push((n, 46.0));
            }
            ui_util::grid_header(ui, &pal, &header);
            let h = ui.available_height().max(80.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("ps_rows").max_height(h).auto_shrink([false, false]).show_rows(ui, 22.0, self.results.len(), |ui, rows| {
                for i in rows {
                    let r = &self.results[i];
                    let mut cells: Vec<(String, f32)> = vec![
                        ((if r.alive { "Online" } else { "Offline" }).to_string(), cols_main[0]),
                        (r.name.clone(), cols_main[1]),
                        (r.ip.to_string(), cols_main[2]),
                        (r.ports.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "), cols_main[3]),
                        (r.mac.clone(), cols_main[4]),
                        (r.vendor.clone(), cols_main[5]),
                    ];
                    let mut checks = Vec::new();
                    for (k, (_, p)) in STD_PORTS.iter().enumerate() {
                        cells.push((String::new(), 46.0));
                        checks.push((6 + k, r.ports.contains(p)));
                    }
                    // Kennung je Rechner: Treffer kommen sortiert dazwischen, ein offenes Menü bleibt so an seinem
                    let resp = ui.push_id(r.ip, |ui| ui_util::grid_row(ui, &pal, self.selected == Some(i), &cells, &checks)).inner;
                    if resp.clicked() || resp.secondary_clicked() {
                        self.selected = Some(i);
                    }
                    if resp.double_clicked() {
                        action = Some((i, 0));
                    }
                    resp.context_menu(|ui| {
                        ui.set_min_width(220.0);
                        if crate::mainui::mi_enabled(ui, Glyph::Monitor, t("Als RDP-Verbindung anlegen", "Create as RDP connection"), edit) {
                            action = Some((i, 0));
                        }
                        if crate::mainui::mi_enabled(ui, Glyph::Terminal, t("Als SSH-Verbindung anlegen", "Create as SSH connection"), edit) {
                            action = Some((i, 1));
                        }
                        ui.separator();
                        if crate::mainui::mi_enabled(ui, Glyph::Connect, t("Verbinden (Quick Connect)", "Connect (Quick Connect)"), true) {
                            action = Some((i, 2));
                        }
                    });
                }
            });
        });
        if let Some((i, what)) = action {
            if let Some(h) = self.results.get(i).cloned() {
                match what {
                    0 => self.create(app, &h, Protocol::Rdp),
                    1 => self.create(app, &h, Protocol::Putty),
                    _ => {
                        app.quick = h.ip.to_string();
                        app.quick_connect();
                    }
                }
            }
        }
        if self.running() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
    }
}

impl Drop for PortScanTab {
    fn drop(&mut self) {
        // Tab geschlossen: laufenden Scan beenden
        if let Some(s) = &self.stop {
            s.store(true, Ordering::Relaxed);
        }
    }
}

/// "1-10,3389" -> sortierte, eindeutige Ports
fn parse_ports(s: &str) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for part in s.split([',', ';', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
        let bad = || tf("Ungültige Portangabe: {}", "Invalid port: {}", &[part]);
        if let Some((a, b)) = part.split_once('-') {
            let a: u16 = a.trim().parse().map_err(|_| bad())?;
            let b: u16 = b.trim().parse().map_err(|_| bad())?;
            if a == 0 || b < a {
                return Err(bad());
            }
            out.extend(a..=b);
        } else {
            let p: u16 = part.parse().map_err(|_| bad())?;
            if p == 0 {
                return Err(bad());
            }
            out.push(p);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Ein Rechner: Ping, bei Antwort Ports, Name, MAC und Hersteller.
fn scan_host(ip: Ipv4Addr, ports: &[u16], vendor: bool, stop: &AtomicBool) -> Option<HostResult> {
    let host = ip.to_string();
    if crate::winutil::ping(&host, PING_TIMEOUT_MS, true).is_none() {
        return Some(HostResult { alive: false, ip, name: String::new(), ports: Vec::new(), mac: String::new(), vendor: String::new() });
    }
    let open: Vec<u16> = if ports.is_empty() {
        Vec::new()
    } else {
        let next = AtomicUsize::new(0);
        let found = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..PARALLEL_PORTS.min(ports.len()) {
                s.spawn(|| loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(p) = ports.get(i).copied() else { break };
                    if crate::winutil::tcp_probe(&host, p, 2000) {
                        if let Ok(mut f) = found.lock() {
                            f.push(p);
                        }
                    }
                });
            }
        });
        let mut v = found.into_inner().unwrap_or_default();
        v.sort_unstable();
        v
    };
    let name = reverse_dns(ip).unwrap_or_default();
    let mac = crate::winutil::resolve_mac(&host).unwrap_or_default();
    let vendor_name = if vendor && !mac.is_empty() { oui_vendor(&mac).unwrap_or("").to_string() } else { String::new() };
    Some(HostResult { alive: true, ip, name, ports: open, mac, vendor: vendor_name })
}

/// Eigene IPv4-Adresse der Standardroute (ohne Pakete zu senden).
fn local_ipv4() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v) if !v.is_unspecified() && !v.is_loopback() => Some(v),
        _ => None,
    }
}

#[cfg(windows)]
fn init_winsock() {
    use windows_sys::Win32::Networking::WinSock::{WSAStartup, WSADATA};
    unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut data);
    }
}

#[cfg(not(windows))]
fn init_winsock() {}

/// Rückwärtsauflösung (PTR) über GetNameInfoW.
#[cfg(windows)]
fn reverse_dns(ip: Ipv4Addr) -> Option<String> {
    use windows_sys::Win32::Networking::WinSock::{GetNameInfoW, AF_INET, IN_ADDR, IN_ADDR_0, NI_NAMEREQD, SOCKADDR, SOCKADDR_IN};
    let sa = SOCKADDR_IN { sin_family: AF_INET, sin_port: 0, sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes(ip.octets()) } }, sin_zero: [0; 8] };
    let mut buf = [0u16; 1025];
    let r = unsafe { GetNameInfoW(&sa as *const SOCKADDR_IN as *const SOCKADDR, std::mem::size_of::<SOCKADDR_IN>() as i32, buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut(), 0, NI_NAMEREQD as i32) };
    if r != 0 {
        return None;
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    if s.is_empty() || s == ip.to_string() { None } else { Some(s) }
}

#[cfg(not(windows))]
fn reverse_dns(_ip: Ipv4Addr) -> Option<String> {
    None
}

/// Kleine eingebaute OUI-Tabelle verbreiteter Hersteller (ohne Internetabfrage).
fn oui_vendor(mac: &str) -> Option<&'static str> {
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).take(6).collect::<String>().to_uppercase();
    if hex.len() < 6 {
        return None;
    }
    // lokal verwaltete Adressen (zweites Bit des ersten Bytes) haben keinen Hersteller
    if u8::from_str_radix(&hex[..2], 16).map(|b| b & 0x02 != 0).unwrap_or(false) {
        return Some(t("Lokal verwaltet", "Locally administered"));
    }
    OUI.iter().find(|(p, _)| *p == hex).map(|(_, v)| *v)
}

const OUI: &[(&str, &str)] = &[
    ("005056", "VMware"),
    ("000C29", "VMware"),
    ("000569", "VMware"),
    ("001C14", "VMware"),
    ("00155D", "Microsoft (Hyper-V)"),
    ("0003FF", "Microsoft"),
    ("080027", "Oracle VirtualBox"),
    ("525400", "QEMU/KVM"),
    ("BC2411", "Proxmox"),
    ("00163E", "Xen"),
    ("001C42", "Parallels"),
    ("B827EB", "Raspberry Pi"),
    ("DCA632", "Raspberry Pi"),
    ("E45F01", "Raspberry Pi"),
    ("D83ADD", "Raspberry Pi"),
    ("2CCF67", "Raspberry Pi"),
    ("001132", "Synology"),
    ("9009D0", "Synology"),
    ("00089B", "QNAP"),
    ("245EBE", "QNAP"),
    ("00040E", "AVM"),
    ("3CA62F", "AVM"),
    ("7CFF4D", "AVM"),
    ("C02506", "AVM"),
    ("2C91AB", "AVM"),
    ("3810D5", "AVM"),
    ("444E6D", "AVM"),
    ("E0286D", "AVM"),
    ("001422", "Dell"),
    ("00219B", "Dell"),
    ("F8BC12", "Dell"),
    ("D4BED9", "Dell"),
    ("B8CA3A", "Dell"),
    ("1866DA", "Dell"),
    ("001F29", "HP"),
    ("0017A4", "HP"),
    ("3CD92B", "HP"),
    ("9C8E99", "HP"),
    ("A0D3C1", "HP"),
    ("9457A5", "HP"),
    ("001B21", "Intel"),
    ("001517", "Intel"),
    ("001E67", "Intel"),
    ("A0369F", "Intel"),
    ("6805CA", "Intel"),
    ("00000C", "Cisco"),
    ("000142", "Cisco"),
    ("00156D", "Ubiquiti"),
    ("002722", "Ubiquiti"),
    ("24A43C", "Ubiquiti"),
    ("687251", "Ubiquiti"),
    ("802AA8", "Ubiquiti"),
    ("F09FC2", "Ubiquiti"),
    ("788A20", "Ubiquiti"),
    ("FCECDA", "Ubiquiti"),
    ("7483C2", "Ubiquiti"),
    ("B4FBE4", "Ubiquiti"),
    ("E063DA", "Ubiquiti"),
    ("000393", "Apple"),
    ("000A95", "Apple"),
    ("001B63", "Apple"),
    ("002500", "Apple"),
    ("0017F2", "Apple"),
    ("00E04C", "Realtek"),
    ("50C7BF", "TP-Link"),
    ("F4F26D", "TP-Link"),
    ("14CC20", "TP-Link"),
    ("C04A00", "TP-Link"),
    ("98DAC4", "TP-Link"),
    ("002590", "Supermicro"),
    ("0CC47A", "Supermicro"),
    ("AC1F6B", "Supermicro"),
    ("3CECEF", "Supermicro"),
    ("001999", "Fujitsu"),
    ("003005", "Fujitsu"),
    ("4C5262", "Fujitsu"),
    ("008077", "Brother"),
    ("001BA9", "Brother"),
    ("30055C", "Brother"),
    ("00C0EE", "Kyocera"),
    ("000074", "Ricoh"),
    ("002673", "Ricoh"),
    ("000085", "Canon"),
    ("001E8F", "Canon"),
    ("000400", "Lexmark"),
    ("0021B7", "Lexmark"),
    ("0000AA", "Xerox"),
    ("9C934E", "Xerox"),
    ("000E58", "Sonos"),
    ("000585", "Juniper"),
    ("00090F", "Fortinet"),
    ("001A8C", "Sophos"),
    ("7C5A1C", "Sophos"),
    ("4419B6", "Hikvision"),
    ("00408C", "Axis"),
    ("ACCC8E", "Axis"),
    ("B8A44F", "Axis"),
    ("001B1B", "Siemens"),
    ("00095B", "Netgear"),
    ("00146C", "Netgear"),
    ("001B2F", "Netgear"),
    ("A040A0", "Netgear"),
    ("00E0FC", "Huawei"),
    ("0000F0", "Samsung"),
    ("000C6E", "ASUS"),
    ("001A92", "ASUS"),
    ("001D60", "ASUS"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        assert_eq!(parse_ports("1-3,3389, 2").unwrap(), vec![1, 2, 3, 3389]);
        assert!(parse_ports("5-1").is_err());
        assert!(parse_ports("abc").is_err());
        assert_eq!(oui_vendor("00:15:5D:01:02:03"), Some("Microsoft (Hyper-V)"));
    }

    /// "Als RDP-Verbindung anlegen" legt als Leser nichts an (auch kein Fehler beim Speichern),
    /// als Administrator schon.
    #[test]
    fn reader_creates_no_connection() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-portscan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REMOTEJECT_DATA", &dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", dir.join(crate::testutil::REMEMBER_DIR));
        let h = HostResult { alive: true, ip: Ipv4Addr::new(10, 0, 0, 7), name: "PC7".into(), ports: vec![3389], mac: String::new(), vendor: String::new() };
        for (user, created) in [(Some("leser"), false), (None, true)] {
            let mut app = App::demo_as(&egui::Context::default(), dir.join("demo.png"), user);
            let mut tab = PortScanTab::new();
            tab.create(&mut app, &h, Protocol::Rdp);
            assert_eq!(app.conns.iter().any(|c| c.name == "PC7"), created, "{user:?}");
            assert!(app.new_dialogs.is_empty(), "{user:?}: keine Fehlermeldung");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
