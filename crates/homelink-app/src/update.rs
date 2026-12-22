//! Automatic updates from the project's GitHub releases.
//!
//! A release carries `homelink.exe` and a small `update.json` naming its
//! version, size and hash, signed with the project's release key. The program
//! only ever replaces itself with a file that the signature covers and that
//! is newer than itself, so neither a tampered download nor an old release
//! can be installed this way.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use homelink_core::proto::VERSION;
use homelink_core::util;
use serde::{Deserialize, Serialize};

/// The public half of the release key. The private half never leaves the
/// maintainer's PC and is not in the repository.
const PUBLIC_KEY: &str = "08f8d4725167684706f83ab7116cec9d607f84b4d3c97dfaa2768eae6603c6f7";
/// Where releases live. `HOMELINK_UPDATE_URL` points somewhere else for
/// testing; whatever is served there must still carry a valid signature.
const RELEASES: &str = "https://github.com/mi2424/HomeLink/releases";

const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_EXE_BYTES: u64 = 300 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Manifest {
    pub version: String,
    /// BLAKE3 of the program file, in hex.
    pub blake3: String,
    pub size: u64,
    /// Ed25519 signature over version, hash and size, in hex.
    pub sig: String,
}

fn signed_text(version: &str, blake3: &str, size: u64) -> Vec<u8> {
    format!("homelink-update\n{version}\n{blake3}\n{size}").into_bytes()
}

/// "1.2.3" as numbers; `None` for anything else.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().trim_start_matches('v').split('.');
    let mut next = || parts.next()?.parse::<u64>().ok();
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn verify(manifest: &Manifest, public_key: &str) -> Result<()> {
    let key: [u8; 32] =
        util::from_hex(public_key)?.try_into().map_err(|_| anyhow!("bad release key"))?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| anyhow!("bad release key"))?;
    let sig: [u8; 64] = util::from_hex(&manifest.sig)
        .ok()
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| anyhow!("the update's signature is malformed"))?;
    key.verify_strict(
        &signed_text(&manifest.version, &manifest.blake3, manifest.size),
        &ed25519_dalek::Signature::from_bytes(&sig),
    )
    .map_err(|_| anyhow!("the update is not signed by the HomeLink release key"))
}

fn sign(secret: &[u8; 32], program: &[u8], version: &str) -> Manifest {
    let blake3 = blake3::hash(program).to_hex().to_string();
    let size = program.len() as u64;
    let sig = SigningKey::from_bytes(secret).sign(&signed_text(version, &blake3, size));
    Manifest { version: version.to_string(), blake3, size, sig: util::to_hex(&sig.to_bytes()) }
}

fn read_secret(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read the release key {}", path.display()))?;
    util::from_hex(text.trim())?.try_into().map_err(|_| anyhow!("the release key file is damaged"))
}

/// `--new-release-key <file>`: makes the key that signs releases. Prints the
/// public half, which goes into `PUBLIC_KEY` above.
pub fn new_release_key(path: &Path) -> Result<String> {
    if path.exists() {
        bail!("{} already exists; a new key would lock out every installed copy", path.display());
    }
    let mut secret = [0u8; 32];
    rand::fill(&mut secret[..]);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, util::to_hex(&secret))?;
    Ok(util::to_hex(&SigningKey::from_bytes(&secret).verifying_key().to_bytes()))
}

/// `--sign-release <key file> <update.json>`: signs this very program file,
/// so the version in the manifest is always the version of the file.
pub fn sign_release(key: &Path, out: &Path) -> Result<String> {
    let secret = read_secret(key)?;
    let public = util::to_hex(&SigningKey::from_bytes(&secret).verifying_key().to_bytes());
    if public != PUBLIC_KEY {
        bail!("this key does not match the one built into the program ({public})");
    }
    let program = std::fs::read(std::env::current_exe()?)?;
    let manifest = sign(&secret, &program, VERSION);
    verify(&manifest, PUBLIC_KEY)?;
    std::fs::write(out, serde_json::to_string_pretty(&manifest)?)?;
    Ok(format!("signed version {} ({} bytes)", manifest.version, manifest.size))
}

