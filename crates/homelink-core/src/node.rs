//! The running device: announces itself, tracks other devices, accepts and
//! opens encrypted connections, and exposes a snapshot for the UI.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::proto::{Beacon, Intent, Msg, APP_TAG, DEFAULT_TCP_PORT, DISCOVERY_PORT, PROTOCOL_VERSION, VERSION};
use crate::secure::SecureStream;
use crate::store::Store;
use crate::screen::{ScreenView, ViewStatus};
use crate::browse::{self, DirEntry};
use crate::{discovery, pairing, screen, transfer, util, wol};

const BEACON_INTERVAL: Duration = Duration::from_secs(2);
/// A device is shown as offline after missing three beacons.
const ONLINE_WINDOW: Duration = Duration::from_secs(7);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(1);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// The pairing code is replaced after this many wrong guesses.
const MAX_PAIRING_FAILS: u32 = 3;

/// Called whenever something the UI shows may have changed.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub struct NodeOptions {
    pub data_dir: PathBuf,
    /// Preferred TCP port; a free one is picked if it is taken.
    pub tcp_port: u16,
    pub discovery_port: u16,
    /// When false this device never shows a pairing code and refuses pairing.
    /// Used for the unattended (headless) mode.
    pub allow_pairing: bool,
    /// Overrides the stored receive folder (used by tests).
    pub receive_dir: Option<PathBuf>,
    /// Whether a viewer of this PC's screen may also use its mouse and keyboard.
    pub allow_remote_input: bool,
}

