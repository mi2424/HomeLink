//! File transfer between two devices running in one process.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use homelink_core::{
    node, transfer, Command, NodeHandle, NodeOptions, Snapshot, TransferState, TransferView,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("homelink-test-{tag}-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn wait_for(node: &NodeHandle, what: &str, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(120) {
        let snapshot = node.snapshot();
        if check(&snapshot) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}\nlast state: {:#?}", node.snapshot());
}

struct Pair {
    a: NodeHandle,
    b: NodeHandle,
    b_id: String,
    /// Where B saves what it receives.
    inbox: PathBuf,
}

/// Starts two devices and pairs them. A sends, B receives into `inbox`.
async fn paired(discovery_port: u16) -> Pair {
    let inbox = temp_dir("inbox");
    let start = |tag: &'static str, receive: Option<PathBuf>| async move {
        let mut options = NodeOptions::new(temp_dir(tag));
        options.tcp_port = 0;
        options.discovery_port = discovery_port;
        options.receive_dir = receive;
        node::start(options, Arc::new(|| {})).await.unwrap()
    };
    let a = start("a", Some(temp_dir("a-inbox"))).await;
    let b = start("b", Some(inbox.clone())).await;
    let b_id = b.snapshot().my_id;

    let addr = SocketAddr::from(([127, 0, 0, 1], b.snapshot().tcp_port));
    a.send(Command::AddByAddress { addr });
    wait_for(&a, "A lists B", |s| s.peers.iter().any(|p| p.id == b_id)).await;
    a.send(Command::Pair { id: b_id.clone(), code: b.snapshot().pairing_code.unwrap() });
    wait_for(&a, "A paired", |s| s.peers.iter().any(|p| p.id == b_id && p.paired)).await;
    wait_for(&b, "B paired", |s| s.peers.iter().any(|p| p.paired)).await;
    Pair { a, b, b_id, inbox }
}

fn finished(view: &TransferView) -> bool {
    !matches!(view.state, TransferState::Preparing | TransferState::Running)
}

/// Sends the paths from A to B and waits until both sides are finished.
/// Returns (A's view, B's view) of that transfer.
async fn send_and_wait(pair: &Pair, paths: Vec<PathBuf>) -> (TransferView, TransferView) {
    let before_a = pair.a.snapshot().transfers.len();
    let before_b = pair.b.snapshot().transfers.len();
    pair.a.send(Command::SendFiles { id: pair.b_id.clone(), paths });
    let a = wait_for(&pair.a, "A finished sending", |s| {
        s.transfers.len() > before_a && finished(&s.transfers[0])
    })
    .await;
    let b = wait_for(&pair.b, "B finished receiving", |s| {
        s.transfers.len() > before_b && finished(&s.transfers[0])
    })
    .await;
    (a.transfers[0].clone(), b.transfers[0].clone())
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut data = vec![0u8; len];
    rand::fill(&mut data[..]);
    data
}

