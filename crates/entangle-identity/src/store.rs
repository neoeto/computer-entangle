use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use entangle_proto::{DEFAULT_PORT, OsKind, SessionPermissions, VideoCodecKind};
use serde::{Deserialize, Serialize};

use crate::{AuditLogStore, DeviceId, DeviceIdentity, IdentityError};

/// A previously paired / trusted controller device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: DeviceId,
    pub name: String,
    pub os: OsKind,
    pub public_key_hex: String,
    pub added_unix_secs: u64,
    #[serde(default)]
    pub permissions: SessionPermissions,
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
    #[serde(default)]
    pub mac_address: Option<String>,
    pub last_connected_unix_secs: u64,
}

/// Saved device in the user's persistent Address Book (supports custom alias, group, note, pin & WoL MAC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookEntry {
    pub id: String,
    #[serde(default)]
    pub device_id: Option<DeviceId>,
    pub alias: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub os: OsKind,
    #[serde(default)]
    pub mac_address: Option<String>,
    #[serde(default)]
    pub broadcast_addr: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub last_connected_unix_secs: u64,
}

fn default_true() -> bool {
    true
}

/// UI appearance theme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
            Self::System => "跟随系统",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }
}

/// Visual animation style for the host-side remote-control border glow indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlGlowStyle {
    /// Gentle pulsing breathing glow around the screen border.
    #[default]
    Breathing,
    /// Soft dual-tone highlight gliding smoothly along the screen perimeter.
    Flowing,
    /// Steady subtle luminous frame with no motion.
    Static,
}

impl ControlGlowStyle {
    pub const ALL: [Self; 3] = [Self::Breathing, Self::Flowing, Self::Static];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Breathing => "呼吸脉动",
            Self::Flowing => "流光环绕",
            Self::Static => "柔和常亮",
        }
    }
}

/// Color preset for the host-side remote-control border glow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlGlowColor {
    /// Brand sky-cyan glow (#38BDF8 / #22D3EE).
    #[default]
    SkyCyan,
    /// Soft emerald green glow (#34D399 / #2DD4BF).
    Emerald,
    /// Warm amber-gold glow (#F59E0B / #FBBF24).
    Amber,
    /// Subtle violet-indigo glow (#A78BFA / #818CF8).
    Violet,
    /// Coral red high-visibility glow (#FB7185 / #F43F5E).
    Coral,
}

impl ControlGlowColor {
    pub const ALL: [Self; 5] = [
        Self::SkyCyan,
        Self::Emerald,
        Self::Amber,
        Self::Violet,
        Self::Coral,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SkyCyan => "天青蓝",
            Self::Emerald => "翡翠绿",
            Self::Amber => "琥珀橙",
            Self::Violet => "柔光紫",
            Self::Coral => "珊瑚红",
        }
    }

    /// Primary and companion RGB colors (0..=255) for subtle gradients & flowing animation.
    pub const fn rgb_pair(self) -> ([u8; 3], [u8; 3]) {
        match self {
            Self::SkyCyan => ([56, 189, 248], [34, 211, 238]),
            Self::Emerald => ([52, 211, 153], [45, 212, 191]),
            Self::Amber => ([245, 158, 11], [251, 191, 36]),
            Self::Violet => ([167, 139, 250], [129, 140, 248]),
            Self::Coral => ([251, 113, 133], [244, 63, 94]),
        }
    }
}

/// Intensity and halo thickness level for the host-side remote-control border glow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlGlowIntensity {
    /// Ultra-subtle halo (narrower & lower opacity, least distracting).
    #[default]
    Subtle,
    /// Balanced visibility for everyday remote sessions.
    Standard,
    /// Stronger halo for high-visibility security awareness.
    Vivid,
}

impl ControlGlowIntensity {
    pub const ALL: [Self; 3] = [Self::Subtle, Self::Standard, Self::Vivid];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Subtle => "淡雅",
            Self::Standard => "标准",
            Self::Vivid => "醒目",
        }
    }
}

/// Host-side screen border glow configuration shown while a display is remotely controlled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlGlowConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub style: ControlGlowStyle,
    #[serde(default)]
    pub color: ControlGlowColor,
    #[serde(default)]
    pub intensity: ControlGlowIntensity,
}

impl Default for ControlGlowConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            style: ControlGlowStyle::Breathing,
            color: ControlGlowColor::SkyCyan,
            intensity: ControlGlowIntensity::Subtle,
        }
    }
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
    #[serde(default)]
    pub default_max_fps: Option<u8>,
    pub audio_enabled: bool,
    pub clipboard_sync_enabled: bool,
    pub trusted_devices: Vec<TrustedDevice>,
    pub recent_peers: Vec<RecentPeer>,
    #[serde(default)]
    pub address_book: Vec<AddressBookEntry>,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_true")]
    pub allow_privacy_mode: bool,
    #[serde(default = "default_true")]
    pub allow_remote_terminal: bool,
    #[serde(default = "default_true")]
    pub allow_virtual_display: bool,
    #[serde(default = "default_true")]
    pub allow_screen_annotation: bool,
    #[serde(default)]
    pub control_glow: ControlGlowConfig,
    #[serde(default)]
    pub auto_lock_on_disconnect: bool,
    #[serde(default)]
    pub prefer_exclusive_virtual_display: bool,
    #[serde(default = "default_true")]
    pub check_updates_on_startup: bool,
    #[serde(default = "default_true")]
    pub lan_web_enabled: bool,
    #[serde(default = "default_lan_web_port")]
    pub lan_web_port: u16,
    #[serde(default)]
    pub theme_mode: ThemeMode,
    #[serde(default)]
    pub wan: WanConfig,
}

