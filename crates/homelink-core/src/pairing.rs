//! One-time-code pairing.
//!
//! The 6-digit code is never sent. Both sides run SPAKE2 over the already
//! encrypted channel, which gives an attacker exactly one guess per attempt
//! and nothing to brute-force offline. The confirmation values also cover the
//! channel's handshake hash, so a device sitting in the middle of two separate
//! connections cannot pass the check even while the real code is being typed.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::proto::Msg;
use crate::secure::SecureStream;
use crate::util;

const STEP_TIMEOUT: Duration = Duration::from_secs(15);

pub fn new_code() -> String {
    format!("{:06}", rand::random_range(0..1_000_000u32))
}

/// Keeps only the digits, so "123 456" and "123-456" are accepted.
pub fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn confirmation(shared_key: &[u8], role: &[u8], handshake_hash: &[u8]) -> blake3::Hash {
    let key = blake3::derive_key("homelink pairing confirmation v1", shared_key);
    let mut hasher = blake3::Hasher::new_keyed(&key);
    hasher.update(role);
    hasher.update(handshake_hash);
    hasher.finalize()
}

fn parse_confirmation(hex: &str) -> Result<blake3::Hash> {
    let bytes: [u8; 32] = util::from_hex(hex)?
        .try_into()
        .map_err(|_| anyhow!("malformed confirmation"))?;
    Ok(blake3::Hash::from_bytes(bytes))
}

/// Run by the device where the user typed the code. Returns once the other
/// device has proven it knows the same code.
pub async fn initiate(
    stream: &mut SecureStream,
    code: &str,
    my_id: &str,
    their_id: &str,
) -> Result<()> {
    let (state, outbound) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.as_bytes()),
        &Identity::new(my_id.as_bytes()),
        &Identity::new(their_id.as_bytes()),
    );
    stream.send(&Msg::PairStart { spake: util::to_hex(&outbound) }).await?;

    let (their_spake, their_confirm) = match stream.recv_timeout(STEP_TIMEOUT).await? {
        Msg::PairReply { spake, confirm } => (spake, confirm),
        Msg::Reject { reason } => bail!("{reason}"),
        _ => bail!("unexpected reply during pairing"),
    };
    let key = state
        .finish(&util::from_hex(&their_spake)?)
        .map_err(|_| anyhow!("pairing exchange failed"))?;

    // blake3::Hash compares in constant time.
    let hash = stream.handshake_hash().to_vec();
    if parse_confirmation(&their_confirm)? != confirmation(&key, b"responder", &hash) {
        bail!("wrong pairing code");
    }
    let mine = confirmation(&key, b"initiator", &hash);
    stream.send(&Msg::PairConfirm { confirm: util::to_hex(mine.as_bytes()) }).await?;

    match stream.recv_timeout(STEP_TIMEOUT).await? {
        Msg::PairDone => Ok(()),
        Msg::Reject { reason } => bail!("{reason}"),
        _ => bail!("unexpected reply during pairing"),
    }
}

/// Run by the device showing the code. `Ok(true)` means the other side proved
/// it knows the code; `Ok(false)` means it guessed wrong.
pub async fn respond(
    stream: &mut SecureStream,
    code: &str,
    their_id: &str,
    my_id: &str,
) -> Result<bool> {
    let their_spake = match stream.recv_timeout(STEP_TIMEOUT).await? {
        Msg::PairStart { spake } => spake,
        _ => bail!("unexpected message during pairing"),
    };
    let (state, outbound) = Spake2::<Ed25519Group>::start_b(
        &Password::new(code.as_bytes()),
        &Identity::new(their_id.as_bytes()),
        &Identity::new(my_id.as_bytes()),
    );
    let key = state
        .finish(&util::from_hex(&their_spake)?)
        .map_err(|_| anyhow!("pairing exchange failed"))?;

    let hash = stream.handshake_hash().to_vec();
    let mine = confirmation(&key, b"responder", &hash);
    stream
        .send(&Msg::PairReply {
            spake: util::to_hex(&outbound),
            confirm: util::to_hex(mine.as_bytes()),
        })
        .await?;

    // With a wrong code the initiator stops here, so a closed connection is a failed guess.
    let their_confirm = match stream.recv_timeout(STEP_TIMEOUT).await {
        Ok(Msg::PairConfirm { confirm }) => confirm,
        _ => return Ok(false),
    };
    Ok(parse_confirmation(&their_confirm)? == confirmation(&key, b"initiator", &hash))
}
