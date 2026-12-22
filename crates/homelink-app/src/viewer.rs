//! The remote screen view: draws the other PC's screen and sends this PC's
//! mouse and keyboard to it.

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, RichText, Sense};
use homelink_core::screen::{ScreenView, ViewStatus};
use homelink_core::{Command, NodeHandle, Snapshot, TransferState};
use homelink_screen::input::InputEvent;
use homelink_screen::keyhook;

use crate::theme::{self, AMBER, GREEN, MUTED, RED};

const MENU_WIDTH: f32 = 236.0;
const MENU_CLOSED_WIDTH: f32 = 44.0;

pub struct Viewer {
    peer_id: String,
    texture: Option<egui::TextureHandle>,
    /// Off = watch only.
    control: bool,
    fullscreen: bool,
    /// Mouse buttons pressed on the picture and not yet released.
    held: Vec<u8>,
    /// 0 = light on the network, 1 = normal, 2 = sharpest.
    quality: u8,
    /// The menu at the left, open or folded to a narrow strip.
    menu_open: bool,
    /// Set while another window of the app is in front: nothing goes to the other PC.
    pub paused: bool,
}

const QUALITIES: [&str; 3] = ["Light", "Normal", "Sharp"];

fn cursor_icon(kind: &str) -> CursorIcon {
    match kind {
        "ibeam" => CursorIcon::Text,
        "hand" => CursorIcon::PointingHand,
        "size_we" => CursorIcon::ResizeHorizontal,
        "size_ns" => CursorIcon::ResizeVertical,
        "size_nwse" => CursorIcon::ResizeNwSe,
        "size_nesw" => CursorIcon::ResizeNeSw,
        "move" => CursorIcon::Move,
        "wait" => CursorIcon::Wait,
        "progress" => CursorIcon::Progress,
        "cross" => CursorIcon::Crosshair,
        "no" => CursorIcon::NotAllowed,
        "help" => CursorIcon::Help,
        _ => CursorIcon::Default,
    }
}

/// The largest rectangle of the picture's shape that fits in `space`, centred.
pub fn fit(space: Rect, width: f32, height: f32) -> Rect {
    if width <= 0.0 || height <= 0.0 {
        return space;
    }
    let scale = (space.width() / width).min(space.height() / height);
    Rect::from_center_size(space.center(), egui::vec2(width * scale, height * scale))
}

fn button_index(button: egui::PointerButton) -> Option<u8> {
    match button {
        egui::PointerButton::Primary => Some(0),
        egui::PointerButton::Secondary => Some(1),
        egui::PointerButton::Middle => Some(2),
        _ => None,
    }
}

impl Viewer {
    pub fn new(view: &ScreenView, ctx: &egui::Context, control: bool) -> Self {
        // A remote screen needs room; the main window is small.
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        Self {
            peer_id: view.peer_id.clone(),
            texture: None,
            control,
            fullscreen: false,
            held: Vec::new(),
            quality: 1,
            menu_open: true,
            paused: false,
        }
    }

    pub fn is_for(&self, view: &ScreenView) -> bool {
        self.peer_id == view.peer_id
    }

    /// Puts the window back the way it was. Call when the view goes away.
    pub fn close(&mut self, ctx: &egui::Context) {
        keyhook::stop();
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        // Full screen is for the picture; the menu folds away and can be reopened.
        if on {
            self.menu_open = false;
        }
    }

    /// The folded menu: just enough to get back.
    fn menu_strip(&mut self, ui: &mut egui::Ui, node: &NodeHandle) {
        ui.vertical_centered(|ui| {
            if ui.add(theme::quiet("»")).on_hover_text("Open the menu").clicked() {
                self.menu_open = true;
            }
            if ui.add(theme::quiet("‹")).on_hover_text("Back to the list").clicked() {
                node.send(Command::CloseScreen);
            }
            if self.fullscreen && ui.add(theme::quiet("⛶")).on_hover_text("Exit full screen").clicked() {
                self.set_fullscreen(&ui.ctx().clone(), false);
            }
        });
    }

