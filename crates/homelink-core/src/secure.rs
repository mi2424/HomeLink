//! Encrypted channel over TCP using the Noise XX handshake.
//!
//! Both sides prove ownership of their static key during the handshake, so
//! after it finishes each side knows exactly which device it is talking to.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::proto::Msg;

const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Mixed into the handshake so only HomeLink peers of the same protocol can complete it.
const PROLOGUE: &[u8] = b"homelink/1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest plaintext that fits in one Noise message (65535 minus the 16-byte tag).
pub const MAX_PLAINTEXT: usize = 65535 - 16;

pub fn generate_keypair() -> Result<(Vec<u8>, Vec<u8>)> {
    let builder = snow::Builder::new(NOISE_PARAMS.parse()?);
    let pair = builder.generate_keypair()?;
    Ok((pair.private, pair.public))
}

pub struct SecureStream {
    stream: TcpStream,
    noise: snow::TransportState,
    remote_static: Vec<u8>,
    handshake_hash: Vec<u8>,
}

async fn write_frame(stream: &mut TcpStream, data: &[u8]) -> Result<()> {
    let len = u16::try_from(data.len()).map_err(|_| anyhow!("frame too large"))?;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(data).await?;
    Ok(())
}

async fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await?;
    let mut data = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut data).await?;
    Ok(data)
}

impl SecureStream {
    /// Runs the handshake as the side that opened the TCP connection.
    pub async fn connect(stream: TcpStream, private_key: &[u8]) -> Result<Self> {
        timeout(HANDSHAKE_TIMEOUT, Self::handshake(stream, private_key, true))
            .await
            .map_err(|_| anyhow!("handshake timed out"))?
    }

    /// Runs the handshake as the side that accepted the TCP connection.
    pub async fn accept(stream: TcpStream, private_key: &[u8]) -> Result<Self> {
        timeout(HANDSHAKE_TIMEOUT, Self::handshake(stream, private_key, false))
            .await
            .map_err(|_| anyhow!("handshake timed out"))?
    }

    async fn handshake(mut stream: TcpStream, private_key: &[u8], initiator: bool) -> Result<Self> {
        stream.set_nodelay(true).ok();
        let builder = snow::Builder::new(NOISE_PARAMS.parse()?)
            .local_private_key(private_key)?
            .prologue(PROLOGUE)?;
        let mut state = if initiator {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut buf = vec![0u8; 65535];

        // XX is three messages: initiator, responder, initiator.
        while !state.is_handshake_finished() {
            if state.is_my_turn() {
                let n = state.write_message(&[], &mut buf)?;
                write_frame(&mut stream, &buf[..n]).await?;
            } else {
                let frame = read_frame(&mut stream).await.context("peer closed during handshake")?;
                state.read_message(&frame, &mut buf).context("handshake rejected")?;
            }
        }

        let remote_static = state
            .get_remote_static()
            .ok_or_else(|| anyhow!("peer sent no static key"))?
            .to_vec();
        let handshake_hash = state.get_handshake_hash().to_vec();
        let noise = state.into_transport_mode()?;
        Ok(Self { stream, noise, remote_static, handshake_hash })
    }

    /// The peer's static public key, proven by the handshake.
    pub fn remote_static(&self) -> &[u8] {
        &self.remote_static
    }

    /// Unique per connection and identical on both ends. Used to bind pairing
    /// to this exact connection so a relay in the middle cannot reuse it.
    pub fn handshake_hash(&self) -> &[u8] {
        &self.handshake_hash
    }

    pub fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        self.stream.peer_addr().ok()
    }

    pub async fn send(&mut self, msg: &Msg) -> Result<()> {
        let plain = serde_json::to_vec(msg)?;
        if plain.len() > MAX_PLAINTEXT {
            bail!("message too large");
        }
        let mut buf = vec![0u8; plain.len() + 16];
        let n = self.noise.write_message(&plain, &mut buf)?;
        write_frame(&mut self.stream, &buf[..n]).await
    }

    /// Not cancel-safe: dropping this future mid-read loses the stream position,
    /// so callers must close the connection if they give up on it.
    pub async fn recv(&mut self) -> Result<Msg> {
        let frame = read_frame(&mut self.stream).await?;
        let mut buf = vec![0u8; frame.len()];
        let n = self.noise.read_message(&frame, &mut buf).context("decryption failed")?;
        Ok(serde_json::from_slice(&buf[..n])?)
    }

    pub async fn recv_timeout(&mut self, limit: Duration) -> Result<Msg> {
        timeout(limit, self.recv()).await.map_err(|_| anyhow!("peer did not answer in time"))?
    }
}
