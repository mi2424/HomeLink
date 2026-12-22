//! Sending and receiving files and folders over an encrypted channel.
//!
//! One connection carries one transfer. Files go one after another; for each
//! the receiver says where to start, so an interrupted transfer continues from
//! the bytes that already arrived instead of starting over.
//!
//! Integrity: every frame is authenticated by the channel, so data cannot be
//! altered on the wire. On top of that both sides hash the bytes of each file
//! as they pass and compare at the end, which catches a file that was read or
//! written wrongly.

use std::io::SeekFrom;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::time::timeout;

use crate::proto::Msg;
use crate::secure::SecureStream;
use crate::util;

/// How much is read from disk and handed to the network at a time.
const BLOCK: usize = 1024 * 1024;
/// A transfer fails if the other side is silent for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Extension of a file that is still arriving.
const PART_EXT: &str = "hlpart";

/// Shared between a running transfer and whoever displays or cancels it.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

pub enum EntryKind {
    Dir,
    File { size: u64, mtime: u64 },
}

pub struct Entry {
    pub source: PathBuf,
    /// Path the receiver will use, relative to its receive folder, with `/`.
    pub rel: String,
    pub kind: EntryKind,
}

/// Everything a transfer will send, found by walking the chosen files and folders.
#[derive(Default)]
pub struct Plan {
    pub entries: Vec<Entry>,
    pub total_bytes: u64,
    pub file_count: u64,
    /// Items that could not be read. They are left out and reported at the end.
    pub skipped: Vec<String>,
}

fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A short name for the transfer list: the file name, or "3 items".
pub fn label_for(paths: &[PathBuf]) -> String {
    match paths {
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| one.display().to_string()),
        many => format!("{} items", many.len()),
    }
}

/// Walks the chosen paths. Reads the disk, so call it from a blocking thread.
pub fn scan(paths: &[PathBuf]) -> Plan {
    let mut plan = Plan::default();
    for path in paths {
        match path.file_name() {
            Some(name) => walk(path, name.to_string_lossy().into_owned(), &mut plan),
            // A drive root like "D:\" has no name of its own.
            None => plan.skipped.push(format!("{} (a whole drive cannot be sent)", path.display())),
        }
    }
    plan
}

fn walk(source: &Path, rel: String, plan: &mut Plan) {
    let meta = match std::fs::symlink_metadata(source) {
        Ok(meta) => meta,
        Err(e) => return plan.skipped.push(format!("{} ({e})", source.display())),
    };
    // Links are not followed: a link to a parent folder would never end.
    if meta.file_type().is_symlink() {
        return plan.skipped.push(format!("{} (link)", source.display()));
    }
    if meta.is_dir() {
        plan.entries.push(Entry { source: source.to_path_buf(), rel: rel.clone(), kind: EntryKind::Dir });
        let children = match std::fs::read_dir(source) {
            Ok(children) => children,
            Err(e) => return plan.skipped.push(format!("{} ({e})", source.display())),
        };
        let mut names: Vec<_> = children.filter_map(|c| c.ok()).map(|c| c.file_name()).collect();
        names.sort();
        for name in names {
            walk(&source.join(&name), format!("{rel}/{}", name.to_string_lossy()), plan);
        }
    } else if meta.is_file() {
        plan.total_bytes += meta.len();
        plan.file_count += 1;
        plan.entries.push(Entry {
            source: source.to_path_buf(),
            rel,
            kind: EntryKind::File { size: meta.len(), mtime: mtime_secs(&meta) },
        });
    }
}

/// Turns a path received from the other device into a path inside the receive
/// folder. Anything that could point outside it is refused.
pub fn sanitize(rel: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in rel.split('/') {
        let bad_char = part.chars().any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c));
        if part.is_empty() || part == "." || part == ".." || bad_char {
            bail!("unsafe path received: {rel:?}");
        }
        out.push(part);
    }
    // Belt and braces: the result must consist of plain names only.
    if out.as_os_str().is_empty() || !out.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("unsafe path received: {rel:?}");
    }
    Ok(out)
}

/// `report.pdf` -> `report (2).pdf`, `report (3).pdf`, ... until the name is free.
fn free_name(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|candidate| !candidate.exists())
        .expect("an unbounded range always yields a free name")
}

/// Where the unfinished copy of a file lives. The name depends on the file's
/// path, size and date, so a changed source file never continues an old copy.
pub fn part_path(target: &Path, rel: &str, size: u64, mtime: u64) -> PathBuf {
    let tag = blake3::hash(format!("{rel}|{size}|{mtime}").as_bytes());
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    target.with_file_name(format!("{name}.{}.{PART_EXT}", &util::to_hex(&tag.as_bytes()[..4])))
}

