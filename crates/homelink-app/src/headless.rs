//! Windowless mode for a PC that runs unattended. It announces itself and
//! accepts connections from already-paired devices; it never offers pairing.

use std::sync::Arc;
use std::time::Duration;

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use homelink_core::{Command, NodeHandle};
use homelink_core::{node, util, NodeOptions, SessionState, Snapshot, TransferState};

fn describe(snapshot: &Snapshot) -> String {
    let devices = describe_devices(snapshot);
    let running = snapshot
        .transfers
        .iter()
        .filter(|t| matches!(t.state, TransferState::Preparing | TransferState::Running))
        .count();
    let finished = snapshot.transfers.len() - running;
    format!("{devices} | transfers: {running} running, {finished} finished")
}

fn describe_devices(snapshot: &Snapshot) -> String {
    if snapshot.peers.is_empty() {
        return "no other devices".to_string();
    }
    snapshot
        .peers
        .iter()
        .map(|peer| {
            let mut tags = vec![if peer.online { "online" } else { "offline" }];
            tags.push(if peer.paired { "paired" } else { "not paired" });
            if peer.connected_to_us {
                tags.push("connected to this PC");
            }
            if matches!(peer.session, SessionState::Connected { .. }) {
                tags.push("we are connected to it");
            }
            format!("{} [{}] ({})", peer.name, util::format_id(&peer.id), tags.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Sends the paths to one paired device and returns when the transfer ends.
async fn send_and_exit(node: &NodeHandle, id: String, paths: Vec<PathBuf>) -> Result<()> {
    // Give discovery a moment to learn where the device is.
    let mut waited = 0;
    loop {
        let snapshot = node.snapshot();
        match snapshot.peers.iter().find(|p| p.id == id) {
            Some(peer) if !peer.paired => bail!("{} is not paired with this PC", peer.name),
            Some(peer) if peer.addr.is_some() => break,
            _ if waited >= 15 => bail!("device {} was not found on the network", util::format_id(&id)),
            _ => {}
        }
        waited += 1;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    node.send(Command::SendFiles { id, paths });
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let snapshot = node.snapshot();
        let Some(t) = snapshot.transfers.first() else { continue };
        match &t.state {
            TransferState::Preparing => println!("looking at the files..."),
            TransferState::Running => println!(
                "{} of {} MB, {:.0} MB/s",
                t.done / 1024 / 1024,
                t.total / 1024 / 1024,
                t.bytes_per_sec / 1024.0 / 1024.0
            ),
            TransferState::Done { skipped } => {
                println!("finished: {} MB sent to {}", t.total / 1024 / 1024, t.peer_name);
                for item in skipped {
                    println!("left out: {item}");
                }
                return Ok(());
            }
            TransferState::Failed(reason) => return Err(anyhow!("transfer failed: {reason}")),
            TransferState::Cancelled => bail!("transfer was cancelled"),
        }
    }
}

pub fn run(
    runtime: tokio::runtime::Runtime,
    options: NodeOptions,
    send: Option<(String, Vec<PathBuf>)>,
    auto_update: bool,
) -> Result<()> {
    runtime.block_on(async move {
        let node = node::start(options, Arc::new(|| {})).await?;
        if let Some((id, paths)) = send {
            return send_and_exit(&node, id, paths).await;
        }
        // Kept alive for as long as the program runs.
        let _updater = auto_update.then(|| {
            crate::update::clean_up();
            let watched = node.clone();
            crate::update::Updater::start(
                Duration::from_secs(20),
                crate::update::AfterInstall::Exit,
                move || crate::update::is_idle(&watched.snapshot()),
                || {},
            )
        });
        let first = node.snapshot();
        println!(
            "HomeLink running without a window. Name: {}  ID: {}  Port: {}",
            first.my_name,
            util::format_id(&first.my_id),
            first.tcp_port
        );
        let mut last = String::new();
        loop {
            let line = describe(&node.snapshot());
            if line != last {
                println!("{line}");
                last = line;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}