impl NodeOptions {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            tcp_port: DEFAULT_TCP_PORT,
            discovery_port: DISCOVERY_PORT,
            allow_pairing: true,
            receive_dir: None,
            allow_remote_input: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionState {
    Idle,
    Connecting,
    Connected { rtt_ms: Option<f32> },
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct PeerView {
    pub id: String,
    pub name: String,
    pub addr: Option<SocketAddr>,
    pub online: bool,
    pub paired: bool,
    /// The connection this device opened to the peer.
    pub session: SessionState,
    /// True while the peer has a connection open to this device.
    pub connected_to_us: bool,
    /// True when this device knows how to switch the peer on over the network.
    pub can_wake: bool,
    /// The HomeLink version the peer runs, once it has been seen online.
    pub version: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub my_id: String,
    pub my_name: String,
    pub tcp_port: u16,
    pub pairing_code: Option<String>,
    pub peers: Vec<PeerView>,
    /// Latest status line for the user, e.g. the result of a pairing attempt.
    pub notice: Option<String>,
    /// Newest first.
    pub transfers: Vec<TransferView>,
    pub receive_dir: PathBuf,
    /// The screen this device is viewing, if any. Stays after it ends so the
    /// reason can be shown, until `CloseScreen`.
    pub screen: Option<ScreenView>,
    /// Name of the device that is viewing this PC's screen right now.
    pub shared_with: Option<String>,
    /// The other PC's folder shown in the "Get files" window, while it is open.
    pub browse: Option<BrowseView>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TransferState {
    /// Listing the files to send.
    Preparing,
    Running,
    /// Finished. `skipped` lists items that could not be read and were left out.
    Done { skipped: Vec<String> },
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct TransferView {
    pub id: u64,
    pub peer_id: String,
    pub peer_name: String,
    /// True when this device is the receiver.
    pub incoming: bool,
    pub label: String,
    pub total: u64,
    pub done: u64,
    pub bytes_per_sec: f64,
    pub state: TransferState,
    /// Where the files were saved (incoming transfers only).
    pub folder: Option<PathBuf>,
}

/// The folder of another PC that is open in the "Get files" window.
#[derive(Clone, Debug)]
pub struct BrowseView {
    pub peer_id: String,
    pub peer_name: String,
    /// Empty while the starting places are shown.
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
    pub truncated: bool,
    /// A folder is being asked for; `entries` still shows the previous one.
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum Command {
    Pair { id: String, code: String },
    Connect { id: String },
    Disconnect { id: String },
    Forget { id: String },
    Rename { name: String },
    NewPairingCode,
    /// Contact a device by address when discovery cannot see it.
    AddByAddress { addr: SocketAddr },
    /// Send files and folders to a paired device.
    SendFiles { id: String, paths: Vec<PathBuf> },
    CancelTransfer { id: u64 },
    /// Remove finished, failed and cancelled transfers from the list.
    ClearTransfers,
    SetReceiveDir { path: PathBuf },
    /// View and control the screen of a paired device.
    ViewScreen { id: String },
    /// Stop viewing and forget the view.
    CloseScreen,
    /// Stop the device that is viewing this PC's screen.
    StopSharing,
    /// Switch on a paired device that is off (Wake-on-LAN).
    Wake { id: String },
    /// Show a folder of a paired device; an empty path shows its starting places.
    Browse { id: String, path: String },
    CloseBrowse,
    /// Ask a paired device to send these files and folders of its own to this PC.
    Fetch { id: String, paths: Vec<String> },
}

struct Transfer {
    view: TransferView,
    progress: Arc<transfer::Progress>,
    /// For the speed estimate: bytes done and time at the previous tick.
    last_done: u64,
    last_tick: Instant,
}

struct Discovered {
    name: String,
    addr: SocketAddr,
    last_seen: Instant,
    version: Option<String>,
}

struct Session {
    state: SessionState,
    cancel: Arc<tokio::sync::Notify>,
}

struct Inner {
    store: Store,
    discovered: HashMap<String, Discovered>,
    sessions: HashMap<String, Session>,
    incoming: HashMap<String, u32>,
    pairing_code: Option<String>,
    pairing_fails: u32,
    notice: Option<String>,
    transfers: Vec<Transfer>,
    next_transfer_id: u64,
    viewing: Option<(ScreenView, Arc<tokio::sync::Notify>)>,
    sharing: Option<(String, Arc<tokio::sync::Notify>)>,
    browse: Option<BrowseView>,
    /// Counts folder requests, so a late answer to an older one is dropped.
    browse_seq: u64,
}

struct Shared {
    inner: Mutex<Inner>,
    notify: Notify,
    private_key: Vec<u8>,
    my_id: String,
    tcp_port: u16,
    allow_pairing: bool,
    allow_remote_input: bool,
    receive_dir_override: Option<PathBuf>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic in one task must not take the whole app down with a poisoned lock.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        (self.notify)();
    }

    fn set_notice(&self, text: impl Into<String>) {
        self.lock().notice = Some(text.into());
        self.changed();
    }

    fn my_name(&self) -> String {
        self.lock().store.config.name.clone()
    }

    fn save(&self, inner: &Inner) {
        if let Err(e) = inner.store.save() {
            tracing::error!("cannot save config: {e:#}");
        }
    }

    fn receive_dir(&self) -> PathBuf {
        if let Some(dir) = &self.receive_dir_override {
            return dir.clone();
        }
        match &self.lock().store.config.receive_dir {
            Some(dir) => PathBuf::from(dir),
            None => transfer::default_receive_dir(),
        }
    }

    fn set_session(&self, id: &str, state: SessionState) {
        if let Some(session) = self.lock().sessions.get_mut(id) {
            session.state = state;
        }
        self.changed();
    }
}

#[derive(Clone)]
pub struct NodeHandle {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<Command>,
}

impl NodeHandle {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.shared.lock();
        let now = Instant::now();
        let mut peers: HashMap<String, PeerView> = HashMap::new();

        for trusted in &inner.store.config.trusted {
            peers.insert(
                trusted.id.clone(),
                PeerView {
                    id: trusted.id.clone(),
                    name: trusted.name.clone(),
                    addr: trusted.last_addr.as_deref().and_then(|a| a.parse().ok()),
                    online: false,
                    paired: true,
                    session: SessionState::Idle,
                    connected_to_us: false,
                    can_wake: trusted.mac.is_some(),
                    version: None,
                },
            );
        }
        for (id, found) in &inner.discovered {
            let online = now.duration_since(found.last_seen) < ONLINE_WINDOW;
            let view = peers.entry(id.clone()).or_insert_with(|| PeerView {
                id: id.clone(),
                name: found.name.clone(),
                addr: None,
                online: false,
                paired: false,
                session: SessionState::Idle,
                connected_to_us: false,
                can_wake: false,
                version: None,
            });
            // Unpaired devices disappear from the list once they go offline.
            view.online = online;
            view.addr = Some(found.addr);
            view.name = found.name.clone();
            view.version = found.version.clone();
        }
        for (id, session) in &inner.sessions {
            if let Some(view) = peers.get_mut(id) {
                view.session = session.state.clone();
            }
        }
        for (id, count) in &inner.incoming {
            if let Some(view) = peers.get_mut(id) {
                view.connected_to_us = *count > 0;
            }
        }

        let mut peers: Vec<PeerView> =
            peers.into_values().filter(|p| p.paired || p.online).collect();
        peers.sort_by(|a, b| {
            (!a.paired, !a.online, a.name.to_lowercase(), &a.id)
                .cmp(&(!b.paired, !b.online, b.name.to_lowercase(), &b.id))
        });

        let transfers = inner
            .transfers
            .iter()
            .rev()
            .map(|t| {
                let mut view = t.view.clone();
                view.done = t.progress.done.load(Ordering::Relaxed);
                view.total = t.progress.total.load(Ordering::Relaxed);
                view
            })
            .collect();
        let receive_dir = match (&self.shared.receive_dir_override, &inner.store.config.receive_dir) {
            (Some(dir), _) => dir.clone(),
            (None, Some(dir)) => PathBuf::from(dir),
            (None, None) => transfer::default_receive_dir(),
        };

        Snapshot {
            my_id: self.shared.my_id.clone(),
            my_name: inner.store.config.name.clone(),
            tcp_port: self.shared.tcp_port,
            pairing_code: inner.pairing_code.clone(),
            peers,
            notice: inner.notice.clone(),
            transfers,
            receive_dir,
            screen: inner.viewing.as_ref().map(|(view, _)| view.clone()),
            shared_with: inner.sharing.as_ref().map(|(name, _)| name.clone()),
            browse: inner.browse.clone(),
        }
    }
}

/// Starts the node on the current Tokio runtime.
pub async fn start(options: NodeOptions, notify: Notify) -> Result<NodeHandle> {
    let store = Store::load_or_create(&options.data_dir)?;
    let private_key = store.private_key()?;
    let my_id = util::device_id(&store.public_key()?);

    let listener = match TcpListener::bind(("0.0.0.0", options.tcp_port)).await {
        Ok(listener) => listener,
        // Another instance on this PC already has the usual port.
        Err(_) => TcpListener::bind(("0.0.0.0", 0)).await.context("cannot open a TCP port")?,
    };
    let tcp_port = listener.local_addr()?.port();
    let udp = Arc::new(discovery::bind(options.discovery_port)?);

    let shared = Arc::new(Shared {
        inner: Mutex::new(Inner {
            store,
            discovered: HashMap::new(),
            sessions: HashMap::new(),
            incoming: HashMap::new(),
            pairing_code: options.allow_pairing.then(pairing::new_code),
            pairing_fails: 0,
            notice: None,
            transfers: Vec::new(),
            next_transfer_id: 1,
            viewing: None,
            sharing: None,
            browse: None,
            browse_seq: 0,
        }),
        notify,
        private_key,
        my_id,
        tcp_port,
        allow_pairing: options.allow_pairing,
        allow_remote_input: options.allow_remote_input,
        receive_dir_override: options.receive_dir,
    });
    tracing::info!(id = %shared.my_id, tcp_port, "node started");

    let (commands, command_rx) = mpsc::unbounded_channel();
    tokio::spawn(beacon_loop(shared.clone(), udp.clone(), options.discovery_port));
    tokio::spawn(discovery_loop(shared.clone(), udp));
    tokio::spawn(accept_loop(shared.clone(), listener));
    tokio::spawn(command_loop(shared.clone(), command_rx));
    tokio::spawn(tick_loop(shared.clone()));

    Ok(NodeHandle { shared, commands })
}

async fn beacon_loop(shared: Arc<Shared>, udp: Arc<UdpSocket>, port: u16) {
    loop {
        let beacon = Beacon {
            app: APP_TAG.to_string(),
            v: PROTOCOL_VERSION,
            id: shared.my_id.clone(),
            name: shared.my_name(),
            port: shared.tcp_port,
            ver: VERSION.to_string(),
        };
        discovery::send_beacon(&udp, &beacon, port).await;
        tokio::time::sleep(BEACON_INTERVAL).await;
    }
}

async fn discovery_loop(shared: Arc<Shared>, udp: Arc<UdpSocket>) {
    let mut buf = [0u8; 2048];
    // PCs running an incompatible version, already pointed out to the user.
    let mut mismatched = std::collections::HashSet::new();
    loop {
        let (len, from) = match udp.recv_from(&mut buf).await {
            Ok(received) => received,
            Err(_) => {
                // Windows reports ICMP errors from earlier sends here; they are harmless.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(beacon) = discovery::parse_beacon(&buf[..len]) else {
            if let Some(other) = discovery::parse_mismatched(&buf[..len]) {
                if other.id != shared.my_id && mismatched.insert(other.id.clone()) {
                    let theirs = if other.ver.is_empty() { "an older version".to_string() } else { format!("version {}", other.ver) };
                    tracing::warn!(name = %other.name, their_protocol = other.v, "a PC with an incompatible HomeLink version is on the network");
                    shared.set_notice(format!(
                        "{} runs {theirs} of HomeLink, which cannot work with version {VERSION} on this PC. Install the same version on both.",
                        other.name
                    ));
                }
            }
            continue;
        };
        if beacon.id == shared.my_id {
            continue;
        }
        let addr = SocketAddr::new(from.ip(), beacon.port);
        let previous = shared.lock().discovered.insert(
            beacon.id.clone(),
            Discovered {
                name: beacon.name.clone(),
                addr,
                last_seen: Instant::now(),
                version: (!beacon.ver.is_empty()).then(|| beacon.ver.clone()),
            },
        );
        // On first sight, and until the address is known (for example for a
        // device paired after it was first seen).
        let unknown = shared.lock().store.trusted_by_id(&beacon.id).is_some_and(|p| p.mac.is_none());
        if previous.is_none() || unknown {
            remember_mac(&shared, &beacon.id, from.ip());
        }
        match previous {
            None => {
                tracing::info!(id = %beacon.id, name = %beacon.name, %addr, "device discovered");
                shared.changed();
            }
            Some(old) if old.addr != addr || old.name != beacon.name => shared.changed(),
            Some(_) => {}
        }
    }
}

/// Wakes the UI once a second so devices that stopped announcing turn offline.
/// Notes a paired device's network card address while it is online, so it can
/// be woken later. Runs in the background: the lookup can take a moment.
fn remember_mac(shared: &Arc<Shared>, id: &str, ip: std::net::IpAddr) {
    let std::net::IpAddr::V4(ip) = ip else { return };
    if ip.is_loopback() || shared.lock().store.trusted_by_id(id).is_none() {
        return;
    }
    let (shared, id) = (shared.clone(), id.to_string());
    tokio::spawn(async move {
        let Ok(Some(mac)) = tokio::task::spawn_blocking(move || wol::lookup_mac(ip)).await else { return };
        let mac = wol::format_mac(&mac);
        let mut inner = shared.lock();
        let Some(peer) = inner.store.config.trusted.iter_mut().find(|p| p.id == id) else { return };
        if peer.mac.as_deref() != Some(mac.as_str()) {
            tracing::info!(%id, %mac, "network card address noted for wake-up");
            peer.mac = Some(mac);
            shared.save(&inner);
            drop(inner);
            shared.changed();
        }
    });
}

async fn tick_loop(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        {
            let mut inner = shared.lock();
            let now = Instant::now();
            for t in inner.transfers.iter_mut() {
                if t.view.state != TransferState::Running {
                    continue;
                }
                let done = t.progress.done.load(Ordering::Relaxed);
                let seconds = now.duration_since(t.last_tick).as_secs_f64();
                if seconds > 0.0 {
                    let latest = done.saturating_sub(t.last_done) as f64 / seconds;
                    // Smoothed, so the number on screen does not jump around.
                    t.view.bytes_per_sec = if t.view.bytes_per_sec == 0.0 {
                        latest
                    } else {
                        0.6 * t.view.bytes_per_sec + 0.4 * latest
                    };
                }
                t.last_done = done;
                t.last_tick = now;
            }
        }
        shared.changed();
    }
}

async fn accept_loop(shared: Arc<Shared>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, from)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_incoming(shared, stream).await {
                        tracing::debug!(%from, "incoming connection ended: {e:#}");
                    }
                });
            }
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn handle_incoming(shared: Arc<Shared>, stream: TcpStream) -> Result<()> {
    let mut stream = SecureStream::accept(stream, &shared.private_key).await?;
    let (claimed_id, their_name, intent) = match stream.recv_timeout(REPLY_TIMEOUT).await? {
        Msg::Hello { id, name, intent } => (id, name, intent),
        _ => bail!("expected hello"),
    };
    let their_key = stream.remote_static().to_vec();
    let their_id = util::device_id(&their_key);
    if claimed_id != their_id {
        stream.send(&Msg::Reject { reason: "device ID does not match its key".into() }).await?;
        bail!("peer claimed an ID that is not its own");
    }
    let their_addr = stream.peer_addr();

    match intent {
        Intent::Info => {
            stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
        }
        Intent::Session => {
            let trusted = shared.lock().store.trusted_by_key(&their_key).is_some();
            if !trusted {
                stream.send(&Msg::Reject { reason: "this device is not paired".into() }).await?;
                bail!("unpaired device {their_id} asked for a session");
            }
            {
                let mut inner = shared.lock();
                inner.store.upsert_trusted(&their_key, &their_name, None);
                shared.save(&inner);
                *inner.incoming.entry(their_id.clone()).or_insert(0) += 1;
            }
            shared.changed();
            let result = serve_session(&shared, &mut stream).await;
            {
                let mut inner = shared.lock();
                if let Some(count) = inner.incoming.get_mut(&their_id) {
                    *count = count.saturating_sub(1);
                }
            }
            shared.changed();
            result?;
        }
        Intent::Transfer => {
            let trusted = shared.lock().store.trusted_by_key(&their_key).is_some();
            if !trusted {
                stream.send(&Msg::Reject { reason: "this device is not paired".into() }).await?;
                bail!("unpaired device {their_id} tried to send files");
            }
            stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
            let (label, bytes) = match stream.recv_timeout(REPLY_TIMEOUT).await? {
                Msg::TransferStart { label, bytes, .. } => (label, bytes),
                _ => bail!("expected the start of a transfer"),
            };
            let folder = shared.receive_dir();
            let (transfer_id, progress) = add_transfer(
                &shared,
                &their_id,
                &their_name,
                true,
                label,
                Some(folder.clone()),
                TransferState::Running,
            );
            progress.total.store(bytes, Ordering::Relaxed);
            let result = transfer::receive(&mut stream, &folder, &progress).await;
            finish_transfer(&shared, transfer_id, result.map(|()| Vec::new()));
        }
        Intent::Files => {
            let trusted = shared.lock().store.trusted_by_key(&their_key).is_some();
            if !trusted {
                stream.send(&Msg::Reject { reason: "this device is not paired".into() }).await?;
                bail!("unpaired device {their_id} asked for files");
            }
            stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
            match stream.recv_timeout(REPLY_TIMEOUT).await? {
                Msg::ListDir { path } => {
                    let receive_dir = shared.receive_dir();
                    let listed =
                        tokio::task::spawn_blocking(move || browse::list(&path, &receive_dir)).await?;
                    match listed {
                        Ok(listing) => {
                            let data = serde_json::to_vec(&listing.entries)?;
                            stream
                                .send(&Msg::DirListing {
                                    path: listing.path,
                                    parent: listing.parent,
                                    truncated: listing.truncated,
                                    len: data.len() as u32,
                                })
                                .await?;
                            stream.send_data(&data).await?;
                        }
                        Err(e) => stream.send(&Msg::Reject { reason: format!("{e:#}") }).await?,
                    }
                }
                Msg::Fetch { paths } => {
                    if paths.is_empty() || paths.len() > browse::MAX_FETCH_PATHS {
                        stream.send(&Msg::Reject { reason: "too many files asked for at once".into() }).await?;
                        bail!("{their_id} asked for {} paths", paths.len());
                    }
                    tracing::info!("{their_name} asked for {} files or folders", paths.len());
                    stream.send(&Msg::FetchOk).await?;
                    start_send(&shared, their_id.clone(), paths.into_iter().map(PathBuf::from).collect());
                }
                _ => bail!("expected a request for files"),
            }
        }
        Intent::Screen => {
            let stop = Arc::new(tokio::sync::Notify::new());
            let refusal = {
                let mut inner = shared.lock();
                if inner.store.trusted_by_key(&their_key).is_none() {
                    Some("this device is not paired")
                } else if inner.sharing.is_some() {
                    Some("another device is already viewing that screen")
                } else {
                    inner.sharing = Some((their_name.clone(), stop.clone()));
                    None
                }
            };
            if let Some(reason) = refusal {
                stream.send(&Msg::Reject { reason: reason.into() }).await?;
                bail!("screen request from {their_id} refused: {reason}");
            }
            shared.set_notice(format!("{their_name} is viewing this screen."));
            tracing::info!(peer = %their_id, "screen sharing started");
            let result = async {
                stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
                screen::serve(stream, shared.allow_remote_input, stop).await
            }
            .await;
            shared.lock().sharing = None;
            shared.set_notice(format!("{their_name} stopped viewing this screen."));
            tracing::info!(peer = %their_id, "screen sharing ended");
            return result;
        }
        Intent::Pair => {
            let code = shared.lock().pairing_code.clone();
            let Some(code) = code.filter(|_| shared.allow_pairing) else {
                stream
                    .send(&Msg::Reject { reason: "pairing is turned off on that device".into() })
                    .await?;
                bail!("pairing refused: not allowed");
            };
            stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
            let accepted = pairing::respond(&mut stream, &code, &their_id, &shared.my_id).await?;
            if !accepted {
                let replaced = {
                    let mut inner = shared.lock();
                    inner.pairing_fails += 1;
                    let replace = inner.pairing_fails >= MAX_PAIRING_FAILS;
                    if replace {
                        inner.pairing_code = Some(pairing::new_code());
                        inner.pairing_fails = 0;
                    }
                    replace
                };
                shared.set_notice(if replaced {
                    format!("{their_name} entered a wrong code too often. A new code was made.")
                } else {
                    format!("{their_name} entered a wrong pairing code.")
                });
                bail!("wrong pairing code from {their_id}");
            }
            {
                let mut inner = shared.lock();
                // Remember the port from discovery, not the temporary one this connection came from.
                let addr = inner
                    .discovered
                    .get(&their_id)
                    .map(|d| d.addr.to_string())
                    .or_else(|| their_addr.map(|a| a.to_string()));
                inner.store.upsert_trusted(&their_key, &their_name, addr);
                shared.save(&inner);
                // Each code works once.
                inner.pairing_code = Some(pairing::new_code());
                inner.pairing_fails = 0;
            }
            stream.send(&Msg::PairDone).await?;
            shared.set_notice(format!("Paired with {their_name}."));
        }
    }
    Ok(())
}

