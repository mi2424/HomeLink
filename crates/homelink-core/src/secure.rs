//! Encrypted channel over TCP using the Noise XX handshake.
//!
//! Both sides prove ownership of their static key during the handshake, so
//! after it finishes each side knows exactly which device it is talking to.
//!
//! After the handshake every Noise message carries one frame. The first
//! plaintext byte says what it is: a control message (JSON) or raw file data.

use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, Chain};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::proto::Msg;

const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Mixed into the handshake so only HomeLink peers of the same protocol can complete it.
const PROLOGUE: &[u8] = b"homelink/3";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest Noise message, and the largest plaintext that fits in one (minus the 16-byte tag).
const MAX_MESSAGE: usize = 65535;
const MAX_PLAINTEXT: usize = MAX_MESSAGE - 16;
/// Largest piece of file data in one frame (one byte goes to the frame kind).
pub const MAX_DATA: usize = MAX_PLAINTEXT - 1;

const KIND_MSG: u8 = 0;
const KIND_DATA: u8 = 1;

pub fn generate_keypair() -> Result<(Vec<u8>, Vec<u8>)> {
    let builder = snow::Builder::new(NOISE_PARAMS.parse()?);
    let pair = builder.generate_keypair()?;
    Ok((pair.private, pair.public))
}

pub struct SecureStream {
    /// Buffered so that reading many small frames does not cost a system call each.
    stream: BufReader<TcpStream>,
    noise: snow::TransportState,
    remote_static: Vec<u8>,
    handshake_hash: Vec<u8>,
    // Reused buffers, so a large transfer does not allocate per frame.
    cipher: Vec<u8>,
    plain: Vec<u8>,
    out: Vec<u8>,
    scratch: Vec<u8>,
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
        let mut buf = vec![0u8; MAX_MESSAGE];

        // XX is three messages: initiator, responder, initiator.
        while !state.is_handshake_finished() {
            if state.is_my_turn() {
                let n = state.write_message(&[], &mut buf)?;
                write_frame(&mut stream, &buf[..n]).await?;
            } else {
                let frame = read_frame(&mut stream).await.context("peer closed during handshake")?;
                state
                    .read_message(&frame, &mut buf)
                    .context("handshake rejected (is HomeLink the same version on both PCs?)")?;
            }
        }

        let remote_static = state
            .get_remote_static()
            .ok_or_else(|| anyhow!("peer sent no static key"))?
            .to_vec();
        let handshake_hash = state.get_handshake_hash().to_vec();
        let noise = state.into_transport_mode()?;
        Ok(Self {
            stream: BufReader::with_capacity(256 * 1024, stream),
            noise,
            remote_static,
            handshake_hash,
            cipher: Vec::new(),
            plain: vec![0u8; MAX_MESSAGE],
            out: Vec::new(),
            scratch: Vec::with_capacity(MAX_PLAINTEXT),
        })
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
        self.stream.get_ref().peer_addr().ok()
    }

    /// Encrypts one frame into `out`, prefixed with its length.
    fn seal(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > MAX_DATA {
            bail!("frame too large");
        }
        self.scratch.clear();
        self.scratch.push(kind);
        self.scratch.extend_from_slice(payload);
        let start = self.out.len();
        self.out.resize(start + 2 + self.scratch.len() + 16, 0);
        let n = self.noise.write_message(&self.scratch, &mut self.out[start + 2..])?;
        self.out[start..start + 2].copy_from_slice(&(n as u16).to_be_bytes());
        self.out.truncate(start + 2 + n);
        Ok(())
    }

    async fn flush_out(&mut self) -> Result<()> {
        self.stream.get_mut().write_all(&self.out).await?;
        self.out.clear();
        Ok(())
    }

    pub async fn send(&mut self, msg: &Msg) -> Result<()> {
        let json = serde_json::to_vec(msg)?;
        self.out.clear();
        self.seal(KIND_MSG, &json)?;
        self.flush_out().await
    }

    /// Sends file data of any length, split into frames and written in one go.
    pub async fn send_data(&mut self, data: &[u8]) -> Result<()> {
        self.out.clear();
        for chunk in data.chunks(MAX_DATA) {
            self.seal(KIND_DATA, chunk)?;
        }
        self.flush_out().await
    }

    /// Reads and decrypts one frame into `plain`; returns its length.
    async fn read_plain(&mut self) -> Result<usize> {
        let mut len = [0u8; 2];
        self.stream.read_exact(&mut len).await?;
        self.cipher.resize(u16::from_be_bytes(len) as usize, 0);
        self.stream.read_exact(&mut self.cipher).await?;
        let n = self
            .noise
            .read_message(&self.cipher, &mut self.plain)
            .context("decryption failed")?;
        if n == 0 {
            bail!("empty frame");
        }
        Ok(n)
    }

    /// Reads the next frame. File data is appended to `sink` and `None` is
    /// returned; a control message is returned as `Some`.
    ///
    /// Not cancel-safe: dropping this future mid-read loses the stream position,
    /// so callers must close the connection if they give up on it.
    pub async fn recv_into(&mut self, sink: &mut Vec<u8>) -> Result<Option<Msg>> {
        let n = self.read_plain().await?;
        match self.plain[0] {
            KIND_DATA => {
                sink.extend_from_slice(&self.plain[1..n]);
                Ok(None)
            }
            KIND_MSG => Ok(Some(serde_json::from_slice(&self.plain[1..n])?)),
            _ => bail!("unknown frame kind"),
        }
    }

    /// Reads a control message; file data here is a protocol error.
    pub async fn recv(&mut self) -> Result<Msg> {
        let n = self.read_plain().await?;
        if self.plain[0] != KIND_MSG {
            bail!("unexpected file data");
        }
        Ok(serde_json::from_slice(&self.plain[1..n])?)
    }

    pub async fn recv_timeout(&mut self, limit: Duration) -> Result<Msg> {
        timeout(limit, self.recv()).await.map_err(|_| anyhow!("peer did not answer in time"))?
    }

    /// Splits the channel so one task can read while another writes, as
    /// screen sharing needs (video one way, mouse and keyboard the other).
    pub fn split(self) -> (SecureReader, SecureWriter) {
        // Bytes already read from the socket but not yet used must not be lost.
        let buffered = self.stream.buffer().to_vec();
        let (read, write) = self.stream.into_inner().into_split();
        let noise = Arc::new(Mutex::new(self.noise));
        (
            SecureReader {
                stream: BufReader::with_capacity(256 * 1024, Cursor::new(buffered).chain(read)),
                noise: noise.clone(),
                cipher: self.cipher,
                plain: self.plain,
            },
            SecureWriter { stream: write, noise, out: self.out, scratch: self.scratch },
        )
    }
}

