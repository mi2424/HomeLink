// Release builds are a windowed app: no console window pops up behind the UI.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod headless;
mod report;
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
  --view <id>         Open the window showing that paired PC's screen.
  --watch-only        Open remote screens without mouse and keyboard control.
  --no-remote-input   Other PCs may watch this PC's screen but not control it.
  --video-selftest    Capture, encode and decode this PC's screen for a few
                      seconds and print which encoder is used and how fast it is.
  --renderer <name>   How the window is drawn: auto (default), glow or wgpu.
                      auto uses glow (OpenGL) and switches to wgpu if that fails.
  --help              Show this text.
";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RendererChoice {
    Auto,
    Wgpu,
    Glow,
}

struct Args {
    headless: bool,
    video_selftest: bool,
    start_view: ui::StartView,
    /// Device ID and the paths to send to it, when started with --send.
    send: Option<(String, Vec<PathBuf>)>,
    renderer: RendererChoice,
    options: NodeOptions,
}

fn parse_args() -> Result<Option<Args>> {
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
            other => bail!("unknown option: {other}\n\n{USAGE}"),
        }
    }
    options.allow_pairing = !headless;
    Ok(Some(Args { headless, video_selftest, start_view, send, renderer, options }))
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
    let show_dialogs = !args.headless;
    // Before any window exists: real pixel coordinates on scaled displays.
    homelink_screen::init_process();
    report::init(&args.options.data_dir, show_dialogs);
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        headless = args.headless,
        renderer = ?args.renderer,
        "starting"
    );

    if let Err(e) = run(args) {
        report::fatal(&format!("{e:#}"), show_dialogs);
        std::process::exit(1);
    }
}
