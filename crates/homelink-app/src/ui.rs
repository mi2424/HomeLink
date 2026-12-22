//! The main window: this device's ID and pairing code, the list of other
//! devices, and the file transfers.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use eframe::egui::{self, Align, Layout, RichText};
use homelink_core::proto::DEFAULT_TCP_PORT;
use homelink_core::{
    node, util, Command, NodeHandle, NodeOptions, PeerView, SessionState, Snapshot, TransferState,
    TransferView,
};

use crate::theme::{self, ACCENT, AMBER, GREEN, MUTED, RED};
use crate::update::{self, AfterInstall, Updater};
use crate::viewer::Viewer;
use crate::{report, RendererChoice};

/// What the window does about remote screens when it opens.
#[derive(Default)]
pub struct StartView {
    /// View this device's screen straight away.
    pub id: Option<String>,
    /// Open remote screens with mouse and keyboard control switched off.
    pub watch_only: bool,
    /// Open the "Get files" window on this device, at `browse_path`.
    pub browse: Option<String>,
    pub browse_path: String,
    /// This run was started by the previous version after it updated itself.
    pub updated: bool,
}

pub fn run(
    runtime: tokio::runtime::Runtime,
    options: NodeOptions,
    choice: RendererChoice,
    start: StartView,
    auto_update: bool,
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
            .with_inner_size([600.0, 780.0])
            .with_min_inner_size([480.0, 460.0])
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
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let node = runtime
                .block_on(node::start(options, Arc::new(move || ctx.request_repaint())))?;
            if let Some(id) = start.id {
                node.send(Command::ViewScreen { id });
            }
            let updater = auto_update.then(|| {
                update::clean_up();
                let watched = node.clone();
                let ctx = cc.egui_ctx.clone();
                Updater::start(
                    Duration::from_secs(4),
                    AfterInstall::Relaunch,
                    move || update::is_idle(&watched.snapshot()),
                    move || ctx.request_repaint(),
                )
            });
            if let Some(id) = start.browse {
                node.send(Command::Browse { id: id.replace(' ', ""), path: start.browse_path });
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
                browser: Default::default(),
                updater,
                updated: start.updated,
                asked_check: false,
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
    /// The "Get files" window.
    browser: crate::files::Browser,
    /// Looks for newer versions; `None` when that is switched off.
    updater: Option<Updater>,
    /// This run is the new version, just started by the old one.
    updated: bool,
    /// The user pressed "Check for updates" in this run.
    asked_check: bool,
}

/// Accepts "192.168.1.20" (default port) or "192.168.1.20:47801".
fn parse_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    text.parse::<SocketAddr>()
        .ok()
        .or_else(|| text.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, DEFAULT_TCP_PORT)))
}

pub fn human_bytes(bytes: u64) -> String {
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

/// A large number shown in groups, under a small caption.
fn big_number(ui: &mut egui::Ui, caption: &str, digits: &str, color: egui::Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        theme::section(ui, caption);
        ui.label(RichText::new(digits).monospace().size(26.0).color(color));
    });
}

