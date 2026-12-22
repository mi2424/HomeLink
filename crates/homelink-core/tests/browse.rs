//! Looking at another device's folders and fetching files from it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use homelink_core::{node, Command, NodeHandle, NodeOptions, Snapshot, TransferState};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("homelink-test-{tag}-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn wait_for(node: &NodeHandle, what: &str, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) {
        let snapshot = node.snapshot();
        if check(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}\nlast state: {:#?}", node.snapshot());
}

async fn start(tag: &str, inbox: PathBuf) -> NodeHandle {
    let mut options = NodeOptions::new(temp_dir(tag));
    options.tcp_port = 0;
    options.discovery_port = 47861;
    options.receive_dir = Some(inbox);
    node::start(options, Arc::new(|| {})).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_a_folder_and_fetch_from_it() {
    let a_inbox = temp_dir("fetch-a-inbox");
    let a = start("fetch-a", a_inbox.clone()).await;
    let b = start("fetch-b", temp_dir("fetch-b-inbox")).await;
    let (a_id, b_id) = (a.snapshot().my_id, b.snapshot().my_id);

    // Each must know where the other listens: B sends the files back to A.
    a.send(Command::AddByAddress { addr: SocketAddr::from(([127, 0, 0, 1], b.snapshot().tcp_port)) });
    b.send(Command::AddByAddress { addr: SocketAddr::from(([127, 0, 0, 1], a.snapshot().tcp_port)) });
    wait_for(&a, "A lists B", |s| s.peers.iter().any(|p| p.id == b_id)).await;
    wait_for(&b, "B lists A", |s| s.peers.iter().any(|p| p.id == a_id)).await;

    // Not paired yet: B refuses to show its folders.
    a.send(Command::Browse { id: b_id.clone(), path: String::new() });
    let refused = wait_for(&a, "refusal", |s| s.browse.as_ref().is_some_and(|b| !b.loading)).await;
    assert!(refused.browse.unwrap().error.is_some());
    a.send(Command::CloseBrowse);

    a.send(Command::Pair { id: b_id.clone(), code: b.snapshot().pairing_code.unwrap() });
    wait_for(&a, "A paired", |s| s.peers.iter().any(|p| p.id == b_id && p.paired)).await;
    wait_for(&b, "B paired", |s| s.peers.iter().any(|p| p.paired)).await;

    // What B has on its disk.
    let shelf = temp_dir("fetch-shelf");
    std::fs::write(shelf.join("notes.txt"), b"hello from B").unwrap();
    std::fs::create_dir_all(shelf.join("Album").join("inner")).unwrap();
    std::fs::write(shelf.join("Album").join("one.bin"), vec![7u8; 300_000]).unwrap();
    std::fs::write(shelf.join("Album").join("inner").join("two.bin"), vec![9u8; 10]).unwrap();

    // The starting places, then the folder itself.
    a.send(Command::Browse { id: b_id.clone(), path: String::new() });
    let roots = wait_for(&a, "starting places", |s| {
        s.browse.as_ref().is_some_and(|b| !b.loading && !b.entries.is_empty())
    })
    .await
    .browse
    .unwrap();
    assert_eq!(roots.error, None);
    assert_eq!(roots.entries[0].name, "Received files");

    a.send(Command::Browse { id: b_id.clone(), path: shelf.to_string_lossy().into_owned() });
    let view = wait_for(&a, "the folder", |s| {
        s.browse.as_ref().is_some_and(|b| !b.loading && b.entries.iter().any(|e| e.name == "notes.txt"))
    })
    .await
    .browse
    .unwrap();
    let names: Vec<&str> = view.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Album", "notes.txt"]);
    assert_eq!(view.entries[1].size, 12);
    assert!(view.parent.is_some());

    // A folder that does not exist is an error, and the old list stays.
    a.send(Command::Browse { id: b_id.clone(), path: shelf.join("nope").to_string_lossy().into_owned() });
    let missing = wait_for(&a, "an error", |s| s.browse.as_ref().is_some_and(|b| b.error.is_some())).await;
    assert_eq!(missing.browse.unwrap().entries.len(), 2);

    // Fetch a file and a folder; they arrive in A's receive folder.
    let wanted: Vec<String> = view.entries.iter().map(|e| e.path.clone()).collect();
    a.send(Command::Fetch { id: b_id.clone(), paths: wanted });
    let done = wait_for(&a, "the files", |s| {
        s.transfers.first().is_some_and(|t| !matches!(t.state, TransferState::Preparing | TransferState::Running))
    })
    .await;
    assert!(matches!(done.transfers[0].state, TransferState::Done { .. }), "{:?}", done.transfers[0].state);
    assert!(done.transfers[0].incoming);
    assert_eq!(std::fs::read(a_inbox.join("notes.txt")).unwrap(), b"hello from B");
    assert_eq!(std::fs::read(a_inbox.join("Album").join("one.bin")).unwrap().len(), 300_000);
    assert_eq!(std::fs::read(a_inbox.join("Album").join("inner").join("two.bin")).unwrap(), vec![9u8; 10]);
}
