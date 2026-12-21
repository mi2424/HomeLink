//! Wire formats: the discovery beacon and the messages sent over the encrypted channel.

use serde::{Deserialize, Serialize};

pub const APP_TAG: &str = "homelink";
pub const PROTOCOL_VERSION: u32 = 1;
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
}
