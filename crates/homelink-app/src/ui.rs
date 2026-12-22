//! The main window: this device's ID and pairing code, the list of other
//! devices, and the file transfers.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use eframe::egui::{self, Color32, RichText};
use homelink_core::proto::DEFAULT_TCP_PORT;
use homelink_core::{
    node, util, Command, NodeHandle, NodeOptions, PeerView, SessionState, Snapshot, TransferState,
    TransferView,
};

use crate::viewer::Viewer;
use crate::{report, RendererChoice};

const GREEN: Color32 = Color32::from_rgb(46, 160, 67);
const GRAY: Color32 = Color32::from_rgb(130, 130, 130);
const RED: Color32 = Color32::from_rgb(218, 54, 51);

/// What the window does about remote screens when it opens.
#[derive(Default)]
pub struct StartView {
    /// View this device's screen straight away.
    pub id: Option<String>,
    /// Open remote screens with mouse and keyboard control switched off.
    pub watch_only: bool,
}

pub fn run(
    runtime: tokio::runtime::Runtime,
    options: NodeOptions,
    choice: RendererChoice,
    start: StartView,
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
            .with_inner_size([560.0, 720.0])
            .with_min_inner_size([440.0, 420.0])
            .with_drag_and_drop(true),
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
            if let Some(id) = start.id {
                node.send(Command::ViewScreen { id });
            }
            Ok(Box::new(App {
                first_frame: true,
                node,
                _runtime: runtime,
                pair_codes: HashMap::new(),
                rename: None,
                add_address: String::new(),
                add_error: None,
                dropped: Vec::new(),
                viewer: None,
                watch_only: start.watch_only,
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
    /// Files dropped on the window, waiting for the user to pick a device.
    dropped: Vec<PathBuf>,
    /// The remote screen view, while one is open.
    viewer: Option<Viewer>,
    watch_only: bool,
}

/// Accepts "192.168.1.20" (default port) or "192.168.1.20:47801".
fn parse_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    text.parse::<SocketAddr>()
        .ok()
        .or_else(|| text.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, DEFAULT_TCP_PORT)))
}

fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / KB / KB)
    } else {
        format!("{:.2} GB", b / KB / KB / KB)
    }
}

