//! The main window: this device's ID and pairing code, and the list of other devices.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use eframe::egui::{self, Color32, RichText};
use homelink_core::proto::DEFAULT_TCP_PORT;
use homelink_core::{node, util, Command, NodeHandle, NodeOptions, PeerView, SessionState};

use crate::{report, RendererChoice};

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const GRAY: Color32 = Color32::from_rgb(130, 130, 130);
const RED: Color32 = Color32::from_rgb(218, 54, 51);

pub fn run(
    runtime: tokio::runtime::Runtime,
    options: NodeOptions,
    choice: RendererChoice,
) -> Result<()> {
    // OpenGL is the default: the Vulkan driver of some Intel graphics chips
    // crashes the whole process inside wgpu, which no error handling can catch.
    let renderer = match choice {
        RendererChoice::Auto | RendererChoice::Glow => eframe::Renderer::Glow,
        RendererChoice::Wgpu => {
            // Keep wgpu on DirectX 12 for the same reason, unless the user chose otherwise.
            if std::env::var_os("WGPU_BACKEND").is_none() {
                // SAFETY: Windows sets environment variables through a thread-safe
                // system call; the data race this is marked unsafe for is a Unix issue.
                unsafe { std::env::set_var("WGPU_BACKEND", "dx12") };
            }
            eframe::Renderer::Wgpu
        }
    };
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("HomeLink")
            .with_inner_size([540.0, 660.0])
            .with_min_inner_size([420.0, 420.0]),
        renderer,
        ..Default::default()
    };
    // If OpenGL cannot start, the app restarts itself with the wgpu renderer.
    // That switch is only allowed until the first frame is on screen.
    report::allow_renderer_switch(choice == RendererChoice::Auto);
    tracing::info!(?renderer, "opening the window");
    let result = eframe::run_native(
        "HomeLink",
        native,
        Box::new(move |cc| {
            // The node wakes the window whenever a device appears or a state changes.
            let ctx = cc.egui_ctx.clone();
            let node = runtime
                .block_on(node::start(options, Arc::new(move || ctx.request_repaint())))?;
            Ok(Box::new(App {
                first_frame: true,
                node,
                _runtime: runtime,
                pair_codes: HashMap::new(),
                rename: None,
                add_address: String::new(),
                add_error: None,
            }))
        }),
    );
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::error!("window failed with {renderer:?}: {e}");
            if report::take_renderer_switch() && report::restart_with_other_renderer() {
                return Ok(());
            }
            Err(anyhow!("The window could not be opened: {e}"))
        }
    }
}

struct App {
    first_frame: bool,
    node: NodeHandle,
    /// Keeps the background tasks alive for as long as the window exists.
    _runtime: tokio::runtime::Runtime,
    /// Code being typed for each device whose "Pair" box is open.
    pair_codes: HashMap<String, String>,
    rename: Option<String>,
    add_address: String,
    add_error: Option<String>,
}

/// Accepts "192.168.1.20" (default port) or "192.168.1.20:47801".
fn parse_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    text.parse::<SocketAddr>()
        .ok()
        .or_else(|| text.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, DEFAULT_TCP_PORT)))
}

fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

