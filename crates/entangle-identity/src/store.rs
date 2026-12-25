use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use entangle_proto::{DEFAULT_PORT, OsKind, VideoCodecKind};
use serde::{Deserialize, Serialize};

use crate::{DeviceId, DeviceIdentity, IdentityError};

/// A previously paired / trusted controller device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: DeviceId,
    pub name: String,
    pub os: OsKind,
    pub public_key_hex: String,
    pub added_unix_secs: u64,
}

impl TrustedDevice {
    pub fn public_key_bytes(&self) -> Option<[u8; 32]> {
        let bytes = hex::decode(&self.public_key_hex).ok()?;
        bytes.try_into().ok()
    }
}

/// Recent outbound connection target for quick reconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentPeer {
    pub device_id: Option<DeviceId>,
    pub name: String,
    pub addr: String,
    pub os: OsKind,
    pub last_connected_unix_secs: u64,
}

/// Configuration for public-internet (WAN) connectivity via Cloudflare Workers signaling + relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WanConfig {
    pub enabled: bool,
    pub signaling_url: String,
    #[serde(default)]
    pub auth_token: String,
    pub stun_servers: Vec<String>,
    pub relay_url: String,
}

/// Persistent application settings & identity configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_name: String,
    pub secret_key_hex: String,
    pub listen_port: u16,
    pub host_enabled: bool,
    pub fixed_password: Option<String>,
    pub require_manual_approval: bool,
    pub preferred_codec: VideoCodecKind,
    pub audio_enabled: bool,
    pub clipboard_sync_enabled: bool,
    pub trusted_devices: Vec<TrustedDevice>,
    pub recent_peers: Vec<RecentPeer>,
    #[serde(default)]
    pub wan: WanConfig,
}

impl AppConfig {
    pub fn identity(&self) -> Result<DeviceIdentity, IdentityError> {
        let raw = hex::decode(&self.secret_key_hex).map_err(|_| IdentityError::InvalidKey)?;
        let secret: [u8; 32] = raw.try_into().map_err(|_| IdentityError::InvalidKey)?;
        Ok(DeviceIdentity::from_secret_bytes(secret))
    }

    pub fn is_trusted_pubkey(&self, pubkey: &[u8; 32]) -> bool {
        let target_hex = hex::encode(pubkey);
        self.trusted_devices
            .iter()
            .any(|d| d.public_key_hex == target_hex)
    }

    pub fn add_trusted_device(
        &mut self,
        device_id: DeviceId,
        name: String,
        os: OsKind,
        pubkey: [u8; 32],
    ) {
        let pk_hex = hex::encode(pubkey);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(existing) = self
            .trusted_devices
            .iter_mut()
            .find(|d| d.public_key_hex == pk_hex)
        {
            existing.name = name;
            existing.os = os;
        } else {
            self.trusted_devices.push(TrustedDevice {
                device_id,
                name,
                os,
                public_key_hex: pk_hex,
                added_unix_secs: now,
            });
        }
    }

    pub fn revoke_trusted_device(&mut self, device_id: &DeviceId) -> bool {
        let before = self.trusted_devices.len();
        self.trusted_devices.retain(|d| &d.device_id != device_id);
        self.trusted_devices.len() != before
    }

    pub fn record_recent_peer(
        &mut self,
        device_id: Option<DeviceId>,
        name: String,
        addr: String,
        os: OsKind,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.recent_peers.retain(|p| p.addr != addr);
        self.recent_peers.insert(
            0,
            RecentPeer {
                device_id,
                name,
                addr,
                os,
                last_connected_unix_secs: now,
            },
        );
        self.recent_peers.truncate(20);
    }
}

/// Manages loading and saving `AppConfig` on disk (supports named profiles for local multi-instance testing).
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn default_for_profile(profile: Option<&str>) -> Result<Self, IdentityError> {
        let base_dir = ProjectDirs::from("io", "entangle", "computer-entangle")
            .map(|dirs| dirs.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".entangle-config"));
        let dir = match profile {
            Some(p) if !p.is_empty() => base_dir.join(format!("profile-{p}")),
            _ => base_dir,
        };
        Ok(Self::from_dir(&dir))
    }

    pub fn from_dir(dir: &Path) -> Self {
        Self {
            path: dir.join("config.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_or_create(&self) -> Result<AppConfig, IdentityError> {
        if self.path.exists() {
            let content = fs::read_to_string(&self.path)?;
            let cfg: AppConfig = serde_json::from_str(&content)?;
            return Ok(cfg);
        }

        let identity = DeviceIdentity::generate();
        let default_name = default_hostname();
        let cfg = AppConfig {
            device_name: default_name,
            secret_key_hex: hex::encode(identity.secret_bytes()),
            listen_port: DEFAULT_PORT,
            host_enabled: true,
            fixed_password: None,
            require_manual_approval: false,
            preferred_codec: VideoCodecKind::H264,
            audio_enabled: true,
            clipboard_sync_enabled: true,
            trusted_devices: Vec::new(),
            recent_peers: Vec::new(),
            wan: WanConfig {
                enabled: false,
                signaling_url: String::new(),
                auth_token: String::new(),
                stun_servers: vec![
                    "stun:stun.l.google.com:19302".into(),
                    "stun:stun.cloudflare.com:3478".into(),
                ],
                relay_url: String::new(),
            },
        };
        self.save(&cfg)?;
        Ok(cfg)
    }

    pub fn save(&self, cfg: &AppConfig) -> Result<(), IdentityError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(cfg)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn default_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("USER").map(|u| format!("{u}'s Computer")))
        .unwrap_or_else(|_| "Entangle Device".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_store_persists_and_reloads_identity() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        let id1 = cfg.identity().unwrap().device_id().clone();

        let peer = DeviceIdentity::generate();
        cfg.add_trusted_device(
            peer.device_id().clone(),
            "Office Win".into(),
            OsKind::Windows,
            peer.public_key_bytes(),
        );
        store.save(&cfg).unwrap();

        let reloaded = store.load_or_create().unwrap();
        assert_eq!(reloaded.identity().unwrap().device_id(), &id1);
        assert!(reloaded.is_trusted_pubkey(&peer.public_key_bytes()));
    }
}
