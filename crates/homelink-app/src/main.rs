// Release builds are a windowed app: no console window pops up behind the UI.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod headless;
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
  --help              Show this text.
";

struct Args {
    headless: bool,
    options: NodeOptions,
}

fn parse_args() -> Result<Option<Args>> {
    let mut headless = false;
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
            "--help" | "-h" => return Ok(None),
            other => bail!("unknown option: {other}\n\n{USAGE}"),
        }
    }
    options.allow_pairing = !headless;
    Ok(Some(Args { headless, options }))
}

fn main() -> Result<()> {
    let Some(args) = parse_args()? else {
        print!("{USAGE}");
        return Ok(());
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("HOMELINK_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    if args.headless {
        headless::run(runtime, args.options)
    } else {
        ui::run(runtime, args.options)
    }
}