async fn expect(stream: &mut SecureStream) -> Result<Msg> {
    match stream.recv_timeout(IDLE_TIMEOUT).await? {
        Msg::Reject { reason } => bail!("the other PC refused: {reason}"),
        msg => Ok(msg),
    }
}

/// Sends everything in the plan. Returns the items that had to be left out.
pub async fn send(
    stream: &mut SecureStream,
    plan: Plan,
    label: &str,
    progress: &Progress,
) -> Result<Vec<String>> {
    let mut skipped = plan.skipped;
    stream
        .send(&Msg::TransferStart {
            files: plan.file_count,
            bytes: plan.total_bytes,
            label: label.to_string(),
        })
        .await?;

    let mut block = vec![0u8; BLOCK];
    for entry in &plan.entries {
        if progress.cancelled() {
            let _ = stream.send(&Msg::Cancel).await;
            bail!("cancelled");
        }
        let (size, mtime) = match entry.kind {
            EntryKind::Dir => {
                stream.send(&Msg::Dir { path: entry.rel.clone() }).await?;
                continue;
            }
            EntryKind::File { size, mtime } => (size, mtime),
        };
        let mut file = match File::open(&entry.source).await {
            Ok(file) => file,
            Err(e) => {
                // Locked or deleted since the scan: leave it out, keep going.
                skipped.push(format!("{} ({e})", entry.source.display()));
                progress.total.fetch_sub(size, Ordering::Relaxed);
                continue;
            }
        };

        stream.send(&Msg::FileStart { path: entry.rel.clone(), size, mtime }).await?;
        let offset = match expect(stream).await? {
            Msg::FileResume { offset } if offset <= size => offset,
            _ => bail!("unexpected answer from the other PC"),
        };
        progress.add(offset);
        file.seek(SeekFrom::Start(offset)).await?;

        let mut hasher = blake3::Hasher::new();
        let mut remaining = size - offset;
        while remaining > 0 {
            if progress.cancelled() {
                let _ = stream.send(&Msg::Cancel).await;
                bail!("cancelled");
            }
            let want = remaining.min(BLOCK as u64) as usize;
            let n = file.read(&mut block[..want]).await?;
            if n == 0 {
                bail!("{} got smaller while it was being sent", entry.source.display());
            }
            hasher.update(&block[..n]);
            timeout(IDLE_TIMEOUT, stream.send_data(&block[..n]))
                .await
                .map_err(|_| anyhow!("the other PC stopped accepting data"))??;
            progress.add(n as u64);
            remaining -= n as u64;
        }

        stream.send(&Msg::FileEnd { hash: hasher.finalize().to_hex().to_string() }).await?;
        match expect(stream).await? {
            Msg::FileOk => {}
            _ => bail!("unexpected answer from the other PC"),
        }
    }

    stream.send(&Msg::TransferDone).await?;
    match expect(stream).await? {
        Msg::TransferDone => Ok(skipped),
        _ => bail!("unexpected answer from the other PC"),
    }
}

/// Receives a transfer into `root`. The caller has already read `TransferStart`.
pub async fn receive(stream: &mut SecureStream, root: &Path, progress: &Progress) -> Result<()> {
    tokio::fs::create_dir_all(root)
        .await
        .with_context(|| format!("cannot create {}", root.display()))?;
    loop {
        match stream.recv_timeout(IDLE_TIMEOUT).await? {
            Msg::Dir { path } => {
                let dir = root.join(sanitize(&path)?);
                tokio::fs::create_dir_all(&dir)
                    .await
                    .with_context(|| format!("cannot create {}", dir.display()))?;
            }
            Msg::FileStart { path, size, mtime } => {
                receive_file(stream, root, &path, size, mtime, progress).await?;
            }
            Msg::TransferDone => {
                stream.send(&Msg::TransferDone).await?;
                return Ok(());
            }
            Msg::Cancel => {
                progress.cancel.store(true, Ordering::Relaxed);
                bail!("the other PC cancelled");
            }
            _ => bail!("unexpected message during a transfer"),
        }
    }
}

