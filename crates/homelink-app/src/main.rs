// Release builds are a windowed app: no console window pops up behind the UI.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod headless;
mod install;
mod report;
mod service;
mod theme;
mod ui;
mod viewer;

use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use homelink_core::{store, NodeOptions};

const USAGE: &str = "\
HomeLink - connect the PCs on your home network

Usage: homelink [options]

  --headless          Run without a window (for a PC with no monitor).
                      Pairing is turned off in this mode.
  --data-dir <path>   Where the device identity and paired devices are stored.
  --port <number>     Preferred TCP port (default 47801).
  --send <id> <path>  Send a file or folder to a paired PC, then exit.
                      <id> is that PC's 9-digit ID. Runs without a window.
                      Repeat --send to send several items.
  --install           Set this PC up for unattended use: HomeLink then starts with
                      Windows, before anyone signs in, and can show the sign-in
                      screen. Asks for administrator rights.
  --uninstall         Undo --install.
  --view <id>         Open the window showing that paired PC's screen.
  --watch-only        Open remote screens without mouse and keyboard control.
  --no-remote-input   Other PCs may watch this PC's screen but not control it.
  --video-selftest    Capture, encode and decode this PC's screen for a few
                      seconds and print which encoder is used and how fast it is.
  --renderer <name>   How the window is drawn: auto (default), glow or wgpu.
                      auto uses glow (OpenGL) and switches to wgpu if that fails.
  --help              Show this text.
";

/// What this run of the program is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// The window, or the windowless device with --headless.
    Normal,
    /// Started by Windows as the background service.
    Service,
    /// Started by the service: the device itself, running as SYSTEM.
    Agent,
    Install,
    Uninstall,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RendererChoice {
    Auto,
    Wgpu,
    Glow,
}

struct Args {
    mode: Mode,
    headless: bool,
    video_selftest: bool,
    start_view: ui::StartView,
    /// Device ID and the paths to send to it, when started with --send.
    send: Option<(String, Vec<PathBuf>)>,
    renderer: RendererChoice,
    options: NodeOptions,
}

fn parse_args() -> Result<Option<Args>> {
    let mut mode = Mode::Normal;
    let mut headless = false;
    let mut video_selftest = false;
    let mut start_view = ui::StartView::default();
    let mut send: Option<(String, Vec<PathBuf>)> = None;
    let mut renderer = RendererChoice::Auto;
    let mut options = NodeOptions::new(store::default_data_dir());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--service" => mode = Mode::Service,
            "--agent" => mode = Mode::Agent,
            "--install" => mode = Mode::Install,
            "--uninstall" => mode = Mode::Uninstall,
            "--view" => {
                let id: String = args
                    .next()
                    .ok_or_else(|| anyhow!("--view needs a device ID"))?
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect();
                start_view.id = Some(id);
            }
            "--watch-only" => start_view.watch_only = true,
            "--no-remote-input" => options.allow_remote_input = false,
            "--video-selftest" => {
                video_selftest = true;
                headless = true;
            }
            "--data-dir" => {
                options.data_dir =
                    PathBuf::from(args.next().ok_or_else(|| anyhow!("--data-dir needs a path"))?);
            }
            "--port" => {
                let value = args.next().ok_or_else(|| anyhow!("--port needs a number"))?;
                options.tcp_port = value.parse().with_context(|| format!("bad port: {value}"))?;
            }
            "--send" => {
                let id: String = args
                    .next()
                    .ok_or_else(|| anyhow!("--send needs a device ID and a path"))?
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect();
                let path = PathBuf::from(
                    args.next().ok_or_else(|| anyhow!("--send needs a path after the ID"))?,
                );
                match &mut send {
                    Some((first, paths)) if *first == id => paths.push(path),
                    Some(_) => bail!("--send can only target one PC at a time"),
                    None => send = Some((id, vec![path])),
                }
                headless = true;
            }
            "--renderer" => {
                renderer = match args.next().as_deref() {
                    Some("auto") => RendererChoice::Auto,
                    Some("wgpu") => RendererChoice::Wgpu,
                    Some("glow") => RendererChoice::Glow,
                    _ => bail!("--renderer needs auto, wgpu or glow"),
                };
            }
            "--help" | "-h" => return Ok(None),
            "--version" | "-V" => {
                println!("HomeLink {}", homelink_core::proto::VERSION);
                std::process::exit(0);
            }
            other => bail!("unknown option: {other}\n\n{USAGE}"),
        }
    }
    if mode == Mode::Agent {
        // One identity for the whole PC, and files where every user can find them.
        headless = true;
        options.data_dir = service::data_dir();
        options.receive_dir = Some(service::receive_dir());
    }
    options.allow_pairing = !headless;
    Ok(Some(Args { mode, headless, video_selftest, start_view, send, renderer, options }))
}

/// Prints what this PC's video path can do. The lines also go to the log.
fn video_selftest() -> Result<()> {
    let report = homelink_screen::selftest::run(std::time::Duration::from_secs(4))?;
    for line in report.lines() {
        println!("{line}");
        tracing::info!("video self-test: {line}");
    }
    Ok(())
}

fn run(args: Args) -> Result<()> {
    if args.video_selftest {
        return video_selftest();
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    if args.headless {
        headless::run(runtime, args.options, args.send)
    } else {
        ui::run(runtime, args.options, args.renderer, args.start_view)
    }
}

fn main() {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return;
        }
        Err(e) => {
            report::fatal(&format!("{e:#}"), true);
            std::process::exit(2);
        }
    };
    match args.mode {
        Mode::Service => {
            report::init_named(&service::log_dir(), "service.log", false);
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "service starting");
            if let Err(e) = service::run() {
                report::fatal(&format!("{e:#}"), false);
                std::process::exit(1);
            }
            return;
        }
        Mode::Install | Mode::Uninstall => {
            report::init(&args.options.data_dir, true);
            match install::run(args.mode == Mode::Install) {
                Ok(Some(message)) => report::info(&message),
                // An elevated copy of this program is doing the work.
                Ok(None) => {}
                Err(e) => {
                    report::fatal(&format!("{e:#}"), true);
                    std::process::exit(1);
                }
            }
            return;
        }
        Mode::Normal | Mode::Agent => {}
    }
    let show_dialogs = !args.headless;
    // The window and the background service would be the same device twice.
    if args.mode == Mode::Normal && !args.headless && service::is_active() {
        report::info(
            "HomeLink is already running in the background on this PC, so the window is not needed.\n\n\
             To pair another PC or change the name, run uninstall.bat, use the window, \
             then run install.bat again.",
        );
        return;
    }
    // Before any window exists: real pixel coordinates on scaled displays.
    homelink_screen::init_process();
    if args.mode == Mode::Agent {
        report::init(&service::log_dir(), false);
    } else {
        report::init(&args.options.data_dir, show_dialogs);
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        mode = ?args.mode,
        headless = args.headless,
        renderer = ?args.renderer,
        "starting"
    );

    if let Err(e) = run(args) {
        report::fatal(&format!("{e:#}"), show_dialogs);
        std::process::exit(1);
    }
}