fn human_time(seconds: f64) -> String {
    let s = seconds.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

fn open_in_explorer(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    if let Err(e) = std::process::Command::new("explorer").arg(path).spawn() {
        tracing::warn!("cannot open {}: {e}", path.display());
    }
}

fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

fn group<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::group(ui.style())
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

impl App {
    fn this_device(&mut self, ui: &mut egui::Ui, name: &str, id: &str, code: Option<&str>) {
        group(ui, |ui| {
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
        group(ui, |ui| {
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
            ui.horizontal_wrapped(|ui| {
                if peer.paired {
                    let reachable = peer.addr.is_some();
                    if ui.add_enabled(reachable, egui::Button::new("View screen")).clicked() {
                        self.node.send(Command::ViewScreen { id: peer.id.clone() });
                    }
                    if ui.add_enabled(reachable, egui::Button::new("Send files...")).clicked() {
                        if let Some(paths) =
                            rfd::FileDialog::new().set_title("Choose files to send").pick_files()
                        {
                            self.node.send(Command::SendFiles { id: peer.id.clone(), paths });
                        }
                    }
                    if ui.add_enabled(reachable, egui::Button::new("Send folder...")).clicked() {
                        if let Some(folder) =
                            rfd::FileDialog::new().set_title("Choose a folder to send").pick_folder()
                        {
                            self.node
                                .send(Command::SendFiles { id: peer.id.clone(), paths: vec![folder] });
                        }
                    }
                    let active = matches!(
                        peer.session,
                        SessionState::Connecting | SessionState::Connected { .. }
                    );
                    if active {
                        if ui.button("Disconnect").clicked() {
                            self.node.send(Command::Disconnect { id: peer.id.clone() });
                        }
                    } else if ui
                        .add_enabled(reachable, egui::Button::new("Test connection"))
                        .clicked()
                    {
                        self.node.send(Command::Connect { id: peer.id.clone() });
                    }
                    if !peer.online && peer.can_wake && ui.button("Wake up").clicked() {
                        self.node.send(Command::Wake { id: peer.id.clone() });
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

    /// Files dropped on the window: with one paired PC they go straight to it,
    /// otherwise the user picks which PC gets them.
    fn dropped_files(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let new: Vec<PathBuf> =
            ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !new.is_empty() {
            self.dropped = new;
        }
        if self.dropped.is_empty() {
            return;
        }
        let targets: Vec<&PeerView> =
            snapshot.peers.iter().filter(|p| p.paired && p.addr.is_some()).collect();
        if let [only] = targets.as_slice() {
            let paths = std::mem::take(&mut self.dropped);
            self.node.send(Command::SendFiles { id: only.id.clone(), paths });
            return;
        }
        group(ui, |ui| {
            if targets.is_empty() {
                ui.label("Pair with another PC first, then drop the files again.");
                if ui.button("OK").clicked() {
                    self.dropped.clear();
                }
                return;
            }
            ui.label(format!("Send {} dropped item(s) to:", self.dropped.len()));
            ui.horizontal_wrapped(|ui| {
                for peer in targets {
                    if ui.button(&peer.name).clicked() {
                        let paths = std::mem::take(&mut self.dropped);
                        self.node.send(Command::SendFiles { id: peer.id.clone(), paths });
                    }
                }
                if ui.button("Cancel").clicked() {
                    self.dropped.clear();
                }
            });
        });
        ui.add_space(8.0);
    }

    fn transfer_row(&mut self, ui: &mut egui::Ui, t: &TransferView) {
        group(ui, |ui| {
            let direction = if t.incoming { "From" } else { "To" };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&t.label).strong());
                ui.label(RichText::new(format!("{direction} {}", t.peer_name)).weak());
            });
            let fraction = if t.total > 0 { t.done as f32 / t.total as f32 } else { 0.0 };
            let amount = format!("{} of {}", human_bytes(t.done), human_bytes(t.total));

            match &t.state {
                TransferState::Preparing => {
                    ui.label("Looking at the files...");
                }
                TransferState::Running => {
                    ui.add(egui::ProgressBar::new(fraction).show_percentage());
                    let mut line = amount;
                    if t.bytes_per_sec > 1.0 {
                        line.push_str(&format!("  ·  {}/s", human_bytes(t.bytes_per_sec as u64)));
                        let left = t.total.saturating_sub(t.done) as f64 / t.bytes_per_sec;
                        line.push_str(&format!("  ·  {} left", human_time(left)));
                    }
                    ui.label(RichText::new(line).weak());
                }
                TransferState::Done { skipped } => {
                    let done = format!("Finished  ·  {}", human_bytes(t.total));
                    if skipped.is_empty() {
                        ui.colored_label(GREEN, done);
                    } else {
                        ui.colored_label(GREEN, done);
                        ui.colored_label(
                            RED,
                            format!("{} item(s) could not be read and were left out", skipped.len()),
                        )
                        .on_hover_text(skipped.join("\n"));
                    }
                }
                TransferState::Failed(reason) => {
                    ui.colored_label(RED, format!("Stopped at {amount}: {reason}"));
                    ui.label(
                        RichText::new("Send it again to continue from where it stopped.").weak(),
                    );
                }
                TransferState::Cancelled => {
                    ui.label(format!("Cancelled at {amount}"));
                }
            }

            ui.horizontal(|ui| {
                if matches!(t.state, TransferState::Preparing | TransferState::Running)
                    && ui.button("Cancel").clicked()
                {
                    self.node.send(Command::CancelTransfer { id: t.id });
                }
                if let Some(folder) = &t.folder {
                    if ui.button("Open folder").clicked() {
                        open_in_explorer(folder);
                    }
                }
            });
        });
    }

    fn transfers(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("File transfers").strong());
            let any_finished = snapshot.transfers.iter().any(|t| {
                !matches!(t.state, TransferState::Preparing | TransferState::Running)
            });
            if any_finished && ui.small_button("Clear finished").clicked() {
                self.node.send(Command::ClearTransfers);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Received files are saved in:").weak());
            ui.label(RichText::new(snapshot.receive_dir.display().to_string()).weak());
            if ui.small_button("Open").clicked() {
                open_in_explorer(&snapshot.receive_dir);
            }
            if ui.small_button("Change...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Choose where received files are saved")
                    .pick_folder()
                {
                    self.node.send(Command::SetReceiveDir { path });
                }
            }
        });
        ui.add_space(4.0);
        if snapshot.transfers.is_empty() {
            ui.label(
                RichText::new(
                    "Nothing yet. Use \"Send files...\" on a paired PC, or drop files on this window.",
                )
                .weak(),
            );
        }
        for transfer in &snapshot.transfers {
            self.transfer_row(ui, transfer);
            ui.add_space(4.0);
        }
    }

    fn add_by_address(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Not in the list? Add by IP:").weak());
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

        // A remote screen takes over the whole window while it is open.
        let ctx = ui.ctx().clone();
        match &snapshot.screen {
            Some(view) => {
                if self.viewer.as_ref().is_some_and(|v| !v.is_for(view)) {
                    if let Some(mut old) = self.viewer.take() {
                        old.close(&ctx);
                    }
                }
                let viewer = self.viewer.get_or_insert_with(|| Viewer::new(view, &ctx, !self.watch_only));
                egui::CentralPanel::default().show(ui, |ui| viewer.show(ui, &self.node, view));
                return;
            }
            None => {
                if let Some(mut old) = self.viewer.take() {
                    old.close(&ctx);
                }
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.heading("HomeLink");
                ui.add_space(8.0);
                self.this_device(
                    ui,
                    &snapshot.my_name,
                    &snapshot.my_id,
                    snapshot.pairing_code.as_deref(),
                );
                if let Some(name) = &snapshot.shared_with {
                    ui.add_space(4.0);
                    group(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_dot(ui, RED);
                            ui.label(
                                RichText::new(format!("{name} is viewing this screen")).strong(),
                            );
                            if ui.button("Stop").clicked() {
                                self.node.send(Command::StopSharing);
                            }
                        });
                    });
                } else if let Some(notice) = &snapshot.notice {
                    ui.add_space(4.0);
                    ui.label(notice);
                }

                ui.add_space(12.0);
                self.dropped_files(ui, &snapshot);
                ui.label(RichText::new("Other PCs on this network").strong());
                ui.add_space(4.0);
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
                self.add_by_address(ui);

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(4.0);
                self.transfers(ui, &snapshot);
            });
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

    #[test]
    fn formats_sizes_and_times() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
        assert_eq!(human_time(42.2), "42 s");
        assert_eq!(human_time(125.0), "2 min 5 s");
        assert_eq!(human_time(3720.0), "1 h 2 min");
    }
}