fn base_url() -> String {
    std::env::var("HOMELINK_UPDATE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| RELEASES.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn http(limit: Duration) -> ureq::Agent {
    use ureq::tls::{TlsConfig, TlsProvider};
    ureq::config::Config::builder()
        // Windows' own TLS and certificate store.
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .timeout_global(Some(limit))
        .user_agent(format!("HomeLink/{VERSION}"))
        .build()
        .new_agent()
}

/// Asks for the newest release. `Some` only when it is properly signed and
/// newer than this program.
fn check() -> Result<Option<Manifest>> {
    let url = format!("{}/latest/download/update.json", base_url());
    let mut response = http(Duration::from_secs(30)).get(&url).call().map_err(|e| anyhow!("{e}"))?;
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_MANIFEST_BYTES)
        .read_to_string()
        .map_err(|e| anyhow!("{e}"))?;
    let manifest: Manifest = serde_json::from_str(&text).context("the update information is not readable")?;
    verify(&manifest, PUBLIC_KEY)?;
    if manifest.size == 0 || manifest.size > MAX_EXE_BYTES {
        bail!("the update has an impossible size");
    }
    Ok(is_newer(&manifest.version, VERSION).then_some(manifest))
}

fn own_path() -> Result<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe().context("cannot find this program's own path")?;
    let dir = exe.parent().ok_or_else(|| anyhow!("this program has no folder"))?.to_path_buf();
    Ok((exe, dir))
}

