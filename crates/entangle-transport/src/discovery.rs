use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use entangle_identity::DeviceId;
use entangle_proto::{MDNS_SERVICE_TYPE, OsKind, PROTOCOL_VERSION};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::RwLock;
use tokio::sync::broadcast;

use crate::TransportError;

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

/// Manages mDNS service advertisement and LAN peer browsing.
pub struct LanDiscovery {
    daemon: ServiceDaemon,
    service_fullname: RwLock<Option<String>>,
    peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    tx: broadcast::Sender<DiscoveryEvent>,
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

        let discovery = Self {
            daemon,
            service_fullname: RwLock::new(None),
            peers: peers.clone(),
            tx: tx.clone(),
        };

        if advertise {
            discovery.advertise(&self_device_id, &self_name, listen_port)?;
        }

        let receiver = discovery
            .daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| TransportError::Discovery(format!("mDNS browse failed: {e}")))?;

        let own_id = self_device_id.clone();
        std::thread::Builder::new()
            .name("entangle-mdns-browser".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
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
                        _ => {}
                    }
                }
            })
            .map_err(TransportError::Io)?;

        Ok(discovery)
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
        Ok(())
    }

    pub fn stop_advertising(&self) {
        if let Some(fullname) = self.service_fullname.write().take() {
            let _ = self.daemon.unregister(&fullname);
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
        self.stop_advertising();
        let _ = self.daemon.shutdown();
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
