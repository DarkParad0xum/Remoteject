//! Gerät aus der Geräteliste in ein Adressbuch aufnehmen: Ziehen im Baum (mit Rückfrage) oder
//! Rechtsklick > In Adressbuch aufnehmen (Auswahl). Die einzige Änderung, die Remoteject am
//! RustDesk-Server macht; entfernt, umbenannt und überschrieben wird nie etwas.

use super::{api, refresh, wanted, Book, Device, DEVICE_LIST};
use crate::app::{App, DialogView};
use crate::i18n::{t, tf};
use crate::icons::{self, Glyph};
use crate::ui_util;
use egui::{vec2, Align2, RichText};
use std::sync::mpsc::{channel, Receiver, TryRecvError};

/// Laufendes Aufnehmen
pub struct Adding {
    id: String,
    name: String,
    book: String,
    /// `false`: stand schon drin
    rx: Receiver<Result<bool, String>>,
}

fn listed<'a>(app: &'a App, id: &str) -> Option<&'a Device> {
    app.rustdesk.books.iter().find(|b| b.guid == DEVICE_LIST)?.devices.iter().find(|d| d.id == id)
}

fn target<'a>(app: &'a App, guid: &str) -> Option<&'a Book> {
    app.rustdesk.books.iter().find(|b| b.guid == guid && b.guid != DEVICE_LIST)
}

fn already(app: &mut App, name: &str, book: &str) {
    app.info("RustDesk", &tf("{} steht schon im Adressbuch \"{}\".", "{} is already in the address book \"{}\".", &[name, book]));
}

/// Gerät auf ein Adressbuch gezogen: Rückfrage, oder warum es nicht geht.
pub fn propose(app: &mut App, id: &str, guid: &str) {
    let (Some(d), Some(b)) = (listed(app, id).cloned(), target(app, guid)) else { return };
    let (name, book, there) = (d.label(), b.name.clone(), b.devices.iter().any(|x| x.id == id));
    if !b.writable {
        return app.error("RustDesk", &tf("Das Adressbuch \"{}\" ist für dich nur lesend freigegeben.", "The address book \"{}\" is shared with you read-only.", &[&book]));
    }
    if there {
        // Vielleicht wurde es in RustDesk gerade entfernt: gleich neu laden
        refresh(app);
        return already(app, &name, &book);
    }
    let mut text = tf("{} in das Adressbuch \"{}\" aufnehmen?", "Add {} to the address book \"{}\"?", &[&name, &book]);
    if b.shared {
        text += "\n";
        text += t("Alle, die dieses Adressbuch nutzen, sehen das Gerät dann auch.", "Everyone who uses this address book will then see the device too.");
    }
    let guid = guid.to_string();
    app.ask(t("In Adressbuch aufnehmen", "Add to address book"), &text, Box::new(move |app| add(app, d, &guid)));
}

/// Schickt das Gerät an den Server, in einem eigenen Thread; die Antwort holt `poll` ab.
fn add(app: &mut App, d: Device, guid: &str) {
    // Gesperrt, abgemeldet oder ausgeblendet
    let Some(acc) = wanted(app) else { return };
    let Some(b) = target(app, guid) else {
        return app.error("RustDesk", t("Das Adressbuch gibt es nicht mehr.", "The address book no longer exists."));
    };
    let (name, book, guid) = (d.label(), b.name.clone(), b.guid.clone());
    if app.rustdesk.adding.is_some() {
        return app.error("RustDesk", t("Das vorige Gerät wird noch aufgenommen. Bitte gleich noch einmal versuchen.", "The previous device is still being added. Please try again in a moment."));
    }
    // Vorher ins Logbuch: wird gleich danach gesperrt, kommt die Antwort nicht mehr an
    app.log("Info", &tf("RustDesk: {} ({}) kommt in das Adressbuch \"{}\" ...", "RustDesk: adding {} ({}) to the address book \"{}\" ...", &[&name, &d.id, &book]), "RustDesk.Add");
    let (tx, rx) = channel();
    let ctx = app.ctx.clone();
    app.rustdesk.adding = Some(Adding { id: d.id.clone(), name, book, rx });
    std::thread::spawn(move || {
        let _ = tx.send(api::add(&acc, &guid, &d));
        ctx.request_repaint();
    });
}

#[cfg(test)]
pub fn add_now(app: &mut App, id: &str, guid: &str) {
    add(app, Device { id: id.into(), username: "max".into(), hostname: "PC-1".into(), ..Device::default() }, guid);
}