/// Removes what an earlier update left behind. The previous program file can
/// only go once nothing runs from it any more, so this is tried at each start.
pub fn clean_up() {
    let Ok((_, dir)) = own_path() else { return };
    let Ok(list) = std::fs::read_dir(&dir) else { return };
    for entry in list.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name == "homelink.new.exe" || (name.starts_with("homelink.old-") && name.ends_with(".exe")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Downloads the release into `target`, checking size and hash on the way.
fn download(manifest: &Manifest, target: &Path, progress: &dyn Fn(u8)) -> Result<()> {
    let url = format!("{}/download/v{}/homelink.exe", base_url(), manifest.version);
    let mut response = http(Duration::from_secs(20 * 60)).get(&url).call().map_err(|e| anyhow!("{e}"))?;
    let mut reader = response.body_mut().with_config().limit(manifest.size + 1).reader();
    let mut file = std::fs::File::create(target)
        .with_context(|| format!("cannot write to {}", target.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buffer).map_err(|e| anyhow!("the download stopped: {e}"))?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > manifest.size {
            bail!("the download is larger than the signed size");
        }
        hasher.update(&buffer[..n]);
        file.write_all(&buffer[..n])?;
        progress((done * 100 / manifest.size) as u8);
    }
    file.sync_all()?;
    if done != manifest.size || hasher.finalize().to_hex().as_str() != manifest.blake3 {
        bail!("the downloaded file does not match the signed one");
    }
    Ok(())
}

/// The new program must start on this PC and say it is the promised version.
fn try_run(program: &Path, version: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new(program)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("the new version does not start on this PC")?;
    let said = String::from_utf8_lossy(&output.stdout);
    if said.trim() != format!("HomeLink {version}") {
        bail!("the new version did not identify itself correctly");
    }
    Ok(())
}

/// Downloads, checks and puts the new program in place of this one. This
/// process keeps running from the old file, which is renamed, not deleted.
fn install(manifest: &Manifest, progress: &dyn Fn(u8)) -> Result<()> {
    let (exe, dir) = own_path()?;
    let new = dir.join("homelink.new.exe");
    let result = (|| {
        download(manifest, &new, progress)?;
        try_run(&new, &manifest.version)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let old = dir.join(format!("homelink.old-{stamp}.exe"));
        std::fs::rename(&exe, &old).context("cannot move the running program aside")?;
        if let Err(e) = std::fs::rename(&new, &exe) {
            // Put things back exactly as they were.
            let _ = std::fs::rename(&old, &exe);
            return Err(e).context("cannot put the new program in place");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

/// True when restarting the program would interrupt nothing.
pub fn is_idle(snapshot: &homelink_core::Snapshot) -> bool {
    use homelink_core::TransferState;
    snapshot.screen.is_none()
        && snapshot.shared_with.is_none()
        && snapshot.browse.is_none()
        && !snapshot
            .transfers
            .iter()
            .any(|t| matches!(t.state, TransferState::Preparing | TransferState::Running))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Not checked yet.
    Quiet,
    Checking,
    UpToDate,
    /// The release page could not be reached (no internet, usually).
    Unreachable(String),
    /// A newer version exists; it is installed as soon as the PC is not busy.
    Waiting { version: String },
    Downloading { version: String, percent: u8 },
    Restarting { version: String },
    Failed(String),
}

/// What happens once the new program is in place.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AfterInstall {
    /// Start the new program with the same options, then leave (the window).
    Relaunch,
    /// Just leave: the background service starts the program again by itself.
    Exit,
}

#[derive(Clone)]
pub struct Updater {
    status: Arc<Mutex<Status>>,
    kick: mpsc::Sender<()>,
}

impl Updater {
    /// Starts checking in the background: once after `first`, then every half hour.
    /// `idle` says whether the program may restart right now; `changed` is
    /// called whenever the status changes.
    pub fn start(
        first: Duration,
        after: AfterInstall,
        idle: impl Fn() -> bool + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> Self {
        let status = Arc::new(Mutex::new(Status::Quiet));
        let (kick, kicked) = mpsc::channel::<()>();
        let shared = status.clone();
        let set = move |value: Status| {
            *shared.lock().unwrap() = value;
            changed();
        };
        let work = move || {
            let mut wait = first;
            loop {
                match kicked.recv_timeout(wait) {
                    Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                wait = CHECK_EVERY;
                set(Status::Checking);
                let manifest = match check() {
                    Ok(Some(manifest)) => manifest,
                    Ok(None) => {
                        tracing::debug!("update check: up to date");
                        set(Status::UpToDate);
                        continue;
                    }
                    Err(e) => {
                        // No internet is normal on a home network; stay quiet about it.
                        tracing::info!("update check failed: {e:#}");
                        set(Status::Unreachable(format!("{e:#}")));
                        continue;
                    }
                };
                let version = manifest.version.clone();
                tracing::info!(%version, "a newer version is available");
                set(Status::Waiting { version: version.clone() });
                while !idle() {
                    std::thread::sleep(Duration::from_secs(3));
                }
                set(Status::Downloading { version: version.clone(), percent: 0 });
                let last = std::cell::Cell::new(0u8);
                let result = install(&manifest, &|percent| {
                    if percent != last.get() {
                        last.set(percent);
                        set(Status::Downloading { version: version.clone(), percent });
                    }
                });
                match result {
                    Ok(()) => {
                        tracing::info!(%version, "update installed; restarting");
                        set(Status::Restarting { version });
                        finish(after);
                    }
                    Err(e) => {
                        tracing::warn!("update to {version} failed: {e:#}");
                        set(Status::Failed(format!("Updating to version {version} did not work: {e:#}")));
                    }
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("update".into()).spawn(work) {
            tracing::warn!("cannot start the update check: {e}");
        }
        Self { status, kick }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// Check again right now.
    pub fn check_now(&self) {
        let _ = self.kick.send(());
    }
}

fn finish(after: AfterInstall) -> ! {
    if after == AfterInstall::Relaunch {
        if let Ok((exe, _)) = own_path() {
            // The same options as this run, minus the marker of an earlier update.
            let mut args: Vec<String> = Vec::new();
            let mut given = std::env::args().skip(1);
            while let Some(arg) = given.next() {
                if arg == "--after-update" {
                    given.next();
                } else {
                    args.push(arg);
                }
            }
            let started = std::process::Command::new(&exe)
                .args(&args)
                .arg("--after-update")
                .arg(std::process::id().to_string())
                .spawn();
            if let Err(e) = started {
                tracing::error!("the new version could not be started: {e}");
            }
        }
    }
    std::process::exit(0);
}

/// `--after-update <pid>`: the new program waits for the old one to be gone,
/// so the network port is free again.
pub fn wait_for_old(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // SAFETY: plain calls; a null handle means the process is already gone.
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            WaitForSingleObject(handle, 15_000);
            CloseHandle(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v10.0.1"), Some((10, 0, 1)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.2.x"), None);
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.9", "1.0.0"));
        assert!(!is_newer("nonsense", "1.0.0"));
    }

    #[test]
    fn only_properly_signed_updates_pass() {
        let secret = [7u8; 32];
        let public = util::to_hex(&SigningKey::from_bytes(&secret).verifying_key().to_bytes());
        let manifest = sign(&secret, b"the program", "1.2.3");
        verify(&manifest, &public).unwrap();

        // Any change to what was signed is refused.
        let mut other = manifest.clone();
        other.version = "9.9.9".into();
        assert!(verify(&other, &public).is_err());
        let mut other = manifest.clone();
        other.size += 1;
        assert!(verify(&other, &public).is_err());
        let mut other = manifest.clone();
        other.blake3 = blake3::hash(b"another program").to_hex().to_string();
        assert!(verify(&other, &public).is_err());
        let mut other = manifest.clone();
        other.sig = "00".repeat(64);
        assert!(verify(&other, &public).is_err());
        other.sig = "zz".into();
        assert!(verify(&other, &public).is_err());

        // Signed by somebody else's key.
        let stranger = sign(&[8u8; 32], b"the program", "1.2.3");
        assert!(verify(&stranger, &public).is_err());
    }

    #[test]
    fn the_built_in_key_is_a_real_key() {
        let key: [u8; 32] = util::from_hex(PUBLIC_KEY).unwrap().try_into().unwrap();
        assert_ne!(key, [0u8; 32], "run --new-release-key and paste the public key");
        VerifyingKey::from_bytes(&key).unwrap();
    }
}