/// Phase 1 sessions only answer pings; file transfer and screen sharing plug in here later.
async fn serve_session(shared: &Shared, stream: &mut SecureStream) -> Result<()> {
    stream.send(&Msg::HelloAck { name: shared.my_name() }).await?;
    loop {
        match stream.recv_timeout(Duration::from_secs(15)).await? {
            Msg::Ping { n } => stream.send(&Msg::Pong { n }).await?,
            Msg::Bye => return Ok(()),
            _ => bail!("unexpected message in session"),
        }
    }
}

async fn command_loop(shared: Arc<Shared>, mut commands: mpsc::UnboundedReceiver<Command>) {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Pair { id, code } => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    match pair_with(&shared, &id, &code).await {
                        Ok(name) => shared.set_notice(format!("Paired with {name}.")),
                        Err(e) => shared.set_notice(format!("Pairing failed: {e}")),
                    }
                });
            }
            Command::Connect { id } => start_session(&shared, id),
            Command::Disconnect { id } => {
                if let Some(session) = shared.lock().sessions.get(&id) {
                    session.cancel.notify_one();
                }
            }
            Command::Forget { id } => {
                {
                    let mut inner = shared.lock();
                    if let Some(session) = inner.sessions.remove(&id) {
                        session.cancel.notify_one();
                    }
                    inner.store.forget(&id);
                    shared.save(&inner);
                }
                shared.changed();
            }
            Command::Rename { name } => {
                let name = name.trim().to_string();
                if !name.is_empty() {
                    let mut inner = shared.lock();
                    inner.store.config.name = name;
                    shared.save(&inner);
                }
                shared.changed();
            }
            Command::NewPairingCode => {
                if shared.allow_pairing {
                    let mut inner = shared.lock();
                    inner.pairing_code = Some(pairing::new_code());
                    inner.pairing_fails = 0;
                }
                shared.changed();
            }
            Command::SendFiles { id, paths } => start_send(&shared, id, paths),
            Command::CancelTransfer { id } => {
                let inner = shared.lock();
                if let Some(t) = inner.transfers.iter().find(|t| t.view.id == id) {
                    t.progress.cancel.store(true, Ordering::Relaxed);
                }
            }
            Command::ClearTransfers => {
                shared.lock().transfers.retain(|t| {
                    matches!(t.view.state, TransferState::Preparing | TransferState::Running)
                });
                shared.changed();
            }
            Command::SetReceiveDir { path } => {
                {
                    let mut inner = shared.lock();
                    inner.store.config.receive_dir = Some(path.to_string_lossy().into_owned());
                    shared.save(&inner);
                }
                shared.changed();
            }
            Command::ViewScreen { id } => start_view(&shared, id),
            Command::Browse { id, path } => start_browse(&shared, id, path),
            Command::CloseBrowse => {
                {
                    let mut inner = shared.lock();
                    inner.browse = None;
                    inner.browse_seq += 1;
                }
                shared.changed();
            }
            Command::Fetch { id, paths } => start_fetch(&shared, id, paths),
            Command::CloseScreen => {
                if let Some((_, cancel)) = shared.lock().viewing.take() {
                    cancel.notify_one();
                }
                shared.changed();
            }
            Command::StopSharing => {
                if let Some((_, stop)) = &shared.lock().sharing {
                    stop.notify_one();
                }
            }
            Command::Wake { id } => {
                let target = {
                    let inner = shared.lock();
                    inner.store.trusted_by_id(&id).map(|p| (p.name.clone(), p.mac.as_deref().and_then(wol::parse_mac)))
                };
                let shared = shared.clone();
                tokio::spawn(async move {
                    match target {
                        Some((name, Some(mac))) => match wol::wake(&mac).await {
                            Ok(()) => shared.set_notice(format!(
                                "Wake-up signal sent to {name}. It appears in the list when it has started."
                            )),
                            Err(e) => shared.set_notice(format!("Could not send the wake-up signal: {e}")),
                        },
                        _ => shared.set_notice("That PC's network card address is not known yet."),
                    }
                });
            }
            Command::AddByAddress { addr } => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    match probe(&shared, addr).await {
                        Ok(name) => shared.set_notice(format!("Found {name} at {addr}.")),
                        Err(e) => shared.set_notice(format!("Nothing found at {addr}: {e}")),
                    }
                });
            }
        }
    }
}

