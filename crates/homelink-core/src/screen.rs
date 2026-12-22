//! Screen sharing over an encrypted connection.
//!
//! `serve` runs on the PC being shared: it sends video and replays the
//! viewer's mouse and keyboard. `view` runs on the PC being used: it receives
//! and decodes the video and sends input back.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use homelink_screen::decoder::Decoder;
use homelink_screen::host::{Host, HostEvent};
use homelink_screen::input::{InputEvent, InputThread};
use tokio::sync::{mpsc, Notify as Signal};
use tokio::time::timeout;

use crate::proto::Msg;
use crate::secure::{SecureReader, SecureStream, SecureWriter};
use homelink_screen::clipboard;

/// Each side sends something at least this often, so a dead link is noticed.
const PING_INTERVAL: Duration = Duration::from_secs(2);
const SILENCE_LIMIT: Duration = Duration::from_secs(8);
/// A write that takes this long means the other side stopped reading.
const WRITE_LIMIT: Duration = Duration::from_secs(10);
/// A sanity limit on one encoded frame.
const MAX_FRAME: usize = 64 * 1024 * 1024;

async fn write(writer: &mut SecureWriter, msg: &Msg, data: &[u8]) -> Result<()> {
    timeout(WRITE_LIMIT, writer.send_with_data(msg, data))
        .await
        .map_err(|_| anyhow!("the other PC stopped receiving"))?
}

/// Reads the `len` bytes of data that follow a message.
async fn read_data(reader: &mut SecureReader, len: usize, limit: usize) -> Result<Vec<u8>> {
    if len > limit {
        bail!("the other PC sent more data than allowed");
    }
    let mut data = Vec::with_capacity(len);
    while data.len() < len {
        let part = timeout(SILENCE_LIMIT, reader.recv_into(&mut data))
            .await
            .map_err(|_| anyhow!("the other PC stopped answering"))??;
        if part.is_some() {
            bail!("data was cut short");
        }
    }
    if data.len() != len {
        bail!("data has the wrong length");
    }
    Ok(data)
}

/// Puts text from the other PC on this PC's clipboard, off the network task.
fn place_on_clipboard(data: Vec<u8>) {
    if let Ok(text) = String::from_utf8(data) {
        tokio::task::spawn_blocking(move || clipboard::set_text(&text));
    }
}

// ---------------------------------------------------------------- sharing side