    /// Sends files to the PC being viewed. The file picker is a Windows
    /// dialog, so the keyboard and mouse go back to this PC first.
    fn send(&mut self, node: &NodeHandle, view: &ScreenView, folder: bool) {
        keyhook::stop();
        self.release_buttons(view);
        let dialog = rfd::FileDialog::new();
        let paths = if folder {
            dialog.set_title("Choose a folder to send").pick_folder().map(|f| vec![f])
        } else {
            dialog.set_title("Choose files to send").pick_files()
        };
        if let Some(paths) = paths {
            node.send(Command::SendFiles { id: view.peer_id.clone(), paths });
        }
    }

    /// Transfers with this PC that are running or just ended.
    fn transfers(&self, ui: &mut egui::Ui, node: &NodeHandle, view: &ScreenView, snapshot: &Snapshot) {
        for transfer in snapshot.transfers.iter().filter(|t| t.peer_id == view.peer_id).take(3) {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(theme::bold(&transfer.label).size(12.5));
            let fraction = if transfer.total > 0 { transfer.done as f32 / transfer.total as f32 } else { 0.0 };
            match &transfer.state {
                TransferState::Preparing => {
                    ui.label(theme::muted("Looking at the files...").size(12.0));
                }
                TransferState::Running => {
                    ui.add(egui::ProgressBar::new(fraction).fill(theme::ACCENT).desired_height(8.0));
                    ui.horizontal(|ui| {
                        let speed = transfer.bytes_per_sec / 1024.0 / 1024.0;
                        ui.label(theme::muted(format!("{:.0}%  ·  {speed:.0} MB/s", fraction * 100.0)).size(12.0));
                        if ui.add(theme::quiet("Cancel")).clicked() {
                            node.send(Command::CancelTransfer { id: transfer.id });
                        }
                    });
                }
                TransferState::Done { skipped } if skipped.is_empty() => {
                    ui.label(RichText::new("Sent").color(GREEN).size(12.0));
                }
                TransferState::Done { skipped } => {
                    ui.label(RichText::new(format!("Sent, {} left out", skipped.len())).color(AMBER).size(12.0));
                }
                TransferState::Failed(reason) => {
                    ui.label(RichText::new(format!("Stopped: {reason}")).color(RED).size(12.0));
                }
                TransferState::Cancelled => {
                    ui.label(theme::muted("Cancelled").size(12.0));
                }
            }
            ui.add_space(4.0);
        }
    }

    fn menu(
        &mut self,
        ui: &mut egui::Ui,
        node: &NodeHandle,
        view: &ScreenView,
        state: &homelink_core::screen::ViewState,
        snapshot: &Snapshot,
    ) {
        let ctx = ui.ctx().clone();
        let live = state.status == ViewStatus::Live;
        let wide = |ui: &mut egui::Ui, button: egui::Button<'static>| {
            ui.add_sized([ui.available_width(), 32.0], button)
        };