/// The address to reach a device at: fresh discovery first, then the last known one.
fn address_of(shared: &Shared, id: &str) -> Option<SocketAddr> {
    let inner = shared.lock();
    inner.discovered.get(id).map(|d| d.addr).or_else(|| {
        inner
            .store
            .trusted_by_id(id)
            .and_then(|t| t.last_addr.as_deref())
            .and_then(|a| a.parse().ok())
    })
}

async fn open(shared: &Shared, addr: SocketAddr) -> Result<SecureStream> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("no answer from {addr}"))?
        .with_context(|| format!("cannot reach {addr}"))?;
    SecureStream::connect(tcp, &shared.private_key).await
}

/// Sends the hello and waits for the answer, so a refusal is always read
/// before anything else is sent. Returns the other device's name.
async fn hello(shared: &Shared, stream: &mut SecureStream, intent: Intent) -> Result<String> {
    stream
        .send(&Msg::Hello { id: shared.my_id.clone(), name: shared.my_name(), intent })
        .await?;
    match stream.recv_timeout(REPLY_TIMEOUT).await? {
        Msg::HelloAck { name } => Ok(name),
        Msg::Reject { reason } => bail!("{reason}"),
        _ => bail!("unexpected reply"),
    }
}

async fn probe(shared: &Shared, addr: SocketAddr) -> Result<String> {
    let mut stream = open(shared, addr).await?;
    let name = hello(shared, &mut stream, Intent::Info).await?;
    let id = util::device_id(stream.remote_static());
    if id == shared.my_id {
        bail!("that is this device");
    }
    shared.lock().discovered.insert(
        id,
        Discovered { name: name.clone(), addr, last_seen: Instant::now(), version: None },
    );
    Ok(name)
}