fn default_lan_web_port() -> u16 {
    DEFAULT_PORT + 1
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

    pub fn trusted_device_permissions(&self, pubkey: &[u8; 32]) -> Option<SessionPermissions> {
        let target_hex = hex::encode(pubkey);
        self.trusted_devices
            .iter()
            .find(|d| d.public_key_hex == target_hex)
            .map(|d| d.permissions)
    }

    pub fn update_trusted_device_permissions(
        &mut self,
        device_id: &DeviceId,
        permissions: SessionPermissions,
    ) -> bool {
        if let Some(dev) = self
            .trusted_devices
            .iter_mut()
            .find(|d| &d.device_id == device_id)
        {
            dev.permissions = permissions;
            true
        } else {
            false
        }
    }

    pub fn add_trusted_device(
        &mut self,
        device_id: DeviceId,
        name: String,
        os: OsKind,
        pubkey: [u8; 32],
    ) {
        self.add_trusted_device_with_permissions(
            device_id,
            name,
            os,
            pubkey,
            SessionPermissions::full(),
        );
    }

    pub fn add_trusted_device_with_permissions(
        &mut self,
        device_id: DeviceId,
        name: String,
        os: OsKind,
        pubkey: [u8; 32],
        permissions: SessionPermissions,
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
            existing.permissions = permissions;
        } else {
            self.trusted_devices.push(TrustedDevice {
                device_id,
                name,
                os,
                public_key_hex: pk_hex,
                added_unix_secs: now,
                permissions,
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
        mac_address: Option<String>,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let inherited_mac = mac_address.or_else(|| {
            self.recent_peers
                .iter()
                .find(|p| p.addr == addr || (device_id.is_some() && p.device_id == device_id))
                .and_then(|p| p.mac_address.clone())
        });
        self.recent_peers.retain(|p| p.addr != addr);
        self.recent_peers.insert(
            0,
            RecentPeer {
                device_id: device_id.clone(),
                name,
                addr: addr.clone(),
                os,
                mac_address: inherited_mac.clone(),
                last_connected_unix_secs: now,
            },
        );
        self.recent_peers.truncate(20);

        // Also refresh matching Address Book entry's last-connected timestamp & discovered MAC.
        if let Some(entry) = self.address_book.iter_mut().find(|e| {
            (device_id.is_some() && e.device_id == device_id)
                || (!e.addr.is_empty() && e.addr == addr)
        }) {
            entry.last_connected_unix_secs = now;
            if entry.os == OsKind::Other {
                entry.os = os;
            }
            if entry.mac_address.is_none() && inherited_mac.is_some() {
                entry.mac_address = inherited_mac;
            }
        }
    }

    pub fn upsert_address_book_entry(&mut self, entry: AddressBookEntry) {
        if let Some(existing) = self.address_book.iter_mut().find(|e| {
            e.id == entry.id
                || (entry.device_id.is_some() && e.device_id == entry.device_id)
        }) {
            *existing = entry;
        } else {
            self.address_book.push(entry);
        }
    }

    pub fn remove_address_book_entry(&mut self, id: &str) -> bool {
        let before = self.address_book.len();
        self.address_book.retain(|e| e.id != id);
        self.address_book.len() != before
    }

    pub fn toggle_address_book_pin(&mut self, id: &str) -> bool {
        if let Some(entry) = self.address_book.iter_mut().find(|e| e.id == id) {
            entry.pinned = !entry.pinned;
            return true;
        }
        false
    }

    pub fn sorted_address_book(&self) -> Vec<&AddressBookEntry> {
        let mut out: Vec<&AddressBookEntry> = self.address_book.iter().collect();
        out.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.group.to_lowercase().cmp(&b.group.to_lowercase()))
                .then_with(|| a.alias.to_lowercase().cmp(&b.alias.to_lowercase()))
        });
        out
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

    /// Persistent security audit log store located beside `config.json`.
    pub fn audit_log_store(&self) -> AuditLogStore {
        let audit_path = self
            .path
            .parent()
            .map(|p| p.join("audit.jsonl"))
            .unwrap_or_else(|| PathBuf::from("audit.jsonl"));
        AuditLogStore::from_path(audit_path)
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
            default_max_fps: None,
            audio_enabled: true,
            clipboard_sync_enabled: true,
            trusted_devices: Vec::new(),
            recent_peers: Vec::new(),
            address_book: Vec::new(),
            minimize_to_tray: true,
            auto_start: false,
            allow_privacy_mode: true,
            allow_remote_terminal: true,
            allow_virtual_display: true,
            allow_screen_annotation: true,
            control_glow: ControlGlowConfig::default(),
            auto_lock_on_disconnect: false,
            prefer_exclusive_virtual_display: false,
            check_updates_on_startup: true,
            lan_web_enabled: true,
            lan_web_port: default_lan_web_port(),
            theme_mode: ThemeMode::Dark,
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

    #[test]
    fn address_book_upsert_pin_sort_and_backward_compat() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        assert!(cfg.minimize_to_tray);
        assert!(!cfg.auto_start);

        cfg.upsert_address_book_entry(AddressBookEntry {
            id: "office-pc".into(),
            device_id: Some(DeviceId("ENT-111-222-333".into())),
            alias: "办公室主机".into(),
            group: "办公".into(),
            note: "Windows GPU 主机".into(),
            addr: "192.168.1.50:29480".into(),
            os: OsKind::Windows,
            mac_address: Some("AA:BB:CC:11:22:33".into()),
            broadcast_addr: None,
            pinned: false,
            last_connected_unix_secs: 0,
        });
        cfg.upsert_address_book_entry(AddressBookEntry {
            id: "home-mac".into(),
            device_id: Some(DeviceId("ENT-444-555-666".into())),
            alias: "家里 Mac Studio".into(),
            group: "家里".into(),
            note: String::new(),
            addr: "ENT-444-555-666".into(),
            os: OsKind::MacOs,
            mac_address: None,
            broadcast_addr: None,
            pinned: true,
            last_connected_unix_secs: 0,
        });
        store.save(&cfg).unwrap();

        let reloaded = store.load_or_create().unwrap();
        let sorted = reloaded.sorted_address_book();
        assert_eq!(sorted.len(), 2);
        assert_eq!(sorted[0].id, "home-mac", "pinned entry must sort first");
        assert_eq!(sorted[1].mac_address.as_deref(), Some("AA:BB:CC:11:22:33"));
    }

    #[test]
    fn theme_mode_defaults_to_dark_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        assert_eq!(cfg.theme_mode, ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.next(), ThemeMode::Light);
        assert_eq!(ThemeMode::Light.next(), ThemeMode::System);
        assert_eq!(ThemeMode::System.next(), ThemeMode::Dark);

        // Simulate legacy config.json without `theme_mode` field
        let mut val: serde_json::Value = serde_json::to_value(&cfg).unwrap();
        val.as_object_mut().unwrap().remove("theme_mode");
        let legacy: AppConfig = serde_json::from_value(val).unwrap();
        assert_eq!(legacy.theme_mode, ThemeMode::Dark);

        cfg.theme_mode = ThemeMode::Light;
        store.save(&cfg).unwrap();
        assert_eq!(store.load_or_create().unwrap().theme_mode, ThemeMode::Light);

        cfg.theme_mode = ThemeMode::System;
        store.save(&cfg).unwrap();
        assert_eq!(
            store.load_or_create().unwrap().theme_mode,
            ThemeMode::System
        );
    }

    #[test]
    fn default_max_fps_is_backward_compatible_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        assert_eq!(cfg.default_max_fps, None);

        let mut val: serde_json::Value = serde_json::to_value(&cfg).unwrap();
        val.as_object_mut().unwrap().remove("default_max_fps");
        let legacy: AppConfig = serde_json::from_value(val).unwrap();
        assert_eq!(legacy.default_max_fps, None);

        cfg.default_max_fps = Some(30);
        store.save(&cfg).unwrap();
        assert_eq!(store.load_or_create().unwrap().default_max_fps, Some(30));
    }

    #[test]
    fn control_glow_defaults_persist_and_are_backward_compatible() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_dir(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        assert_eq!(cfg.control_glow, ControlGlowConfig::default());
        assert!(cfg.control_glow.enabled);
        assert_eq!(cfg.control_glow.style, ControlGlowStyle::Breathing);
        assert_eq!(cfg.control_glow.color, ControlGlowColor::SkyCyan);
        assert_eq!(cfg.control_glow.intensity, ControlGlowIntensity::Subtle);

        // Simulate legacy config.json without `control_glow`
        let mut val: serde_json::Value = serde_json::to_value(&cfg).unwrap();
        val.as_object_mut().unwrap().remove("control_glow");
        let legacy: AppConfig = serde_json::from_value(val).unwrap();
        assert_eq!(legacy.control_glow, ControlGlowConfig::default());

        // Simulate partial `control_glow` object with missing fields
        let partial: ControlGlowConfig = serde_json::from_str(r#"{"style":"flowing"}"#).unwrap();
        assert!(partial.enabled);
        assert_eq!(partial.style, ControlGlowStyle::Flowing);
        assert_eq!(partial.color, ControlGlowColor::SkyCyan);
        assert_eq!(partial.intensity, ControlGlowIntensity::Subtle);

        cfg.control_glow = ControlGlowConfig {
            enabled: false,
            style: ControlGlowStyle::Flowing,
            color: ControlGlowColor::Emerald,
            intensity: ControlGlowIntensity::Vivid,
        };
        store.save(&cfg).unwrap();
        let reloaded = store.load_or_create().unwrap();
        assert_eq!(reloaded.control_glow, cfg.control_glow);
    }
}
