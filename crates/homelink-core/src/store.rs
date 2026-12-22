//! On-disk state: this device's identity and the list of paired devices.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{secure, util};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TrustedPeer {
    pub id: String,
    pub name: String,
    /// Hex of the peer's static public key. This is what trust is based on.
    pub public_key: String,
    /// Last address the peer was reached at, used when discovery has not seen it yet.
    #[serde(default)]
    pub last_addr: Option<String>,
    /// The peer's network card address, learned while it is online and used
    /// to switch it on again (Wake-on-LAN).
    #[serde(default)]
    pub mac: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub name: String,
    pub private_key: String,
    pub public_key: String,
    #[serde(default)]
    pub trusted: Vec<TrustedPeer>,
    /// Where received files go. `None` means the default folder.
    #[serde(default)]
    pub receive_dir: Option<String>,
}

pub struct Store {
    path: PathBuf,
    pub config: Config,
}

impl Store {
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("cannot create data folder {}", data_dir.display()))?;
        let path = data_dir.join("config.json");
        if path.exists() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            let config: Config = serde_json::from_str(&text)
                .with_context(|| format!("{} is not valid", path.display()))?;
            return Ok(Self { path, config });
        }
        let (private_key, public_key) = secure::generate_keypair()?;
        let config = Config {
            name: default_device_name(),
            private_key: util::to_hex(&private_key),
            public_key: util::to_hex(&public_key),
            trusted: Vec::new(),
            receive_dir: None,
        };
        let store = Self { path, config };
        store.save()?;
        Ok(store)
    }

    /// Writes to a temporary file first so a crash cannot leave a half-written config.
    pub fn save(&self) -> Result<()> {
        let text = serde_json::to_string_pretty(&self.config)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("cannot replace {}", self.path.display()))?;
        Ok(())
    }

    pub fn private_key(&self) -> Result<Vec<u8>> {
        util::from_hex(&self.config.private_key)
    }

    pub fn public_key(&self) -> Result<Vec<u8>> {
        util::from_hex(&self.config.public_key)
    }

    pub fn trusted_by_key(&self, public_key: &[u8]) -> Option<&TrustedPeer> {
        let hex = util::to_hex(public_key);
        self.config.trusted.iter().find(|p| p.public_key == hex)
    }

    pub fn trusted_by_id(&self, id: &str) -> Option<&TrustedPeer> {
        self.config.trusted.iter().find(|p| p.id == id)
    }

    /// Adds a paired device, or refreshes its name and address if already paired.
    pub fn upsert_trusted(&mut self, public_key: &[u8], name: &str, addr: Option<String>) {
        let hex = util::to_hex(public_key);
        let id = util::device_id(public_key);
        if let Some(peer) = self.config.trusted.iter_mut().find(|p| p.public_key == hex) {
            peer.name = name.to_string();
            if addr.is_some() {
                peer.last_addr = addr;
            }
        } else {
            // A different key with the same short ID replaces the old entry.
            self.config.trusted.retain(|p| p.id != id);
            self.config.trusted.push(TrustedPeer {
                id,
                name: name.to_string(),
                public_key: hex,
                last_addr: addr,
                mac: None,
            });
        }
    }

    pub fn forget(&mut self, id: &str) {
        self.config.trusted.retain(|p| p.id != id);
    }
}

pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "My PC".to_string())
}

/// `%APPDATA%\HomeLink`
pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("HomeLink")
}