fn part_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(part_files(&path));
        } else if path.extension().is_some_and(|e| e == "hlpart") {
            found.push(path);
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_files_and_folders_intact() {
    let pair = paired(47920).await;
    let source = temp_dir("source");
    let folder = source.join("My Folder");
    std::fs::create_dir_all(folder.join("sub").join("deep")).unwrap();
    std::fs::create_dir_all(folder.join("empty dir")).unwrap();

    // Sizes chosen to hit the edges: empty, one byte, exactly one frame,
    // exactly one block, and several blocks plus a remainder.
    let files: Vec<(PathBuf, Vec<u8>)> = vec![
        (folder.join("empty.bin"), Vec::new()),
        (folder.join("one.bin"), vec![7]),
        (folder.join("frame.bin"), random_bytes(65518)),
        (folder.join("block.bin"), random_bytes(1024 * 1024)),
        (folder.join("sub").join("big.bin"), random_bytes(5 * 1024 * 1024 + 123)),
        (folder.join("sub").join("deep").join("ছবি фото 写真.txt"), b"unicode name".to_vec()),
        (source.join("single file.txt"), b"hello from A".to_vec()),
    ];
    for (path, data) in &files {
        std::fs::write(path, data).unwrap();
    }
    // An old date, to check that the receiver keeps it.
    let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    std::fs::File::options().write(true).open(&files[4].0).unwrap().set_modified(old).unwrap();

    let (sent, received) =
        send_and_wait(&pair, vec![folder.clone(), source.join("single file.txt")]).await;
    assert_eq!(sent.state, TransferState::Done { skipped: vec![] });
    assert_eq!(received.state, TransferState::Done { skipped: vec![] });
    let total: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
    assert_eq!((sent.total, sent.done), (total, total));
    assert_eq!((received.total, received.done), (total, total));
    assert!(received.incoming && !sent.incoming);
    assert_eq!(sent.label, "2 items");

    for (path, data) in &files {
        let arrived = pair.inbox.join(path.strip_prefix(&source).unwrap());
        assert_eq!(&std::fs::read(&arrived).unwrap(), data, "{} differs", arrived.display());
    }
    assert!(pair.inbox.join("My Folder").join("empty dir").is_dir());
    let kept = std::fs::metadata(pair.inbox.join("My Folder").join("sub").join("big.bin")).unwrap();
    assert_eq!(kept.modified().unwrap(), old);
    assert!(part_files(&pair.inbox).is_empty(), "unfinished files were left behind");

    // Sending the same things again copies nothing and makes no duplicates.
    let (again, _) = send_and_wait(&pair, vec![folder.clone()]).await;
    assert_eq!(again.state, TransferState::Done { skipped: vec![] });
    assert!(!pair.inbox.join("My Folder").join("one (2).bin").exists());

    // A file that changed arrives next to the old one instead of replacing it.
    std::fs::write(folder.join("one.bin"), b"changed").unwrap();
    send_and_wait(&pair, vec![folder.clone()]).await;
    assert_eq!(std::fs::read(pair.inbox.join("My Folder").join("one.bin")).unwrap(), vec![7]);
    assert_eq!(std::fs::read(pair.inbox.join("My Folder").join("one (2).bin")).unwrap(), b"changed");
}

#[tokio::test(flavor = "multi_thread")]
async fn continues_from_the_bytes_already_received() {
    let pair = paired(47921).await;
    let source = temp_dir("source");
    let file = source.join("movie.bin");
    let data = random_bytes(4 * 1024 * 1024 + 99);
    std::fs::write(&file, &data).unwrap();
    let meta = std::fs::metadata(&file).unwrap();
    let mtime = meta.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();

    // Pretend an earlier attempt stopped after 1.5 MB. The bytes are zeros on
    // purpose: if they are still there afterwards, the transfer really did
    // continue instead of starting over.
    let kept = 1024 * 1024 + 512 * 1024;
    let part = transfer::part_path(&pair.inbox.join("movie.bin"), "movie.bin", meta.len(), mtime);
    std::fs::write(&part, vec![0u8; kept]).unwrap();

    let (sent, received) = send_and_wait(&pair, vec![file]).await;
    assert_eq!(sent.state, TransferState::Done { skipped: vec![] });
    assert_eq!(received.state, TransferState::Done { skipped: vec![] });

    let arrived = std::fs::read(pair.inbox.join("movie.bin")).unwrap();
    assert_eq!(arrived.len(), data.len());
    assert!(arrived[..kept].iter().all(|b| *b == 0), "the kept part was sent again");
    assert_eq!(&arrived[kept..], &data[kept..]);
    assert!(!part.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_keeps_the_partial_file_and_resend_completes_it() {
    let pair = paired(47922).await;
    let source = temp_dir("source");
    let file = source.join("large.bin");
    let size: u64 = 400 * 1024 * 1024;
    std::fs::File::create(&file).unwrap().set_len(size).unwrap();

    pair.a.send(Command::SendFiles { id: pair.b_id.clone(), paths: vec![file.clone()] });
    let running = wait_for(&pair.a, "some data sent", |s| {
        s.transfers.first().is_some_and(|t| t.done > 2 * 1024 * 1024)
    })
    .await;
    pair.a.send(Command::CancelTransfer { id: running.transfers[0].id });
    let a = wait_for(&pair.a, "A cancelled", |s| finished(&s.transfers[0])).await;
    let b = wait_for(&pair.b, "B stopped", |s| s.transfers.first().is_some_and(finished)).await;
    assert_eq!(a.transfers[0].state, TransferState::Cancelled);
    assert_eq!(b.transfers[0].state, TransferState::Cancelled);
    assert!(!pair.inbox.join("large.bin").exists());

    let parts = part_files(&pair.inbox);
    assert_eq!(parts.len(), 1, "the partial file should be kept for later");
    let kept = std::fs::metadata(&parts[0]).unwrap().len();
    assert!(kept > 0 && kept < size, "kept {kept} of {size}");

    let (sent, _) = send_and_wait(&pair, vec![file]).await;
    assert_eq!(sent.state, TransferState::Done { skipped: vec![] });
    assert_eq!(std::fs::metadata(pair.inbox.join("large.bin")).unwrap().len(), size);
    assert!(part_files(&pair.inbox).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_items_are_reported_not_fatal() {
    let pair = paired(47923).await;
    let source = temp_dir("source");
    std::fs::write(source.join("good.txt"), b"ok").unwrap();

    let (sent, _) =
        send_and_wait(&pair, vec![source.join("good.txt"), source.join("missing.txt")]).await;
    match sent.state {
        TransferState::Done { skipped } => {
            assert_eq!(skipped.len(), 1);
            assert!(skipped[0].contains("missing.txt"));
        }
        other => panic!("expected Done, got {other:?}"),
    }
    assert_eq!(std::fs::read(pair.inbox.join("good.txt")).unwrap(), b"ok");

    // Nothing readable at all is an error, not a silent success.
    let (nothing, _) = {
        let before = pair.a.snapshot().transfers.len();
        pair.a.send(Command::SendFiles {
            id: pair.b_id.clone(),
            paths: vec![source.join("also missing.txt")],
        });
        let a = wait_for(&pair.a, "A reports failure", |s| {
            s.transfers.len() > before && finished(&s.transfers[0])
        })
        .await;
        (a.transfers[0].clone(), ())
    };
    assert!(matches!(nothing.state, TransferState::Failed(_)), "{:?}", nothing.state);
}

/// Not run by default: measures loopback speed with a 2 GB file.
/// `cargo test --release -p homelink-core --test transfers -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn throughput() {
    let pair = paired(47924).await;
    let source = temp_dir("source");
    let file = source.join("speed.bin");
    let size: u64 = 2 * 1024 * 1024 * 1024;
    std::fs::File::create(&file).unwrap().set_len(size).unwrap();

    let started = Instant::now();
    let (sent, _) = send_and_wait(&pair, vec![file]).await;
    let seconds = started.elapsed().as_secs_f64();
    assert_eq!(sent.state, TransferState::Done { skipped: vec![] });
    println!(
        "sent {} MB in {seconds:.2} s = {:.0} MB/s",
        size / 1024 / 1024,
        size as f64 / 1024.0 / 1024.0 / seconds
    );
    let _ = std::fs::remove_dir_all(&pair.inbox);
    let _ = std::fs::remove_dir_all(&source);
}
