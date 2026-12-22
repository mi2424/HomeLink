//! Wire formats: the discovery beacon and the messages sent over the encrypted channel.

use serde::{Deserialize, Serialize};

pub const APP_TAG: &str = "homelink";
/// Raised whenever devices of different versions could no longer talk to each other.
pub const PROTOCOL_VERSION: u32 = 2;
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
}
