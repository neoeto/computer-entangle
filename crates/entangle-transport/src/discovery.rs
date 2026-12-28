use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entangle_identity::DeviceId;
use entangle_proto::{MDNS_SERVICE_TYPE, OsKind, PROTOCOL_VERSION};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::RwLock;
use tokio::sync::broadcast;

use crate::TransportError;

/// Maximum time to wait for `mdns-sd` to flush a TTL=0 goodbye packet when unregistering.
const UNREGISTER_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
/// Maximum time to wait for `mdns-sd` daemon shutdown confirmation.
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
/// Interval between active liveness verifications of discovered LAN peers.
/// Keeps dead/crashed peers from lingering until the 75-minute RFC 6762 PTR TTL expires.
const PEER_VERIFY_INTERVAL: Duration = Duration::from_secs(10);
/// Wait time for a peer to answer a periodic mDNS liveness verification query.
const PEER_VERIFY_TIMEOUT: Duration = Duration::from_secs(3);
/// Wait time for a peer to answer an explicit user-triggered refresh verification.
const REFRESH_VERIFY_TIMEOUT: Duration = Duration::from_secs(2);
/// Wake-up granularity of the background verifier thread so shutdown returns promptly.
const VERIFIER_POLL_STEP: Duration = Duration::from_millis(250);

/// A remote Entangle host discovered on the local network via mDNS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub fullname: String,
    pub device_id: DeviceId,
    pub name: String,
    pub os: OsKind,
    pub addr: SocketAddr,
    pub protocol_version: u16,
    pub mac_address: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    PeerUp(DiscoveredPeer),
    PeerDown { fullname: String },
}

#[derive(Debug, Clone)]
struct AdvertiseSpec {
    device_id: DeviceId,
    device_name: String,
    listen_port: u16,
}

/// Manages mDNS service advertisement and LAN peer browsing.
pub struct LanDiscovery {
    daemon: ServiceDaemon,
    own_device_id: DeviceId,
    service_fullname: RwLock<Option<String>>,
    advertise_spec: RwLock<Option<AdvertiseSpec>>,
    peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    tx: broadcast::Sender<DiscoveryEvent>,
    shut_down: Arc<AtomicBool>,
}