/// Shares this PC's screen over `stream` until the viewer leaves, the link
/// breaks, or `stop` is signalled.
pub async fn serve(stream: SecureStream, allow_input: bool, stop: Arc<Signal>) -> Result<()> {
    let (mut reader, mut writer) = stream.split();
    let mut host = Host::start();
    let control = host.control();
    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<Msg>();

    // Reads the viewer's messages. Dropping it releases any key still held.
    let mut input = tokio::spawn(async move {
        let injector = InputThread::start();
        loop {
            let msg = timeout(SILENCE_LIMIT, reader.recv())
                .await
                .map_err(|_| anyhow!("the viewer went silent"))??;
            let event = match msg {
                Msg::Bye => return Ok(()),
                Msg::Ping { n } => {
                    let _ = reply_tx.send(Msg::Pong { n });
                    continue;
                }
                Msg::KeyframeRequest => {
                    control.request_keyframe();
                    continue;
                }
                Msg::MouseMove { x, y } => InputEvent::MouseMove { x, y },
                Msg::MouseButton { button, down } => InputEvent::MouseButton { button, down },
                Msg::MouseWheel { dx, dy } => InputEvent::MouseWheel { dx, dy },
                Msg::Key { scan, extended, down } => InputEvent::Key { scan, extended, down },
                Msg::SelectMonitor { index } => {
                    control.select_monitor(index);
                    continue;
                }
                Msg::Quality { level } => {
                    control.set_quality(level);
                    continue;
                }
                Msg::Clipboard { len } => {
                    let data = read_data(&mut reader, len as usize, clipboard::MAX_BYTES).await?;
                    if allow_input {
                        place_on_clipboard(data);
                    }
                    continue;
                }
                Msg::SecureAttention => {
                    if allow_input && !homelink_screen::sas::request() {
                        tracing::info!("Ctrl+Alt+Del was asked for, but HomeLink is not installed as a service here");
                    }
                    continue;
                }
                _ => bail!("unexpected message from the viewer"),
            };
            if allow_input {
                injector.send(event, control.screen());
            }
        }
    });

    let result = async {
        loop {
            tokio::select! {
                event = host.events.recv() => match event {
                    Some(HostEvent::Frame(frame)) => {
                        let header = Msg::Frame { len: frame.data.len() as u32, key: frame.key, ts: frame.ts_us };
                        write(&mut writer, &header, &frame.data).await?;
                    }
                    Some(HostEvent::Started { width, height, fps, encoder, monitors, monitor }) => {
                        let start = Msg::ScreenStart { width, height, fps, encoder, monitors, monitor };
                        write(&mut writer, &start, &[]).await?;
                    }
                    Some(HostEvent::Clipboard(text)) => {
                        write(&mut writer, &Msg::Clipboard { len: text.len() as u32 }, text.as_bytes()).await?;
                    }
                    Some(HostEvent::Cursor(kind)) => {
                        write(&mut writer, &Msg::Cursor { kind: kind.to_string() }, &[]).await?;
                    }
                    Some(HostEvent::Unavailable(reason)) => {
                        write(&mut writer, &Msg::ScreenUnavailable { reason }, &[]).await?;
                    }
                    None => bail!("screen capture stopped"),
                },
                Some(reply) = reply_rx.recv() => write(&mut writer, &reply, &[]).await?,
                ended = &mut input => return ended.unwrap_or_else(|e| Err(anyhow!("input task failed: {e}"))),
                _ = stop.notified() => {
                    let _ = write(&mut writer, &Msg::Bye, &[]).await;
                    return Ok(());
                }
            }
        }
    }
    .await;
    input.abort();
    result
}

// ---------------------------------------------------------------- viewing side

#[derive(Clone, Debug, PartialEq)]
pub enum ViewStatus {
    Connecting,
    Live,
    /// Connected, but the other PC cannot capture its screen right now.
    Unavailable(String),
    /// Over. `Some` holds the reason if it did not end on purpose.
    Ended(Option<String>),
}

#[derive(Clone, Debug)]
pub struct ViewState {
    pub status: ViewStatus,
    pub width: u32,
    pub height: u32,
    pub encoder: String,
    /// Pointer shape on the shared PC ("arrow", "ibeam", ...).
    pub cursor: String,
    pub fps: f32,
    pub mbit_per_sec: f32,
    /// How many monitors the shared PC has, and which one is shown (0 = primary).
    pub monitors: u32,
    pub monitor: u32,
}

/// The newest decoded picture.
#[derive(Default)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    /// Set when a new picture arrives; the UI clears it after drawing.
    pub fresh: bool,
}

struct ViewShared {
    state: Mutex<ViewState>,
    picture: Mutex<Picture>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The UI's handle on a screen being viewed.
#[derive(Clone)]
pub struct ScreenView {
    pub peer_id: String,
    pub peer_name: String,
    shared: Arc<ViewShared>,
    outgoing: mpsc::UnboundedSender<Outgoing>,
}

/// A message for the shared PC, and the data that follows it (usually none).
pub(crate) type Outgoing = (Msg, Vec<u8>);

impl std::fmt::Debug for ScreenView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScreenView({})", self.peer_name)
    }
}

