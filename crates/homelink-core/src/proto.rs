//! Wire formats: the discovery beacon and the messages sent over the encrypted channel.

use serde::{Deserialize, Serialize};

pub const APP_TAG: &str = "homelink";
/// The program's version, as shown to the user ("1.0.0").
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Raised whenever devices of different versions could no longer talk to each other.
pub const PROTOCOL_VERSION: u32 = 4;
pub const DISCOVERY_PORT: u16 = 47800;
pub const DEFAULT_TCP_PORT: u16 = 47801;

/// Broadcast on the LAN every couple of seconds so other devices can list this one.
/// Carries nothing secret; identity is proven later by the encrypted handshake.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Beacon {
    pub app: String,
    pub v: u32,
    pub id: String,
    pub name: String,
    /// TCP port this device accepts connections on.
    pub port: u16,
    /// The program version, for display. Empty from programs that predate it.
    #[serde(default)]
    pub ver: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Only ask who is there (used by "Add by IP").
    Info,
    /// Pair with a one-time code.
    Pair,
    /// Open a session; allowed only for paired devices.
    Session,
    /// Send files; allowed only for paired devices. One connection per transfer.
    Transfer,
    /// View and control this device's screen; allowed only for paired devices.
    Screen,
    /// Look at this device's folders and ask it to send files; paired devices only.
    Files,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t")]
pub enum Msg {
    Hello { id: String, name: String, intent: Intent },
    HelloAck { name: String },
    Reject { reason: String },
    PairStart { spake: String },
    PairReply { spake: String, confirm: String },
    PairConfirm { confirm: String },
    PairDone,
    Ping { n: u64 },
    Pong { n: u64 },
    Bye,

    // File transfer. The sender drives; the receiver answers FileStart and FileEnd.
    /// First message of a transfer: how much is coming, and a short name for it.
    TransferStart { files: u64, bytes: u64, label: String },
    /// A folder to create (so empty folders arrive too).
    Dir { path: String },
    /// A file is about to be sent. `path` is relative and uses `/`.
    FileStart { path: String, size: u64, mtime: u64 },
    /// Receiver's answer: send from this offset. Equal to the size if it already has the file.
    FileResume { offset: u64 },
    /// All data of the file was sent. `hash` is BLAKE3 of the bytes sent on this connection.
    FileEnd { hash: String },
    FileOk,
    /// Sent by the sender after the last file and echoed by the receiver.
    TransferDone,
    /// The sender is stopping the transfer.
    Cancel,

    // Screen sharing. Video flows from the shared PC to the viewer, input the other way.
    /// Sent before the first frame and again whenever the picture size changes.
    /// `monitors` is how many the shared PC has, `monitor` the one shown (0 = primary).
    ScreenStart { width: u32, height: u32, fps: u32, encoder: String, monitors: u32, monitor: u32 },
    /// One H.264 frame of `len` bytes follows as data frames.
    Frame { len: u32, key: bool, ts: u64 },
    /// The shape of the mouse pointer on the shared PC.
    Cursor { kind: String },
    /// The screen cannot be captured right now; the shared PC keeps trying.
    ScreenUnavailable { reason: String },
    /// Viewer: the decoder lost track and needs a frame that stands on its own.
    KeyframeRequest,
    /// Mouse position on the shared screen, 0.0 to 1.0 on each axis.
    MouseMove { x: f32, y: f32 },
    /// 0 = left, 1 = right, 2 = middle.
    MouseButton { button: u8, down: bool },
    /// In wheel notches; positive `dy` scrolls up.
    MouseWheel { dx: f32, dy: f32 },
    /// A physical key by hardware scan code.
    Key { scan: u16, extended: bool, down: bool },
    /// Either way: text was copied. `len` bytes of UTF-8 follow as data frames.
    Clipboard { len: u32 },
    /// Viewer: show another monitor.
    SelectMonitor { index: u32 },
    /// Viewer: 0 = light on the network, 1 = normal, 2 = sharpest.
    Quality { level: u8 },
    /// Viewer: press Ctrl+Alt+Del on the shared PC.
    SecureAttention,

    // Fetching files from the other PC (intent `Files`): one request per connection.
    /// List this folder; an empty path asks for the starting places.
    ListDir { path: String },
    /// The answer: `len` bytes of JSON (a list of `browse::DirEntry`) follow as data frames.
    DirListing { path: String, parent: Option<String>, truncated: bool, len: u32 },
    /// Send these files and folders to the PC that asks, as an ordinary transfer.
    Fetch { paths: Vec<String> },
    FetchOk,
}