async fn pair_with(shared: &Shared, id: &str, code: &str) -> Result<String> {
    let code = pairing::normalize_code(code);
    if code.len() != 6 {
        bail!("the code has 6 digits");
    }
    let addr = address_of(shared, id).ok_or_else(|| anyhow!("device address is not known"))?;
    let mut stream = open(shared, addr).await?;
    let their_key = stream.remote_static().to_vec();
    if util::device_id(&their_key) != id {
        bail!("a different device answered at that address");
    }
    let name = hello(shared, &mut stream, Intent::Pair).await?;
    pairing::initiate(&mut stream, &code, &shared.my_id, id).await?;

    let mut inner = shared.lock();
    inner.store.upsert_trusted(&their_key, &name, Some(addr.to_string()));
    shared.save(&inner);
    Ok(name)
}

fn start_view(shared: &Arc<Shared>, id: String) {
    let cancel = Arc::new(tokio::sync::Notify::new());
    let (view, outgoing) = {
        let mut inner = shared.lock();
        let name = inner.store.trusted_by_id(&id).map(|t| t.name.clone()).unwrap_or_else(|| id.clone());
        let (view, outgoing) = ScreenView::new(id.clone(), name);
        // Only one screen is viewed at a time.
        if let Some((_, old)) = inner.viewing.replace((view.clone(), cancel.clone())) {
            old.notify_one();
        }
        (view, outgoing)
    };
    shared.changed();

    let shared = shared.clone();
    tokio::spawn(async move {
        let result = async {
            let (mut stream, _) = open_trusted(&shared, &id).await?;
            hello(&shared, &mut stream, Intent::Screen).await?;
            screen::view(stream, view.clone(), outgoing, shared.notify.clone(), cancel).await
        }
        .await;
        if let Err(e) = &result {
            tracing::warn!("viewing {id} ended: {e:#}");
        }
        view.set_status(ViewStatus::Ended(result.err().map(|e| e.to_string())));
        shared.changed();
    });
}