async fn receive_file(
    stream: &mut SecureStream,
    root: &Path,
    rel: &str,
    size: u64,
    mtime: u64,
    progress: &Progress,
) -> Result<()> {
    let target = root.join(sanitize(rel)?);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    // Same name, size and date already here: nothing to send.
    let already_here = match tokio::fs::metadata(&target).await {
        Ok(meta) => meta.is_file() && meta.len() == size && mtime_secs(&meta) == mtime,
        Err(_) => false,
    };
    let part = part_path(&target, rel, size, mtime);
    let offset = if already_here {
        size
    } else {
        match tokio::fs::metadata(&part).await {
            Ok(meta) if meta.len() <= size => meta.len(),
            _ => 0,
        }
    };

    let mut file = None;
    if !already_here {
        let mut opened = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&part)
            .await
            .with_context(|| format!("cannot write {}", part.display()))?;
        opened.set_len(offset).await?;
        opened.seek(SeekFrom::Start(offset)).await?;
        file = Some(opened);
    }
    stream.send(&Msg::FileResume { offset }).await?;
    progress.add(offset);

    let mut hasher = blake3::Hasher::new();
    let mut received = offset;
    let mut pending: Vec<u8> = Vec::with_capacity(BLOCK + crate::secure::MAX_DATA);
    let their_hash = loop {
        if progress.cancelled() {
            bail!("cancelled");
        }
        let msg = timeout(IDLE_TIMEOUT, stream.recv_into(&mut pending))
            .await
            .map_err(|_| anyhow!("the other PC stopped sending"))??;
        let ended = match msg {
            None => None,
            Some(Msg::FileEnd { hash }) => Some(hash),
            Some(Msg::Cancel) => {
                progress.cancel.store(true, Ordering::Relaxed);
                bail!("the other PC cancelled");
            }
            Some(_) => bail!("unexpected message during a file"),
        };
        // Write once a block has gathered, and whatever is left at the end.
        if pending.len() >= BLOCK || (ended.is_some() && !pending.is_empty()) {
            received += pending.len() as u64;
            if received > size {
                bail!("the other PC sent more data than it announced");
            }
            let file = file.as_mut().ok_or_else(|| anyhow!("data for a file that is complete"))?;
            file.write_all(&pending)
                .await
                .with_context(|| format!("cannot write {}", part.display()))?;
            hasher.update(&pending);
            progress.add(pending.len() as u64);
            pending.clear();
        }
        if let Some(hash) = ended {
            break hash;
        }
    };

    if received != size {
        bail!("{rel} arrived incomplete");
    }
    if their_hash != hasher.finalize().to_hex().to_string() {
        // Do not keep a copy that is known to be wrong.
        drop(file);
        let _ = tokio::fs::remove_file(&part).await;
        stream.send(&Msg::Reject { reason: format!("{rel} did not arrive intact") }).await?;
        bail!("{rel} did not arrive intact");
    }

    if let Some(mut file) = file {
        file.flush().await?;
        let file = file.into_std().await;
        // Keep the original date, so the same file is recognised next time.
        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(mtime));
        drop(file);
        let destination = free_name(&target);
        tokio::fs::rename(&part, &destination)
            .await
            .with_context(|| format!("cannot finish {}", destination.display()))?;
    }
    stream.send(&Msg::FileOk).await?;
    Ok(())
}

/// Default folder for received files: `Downloads\HomeLink` in the user's profile.
pub fn default_receive_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Downloads").join("HomeLink")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_normal_paths() {
        assert_eq!(sanitize("a.txt").unwrap(), PathBuf::from("a.txt"));
        assert_eq!(sanitize("Photos/2024/img 1.jpg").unwrap(), PathBuf::from("Photos").join("2024").join("img 1.jpg"));
    }

    #[test]
    fn sanitize_refuses_paths_that_escape() {
        for bad in [
            "", "/", "..", "../x", "a/../../x", "a//b", "/etc/passwd", "C:/Windows/x",
            "C:x", r"a\..\..\x", r"\\server\share\x", "a/./b", "a/b/", "x\0y", "a:stream",
        ] {
            assert!(sanitize(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn part_name_changes_with_the_source() {
        let target = Path::new("dir").join("movie.mkv");
        let a = part_path(&target, "movie.mkv", 100, 5);
        assert_eq!(a, part_path(&target, "movie.mkv", 100, 5));
        assert_ne!(a, part_path(&target, "movie.mkv", 101, 5));
        assert_ne!(a, part_path(&target, "movie.mkv", 100, 6));
        assert!(a.to_string_lossy().ends_with(".hlpart"));
        assert_eq!(a.parent(), target.parent());
    }

    #[test]
    fn labels() {
        assert_eq!(label_for(&[PathBuf::from("C:/x/movie.mkv")]), "movie.mkv");
        assert_eq!(label_for(&[PathBuf::from("a"), PathBuf::from("b")]), "2 items");
    }
}
