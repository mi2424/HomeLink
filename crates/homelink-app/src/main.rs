// Release builds are a windowed app: no console window pops up behind the UI.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod headless;
mod report;
mod ui;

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
    renderer: RendererChoice,
    options: NodeOptions,
}

fn parse_args() -> Result<Option<Args>> {
    let mut headless = false;
    let mut renderer = RendererChoice::Auto;
    let mut options = NodeOptions::new(store::default_data_dir());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--data-dir" => {
                options.data_dir =
                    PathBuf::from(args.next().ok_or_else(|| anyhow!("--data-dir needs a path"))?);
            }
            "--port" => {
                let value = args.next().ok_or_else(|| anyhow!("--port needs a number"))?;
                options.tcp_port = value.parse().with_context(|| format!("bad port: {value}"))?;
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
    Ok(Some(Args { headless, renderer, options }))
}

fn run(args: Args) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    if args.headless {
        headless::run(runtime, args.options)
    } else {
        ui::run(runtime, args.options, args.renderer)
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