/// Connects to a paired device and checks that the paired key answered.
async fn open_trusted(shared: &Shared, id: &str) -> Result<(SecureStream, SocketAddr)> {
    let expected_key = {
        let inner = shared.lock();
        let trusted = inner.store.trusted_by_id(id).ok_or_else(|| anyhow!("device is not paired"))?;
        util::from_hex(&trusted.public_key)?
    };
    // Right after start-up the device may not have been heard from yet.
    let mut addr = address_of(shared, id);
    for _ in 0..40 {
        if addr.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        addr = address_of(shared, id);
    }
    let addr = addr.ok_or_else(|| anyhow!("that PC was not found on the network"))?;
    let stream = open(shared, addr).await?;
    // The handshake proved which key is on the other end; it must be the paired one.
    if stream.remote_static() != expected_key.as_slice() {
        bail!("the device at that address is not the paired one");
    }
    Ok((stream, addr))
}

fn start_session(shared: &Arc<Shared>, id: String) {
    let cancel = Arc::new(tokio::sync::Notify::new());
    {
        let mut inner = shared.lock();
        if let Some(existing) = inner.sessions.get(&id) {
            if matches!(existing.state, SessionState::Connecting | SessionState::Connected { .. }) {
                return;
            }
        }
        inner.sessions.insert(
            id.clone(),
            Session { state: SessionState::Connecting, cancel: cancel.clone() },
        );
    }
    shared.changed();

    let shared = shared.clone();
    tokio::spawn(async move {
        let outcome = run_session(&shared, &id, &cancel).await;
        let state = match outcome {
            Ok(()) => SessionState::Idle,
            Err(e) => SessionState::Failed(e.to_string()),
        };
        shared.set_session(&id, state);
    });
}