        ui.horizontal(|ui| {
            if ui.add(theme::quiet("‹  Back")).clicked() {
                node.send(Command::CloseScreen);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(theme::quiet("«")).on_hover_text("Fold the menu away").clicked() {
                    self.menu_open = false;
                }
            });
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            theme::pc_icon(ui, 38.0, if live { GREEN } else { MUTED });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(theme::bold(&view.peer_name).size(15.0));
                match &state.status {
                    ViewStatus::Live => theme::chip(ui, "Live", GREEN),
                    ViewStatus::Connecting => theme::chip(ui, "Connecting", AMBER),
                    ViewStatus::Unavailable(_) => theme::chip(ui, "No picture", AMBER),
                    ViewStatus::Ended(_) => theme::chip(ui, "Ended", RED),
                }
            });
        });

        ui.add_space(12.0);
        theme::section(ui, "Control");
        ui.checkbox(&mut self.control, "Mouse and keyboard");
        let label = if self.fullscreen { "Exit full screen" } else { "Full screen" };
        if wide(ui, egui::Button::new(label)).clicked() {
            self.set_fullscreen(&ctx, !self.fullscreen);
        }
        if ui
            .add_enabled_ui(live && self.control, |ui| wide(ui, egui::Button::new("Ctrl + Alt + Del")))
            .inner
            .on_hover_text("Works when HomeLink is installed (install.bat) on the other PC")
            .clicked()
        {
            view.send_ctrl_alt_del();
        }

        ui.add_space(12.0);
        theme::section(ui, "Files");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().button_padding.x = 2.0;
            let width = (ui.available_width() - 4.0) / 2.0;
            if ui.add_sized([width, 32.0], egui::Button::new("Send files")).clicked() {
                self.send(node, view, false);
            }
            if ui.add_sized([width, 32.0], egui::Button::new("Send folder")).clicked() {
                self.send(node, view, true);
            }
        });
        if ui
            .add_sized([ui.available_width(), 32.0], egui::Button::new("Get files from this PC"))
            .clicked()
        {
            node.send(Command::Browse { id: view.peer_id.clone(), path: String::new() });
        }
        ui.label(theme::muted("Or drop files on this window.").size(12.0));
        self.transfers(ui, node, view, snapshot);

        ui.add_space(12.0);
        theme::section(ui, "Quality");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().button_padding.x = 2.0;
            let width = (ui.available_width() - 8.0) / 3.0;
            for (level, name) in QUALITIES.iter().enumerate() {
                let button = theme::choice(name, self.quality == level as u8);
                if ui.add_sized([width, 30.0], button).clicked() && self.quality != level as u8 {
                    self.quality = level as u8;
                    view.set_quality(self.quality);
                }
            }
        });

        if state.monitors > 1 {
            ui.add_space(12.0);
            theme::section(ui, "Monitor");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for index in 0..state.monitors {
                    let button = theme::choice(&(index + 1).to_string(), state.monitor == index);
                    if ui.add_sized([40.0, 30.0], button).clicked() && state.monitor != index {
                        self.release_buttons(view);
                        view.select_monitor(index);
                    }
                }
            });
        }

        // Figures at the bottom, out of the way.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.label(theme::muted(format!("HomeLink v{}", homelink_core::proto::VERSION)).size(11.5));
            if live {
                ui.spacing_mut().item_spacing.y = 3.0;
                // Some drivers put a stray character before the (R) sign.
                let encoder = state.encoder.replace('Â', "").replace(" MFT", "");
                ui.label(theme::muted(encoder).size(12.0));
                ui.label(theme::muted(format!("{:.1} Mbit/s", state.mbit_per_sec)).size(12.5));
                ui.label(theme::muted(format!("{:.0} frames per second", state.fps)).size(12.5));
                ui.label(theme::muted(format!("{} × {}", state.width, state.height)).size(12.5));
                theme::section(ui, "Video");
                ui.add_space(6.0);
            }
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, node: &NodeHandle, view: &ScreenView, snapshot: &Snapshot) {
        let state = view.state();
        // Files dropped anywhere on the window go to the PC being viewed.
        let dropped: Vec<std::path::PathBuf> =
            ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            node.send(Command::SendFiles { id: view.peer_id.clone(), paths: dropped });
        }
        let side = egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(if self.menu_open { 14 } else { 4 }));
        let width = if self.menu_open { MENU_WIDTH } else { MENU_CLOSED_WIDTH };
        egui::Panel::left(if self.menu_open { "viewer-menu" } else { "viewer-menu-strip" })
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(side)
            .show(ui, |ui| {
                if self.menu_open {
                    self.menu(ui, node, view, &state, snapshot);
                } else {
                    self.menu_strip(ui, node);
                }
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::from_rgb(6, 7, 10)))
            .show(ui, |ui| self.picture(ui, view, &state));
    }

    fn picture(&mut self, ui: &mut egui::Ui, view: &ScreenView, state: &homelink_core::screen::ViewState) {
        let ctx = ui.ctx().clone();

        // Upload the newest picture, if there is one.
        let ready = view.with_picture(|picture| {
            if picture.fresh && picture.rgba.len() == picture.width * picture.height * 4 {
                picture.fresh = false;
                let image = egui::ColorImage::from_rgba_premultiplied(
                    [picture.width, picture.height],
                    &picture.rgba,
                );
                match &mut self.texture {
                    Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        self.texture =
                            Some(ctx.load_texture("remote-screen", image, egui::TextureOptions::LINEAR));
                    }
                }
            }
            self.texture.is_some()
        });

        let space = ui.available_rect_before_wrap();
        let live = state.status == ViewStatus::Live && ready;
        let mut picture_rect = None;
        if let (true, Some(texture)) = (ready, &self.texture) {
            let size = texture.resolution_vec2();
            let rect = fit(space, size.x, size.y);
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            let tint = if live { Color32::WHITE } else { Color32::from_gray(90) };
            ui.painter().image(texture.id(), rect, uv, tint);
            picture_rect = Some(rect);
        }
        // Claim the area so clicks on it are ours and not the window's.
        let response = ui.allocate_rect(space, Sense::click_and_drag());

        let message = match &state.status {
            ViewStatus::Connecting => Some(format!("Connecting to {}...", view.peer_name)),
            ViewStatus::Live if !ready => Some("Waiting for the first picture...".to_string()),
            ViewStatus::Live => None,
            ViewStatus::Unavailable(reason) => {
                Some(format!("{} cannot show its screen right now.\n{reason}", view.peer_name))
            }
            ViewStatus::Ended(Some(reason)) => Some(format!("The connection ended: {reason}")),
            ViewStatus::Ended(None) => Some(format!("{} stopped sharing its screen.", view.peer_name)),
        };
        if let Some(message) = message {
            ui.painter().text(
                space.center(),
                egui::Align2::CENTER_CENTER,
                message,
                egui::FontId::proportional(18.0),
                Color32::WHITE,
            );
        }

        let controlling = self.control && live && !self.paused && ui.input(|i| i.focused);
        if controlling {
            // Text copied here since the last look goes to the other PC.
            if let Some(text) = homelink_screen::clipboard::changed_text() {
                view.send_clipboard(text);
            }
        }
        match picture_rect {
            Some(rect) if controlling => {
                self.mouse(ui, view, rect);
                if response.hovered() && rect.contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or(Pos2::ZERO)) {
                    ctx.set_cursor_icon(match state.cursor.as_str() {
                        // A hidden pointer would leave nothing to aim with here.
                        "hidden" => CursorIcon::Default,
                        kind => cursor_icon(kind),
                    });
                }
            }
            _ => self.release_buttons(view),
        }

        // Keyboard capture follows "controlling"; see keyhook for why it is
        // not simply left on.
        if controlling != keyhook::is_active() {
            if controlling {
                let target = view.clone();
                keyhook::start(Box::new(move |event| target.send_input(event)));
            } else {
                keyhook::stop();
            }
        }
    }

    fn release_buttons(&mut self, view: &ScreenView) {
        for button in self.held.drain(..) {
            view.send_input(InputEvent::MouseButton { button, down: false });
        }
    }

    fn mouse(&mut self, ui: &egui::Ui, view: &ScreenView, rect: Rect) {
        let place = |pos: Pos2| InputEvent::MouseMove {
            x: ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0),
            y: ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0),
        };
        let events = ui.input(|i| i.events.clone());
        let over = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
        // Many moves can arrive in one frame; only the last one before a
        // click or the end of the frame matters.
        let mut pending_move = None;
        for event in events {
            match event {
                egui::Event::PointerMoved(pos) => {
                    // While dragging, keep following the pointer outside the picture.
                    if rect.contains(pos) || !self.held.is_empty() {
                        pending_move = Some(place(pos));
                    }
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    let Some(index) = button_index(button) else { continue };
                    if pressed && rect.contains(pos) {
                        pending_move = None;
                        view.send_input(place(pos));
                        view.send_input(InputEvent::MouseButton { button: index, down: true });
                        self.held.push(index);
                    } else if !pressed && self.held.contains(&index) {
                        if let Some(last) = pending_move.take() {
                            view.send_input(last);
                        }
                        view.send_input(InputEvent::MouseButton { button: index, down: false });
                        self.held.retain(|held| *held != index);
                    }
                }
                egui::Event::MouseWheel { unit, delta, .. } if over => {
                    let notches = match unit {
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Point => delta / 50.0,
                        egui::MouseWheelUnit::Page => delta * 3.0,
                    };
                    view.send_input(InputEvent::MouseWheel { dx: notches.x, dy: notches.y });
                }
                _ => {}
            }
        }
        if let Some(last) = pending_move {
            view.send_input(last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_keeps_its_shape() {
        let space = Rect::from_min_size(Pos2::new(0.0, 30.0), egui::vec2(1000.0, 1000.0));
        let wide = fit(space, 1920.0, 1080.0);
        assert!((wide.width() - 1000.0).abs() < 0.01 && (wide.height() - 562.5).abs() < 0.01);
        assert!((wide.center().y - 530.0).abs() < 0.01);
        let tall = fit(space, 500.0, 2000.0);
        assert!((tall.height() - 1000.0).abs() < 0.01 && (tall.width() - 250.0).abs() < 0.01);
    }
}
