//! Windowless mode for a PC that runs unattended. It announces itself and
//! accepts connections from already-paired devices; it never offers pairing.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use homelink_core::{node, util, NodeOptions, SessionState, Snapshot};

fn describe(snapshot: &Snapshot) -> String {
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

pub fn run(runtime: tokio::runtime::Runtime, options: NodeOptions) -> Result<()> {
    runtime.block_on(async move {
        let node = node::start(options, Arc::new(|| {})).await?;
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