async fn run_session(shared: &Shared, id: &str, cancel: &tokio::sync::Notify) -> Result<()> {
    let expected_key = {
        let inner = shared.lock();
        let trusted = inner.store.trusted_by_id(id).ok_or_else(|| anyhow!("device is not paired"))?;
        util::from_hex(&trusted.public_key)?
    };
    let addr = address_of(shared, id).ok_or_else(|| anyhow!("device address is not known"))?;
    let mut stream = open(shared, addr).await?;
    // The handshake proved which key is on the other end; it must be the paired one.
    if stream.remote_static() != expected_key.as_slice() {
        bail!("the device at that address is not the paired one");
    }
    let name = hello(shared, &mut stream, Intent::Session).await?;
    {
        let mut inner = shared.lock();
        inner.store.upsert_trusted(&expected_key, &name, Some(addr.to_string()));
        shared.save(&inner);
    }
    shared.set_session(id, SessionState::Connected { rtt_ms: None });

    let mut n = 0u64;
    loop {
        n += 1;
        let sent = Instant::now();
        stream.send(&Msg::Ping { n }).await?;
        match stream.recv_timeout(REPLY_TIMEOUT).await? {
            Msg::Pong { n: echoed } if echoed == n => {}
            _ => bail!("connection lost"),
        }
        let rtt_ms = sent.elapsed().as_secs_f32() * 1000.0;
        shared.set_session(id, SessionState::Connected { rtt_ms: Some(rtt_ms) });

        tokio::select! {
            _ = tokio::time::sleep(PING_INTERVAL) => {}
            _ = cancel.notified() => {
                let _ = stream.send(&Msg::Bye).await;
                return Ok(());
            }
        }
    }
}

fn add_transfer(
    shared: &Shared,
    peer_id: &str,
    peer_name: &str,
    incoming: bool,
    label: String,
    folder: Option<PathBuf>,
    state: TransferState,
) -> (u64, Arc<transfer::Progress>) {
    let progress = Arc::new(transfer::Progress::default());
    let id = {
        let mut inner = shared.lock();
        let id = inner.next_transfer_id;
        inner.next_transfer_id += 1;
        inner.transfers.push(Transfer {
            view: TransferView {
                id,
                peer_id: peer_id.to_string(),
                peer_name: peer_name.to_string(),
                incoming,
                label,
                total: 0,
                done: 0,
                bytes_per_sec: 0.0,
                state,
                folder,
            },
            progress: progress.clone(),
            last_done: 0,
            last_tick: Instant::now(),
        });
        id
    };
    shared.changed();
    (id, progress)
}

fn set_transfer_state(shared: &Shared, id: u64, state: TransferState) {
    if let Some(t) = shared.lock().transfers.iter_mut().find(|t| t.view.id == id) {
        t.view.state = state;
        t.last_tick = Instant::now();
    }
    shared.changed();
}

fn finish_transfer(shared: &Shared, id: u64, result: Result<Vec<String>>) {
    let cancelled = shared
        .lock()
        .transfers
        .iter()
        .find(|t| t.view.id == id)
        .is_some_and(|t| t.progress.cancel.load(Ordering::Relaxed));
    let state = match result {
        Ok(skipped) => TransferState::Done { skipped },
        Err(_) if cancelled => TransferState::Cancelled,
        Err(e) => {
            tracing::warn!("transfer {id} failed: {e:#}");
            TransferState::Failed(format!("{e:#}"))
        }
    };
    set_transfer_state(shared, id, state);
}

/// An older HomeLink does not know the request and just closes the connection.
fn files_hello_error(e: anyhow::Error) -> anyhow::Error {
    let text = format!("{e:#}");
    if text.contains("paired") {
        e
    } else {
        anyhow!("that PC did not accept the request. It may run an older HomeLink version; update it first")
    }
}