impl App {
    fn this_device(&mut self, ui: &mut egui::Ui, name: &str, id: &str, code: Option<&str>) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::pc_icon(ui, 40.0, ACCENT);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    theme::section(ui, "This PC");
                    match &mut self.rename {
                        Some(text) => {
                            let mut close = false;
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(text).desired_width(180.0));
                                if ui.add(theme::primary("Save")).clicked() {
                                    self.node.send(Command::Rename { name: text.clone() });
                                    close = true;
                                } else if ui.button("Cancel").clicked() {
                                    close = true;
                                }
                            });
                            if close {
                                self.rename = None;
                            }
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.label(theme::bold(name).size(18.0));
                                if ui.add(theme::quiet("Rename")).clicked() {
                                    self.rename = Some(name.to_string());
                                }
                            });
                        }
                    }
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                big_number(ui, "ID", &util::format_id(id), theme::TEXT);
                if let Some(code) = code {
                    ui.add_space(28.0);
                    big_number(ui, "Pairing code", &format!("{} {}", &code[..3], &code[3..]), ACCENT);
                    ui.with_layout(Layout::right_to_left(Align::BOTTOM), |ui| {
                        if ui.button("New code").clicked() {
                            self.node.send(Command::NewPairingCode);
                        }
                    });
                }
            });
            if code.is_some() {
                ui.label(theme::muted("To pair, type this code on the other PC. Each code works once.").size(12.5));
            }
        });
    }

    fn device_row(&mut self, ui: &mut egui::Ui, peer: &PeerView) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::pc_icon(ui, 40.0, if peer.online { GREEN } else { MUTED });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(theme::bold(&peer.name).size(16.5));
                    let mut line = util::format_id(&peer.id);
                    if let Some(addr) = peer.addr {
                        line.push_str(&format!("   ·   {}", addr.ip()));
                    }
                    if let Some(version) = &peer.version {
                        line.push_str(&format!("   ·   v{version}"));
                    }
                    ui.label(theme::muted(line).monospace().size(12.5));
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if peer.paired {
                        theme::chip(ui, "Paired", ACCENT);
                    } else {
                        theme::chip(ui, "Not paired", AMBER);
                    }
                    if peer.online {
                        theme::chip(ui, "Online", GREEN);
                    } else {
                        theme::chip(ui, "Offline", MUTED);
                    }
                });
            });

            match &peer.session {
                SessionState::Idle => {}
                SessionState::Connecting => {
                    ui.label(theme::muted("Connecting..."));
                }
                SessionState::Connected { rtt_ms } => {
                    let text = match rtt_ms {
                        Some(ms) => format!("Connected, encrypted  ·  {ms:.1} ms"),
                        None => "Connected, encrypted".to_string(),
                    };
                    ui.horizontal(|ui| {
                        theme::dot(ui, GREEN);
                        ui.colored_label(GREEN, text);
                    });
                }
                SessionState::Failed(reason) => {
                    ui.colored_label(RED, format!("Could not connect: {reason}"));
                }
            }
            if peer.connected_to_us {
                ui.label(theme::muted("This PC is connected to it too."));
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if peer.paired {
                    let reachable = peer.addr.is_some();
                    if ui.add_enabled(reachable, theme::primary("View screen")).clicked() {
                        self.node.send(Command::ViewScreen { id: peer.id.clone() });
                    }
                    if ui.add_enabled(reachable, egui::Button::new("Send files")).clicked() {
                        if let Some(paths) =
                            rfd::FileDialog::new().set_title("Choose files to send").pick_files()
                        {
                            self.node.send(Command::SendFiles { id: peer.id.clone(), paths });
                        }
                    }
                    if ui.add_enabled(reachable, egui::Button::new("Send folder")).clicked() {
                        if let Some(folder) =
                            rfd::FileDialog::new().set_title("Choose a folder to send").pick_folder()
                        {
                            self.node
                                .send(Command::SendFiles { id: peer.id.clone(), paths: vec![folder] });
                        }
                    }
                    if ui
                        .add_enabled(reachable, egui::Button::new("Get files"))
                        .on_hover_text("Look in this PC's folders and copy files from it")
                        .clicked()
                    {
                        self.node.send(Command::Browse { id: peer.id.clone(), path: String::new() });
                    }
                    if !peer.online && peer.can_wake && ui.button("Wake up").clicked() {
                        self.node.send(Command::Wake { id: peer.id.clone() });
                    }
                    let active = matches!(
                        peer.session,
                        SessionState::Connecting | SessionState::Connected { .. }
                    );
                    if active {
                        if ui.add(theme::quiet("Disconnect")).clicked() {
                            self.node.send(Command::Disconnect { id: peer.id.clone() });
                        }
                    } else if ui.add_enabled(reachable, theme::quiet("Test connection")).clicked() {
                        self.node.send(Command::Connect { id: peer.id.clone() });
                    }
                    if ui.add(theme::quiet("Forget")).clicked() {
                        self.node.send(Command::Forget { id: peer.id.clone() });
                    }
                } else if let Some(code) = self.pair_codes.get_mut(&peer.id) {
                    let edit = ui.add(
                        egui::TextEdit::singleline(code)
                            .desired_width(120.0)
                            .hint_text("6-digit code"),
                    );
                    let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.add(theme::primary("Pair")).clicked() || entered {
                        self.node.send(Command::Pair { id: peer.id.clone(), code: code.clone() });
                        self.pair_codes.remove(&peer.id);
                    } else if ui.button("Cancel").clicked() {
                        self.pair_codes.remove(&peer.id);
                    }
                } else if ui.add(theme::primary("Pair")).clicked() {
                    self.pair_codes.insert(peer.id.clone(), String::new());
                }
            });
        });
    }

    /// One line under the title while an update is found, running or just done.
    fn update_line(&mut self, ui: &mut egui::Ui) {
        let status = self.updater.as_ref().map(|u| u.status()).unwrap_or(update::Status::Quiet);
        let (color, text) = match status {
            // The routine checks stay silent; only a check the user asked for answers.
            update::Status::Checking if self.asked_check => (MUTED, "Looking for a newer version...".to_string()),
            update::Status::UpToDate if self.asked_check => (GREEN, "This is the newest version.".to_string()),
            update::Status::Unreachable(reason) if self.asked_check => {
                (AMBER, format!("Could not look for updates: {reason}"))
            }
            _ if self.updated => (GREEN, format!("Updated to version {}.", homelink_core::proto::VERSION)),
            update::Status::Quiet
            | update::Status::Checking
            | update::Status::UpToDate
            | update::Status::Unreachable(_) => return,
            update::Status::Waiting { version } => {
                (ACCENT, format!("Version {version} is available. It installs as soon as nothing is running."))
            }
            update::Status::Downloading { version, percent } => {
                (ACCENT, format!("Downloading version {version}...  {percent}%"))
            }
            update::Status::Restarting { version } => (ACCENT, format!("Restarting as version {version}...")),
            update::Status::Failed(reason) => (AMBER, reason),
        };
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            theme::dot(ui, color);
            ui.colored_label(color, text);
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
        theme::card(ui, |ui| {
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
                    if ui.add(theme::primary(&peer.name)).clicked() {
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
        theme::card(ui, |ui| {
            let direction = if t.incoming { "From" } else { "To" };
            ui.horizontal(|ui| {
                ui.label(theme::bold(&t.label));
                ui.label(theme::muted(format!("{direction} {}", t.peer_name)));
            });
            let fraction = if t.total > 0 { t.done as f32 / t.total as f32 } else { 0.0 };
            let amount = format!("{} of {}", human_bytes(t.done), human_bytes(t.total));

            match &t.state {
                TransferState::Preparing => {
                    ui.label("Looking at the files...");
                }
                TransferState::Running => {
                    ui.add(egui::ProgressBar::new(fraction).show_percentage().fill(ACCENT).desired_height(14.0));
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
            theme::section(ui, "File transfers");
            let any_finished = snapshot.transfers.iter().any(|t| {
                !matches!(t.state, TransferState::Preparing | TransferState::Running)
            });
            if any_finished && ui.add(theme::quiet("Clear finished")).clicked() {
                self.node.send(Command::ClearTransfers);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Received files are saved in:").weak());
            ui.label(RichText::new(snapshot.receive_dir.display().to_string()).weak());
            if ui.add(theme::quiet("Open")).clicked() {
                open_in_explorer(&snapshot.receive_dir);
            }
            if ui.add(theme::quiet("Change")).clicked() {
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
                    "Nothing yet. Use \"Send files\" on a paired PC, or drop files on this window.",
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
                // With the "Get files" window open, clicks belong to it and not to the other PC.
                viewer.paused = snapshot.browse.is_some();
                viewer.show(ui, &self.node, view, &snapshot);
                self.browser.show(&ctx, &self.node, &snapshot);
                return;
            }
            None => {
                if let Some(mut old) = self.viewer.take() {
                    old.close(&ctx);
                }
            }
        }

        let page = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(18, 14));
        egui::CentralPanel::default().frame(page).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::logo(ui, 30.0);
                    ui.label(theme::bold("HomeLink").size(21.0));
                    theme::chip(ui, &format!("v{}", homelink_core::proto::VERSION), MUTED);
                    if let Some(updater) = &self.updater {
                        if ui.add(theme::quiet("Check for updates")).clicked() {
                            self.asked_check = true;
                            self.updated = false;
                            updater.check_now();
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(theme::muted("Encrypted  ·  home network only").size(12.5));
                    });
                });
                self.update_line(ui);
                ui.add_space(6.0);
                self.this_device(
                    ui,
                    &snapshot.my_name,
                    &snapshot.my_id,
                    snapshot.pairing_code.as_deref(),
                );
                if let Some(name) = &snapshot.shared_with {
                    egui::Frame::new()
                        .fill(RED.gamma_multiply(0.14))
                        .stroke(egui::Stroke::new(1.0, RED.gamma_multiply(0.6)))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                theme::dot(ui, RED);
                                ui.label(theme::bold(format!("{name} is viewing this screen")));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.button("Stop").clicked() {
                                        self.node.send(Command::StopSharing);
                                    }
                                });
                            });
                        });
                } else if let Some(notice) = &snapshot.notice {
                    ui.label(theme::muted(notice));
                }

                ui.add_space(10.0);
                self.dropped_files(ui, &snapshot);
                theme::section(ui, "Other PCs on this network");
                if snapshot.peers.is_empty() {
                    theme::card(ui, |ui| {
                        ui.label(theme::muted(
                            "No other PCs found yet. Start HomeLink on the other PC; \
                             it will appear here by itself.",
                        ));
                    });
                }
                for peer in &snapshot.peers {
                    self.device_row(ui, peer);
                }
                self.add_by_address(ui);

                ui.add_space(14.0);
                self.transfers(ui, &snapshot);
            });
        });
        self.browser.show(&ctx, &self.node, &snapshot);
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