impl LanDiscovery {
    pub fn start(
        self_device_id: DeviceId,
        self_name: String,
        listen_port: u16,
        advertise: bool,
    ) -> Result<Self, TransportError> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| TransportError::Discovery(format!("failed to start mDNS daemon: {e}")))?;

        let (tx, _) = broadcast::channel(64);
        let peers = Arc::new(RwLock::new(HashMap::new()));
        let shut_down = Arc::new(AtomicBool::new(false));

        let discovery = Self {
            daemon,
            own_device_id: self_device_id.clone(),
            service_fullname: RwLock::new(None),
            advertise_spec: RwLock::new(None),
            peers,
            tx,
            shut_down,
        };

        if advertise {
            discovery.advertise(&self_device_id, &self_name, listen_port)?;
        }

        discovery.spawn_browser()?;
        discovery.spawn_verifier()?;

        Ok(discovery)
    }

    fn spawn_browser(&self) -> Result<(), TransportError> {
        let receiver = self
            .daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| TransportError::Discovery(format!("mDNS browse failed: {e}")))?;

        let own_id = self.own_device_id.clone();
        let peers = self.peers.clone();
        let tx = self.tx.clone();
        let shut_down = self.shut_down.clone();

        std::thread::Builder::new()
            .name("entangle-mdns-browser".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    if shut_down.load(Ordering::Relaxed) {
                        break;
                    }
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let props = info.get_properties();
                            let Some(id_str) = props.get_property_val_str("id") else {
                                continue;
                            };
                            let device_id = DeviceId(id_str.to_string());
                            if device_id == own_id {
                                continue;
                            }
                            let name = props
                                .get_property_val_str("name")
                                .unwrap_or("Entangle Peer")
                                .to_string();
                            let os = props
                                .get_property_val_str("os")
                                .map(OsKind::from_str_lossy)
                                .unwrap_or(OsKind::Other);
                            let proto_ver = props
                                .get_property_val_str("ver")
                                .and_then(|v| v.parse::<u16>().ok())
                                .unwrap_or(PROTOCOL_VERSION);
                            let mac_address = props
                                .get_property_val_str("mac")
                                .and_then(crate::wol::parse_mac_address)
                                .map(crate::wol::format_mac_address);

                            // Prefer IPv4 LAN addresses over IPv6 link-local for reliable UDP.
                            let ip = info
                                .get_addresses()
                                .iter()
                                .copied()
                                .find(|a| a.is_ipv4())
                                .or_else(|| info.get_addresses().iter().copied().next());
                            let Some(ip) = ip else { continue };

                            let peer = DiscoveredPeer {
                                fullname: info.get_fullname().to_string(),
                                device_id,
                                name,
                                os,
                                addr: SocketAddr::new(ip, info.get_port()),
                                protocol_version: proto_ver,
                                mac_address,
                            };
                            peers
                                .write()
                                .insert(peer.fullname.clone(), peer.clone());
                            let _ = tx.send(DiscoveryEvent::PeerUp(peer));
                        }
                        ServiceEvent::ServiceRemoved(_, fullname)
                            if peers.write().remove(&fullname).is_some() =>
                        {
                            let _ = tx.send(DiscoveryEvent::PeerDown { fullname });
                        }
                        ServiceEvent::SearchStopped(_) => {
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .map_err(TransportError::Io)?;

        Ok(())
    }

    /// Periodically verifies cached peers via RFC 6762 mDNS verify queries so peers that
    /// crashed, lost Wi-Fi, or exited without sending a goodbye packet are evicted within
    /// ~10-13 seconds instead of lingering until the default 75-minute PTR TTL expires.
    fn spawn_verifier(&self) -> Result<(), TransportError> {
        let daemon = self.daemon.clone();
        let peers = self.peers.clone();
        let shut_down = self.shut_down.clone();

        std::thread::Builder::new()
            .name("entangle-mdns-verifier".into())
            .spawn(move || {
                let mut last_verify = Instant::now();
                while !shut_down.load(Ordering::Relaxed) {
                    std::thread::sleep(VERIFIER_POLL_STEP);
                    if shut_down.load(Ordering::Relaxed) {
                        break;
                    }
                    if last_verify.elapsed() < PEER_VERIFY_INTERVAL {
                        continue;
                    }
                    last_verify = Instant::now();

                    let fullnames: Vec<String> = peers.read().keys().cloned().collect();
                    for fullname in fullnames {
                        if shut_down.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = daemon.verify(fullname, PEER_VERIFY_TIMEOUT);
                    }
                }
            })
            .map_err(TransportError::Io)?;

        Ok(())
    }

    pub fn advertise(
        &self,
        device_id: &DeviceId,
        device_name: &str,
        listen_port: u16,
    ) -> Result<(), TransportError> {
        let host_label = format!("{}.local.", device_id.as_str().to_lowercase());
        let instance_name = format!("entangle-{}", device_id.as_str());
        let ver_str = PROTOCOL_VERSION.to_string();
        let local_mac = crate::wol::primary_local_mac_address();
        let mut props = vec![
            ("id", device_id.as_str()),
            ("name", device_name),
            ("os", OsKind::current().as_str()),
            ("ver", ver_str.as_str()),
        ];
        if let Some(mac) = local_mac.as_deref() {
            props.push(("mac", mac));
        }

        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_label,
            (),
            listen_port,
            props.as_slice(),
        )
        .map_err(|e| TransportError::Discovery(format!("invalid mDNS ServiceInfo: {e}")))?
        .enable_addr_auto();

        let fullname = info.get_fullname().to_string();
        self.daemon
            .register(info)
            .map_err(|e| TransportError::Discovery(format!("mDNS register failed: {e}")))?;
        *self.service_fullname.write() = Some(fullname);
        *self.advertise_spec.write() = Some(AdvertiseSpec {
            device_id: device_id.clone(),
            device_name: device_name.to_string(),
            listen_port,
        });
        Ok(())
    }

    pub fn stop_advertising(&self) {
        *self.advertise_spec.write() = None;
        if let Some(fullname) = self.service_fullname.write().take()
            && let Ok(rx) = self.daemon.unregister(&fullname)
        {
            // Wait briefly so mdns-sd actually transmits the TTL=0 goodbye packet
            // before the daemon shuts down or the process exits.
            let _ = rx.recv_timeout(UNREGISTER_WAIT_TIMEOUT);
        }
    }

    /// Re-trigger mDNS discovery queries and actively verify currently known peers.
    /// Useful after Wi-Fi/subnet changes or when the user clicks manual refresh.
    pub fn refresh(&self) -> Result<(), TransportError> {
        if self.shut_down.load(Ordering::Relaxed) {
            return Ok(());
        }

        // Re-announce ourselves if host mode is enabled so updated local IPs are broadcast.
        let spec = self.advertise_spec.read().clone();
        if let Some(spec) = spec {
            let _ = self.advertise(&spec.device_id, &spec.device_name, spec.listen_port);
        }

        // Restart browsing so mdns-sd immediately sends fresh PTR multicast queries.
        let _ = self.daemon.stop_browse(MDNS_SERVICE_TYPE);
        self.spawn_browser()?;

        // Verify all currently cached peers so any stale/dead peers are purged within ~2s.
        self.verify_peers(REFRESH_VERIFY_TIMEOUT);
        Ok(())
    }

    /// Actively probe all currently cached peers via mDNS verify queries.
    pub fn verify_peers(&self, timeout: Duration) {
        if self.shut_down.load(Ordering::Relaxed) {
            return;
        }
        let fullnames: Vec<String> = self.peers.read().keys().cloned().collect();
        for fullname in fullnames {
            let _ = self.daemon.verify(fullname, timeout);
        }
    }

    /// Gracefully unregister our mDNS service (waiting for goodbye packet transmission)
    /// and shut down the underlying mDNS daemon. Idempotent.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop_advertising();
        let _ = self.daemon.stop_browse(MDNS_SERVICE_TYPE);
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(SHUTDOWN_WAIT_TIMEOUT);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DiscoveryEvent> {
        self.tx.subscribe()
    }

    pub fn snapshot(&self) -> Vec<DiscoveredPeer> {
        let mut list: Vec<DiscoveredPeer> = self.peers.read().values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Enumerate non-loopback IPv4 LAN addresses of the local host for display in the UI.
pub fn local_lan_ipv4_addrs() -> Vec<IpAddr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut addrs: Vec<IpAddr> = ifaces
        .into_iter()
        .filter(|i| !i.is_loopback())
        .map(|i| i.ip())
        .filter(|ip| ip.is_ipv4())
        .collect();
    addrs.sort();
    addrs.dedup();
    addrs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graceful_shutdown_removes_peer_promptly() {
        let host_id = DeviceId(format!("TESTHOST{:04X}", rand::random::<u16>()));
        let client_id = DeviceId(format!("TESTCLNT{:04X}", rand::random::<u16>()));

        let Ok(host) = LanDiscovery::start(host_id.clone(), "Test Host".into(), 29481, true) else {
            return; // Sandbox or environment without multicast socket support
        };
        let Ok(client) = LanDiscovery::start(client_id.clone(), "Test Client".into(), 29482, true)
        else {
            host.shutdown();
            return;
        };

        // Wait up to 4s for host to discover client.
        let start = Instant::now();
        let mut found = false;
        while start.elapsed() < Duration::from_secs(4) {
            if host.snapshot().iter().any(|p| p.device_id == client_id) {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if !found {
            // Skip assertion if loopback multicast is blocked in the test environment.
            client.shutdown();
            host.shutdown();
            return;
        }

        // Now gracefully shut down client and verify host removes it quickly via goodbye packet.
        client.shutdown();

        let remove_start = Instant::now();
        let mut removed = false;
        while remove_start.elapsed() < Duration::from_secs(3) {
            if !host.snapshot().iter().any(|p| p.device_id == client_id) {
                removed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        host.shutdown();
        assert!(
            removed,
            "host should remove client within 3s after graceful shutdown"
        );
    }

    #[test]
    fn verify_evicts_peer_that_exited_without_goodbye() {
        let host_id = DeviceId(format!("TESTHOST{:04X}", rand::random::<u16>()));
        let client_id = DeviceId(format!("TESTDEAD{:04X}", rand::random::<u16>()));

        let Ok(host) = LanDiscovery::start(host_id.clone(), "Test Host".into(), 29483, true) else {
            return;
        };
        let Ok(client) = LanDiscovery::start(client_id.clone(), "Dead Client".into(), 29484, true)
        else {
            host.shutdown();
            return;
        };

        let start = Instant::now();
        let mut found = false;
        while start.elapsed() < Duration::from_secs(4) {
            if host.snapshot().iter().any(|p| p.device_id == client_id) {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if !found {
            client.shutdown();
            host.shutdown();
            return;
        }

        // Simulate abrupt crash / kill -9: shut down daemon directly WITHOUT unregistering,
        // and mark shut_down=true so Drop doesn't send a goodbye packet either.
        client.shut_down.store(true, Ordering::SeqCst);
        if let Ok(rx) = client.daemon.shutdown() {
            let _ = rx.recv_timeout(Duration::from_millis(500));
        }
        drop(client);

        // Trigger active verification (same mechanism used by periodic verifier and manual refresh).
        host.verify_peers(Duration::from_secs(2));

        let evict_start = Instant::now();
        let mut evicted = false;
        while evict_start.elapsed() < Duration::from_secs(5) {
            if !host.snapshot().iter().any(|p| p.device_id == client_id) {
                evicted = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        host.shutdown();
        assert!(
            evicted,
            "host should evict crashed peer within 5s after verify_peers()"
        );
    }
}