/// Einmal je Bild: Antwort abholen und danach neu laden.
pub fn poll(app: &mut App) {
    let r = match app.rustdesk.adding.as_ref().map(|a| a.rx.try_recv()) {
        None | Some(Err(TryRecvError::Empty)) => return,
        Some(Ok(r)) => r,
        Some(Err(TryRecvError::Disconnected)) => Err(t("Der Abruf ist abgebrochen.", "The request was aborted.").to_string()),
    };
    let Some(a) = app.rustdesk.adding.take() else { return };
    match r {
        Ok(true) => app.log("Info", &tf("RustDesk: {} ({}) in das Adressbuch \"{}\" aufgenommen", "RustDesk: {} ({}) added to the address book \"{}\"", &[&a.name, &a.id, &a.book]), "RustDesk.Add"),
        Ok(false) => already(app, &a.name, &a.book),
        Err(e) => {
            // Der Grund kann vom Server stammen und steht nur in der Meldung
            app.log("Warning", &tf("RustDesk: {} ({}) nicht aufgenommen", "RustDesk: {} ({}) not added", &[&a.name, &a.id]), "RustDesk.Add");
            app.error("RustDesk", &e);
        }
    }
    // Ein laufender Abruf kann älter sein als die Änderung: verwerfen und frisch holen
    app.rustdesk.rx = None;
    app.rustdesk.next = None;
}

/// Auswahl des Adressbuchs (Rechtsklick auf ein Gerät der Geräteliste).
pub fn open(app: &mut App, id: &str) {
    let Some(device) = listed(app, id).cloned() else { return };
    let items: Vec<Item> = app
        .rustdesk
        .books
        .iter()
        .filter(|b| b.writable && b.guid != DEVICE_LIST)
        .map(|b| Item { guid: b.guid.clone(), name: b.name.clone(), shared: b.shared })
        .collect();
    if items.is_empty() {
        return app.error("RustDesk", t("Es gibt kein Adressbuch, in das du schreiben darfst.", "There is no address book you may write to."));
    }
    // Was schon drinsteht, soll stimmen
    refresh(app);
    app.open_dialog(Box::new(AddDlg { device, items, filter: String::new(), sel: None }));
}

/// Foto (`REMOTEJECT_DIALOG=rustdeskadd`)
pub fn demo(app: &mut App) {
    super::demo(app);
    open(app, "777888999");
}

struct Item {
    guid: String,
    name: String,
    shared: bool,
}

struct AddDlg {
    device: Device,
    items: Vec<Item>,
    filter: String,
    /// Kennung des gewählten Adressbuchs
    sel: Option<String>,
}

impl DialogView for AddDlg {
    fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let (dark, pal) = (app.dark(), app.pal);
        let title = t("In Adressbuch aufnehmen", "Add to address book");
        let (mut open, mut ok, mut cancel) = (true, false, false);
        let win = egui::Window::new(title).id(egui::Id::unique("rustdesk_add")).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).min_width(420.0).max_width(420.0);
        ui_util::titled(ctx, win, Glyph::RustDesk, title, Some(&mut open), |ui| {
            ui.add(egui::Label::new(RichText::new(tf("{} aufnehmen in:", "Add {} to:", &[&self.device.label()]))).truncate());
            ui.add_space(4.0);
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(t("Filtern", "Filter")).desired_width(f32::INFINITY));
            ui.add_space(4.0);
            let q = self.filter.trim().to_lowercase();
            let hit = |i: &Item| q.is_empty() || i.name.to_lowercase().contains(&q);
            let there = |i: &Item| target(app, &i.guid).is_some_and(|b| b.devices.iter().any(|d| d.id == self.device.id));
            // Was der Filter ausblendet oder schon drinsteht, ist auch nicht mehr gewählt
            if !self.items.iter().any(|i| hit(i) && !there(i) && self.sel.as_ref() == Some(&i.guid)) {
                self.sel = None;
            }
            let stroke = ui.visuals().widgets.noninteractive.bg_stroke.color;
            egui::Frame::new().fill(pal.grid_bg).stroke(egui::Stroke::new(1.0, stroke)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(240.0).min_scrolled_height(240.0).auto_shrink([false, false]).show(ui, |ui| {
                    for i in self.items.iter().filter(|i| hit(i)) {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                            icons::paint(ui.painter(), r, Glyph::Folder, dark);
                            if there(i) {
                                ui.label(RichText::new(format!("{} ({})", i.name, t("steht schon drin", "already in it"))).color(pal.text_weak));
                                return;
                            }
                            let r = ui.selectable_label(self.sel.as_ref() == Some(&i.guid), i.name.as_str());
                            if r.clicked() || r.double_clicked() {
                                self.sel = Some(i.guid.clone());
                            }
                            ok |= r.double_clicked();
                        });
                    }
                });
            });
            ui.add_space(4.0);
            let shared = self.items.iter().any(|i| i.shared && self.sel.as_ref() == Some(&i.guid));
            let hint = if shared { t("Alle, die dieses Adressbuch nutzen, sehen das Gerät dann auch.", "Everyone who uses this address book will then see the device too.") } else { "" };
            ui.label(RichText::new(hint).color(pal.text_weak));
            ui.add_space(6.0);
            ui_util::footer_row(ui, |ui| {
                let (o, c) = ui_util::main_or_why(ui, t("Aufnehmen", "Add"), self.sel.is_none().then(|| t("Erst ein Adressbuch auswählen.", "Select an address book first.")), t("Abbrechen", "Cancel"));
                ok |= o.clicked();
                cancel = c.clicked();
            });
        });
        if let Some(guid) = self.sel.as_ref().filter(|_| ok) {
            add(app, self.device.clone(), guid);
            return false;
        }
        open && !cancel
    }
}
