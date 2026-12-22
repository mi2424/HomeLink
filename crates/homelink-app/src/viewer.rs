//! The remote screen view: draws the other PC's screen and sends this PC's
//! mouse and keyboard to it.

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, RichText, Sense};
use homelink_core::screen::{ScreenView, ViewStatus};
use homelink_core::{Command, NodeHandle};
use homelink_screen::input::InputEvent;
use homelink_screen::keyhook;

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
}

const QUALITIES: [&str; 3] = ["Light", "Normal", "Sharpest"];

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

    pub fn show(&mut self, ui: &mut egui::Ui, node: &NodeHandle, view: &ScreenView) {
        let state = view.state();
        let ctx = ui.ctx().clone();

        ui.horizontal(|ui| {
            if ui.button("< Back").clicked() {
                node.send(Command::CloseScreen);
            }
            ui.label(RichText::new(&view.peer_name).strong());
            ui.separator();
            ui.checkbox(&mut self.control, "Control mouse and keyboard");
            let label = if self.fullscreen { "Exit full screen" } else { "Full screen" };
            if ui.button(label).clicked() {
                self.fullscreen = !self.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            if state.status == ViewStatus::Live {
                if state.monitors > 1 {
                    let mut chosen = state.monitor;
                    egui::ComboBox::from_id_salt("monitor")
                        .selected_text(format!("Monitor {}", state.monitor + 1))
                        .width(90.0)
                        .show_ui(ui, |ui| {
                            for index in 0..state.monitors {
                                ui.selectable_value(&mut chosen, index, format!("Monitor {}", index + 1));
                            }
                        });
                    if chosen != state.monitor {
                        self.release_buttons(view);
                        view.select_monitor(chosen);
                    }
                }
                let mut quality = self.quality;
                egui::ComboBox::from_id_salt("quality")
                    .selected_text(format!("Quality: {}", QUALITIES[quality as usize]))
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for (level, name) in QUALITIES.iter().enumerate() {
                            ui.selectable_value(&mut quality, level as u8, *name);
                        }
                    });
                if quality != self.quality {
                    self.quality = quality;
                    view.set_quality(quality);
                }
                if self.control
                    && ui.button("Ctrl+Alt+Del").on_hover_text("Works when HomeLink is installed (install.bat) on the other PC").clicked()
                {
                    view.send_ctrl_alt_del();
                }
                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{}x{}  ·  {:.0} fps  ·  {:.1} Mbit/s  ·  {}",
                        state.width, state.height, state.fps, state.mbit_per_sec, state.encoder
                    ))
                    .weak(),
                );
            }
        });
        ui.add_space(2.0);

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
        ui.painter().rect_filled(space, 0.0, Color32::from_gray(16));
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

        let controlling = self.control && live && ui.input(|i| i.focused);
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
