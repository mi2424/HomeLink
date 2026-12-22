//! Shares this PC's real screen between two devices in one process and checks
//! that a picture arrives, that a second viewer is refused, and that both
//! sides notice when viewing stops. Input is turned off so the test never
//! moves the mouse of the person running it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use homelink_core::screen::ViewStatus;
use homelink_core::{node, Command, NodeHandle, NodeOptions, Snapshot};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("homelink-test-{tag}-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start(tag: &str) -> NodeHandle {
    let mut options = NodeOptions::new(temp_dir(tag));
    options.tcp_port = 0;
    options.discovery_port = 47930;
    options.allow_remote_input = false;
    node::start(options, Arc::new(|| {})).await.unwrap()
}

async fn wait_for(node: &NodeHandle, what: &str, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    for _ in 0..300 {
        let snapshot = node.snapshot();
        if check(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}\nlast state: {:#?}", node.snapshot());
}

async fn pair(from: &NodeHandle, to: &NodeHandle) {
    let to_id = to.snapshot().my_id;
    let addr = SocketAddr::from(([127, 0, 0, 1], to.snapshot().tcp_port));
    from.send(Command::AddByAddress { addr });
    wait_for(from, "device listed", |s| s.peers.iter().any(|p| p.id == to_id)).await;
    from.send(Command::Pair { id: to_id.clone(), code: to.snapshot().pairing_code.unwrap() });
    wait_for(from, "paired", |s| s.peers.iter().any(|p| p.id == to_id && p.paired)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_arrives_and_viewing_stops_cleanly() {
    homelink_screen::init_process();
    let host = start("host").await;
    let viewer = start("viewer").await;
    let other = start("other").await;
    let host_id = host.snapshot().my_id;
    pair(&viewer, &host).await;
    pair(&other, &host).await;

    viewer.send(Command::ViewScreen { id: host_id.clone() });
    let live = wait_for(&viewer, "video is live", |s| {
        s.screen.as_ref().is_some_and(|v| v.state().status == ViewStatus::Live)
    })
    .await;
    let view = live.screen.unwrap();
    let state = view.state();
    println!("{}x{} via {}", state.width, state.height, state.encoder);
    assert!(state.width >= 640 && state.height >= 480);

    // A decoded picture of the announced size, and not a blank one.
    for _ in 0..200 {
        if view.with_picture(|p| p.fresh) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    view.with_picture(|p| {
        assert!(p.fresh, "no picture was decoded");
        assert_eq!((p.width, p.height), (state.width as usize, state.height as usize));
        assert_eq!(p.rgba.len(), p.width * p.height * 4);
        let first = &p.rgba[..3];
        assert!(p.rgba.chunks(4 * 97).any(|px| &px[..3] != first), "the picture is one flat colour");
    });
    wait_for(&host, "host shows who is viewing", |s| s.shared_with.is_some()).await;

    // Changing the quality restarts the video without ending the view.
    view.with_picture(|p| p.fresh = false);
    view.set_quality(0);
    for _ in 0..200 {
        if view.with_picture(|p| p.fresh) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(view.with_picture(|p| p.fresh), "no picture after changing the quality");
    assert_eq!(view.state().status, ViewStatus::Live);

    // With a second monitor, the viewer can switch to it and back.
    println!("monitors: {}", state.monitors);
    if state.monitors > 1 {
        view.select_monitor(1);
        wait_for(&viewer, "second monitor shown", |s| {
            s.screen.as_ref().is_some_and(|v| v.state().monitor == 1)
        })
        .await;
        let second = view.state();
        println!("monitor 2: {}x{}", second.width, second.height);
        view.select_monitor(0);
        wait_for(&viewer, "first monitor shown again", |s| {
            s.screen.as_ref().is_some_and(|v| v.state().monitor == 0)
        })
        .await;
    }

    // The screen is shared with one device at a time.
    other.send(Command::ViewScreen { id: host_id.clone() });
    wait_for(&other, "second viewer is refused", |s| {
        s.screen.as_ref().is_some_and(|v| {
            matches!(v.state().status, ViewStatus::Ended(Some(reason)) if reason.contains("already viewing"))
        })
    })
    .await;

    // Closing the view ends sharing on the host straight away.
    viewer.send(Command::CloseScreen);
    wait_for(&viewer, "view closed", |s| s.screen.is_none()).await;
    wait_for(&host, "host stopped sharing", |s| s.shared_with.is_none()).await;

    // The host can end it too.
    viewer.send(Command::ViewScreen { id: host_id });
    wait_for(&viewer, "live again", |s| {
        s.screen.as_ref().is_some_and(|v| v.state().status == ViewStatus::Live)
    })
    .await;
    host.send(Command::StopSharing);
    wait_for(&viewer, "viewer told that sharing stopped", |s| {
        s.screen.as_ref().is_some_and(|v| v.state().status == ViewStatus::Ended(None))
    })
    .await;
}
