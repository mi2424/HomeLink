//! The "Get files" window: the folders of another PC, to pick files from.

use std::collections::BTreeSet;

use eframe::egui::{self, Align, Layout, RichText, Sense};
use homelink_core::browse::DirEntry;
use homelink_core::{BrowseView, Command, NodeHandle, Snapshot};

use crate::theme::{self, ACCENT, AMBER, MUTED, RED};
use crate::ui::human_bytes;

const ROW_HEIGHT: f32 = 24.0;

#[derive(Default)]
pub struct Browser {
    /// Full paths ticked in the folder that is shown.
    selected: BTreeSet<String>,
    /// The folder the ticks belong to.
    selected_in: String,
    /// What the last "Get" asked for, as a line to show.
    asked: Option<String>,
}

/// Days since 1970 to a calendar date (the usual civil-calendar arithmetic).
fn date(mtime: u64) -> String {
    if mtime == 0 {
        return String::new();
    }
    let z = (mtime / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02}")
}

impl Browser {
    /// Draws the window while a folder of another PC is open.
    pub fn show(&mut self, ctx: &egui::Context, node: &NodeHandle, snapshot: &Snapshot) {
        let Some(view) = &snapshot.browse else {
            self.selected.clear();
            self.asked = None;
            return;
        };
        if self.selected_in != view.path {
            self.selected.clear();
            self.selected_in = view.path.clone();
        }
        let mut open = true;
        let frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::PANEL)
            .inner_margin(egui::Margin::same(14));
        egui::Window::new(format!("Files on {}", view.peer_name))
            .id(egui::Id::unique("get-files"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([520.0, 480.0])
            .min_size([380.0, 300.0])
            .frame(frame)
            .show(ctx, |ui| self.contents(ui, node, view, snapshot));
        if !open {
            node.send(Command::CloseBrowse);
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, node: &NodeHandle, view: &BrowseView, snapshot: &Snapshot) {
        let at_start = view.path.is_empty();
        let go = |path: &str| node.send(Command::Browse { id: view.peer_id.clone(), path: path.to_string() });

        ui.horizontal(|ui| {
            if ui.add_enabled(view.parent.is_some(), egui::Button::new("Up")).clicked() {
                go(view.parent.as_deref().unwrap_or(""));
            }
            if ui.add_enabled(!at_start, egui::Button::new("Start")).clicked() {
                go("");
            }
            if view.loading {
                ui.spinner();
            }
            let place = if at_start { "Choose where to look".to_string() } else { view.path.clone() };
            ui.add(egui::Label::new(RichText::new(place).monospace().size(12.5).color(MUTED)).truncate());
        });
        if let Some(error) = &view.error {
            ui.colored_label(RED, error);
        }
        ui.add_space(4.0);

        // The bottom bar is laid out first so the list can take the rest.
        egui::Panel::bottom("get-files-bar").show_separator_line(false).show(ui, |ui| {
            ui.add_space(6.0);
            if view.truncated {
                ui.colored_label(AMBER, "This folder has more files than can be listed here.");
            }
            ui.horizontal(|ui| {
                let count = self.selected.len();
                let bytes: u64 = view
                    .entries
                    .iter()
                    .filter(|e| !e.dir && self.selected.contains(&e.path))
                    .map(|e| e.size)
                    .sum();
                let folders = view.entries.iter().filter(|e| e.dir && self.selected.contains(&e.path)).count();
                let label = match (count, folders) {
                    (0, _) => "Tick the files and folders you want.".to_string(),
                    (_, 0) => format!("{count} selected  ·  {}", human_bytes(bytes)),
                    _ => format!("{count} selected  ·  {} and {folders} folder(s)", human_bytes(bytes)),
                };
                ui.label(theme::muted(label));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(count > 0, theme::primary("Get selected")).clicked() {
                        let paths: Vec<String> = self.selected.iter().cloned().collect();
                        self.asked = Some(format!(
                            "Asked {} for {count} {}. Progress is under File transfers.",
                            view.peer_name,
                            if count == 1 { "item" } else { "items" }
                        ));
                        node.send(Command::Fetch { id: view.peer_id.clone(), paths });
                        self.selected.clear();
                    }
                    if !at_start && ui.add(theme::quiet("All")).clicked() {
                        self.selected = view.entries.iter().map(|e| e.path.clone()).collect();
                    }
                });
            });
            let saved = format!("Saved on this PC in: {}", snapshot.receive_dir.display());
            ui.add(egui::Label::new(theme::muted(saved).size(12.0)).truncate());
            if let Some(asked) = &self.asked {
                ui.colored_label(ACCENT, asked);
            }
        });

        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            if view.entries.is_empty() && !view.loading && view.error.is_none() {
                ui.label(theme::muted("This folder is empty."));
            }
            let mut enter: Option<String> = None;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(
                ui,
                ROW_HEIGHT,
                view.entries.len(),
                |ui, rows| {
                    for entry in &view.entries[rows] {
                        if self.row(ui, entry, at_start) {
                            enter = Some(entry.path.clone());
                        }
                    }
                },
            );
            if let Some(path) = enter {
                go(&path);
            }
        });
    }

    /// One line of the list. Returns true when the folder should be opened.
    fn row(&mut self, ui: &mut egui::Ui, entry: &DirEntry, at_start: bool) -> bool {
        let mut open = false;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), ROW_HEIGHT),
            Layout::left_to_right(Align::Center),
            |ui| {
                // The starting places are for looking into, not for fetching whole.
                if !at_start {
                    let mut ticked = self.selected.contains(&entry.path);
                    if ui.checkbox(&mut ticked, "").changed() {
                        if ticked {
                            self.selected.insert(entry.path.clone());
                        } else {
                            self.selected.remove(&entry.path);
                        }
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(theme::muted(date(entry.mtime)).monospace().size(12.0));
                    if !entry.dir {
                        ui.label(theme::muted(human_bytes(entry.size)).size(12.5));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if entry.dir {
                            let name = RichText::new(format!("▸  {}", entry.name)).color(ACCENT);
                            let label = egui::Label::new(name).truncate().sense(Sense::click());
                            if ui.add(label).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                open = true;
                            }
                        } else {
                            ui.add(egui::Label::new(format!("     {}", entry.name)).truncate());
                        }
                    });
                });
            },
        );
        open
    }
}

#[cfg(test)]
mod tests {
    use super::date;

    #[test]
    fn dates() {
        assert_eq!(date(0), "");
        assert_eq!(date(86_400), "1970-01-02");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_798_000_000), "2026-12-23");
    }
}