impl ScreenView {
    pub(crate) fn new(peer_id: String, peer_name: String) -> (Self, mpsc::UnboundedReceiver<Outgoing>) {
        let (outgoing, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(ViewShared {
            state: Mutex::new(ViewState {
                status: ViewStatus::Connecting,
                width: 0,
                height: 0,
                encoder: String::new(),
                cursor: "arrow".into(),
                fps: 0.0,
                mbit_per_sec: 0.0,
                monitors: 1,
                monitor: 0,
            }),
            picture: Mutex::new(Picture::default()),
        });
        (Self { peer_id, peer_name, shared, outgoing }, rx)
    }

    pub fn state(&self) -> ViewState {
        lock(&self.shared.state).clone()
    }

    /// Gives access to the newest picture. Keep the closure short: decoding
    /// waits while it runs.
    pub fn with_picture<R>(&self, f: impl FnOnce(&mut Picture) -> R) -> R {
        f(&mut lock(&self.shared.picture))
    }

    pub fn send_input(&self, event: InputEvent) {
        let msg = match event {
            InputEvent::MouseMove { x, y } => Msg::MouseMove { x, y },
            InputEvent::MouseButton { button, down } => Msg::MouseButton { button, down },
            InputEvent::MouseWheel { dx, dy } => Msg::MouseWheel { dx, dy },
            InputEvent::Key { scan, extended, down } => Msg::Key { scan, extended, down },
        };
        self.send(msg);
    }

    fn send(&self, msg: Msg) {
        let _ = self.outgoing.send((msg, Vec::new()));
    }

    /// Carries text copied on this PC to the shared PC's clipboard.
    pub fn send_clipboard(&self, text: String) {
        let _ = self.outgoing.send((Msg::Clipboard { len: text.len() as u32 }, text.into_bytes()));
    }

    pub fn select_monitor(&self, index: u32) {
        self.send(Msg::SelectMonitor { index });
    }

    /// 0 = light on the network, 1 = normal, 2 = sharpest.
    pub fn set_quality(&self, level: u8) {
        self.send(Msg::Quality { level });
    }

    /// Presses Ctrl+Alt+Del on the shared PC.
    pub fn send_ctrl_alt_del(&self) {
        self.send(Msg::SecureAttention);
    }

    pub(crate) fn set_status(&self, status: ViewStatus) {
        lock(&self.shared.state).status = status;
    }
}

enum Job {
    Start { width: u32, height: u32 },
    Frame { data: Vec<u8>, key: bool, ts: u64 },
}

/// Decodes on its own thread: the decoder is tied to the thread that made it,
/// and decoding must not hold up the network.
fn decode_loop(mut jobs: mpsc::Receiver<Job>, view: ScreenView, notify: crate::node::Notify) {
    let mut decoder: Option<Decoder> = None;
    let (mut width, mut height) = (0u32, 0u32);
    let mut rgba = Vec::new();
    // After a decoding problem everything up to the next keyframe is useless.
    let mut waiting_for_key = false;

    while let Some(job) = jobs.blocking_recv() {
        match job {
            Job::Start { width: w, height: h } => {
                (width, height) = (w, h);
                decoder = None;
                waiting_for_key = false;
            }
            Job::Frame { data, key, ts } => {
                if waiting_for_key && !key {
                    continue;
                }
                if decoder.is_none() {
                    match Decoder::new(width, height) {
                        Ok(new) => decoder = Some(new),
                        Err(e) => {
                            view.set_status(ViewStatus::Unavailable(format!("this PC cannot decode the video: {e:#}")));
                            notify();
                            continue;
                        }
                    }
                }
                let Some(active) = decoder.as_mut() else { continue };
                match active.decode(&data, ts, &mut rgba) {
                    Ok(true) => {
                        waiting_for_key = false;
                        {
                            let mut picture = lock(&view.shared.picture);
                            std::mem::swap(&mut picture.rgba, &mut rgba);
                            picture.width = width as usize;
                            picture.height = height as usize;
                            picture.fresh = true;
                        }
                        notify();
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!("video decoding failed, asking for a fresh frame: {e:#}");
                        decoder = None;
                        waiting_for_key = true;
                        view.send(Msg::KeyframeRequest);
                    }
                }
            }
        }
    }
}

/// Views the screen of the PC at the other end of `stream` until `cancel` is
/// signalled or the link ends.
pub async fn view(
    stream: SecureStream,
    view: ScreenView,
    mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
    notify: crate::node::Notify,
    cancel: Arc<Signal>,
) -> Result<()> {
    let (mut reader, mut writer) = stream.split();

    // Sends input, and a ping when there is none, so the other side knows we are here.
    let mut sender = tokio::spawn(async move {
        let mut n = 0u64;
        loop {
            let (msg, data) = match timeout(PING_INTERVAL, outgoing.recv()).await {
                Ok(Some(outgoing)) => outgoing,
                Ok(None) => return Ok(()),
                Err(_) => {
                    n += 1;
                    (Msg::Ping { n }, Vec::new())
                }
            };
            let last = matches!(msg, Msg::Bye);
            write(&mut writer, &msg, &data).await?;
            if last {
                return Ok::<(), anyhow::Error>(());
            }
        }
    });

    // Small on purpose: when decoding falls behind, the network read waits,
    // which makes the sharing PC send fewer frames instead of adding delay.
    let (jobs, job_rx) = mpsc::channel::<Job>(2);
    let decoding = {
        let (view, notify) = (view.clone(), notify.clone());
        std::thread::Builder::new()
            .name("screen-decode".into())
            .spawn(move || decode_loop(job_rx, view, notify))?
    };

    let receive = async {
        let mut frames = 0u32;
        let mut bytes = 0usize;
        let mut window = Instant::now();
        loop {
            let msg = timeout(SILENCE_LIMIT, reader.recv())
                .await
                .map_err(|_| anyhow!("the other PC stopped answering"))??;
            match msg {
                Msg::ScreenStart { width, height, encoder, monitors, monitor, .. } => {
                    if width == 0 || height == 0 || width > 16384 || height > 16384 {
                        bail!("the other PC announced an impossible screen size");
                    }
                    {
                        let mut state = lock(&view.shared.state);
                        state.status = ViewStatus::Live;
                        (state.width, state.height, state.encoder) = (width, height, encoder);
                        (state.monitors, state.monitor) = (monitors.max(1), monitor);
                    }
                    notify();
                    jobs.send(Job::Start { width, height }).await.map_err(|_| anyhow!("decoder stopped"))?;
                }
                Msg::Frame { len, key, ts } => {
                    let len = len as usize;
                    let data = read_data(&mut reader, len, MAX_FRAME).await?;
                    frames += 1;
                    bytes += len;
                    jobs.send(Job::Frame { data, key, ts }).await.map_err(|_| anyhow!("decoder stopped"))?;
                }
                Msg::Clipboard { len } => {
                    place_on_clipboard(read_data(&mut reader, len as usize, clipboard::MAX_BYTES).await?);
                }
                Msg::Cursor { kind } => {
                    lock(&view.shared.state).cursor = kind;
                    notify();
                }
                Msg::ScreenUnavailable { reason } => {
                    view.set_status(ViewStatus::Unavailable(reason));
                    notify();
                }
                Msg::Pong { .. } => {}
                Msg::Bye => return Ok(()),
                _ => bail!("unexpected message from the shared PC"),
            }
            let elapsed = window.elapsed().as_secs_f32();
            if elapsed >= 1.0 {
                let mut state = lock(&view.shared.state);
                state.fps = frames as f32 / elapsed;
                state.mbit_per_sec = bytes as f32 * 8.0 / elapsed / 1e6;
                (frames, bytes, window) = (0, 0, Instant::now());
            }
        }
    };

    let result = tokio::select! {
        result = receive => result,
        ended = &mut sender => ended.unwrap_or_else(|e| Err(anyhow!("sender task failed: {e}"))),
        _ = cancel.notified() => {
            // Say goodbye so the other PC stops at once instead of timing out.
            view.send(Msg::Bye);
            let _ = timeout(Duration::from_millis(500), &mut sender).await;
            Ok(())
        }
    };
    sender.abort();
    drop(jobs);
    let _ = tokio::task::spawn_blocking(move || decoding.join()).await;
    result
}