async fn ask_listing(shared: &Shared, id: &str, path: String) -> Result<browse::Listing> {
    let (mut stream, _) = open_trusted(shared, id).await?;
    hello(shared, &mut stream, Intent::Files).await.map_err(files_hello_error)?;
    stream.send(&Msg::ListDir { path }).await?;
    let (path, parent, truncated, len) = match stream.recv_timeout(REPLY_TIMEOUT * 4).await? {
        Msg::DirListing { path, parent, truncated, len } => (path, parent, truncated, len as usize),
        Msg::Reject { reason } => bail!("{reason}"),
        _ => bail!("unexpected reply"),
    };
    if len > browse::MAX_LISTING_BYTES {
        bail!("that folder is too large to list");
    }
    let mut data = Vec::with_capacity(len);
    while data.len() < len {
        let part = timeout(REPLY_TIMEOUT, stream.recv_into(&mut data))
            .await
            .map_err(|_| anyhow!("the other PC stopped answering"))??;
        if part.is_some() {
            bail!("the folder list was cut short");
        }
    }
    let entries: Vec<DirEntry> = serde_json::from_slice(&data)?;
    Ok(browse::Listing { path, parent, entries, truncated })
}

fn start_browse(shared: &Arc<Shared>, id: String, path: String) {
    let seq = {
        let mut inner = shared.lock();
        let peer_name =
            inner.store.trusted_by_id(&id).map(|t| t.name.clone()).unwrap_or_else(|| id.clone());
        inner.browse_seq += 1;
        let mut view = match inner.browse.take() {
            Some(view) if view.peer_id == id => view,
            _ => BrowseView {
                peer_id: id.clone(),
                peer_name,
                path: String::new(),
                parent: None,
                entries: Vec::new(),
                truncated: false,
                loading: true,
                error: None,
            },
        };
        view.loading = true;
        view.error = None;
        inner.browse = Some(view);
        inner.browse_seq
    };
    shared.changed();
    let shared = shared.clone();
    tokio::spawn(async move {
        let result = ask_listing(&shared, &id, path).await;
        {
            let mut inner = shared.lock();
            if inner.browse_seq != seq {
                return;
            }
            let Some(view) = inner.browse.as_mut() else { return };
            view.loading = false;
            match result {
                Ok(listing) => {
                    view.path = listing.path;
                    view.parent = listing.parent;
                    view.entries = listing.entries;
                    view.truncated = listing.truncated;
                }
                Err(e) => view.error = Some(format!("{e:#}")),
            }
        }
        shared.changed();
    });
}

fn start_fetch(shared: &Arc<Shared>, id: String, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        let count = paths.len();
        let result = async {
            let (mut stream, _) = open_trusted(&shared, &id).await?;
            let name = hello(&shared, &mut stream, Intent::Files).await.map_err(files_hello_error)?;
            stream.send(&Msg::Fetch { paths }).await?;
            match stream.recv_timeout(REPLY_TIMEOUT).await? {
                Msg::FetchOk => Ok(name),
                Msg::Reject { reason } => bail!("{reason}"),
                _ => bail!("unexpected reply"),
            }
        }
        .await;
        shared.set_notice(match result {
            Ok(name) => format!(
                "{name} is sending {count} {}. See File transfers below.",
                if count == 1 { "item" } else { "items" }
            ),
            Err(e) => format!("Could not get the files: {e:#}"),
        });
    });
}

fn start_send(shared: &Arc<Shared>, id: String, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let peer_name = {
        let inner = shared.lock();
        inner.store.trusted_by_id(&id).map(|t| t.name.clone()).unwrap_or_else(|| id.clone())
    };
    let label = transfer::label_for(&paths);
    let (transfer_id, progress) = add_transfer(
        shared,
        &id,
        &peer_name,
        false,
        label.clone(),
        None,
        TransferState::Preparing,
    );
    let shared = shared.clone();
    tokio::spawn(async move {
        let result = run_send(&shared, &id, paths, &label, transfer_id, &progress).await;
        finish_transfer(&shared, transfer_id, result);
    });
}

async fn run_send(
    shared: &Shared,
    id: &str,
    paths: Vec<PathBuf>,
    label: &str,
    transfer_id: u64,
    progress: &transfer::Progress,
) -> Result<Vec<String>> {
    let expected_key = {
        let inner = shared.lock();
        let trusted = inner.store.trusted_by_id(id).ok_or_else(|| anyhow!("device is not paired"))?;
        util::from_hex(&trusted.public_key)?
    };
    // Walking a big folder reads the disk, so it runs off the async threads.
    let plan = tokio::task::spawn_blocking(move || transfer::scan(&paths)).await?;
    if plan.entries.is_empty() {
        bail!("nothing to send: {}", plan.skipped.join(", "));
    }
    progress.total.store(plan.total_bytes, Ordering::Relaxed);
    set_transfer_state(shared, transfer_id, TransferState::Running);

    let addr = address_of(shared, id).ok_or_else(|| anyhow!("device address is not known"))?;
    let mut stream = open(shared, addr).await?;
    if stream.remote_static() != expected_key.as_slice() {
        bail!("the device at that address is not the paired one");
    }
    hello(shared, &mut stream, Intent::Transfer).await?;
    transfer::send(&mut stream, plan, label, progress).await
}