impl App {
    fn this_device(&mut self, ui: &mut egui::Ui, name: &str, id: &str, code: Option<&str>) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("This PC").strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Name:");
                match &mut self.rename {
                    Some(text) => {
                        ui.add(egui::TextEdit::singleline(text).desired_width(180.0));
                        if ui.button("Save").clicked() {
                            self.node.send(Command::Rename { name: text.clone() });
                            self.rename = None;
                        } else if ui.button("Cancel").clicked() {
                            self.rename = None;
                        }
                    }
                    None => {
                        ui.label(RichText::new(name).strong());
                        if ui.small_button("Rename").clicked() {
                            self.rename = Some(name.to_string());
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("ID:");
                ui.label(RichText::new(util::format_id(id)).monospace().size(20.0));
            });
            if let Some(code) = code {
                ui.horizontal(|ui| {
                    ui.label("Pairing code:");
                    let spaced = format!("{} {}", &code[..3], &code[3..]);
                    ui.label(RichText::new(spaced).monospace().size(20.0));
                    if ui.small_button("New code").clicked() {
                        self.node.send(Command::NewPairingCode);
                    }
                });
                ui.label(
                    RichText::new("To pair, type this code on the other PC. Each code works once.")
                        .weak(),
                );
            }
        });
    }

    fn device_row(&mut self, ui: &mut egui::Ui, peer: &PeerView) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                status_dot(ui, if peer.online { GREEN } else { GRAY });
                ui.label(RichText::new(&peer.name).strong().size(15.0));
                ui.label(RichText::new(util::format_id(&peer.id)).monospace().weak());
            });

            let mut status = vec![if peer.online { "Online" } else { "Offline" }.to_string()];
            status.push(if peer.paired { "Paired" } else { "Not paired" }.to_string());
            if let Some(addr) = peer.addr {
                status.push(addr.ip().to_string());
            }
            if peer.connected_to_us {
                status.push("connected to this PC".to_string());
            }
            ui.label(RichText::new(status.join("  ·  ")).weak());

            match &peer.session {
                SessionState::Idle => {}
                SessionState::Connecting => {
                    ui.label("Connecting...");
                }
                SessionState::Connected { rtt_ms } => {
                    let text = match rtt_ms {
                        Some(ms) => format!("Connected, encrypted  ·  {ms:.1} ms"),
                        None => "Connected, encrypted".to_string(),
                    };
                    ui.colored_label(GREEN, text);
                }
                SessionState::Failed(reason) => {
                    ui.colored_label(RED, format!("Could not connect: {reason}"));
                }
            }

            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if peer.paired {
                    let active = matches!(
                        peer.session,
                        SessionState::Connecting | SessionState::Connected { .. }
                    );
                    if active {
                        if ui.button("Disconnect").clicked() {
                            self.node.send(Command::Disconnect { id: peer.id.clone() });
                        }
                    } else if ui
                        .add_enabled(peer.addr.is_some(), egui::Button::new("Connect"))
                        .clicked()
                    {
                        self.node.send(Command::Connect { id: peer.id.clone() });
                    }
                    if ui.button("Forget").clicked() {
                        self.node.send(Command::Forget { id: peer.id.clone() });
                    }
                } else if let Some(code) = self.pair_codes.get_mut(&peer.id) {
                    let edit = ui.add(
                        egui::TextEdit::singleline(code)
                            .desired_width(110.0)
                            .hint_text("6-digit code"),
                    );
                    let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Pair").clicked() || entered {
                        self.node.send(Command::Pair { id: peer.id.clone(), code: code.clone() });
                        self.pair_codes.remove(&peer.id);
                    } else if ui.button("Cancel").clicked() {
                        self.pair_codes.remove(&peer.id);
                    }
                } else if ui.button("Pair...").clicked() {
                    self.pair_codes.insert(peer.id.clone(), String::new());
                }
            });
        });
    }

    fn add_by_address(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Not in the list? Add by IP:");
            ui.add(
                egui::TextEdit::singleline(&mut self.add_address)
                    .desired_width(130.0)
                    .hint_text("192.168.1.20"),
            );
            if ui.button("Add").clicked() {
                match parse_address(&self.add_address) {
                    Some(addr) => {
                        self.node.send(Command::AddByAddress { addr });
                        self.add_address.clear();
                        self.add_error = None;
                    }
                    None => self.add_error = Some("That is not an IP address.".to_string()),
                }
            }
        });
        if let Some(error) = &self.add_error {
            ui.colored_label(RED, error);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.first_frame {
            self.first_frame = false;
            // The renderer works, so later failures are real errors.
            report::allow_renderer_switch(false);
            tracing::info!("window is up");
        }
        let snapshot = self.node.snapshot();
        // Forget half-typed codes for devices that are gone or already paired.
        self.pair_codes
            .retain(|id, _| snapshot.peers.iter().any(|p| &p.id == id && !p.paired));

        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("HomeLink");
            ui.add_space(8.0);
            self.this_device(
                ui,
                &snapshot.my_name,
                &snapshot.my_id,
                snapshot.pairing_code.as_deref(),
            );

            ui.add_space(12.0);
            ui.label(RichText::new("Other PCs on this network").strong());
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .max_height((ui.available_height() - 70.0).max(80.0))
                .show(ui, |ui| {
                    if snapshot.peers.is_empty() {
                        ui.label(
                            RichText::new(
                                "No other PCs found yet. Start HomeLink on the other PC; \
                                 it will appear here by itself.",
                            )
                            .weak(),
                        );
                    }
                    for peer in &snapshot.peers {
                        self.device_row(ui, peer);
                        ui.add_space(4.0);
                    }
                });

            ui.add_space(8.0);
            ui.separator();
            self.add_by_address(ui);
            if let Some(notice) = &snapshot.notice {
                ui.add_space(4.0);
                ui.label(notice);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ip_with_and_without_port() {
        assert_eq!(
            parse_address(" 192.168.1.20 "),
            Some(SocketAddr::from(([192, 168, 1, 20], DEFAULT_TCP_PORT)))
        );
        assert_eq!(
            parse_address("192.168.1.20:5000"),
            Some(SocketAddr::from(([192, 168, 1, 20], 5000)))
        );
        assert_eq!(parse_address("my-pc"), None);
    }
}
