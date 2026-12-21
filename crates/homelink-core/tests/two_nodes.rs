//! Runs two devices in one process and walks through the Phase 1 flow:
//! find each other, pair with a code, connect, disconnect, forget.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use homelink_core::{node, Command, NodeHandle, NodeOptions, SessionState, Snapshot};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("homelink-test-{tag}-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start(tag: &str, discovery_port: u16, allow_pairing: bool) -> NodeHandle {
    let mut options = NodeOptions::new(temp_dir(tag));
    options.tcp_port = 0;
    options.discovery_port = discovery_port;
    options.allow_pairing = allow_pairing;
    node::start(options, Arc::new(|| {})).await.unwrap()
}

/// Polls until the snapshot satisfies the check, or fails the test after 10 seconds.
async fn wait_for(node: &NodeHandle, what: &str, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    for _ in 0..200 {
        let snapshot = node.snapshot();
        if check(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}\nlast state: {:#?}", node.snapshot());
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn notice_contains(snapshot: &Snapshot, text: &str) -> bool {
    snapshot.notice.as_deref().is_some_and(|n| n.contains(text))
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_connect_disconnect_forget() {
    let a = start("a", 47910, true).await;
    let b = start("b", 47910, true).await;
    let a_id = a.snapshot().my_id;
    let b_id = b.snapshot().my_id;
    assert_ne!(a_id, b_id);

    // Reach B by address so the test does not depend on broadcast delivery.
    a.send(Command::AddByAddress { addr: local(b.snapshot().tcp_port) });
    let seen = wait_for(&a, "A lists B", |s| s.peers.iter().any(|p| p.id == b_id)).await;
    assert!(!seen.peers.iter().find(|p| p.id == b_id).unwrap().paired);

    // An unpaired device must not get a session.
    a.send(Command::Connect { id: b_id.clone() });
    wait_for(&a, "A refuses to connect unpaired", |s| {
        s.peers.iter().any(|p| p.session == SessionState::Failed("device is not paired".into()))
    })
    .await;

    // A wrong code is refused and reported on both sides.
    let real_code = b.snapshot().pairing_code.unwrap();
    let wrong_code = if real_code == "000000" { "111111" } else { "000000" };
    a.send(Command::Pair { id: b_id.clone(), code: wrong_code.into() });
    wait_for(&a, "A sees wrong-code failure", |s| notice_contains(s, "wrong pairing code")).await;
    wait_for(&b, "B sees wrong-code attempt", |s| notice_contains(s, "wrong pairing code")).await;
    assert!(a.snapshot().peers.iter().all(|p| !p.paired));
    assert!(b.snapshot().peers.iter().all(|p| !p.paired));

    // The right code pairs both devices.
    a.send(Command::Pair { id: b_id.clone(), code: real_code.clone() });
    wait_for(&a, "A paired", |s| s.peers.iter().any(|p| p.id == b_id && p.paired)).await;
    let b_view = wait_for(&b, "B paired", |s| s.peers.iter().any(|p| p.id == a_id && p.paired)).await;
    // A used code cannot be used again.
    assert_ne!(b_view.pairing_code.unwrap(), real_code);

    // Paired devices can open a session and measure the round trip.
    a.send(Command::Connect { id: b_id.clone() });
    wait_for(&a, "A connected with ping", |s| {
        s.peers.iter().any(|p| {
            p.id == b_id && matches!(p.session, SessionState::Connected { rtt_ms: Some(_) })
        })
    })
    .await;
    wait_for(&b, "B sees A connected", |s| s.peers.iter().any(|p| p.id == a_id && p.connected_to_us))
        .await;

    a.send(Command::Disconnect { id: b_id.clone() });
    wait_for(&a, "A disconnected", |s| {
        s.peers.iter().any(|p| p.id == b_id && p.session == SessionState::Idle)
    })
    .await;
    wait_for(&b, "B sees A gone", |s| s.peers.iter().any(|p| p.id == a_id && !p.connected_to_us))
        .await;

    // After B forgets A, A's stored pairing no longer opens a session.
    b.send(Command::Forget { id: a_id.clone() });
    wait_for(&b, "B forgot A", |s| s.peers.iter().all(|p| !(p.id == a_id && p.paired))).await;
    a.send(Command::Connect { id: b_id.clone() });
    let failed = wait_for(&a, "A refused after forget", |s| {
        s.peers.iter().any(|p| p.id == b_id && matches!(p.session, SessionState::Failed(_)))
    })
    .await;
    let reason = &failed.peers.iter().find(|p| p.id == b_id).unwrap().session;
    assert_eq!(*reason, SessionState::Failed("this device is not paired".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn headless_device_refuses_pairing() {
    let a = start("c", 47911, true).await;
    let b = start("d", 47911, false).await;
    let b_id = b.snapshot().my_id;
    assert!(b.snapshot().pairing_code.is_none());

    a.send(Command::AddByAddress { addr: local(b.snapshot().tcp_port) });
    wait_for(&a, "A lists B", |s| s.peers.iter().any(|p| p.id == b_id)).await;
    a.send(Command::Pair { id: b_id.clone(), code: "123456".into() });
    wait_for(&a, "A told pairing is off", |s| notice_contains(s, "pairing is turned off")).await;
    assert!(a.snapshot().peers.iter().all(|p| !p.paired));
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_survives_restart() {
    let dir = temp_dir("e");
    let mut options = NodeOptions::new(dir);
    options.tcp_port = 0;
    options.discovery_port = 47912;
    let first = node::start(options.clone(), Arc::new(|| {})).await.unwrap().snapshot().my_id;
    let second = node::start(options, Arc::new(|| {})).await.unwrap().snapshot().my_id;
    assert_eq!(first, second);
}