// The two halves share the cipher state. Each direction has its own counter
// inside it, and the lock is only held while one frame is encrypted or
// decrypted, never across a network wait.
type SharedNoise = Arc<Mutex<snow::TransportState>>;

pub struct SecureReader {
    stream: BufReader<Chain<Cursor<Vec<u8>>, OwnedReadHalf>>,
    noise: SharedNoise,
    cipher: Vec<u8>,
    plain: Vec<u8>,
}

impl SecureReader {
    async fn read_plain(&mut self) -> Result<usize> {
        let mut len = [0u8; 2];
        self.stream.read_exact(&mut len).await?;
        self.cipher.resize(u16::from_be_bytes(len) as usize, 0);
        self.stream.read_exact(&mut self.cipher).await?;
        let n = self
            .noise
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_message(&self.cipher, &mut self.plain)
            .context("decryption failed")?;
        if n == 0 {
            bail!("empty frame");
        }
        Ok(n)
    }

    /// Reads the next frame. Data is appended to `sink` and `None` is
    /// returned; a control message is returned as `Some`. Not cancel-safe.
    pub async fn recv_into(&mut self, sink: &mut Vec<u8>) -> Result<Option<Msg>> {
        let n = self.read_plain().await?;
        match self.plain[0] {
            KIND_DATA => {
                sink.extend_from_slice(&self.plain[1..n]);
                Ok(None)
            }
            KIND_MSG => Ok(Some(serde_json::from_slice(&self.plain[1..n])?)),
            _ => bail!("unknown frame kind"),
        }
    }

    /// Reads a control message; data here is a protocol error.
    pub async fn recv(&mut self) -> Result<Msg> {
        let n = self.read_plain().await?;
        if self.plain[0] != KIND_MSG {
            bail!("unexpected data");
        }
        Ok(serde_json::from_slice(&self.plain[1..n])?)
    }
}

pub struct SecureWriter {
    stream: OwnedWriteHalf,
    noise: SharedNoise,
    out: Vec<u8>,
    scratch: Vec<u8>,
}

impl SecureWriter {
    fn seal(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > MAX_DATA {
            bail!("frame too large");
        }
        self.scratch.clear();
        self.scratch.push(kind);
        self.scratch.extend_from_slice(payload);
        let start = self.out.len();
        self.out.resize(start + 2 + self.scratch.len() + 16, 0);
        let n = self
            .noise
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_message(&self.scratch, &mut self.out[start + 2..])?;
        self.out[start..start + 2].copy_from_slice(&(n as u16).to_be_bytes());
        self.out.truncate(start + 2 + n);
        Ok(())
    }

    pub async fn send(&mut self, msg: &Msg) -> Result<()> {
        self.send_with_data(msg, &[]).await
    }

    /// Sends a control message followed by its data, in a single write.
    pub async fn send_with_data(&mut self, msg: &Msg, data: &[u8]) -> Result<()> {
        let json = serde_json::to_vec(msg)?;
        self.out.clear();
        self.seal(KIND_MSG, &json)?;
        for chunk in data.chunks(MAX_DATA) {
            self.seal(KIND_DATA, chunk)?;
        }
        self.stream.write_all(&self.out).await?;
        Ok(())
    }
}
