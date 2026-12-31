//! `MagicUdpSocket` implementing `quinn::AsyncUdpSocket`.
//!
//! Multiplexes three transport paths transparently underneath a single `quinn::Endpoint`:
//! 1. **Direct LAN UDP**: real IP addresses pass straight to/from `tokio::net::UdpSocket`.
//! 2. **WAN P2P Direct (NAT Hole Punch)**: `ENTP`/`ENTA` punch probes discover and verify
//!    direct peer UDP addresses; once verified, QUIC packets bypass relay with zero interruption.
//! 3. **Cloudflare WSS Encrypted Relay**: when UDP hole punching is blocked or still racing,
//!    QUIC packets addressed to a virtual peer IP (`198.18.0.0/15`) are forwarded verbatim as
//!    binary WebSocket frames through Cloudflare `RelayRoomDO`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use bytes::Bytes;
use parking_lot::{Mutex, RwLock};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

use crate::TransportRouteKind;
use crate::wan::stun::{build_binding_request, parse_binding_response};

/// Magic 4-byte prefixes for lightweight UDP NAT hole-punch packets (never conflict with QUIC
/// long/short headers for our virtual sessions because we verify the 16-byte session digest).
const PUNCH_PROBE_MAGIC: &[u8; 4] = b"ENTP";
const PUNCH_ACK_MAGIC: &[u8; 4] = b"ENTA";
const PUNCH_PACKET_LEN: usize = 4 + 16 + 8; // magic + blake3(session_id)[..16] + nonce

/// Duration a direct punched UDP path remains preferred without receiving fresh packets.
const DIRECT_PATH_FRESHNESS: Duration = Duration::from_secs(12);

/// Returns true if `addr` belongs to our internal RFC 2544 virtual WAN address range (`198.18.0.0/15`).
pub fn is_virtual_wan_addr(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
        }
        IpAddr::V6(_) => false,
    }
}

pub fn session_digest(session_id: &str) -> [u8; 16] {
    let hash = blake3::hash(session_id.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&hash.as_bytes()[..16]);
    out
}

fn encode_punch_packet(magic: &[u8; 4], digest: &[u8; 16], nonce: u64) -> [u8; PUNCH_PACKET_LEN] {
    let mut pkt = [0u8; PUNCH_PACKET_LEN];
    pkt[0..4].copy_from_slice(magic);
    pkt[4..20].copy_from_slice(digest);
    pkt[20..28].copy_from_slice(&nonce.to_be_bytes());
    pkt
}

#[derive(Debug)]
struct WanPeerRoute {
    session_id: String,
    session_digest: [u8; 16],
    direct_addr: Option<SocketAddr>,
    direct_last_seen: Option<Instant>,
    relay_tx: Option<mpsc::Sender<Bytes>>,
}

impl WanPeerRoute {
    fn active_direct_addr(&self) -> Option<SocketAddr> {
        let addr = self.direct_addr?;
        let seen = self.direct_last_seen?;
        if seen.elapsed() <= DIRECT_PATH_FRESHNESS {
            Some(addr)
        } else {
            None
        }
    }

    fn current_route_kind(&self) -> TransportRouteKind {
        if self.active_direct_addr().is_some() {
            TransportRouteKind::WanP2pDirect
        } else {
            TransportRouteKind::WanRelayed
        }
    }
}

/// Shared routing state powering `MagicUdpSocket`, STUN probes, UDP puncher, and WSS Relay tasks.
pub struct MagicRouter {
    udp: Arc<UdpSocket>,
    local_addr: SocketAddr,
    next_virtual_id: AtomicU16,
    routes: RwLock<HashMap<SocketAddr, WanPeerRoute>>,
    digest_to_virtual: RwLock<HashMap<[u8; 16], SocketAddr>>,
    direct_to_virtual: RwLock<HashMap<SocketAddr, SocketAddr>>,
    pending_stun: Mutex<HashMap<[u8; 12], oneshot::Sender<SocketAddr>>>,
    inbound_relayed: Mutex<VecDeque<(SocketAddr, Vec<u8>)>>,
    recv_waker: Mutex<Option<Waker>>,
}

impl fmt::Debug for MagicRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MagicRouter")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl MagicRouter {
    pub fn bind(bind_addr: SocketAddr) -> io::Result<Arc<Self>> {
        let domain = match bind_addr {
            SocketAddr::V4(_) => socket2::Domain::IPV4,
            SocketAddr::V6(_) => socket2::Domain::IPV6,
        };
        let sock = socket2::Socket::new(
            domain,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        // Match quinn-udp's production buffer sizing (2 MiB) so Windows Winsock's 64 KiB
        // default UDP buffer does not overflow and drop high-bitrate video keyframe bursts.
        const DESIRED_UDP_BUF_BYTES: usize = 2 * 1024 * 1024;
        let _ = sock.set_recv_buffer_size(DESIRED_UDP_BUF_BYTES);
        let _ = sock.set_send_buffer_size(DESIRED_UDP_BUF_BYTES);
        sock.set_nonblocking(true)?;
        sock.bind(&bind_addr.into())?;

        let std_sock: std::net::UdpSocket = sock.into();
        let local_addr = std_sock.local_addr()?;
        let udp = Arc::new(UdpSocket::from_std(std_sock)?);

        Ok(Arc::new(Self {
            udp,
            local_addr,
            next_virtual_id: AtomicU16::new(1),
            routes: RwLock::new(HashMap::new()),
            digest_to_virtual: RwLock::new(HashMap::new()),
            direct_to_virtual: RwLock::new(HashMap::new()),
            pending_stun: Mutex::new(HashMap::new()),
            inbound_relayed: Mutex::new(VecDeque::new()),
            recv_waker: Mutex::new(None),
        }))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Allocate a stable virtual `SocketAddr` (`198.18.x.y:40000`) for a WAN session so `quinn`
    /// can maintain one uninterrupted connection across Relay <-> P2P Direct upgrades.
    pub fn register_wan_session(
        &self,
        session_id: String,
        relay_tx: mpsc::Sender<Bytes>,
    ) -> SocketAddr {
        let digest = session_digest(&session_id);
        if let Some(existing) = self.digest_to_virtual.read().get(&digest).copied() {
            if let Some(route) = self.routes.write().get_mut(&existing) {
                route.relay_tx = Some(relay_tx);
            }
            return existing;
        }

        let seq = self.next_virtual_id.fetch_add(1, Ordering::Relaxed);
        let oct2 = 18 + ((seq >> 14) as u8 & 1);
        let oct3 = ((seq >> 8) & 0xFF) as u8;
        let oct4 = (seq & 0xFF) as u8;
        let virtual_addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, oct2, oct3, oct4.max(1))),
            40_000 + (seq % 20_000),
        );

        let route = WanPeerRoute {
            session_id,
            session_digest: digest,
            direct_addr: None,
            direct_last_seen: None,
            relay_tx: Some(relay_tx),
        };
        self.routes.write().insert(virtual_addr, route);
        self.digest_to_virtual.write().insert(digest, virtual_addr);
        virtual_addr
    }

    /// Remove routing entries for a closed WAN session.
    pub fn unregister_wan_session(&self, virtual_addr: SocketAddr) {
        if let Some(route) = self.routes.write().remove(&virtual_addr) {
            self.digest_to_virtual.write().remove(&route.session_digest);
            if let Some(d) = route.direct_addr {
                self.direct_to_virtual.write().remove(&d);
            }
        }
    }

    /// Query the current active route kind (`LanDirect`, `WanP2pDirect`, or `WanRelayed`)
    /// for a peer address seen by `quinn`.
    pub fn route_kind_for(&self, peer_addr: SocketAddr) -> TransportRouteKind {
        if !is_virtual_wan_addr(peer_addr) {
            return TransportRouteKind::LanDirect;
        }
        self.routes
            .read()
            .get(&peer_addr)
            .map(WanPeerRoute::current_route_kind)
            .unwrap_or(TransportRouteKind::WanRelayed)
    }

    /// Deliver an encrypted QUIC packet received from Cloudflare `RelayRoomDO` into `quinn`.
    pub fn inject_relayed_packet(&self, virtual_addr: SocketAddr, payload: Vec<u8>) {
        {
            let mut q = self.inbound_relayed.lock();
            if q.len() < 4096 {
                q.push_back((virtual_addr, payload));
            }
        }
        if let Some(waker) = self.recv_waker.lock().take() {
            waker.wake();
        }
    }

    /// Send a STUN Binding Request over our real UDP socket and await the reflexive public address.
    pub async fn probe_stun(
        &self,
        stun_addr: SocketAddr,
        timeout: Duration,
    ) -> Option<SocketAddr> {
        let (txn_id, req) = build_binding_request();
        let (tx, rx) = oneshot::channel();
        self.pending_stun.lock().insert(txn_id, tx);

        // Send twice in case first UDP packet is dropped.
        let _ = self.udp.send_to(&req, stun_addr).await;
        let res = tokio::time::timeout(timeout, rx).await.ok().and_then(|r| r.ok());
        self.pending_stun.lock().remove(&txn_id);
        res
    }

    /// Send UDP NAT hole-punching probes (`ENTP`) to all candidate addresses of a peer.
    pub async fn send_punch_probes(
        &self,
        session_id: &str,
        targets: &[SocketAddr],
    ) {
        let digest = session_digest(session_id);
        let nonce: u64 = rand::random();
        let pkt = encode_punch_packet(PUNCH_PROBE_MAGIC, &digest, nonce);
        for &target in targets {
            if !is_virtual_wan_addr(target) {
                let _ = self.udp.send_to(&pkt, target).await;
            }
        }
    }

    fn handle_incoming_udp_packet(
        &self,
        src: SocketAddr,
        data: &[u8],
    ) -> Option<SocketAddr> {
        // 1. Check STUN Binding Response
        if let Some((txn_id, mapped)) = parse_binding_response(data) {
            if let Some(tx) = self.pending_stun.lock().remove(&txn_id) {
                let _ = tx.send(mapped);
            }
            return None;
        }

        // 2. Check Entangle UDP Hole-Punch probe / ack
        if data.len() == PUNCH_PACKET_LEN
            && (&data[0..4] == PUNCH_PROBE_MAGIC || &data[0..4] == PUNCH_ACK_MAGIC)
        {
            let digest: [u8; 16] = data[4..20].try_into().ok()?;
            let nonce = u64::from_be_bytes(data[20..28].try_into().ok()?);
            if let Some(virtual_addr) = self.digest_to_virtual.read().get(&digest).copied() {
                if let Some(route) = self.routes.write().get_mut(&virtual_addr) {
                    if let Some(old_direct) = route.direct_addr
                        && old_direct != src
                    {
                        self.direct_to_virtual.write().remove(&old_direct);
                    }
                    route.direct_addr = Some(src);
                    route.direct_last_seen = Some(Instant::now());
                    self.direct_to_virtual.write().insert(src, virtual_addr);
                    tracing::debug!(
                        session_id = %route.session_id,
                        %src,
                        "WAN UDP hole-punch succeeded; upgraded to P2P direct"
                    );
                }
                if &data[0..4] == PUNCH_PROBE_MAGIC {
                    let ack = encode_punch_packet(PUNCH_ACK_MAGIC, &digest, nonce);
                    let _ = self.udp.try_send_to(&ack, src);
                }
            }
            return None;
        }

        // 3. Normal QUIC packet: remap punched WAN source IP -> stable virtual address
        if let Some(virtual_addr) = self.direct_to_virtual.read().get(&src).copied() {
            if let Some(route) = self.routes.write().get_mut(&virtual_addr) {
                route.direct_last_seen = Some(Instant::now());
            }
            return Some(virtual_addr);
        }

        // 4. Plain LAN direct QUIC packet
        Some(src)
    }
}

/// `quinn::AsyncUdpSocket` implementation backed by `MagicRouter`.
#[derive(Debug)]
pub struct MagicUdpSocket {
    router: Arc<MagicRouter>,
}

impl MagicUdpSocket {
    pub fn new(router: Arc<MagicRouter>) -> Arc<Self> {
        Arc::new(Self { router })
    }

    pub fn router(&self) -> &Arc<MagicRouter> {
        &self.router
    }
}

struct MagicUdpPoller {
    udp: Arc<UdpSocket>,
    fut: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl fmt::Debug for MagicUdpPoller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MagicUdpPoller").finish_non_exhaustive()
    }
}

impl UdpPoller for MagicUdpPoller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.fut.is_none() {
            let udp = self.udp.clone();
            self.fut = Some(Box::pin(async move { udp.writable().await }));
        }
        let res = self.fut.as_mut().unwrap().as_mut().poll(cx);
        if res.is_ready() {
            self.fut = None;
        }
        res
    }
}

impl AsyncUdpSocket for MagicUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(MagicUdpPoller {
            udp: self.router.udp.clone(),
            fut: None,
        })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let dest = transmit.destination;
        if !is_virtual_wan_addr(dest) {
            let _ = self.router.udp.try_send_to(transmit.contents, dest)?;
            return Ok(());
        }

        // WAN virtual destination: prefer fresh P2P direct UDP, else forward over Cloudflare WSS Relay.
        let (direct_target, relay_tx) = {
            let routes = self.router.routes.read();
            match routes.get(&dest) {
                Some(r) => (r.active_direct_addr(), r.relay_tx.clone()),
                None => return Ok(()),
            }
        };

        if let Some(real_addr) = direct_target {
            match self.router.udp.try_send_to(transmit.contents, real_addr) {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                Err(_) => {
                    // Direct UDP send failed -> fall through to Relay transparently.
                }
            }
        }

        if let Some(tx) = relay_tx {
            let _ = tx.try_send(Bytes::copy_from_slice(transmit.contents));
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let max_count = bufs.len().min(meta.len());
        if max_count == 0 {
            return Poll::Ready(Ok(0));
        }

        // 1. Drain any incoming relayed QUIC datagrams first (batched up to `max_count`)
        let mut count = 0usize;
        {
            let mut q = self.router.inbound_relayed.lock();
            while count < max_count {
                let Some((src_virtual, payload)) = q.pop_front() else {
                    break;
                };
                let len = payload.len().min(bufs[count].len());
                bufs[count][..len].copy_from_slice(&payload[..len]);
                meta[count] = RecvMeta {
                    addr: src_virtual,
                    len,
                    stride: len,
                    ecn: None,
                    dst_ip: None,
                };
                count += 1;
            }
        }
        if count > 0 {
            return Poll::Ready(Ok(count));
        }

        // Register waker so incoming Cloudflare WSS relay frames wake quinn promptly
        *self.router.recv_waker.lock() = Some(cx.waker().clone());

        // 2. Poll underlying real UDP socket (intercepting STUN and ENTP/ENTA punch packets),
        // then opportunistically batch-drain any additional ready datagrams in one poll.
        loop {
            let mut read_buf = tokio::io::ReadBuf::new(&mut bufs[0]);
            match self.router.udp.poll_recv_from(cx, &mut read_buf) {
                Poll::Ready(Ok(src)) => {
                    let len = read_buf.filled().len();
                    if let Some(effective_addr) = self
                        .router
                        .handle_incoming_udp_packet(src, read_buf.filled())
                    {
                        meta[0] = RecvMeta {
                            addr: effective_addr,
                            len,
                            stride: len,
                            ecn: None,
                            dst_ip: None,
                        };
                        count = 1;
                        while count < max_count {
                            match self.router.udp.try_recv_from(&mut bufs[count]) {
                                Ok((n, next_src)) => {
                                    if let Some(next_addr) = self
                                        .router
                                        .handle_incoming_udp_packet(next_src, &bufs[count][..n])
                                    {
                                        meta[count] = RecvMeta {
                                            addr: next_addr,
                                            len: n,
                                            stride: n,
                                            ecn: None,
                                            dst_ip: None,
                                        };
                                        count += 1;
                                    }
                                }
                                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                // On Windows, unconnected UDP sockets may surface WSAECONNRESET
                                // from stray ICMP Port Unreachable packets; keep draining.
                                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                                Err(_) => break,
                            }
                        }
                        return Poll::Ready(Ok(count));
                    }
                    // Packet was internal STUN or hole-punch control; keep polling
                }
                Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => {
                    // Double-check relay queue to avoid lost wakeups between pop and waker registration
                    let mut q = self.router.inbound_relayed.lock();
                    while count < max_count {
                        let Some((src_virtual, payload)) = q.pop_front() else {
                            break;
                        };
                        let len = payload.len().min(bufs[count].len());
                        bufs[count][..len].copy_from_slice(&payload[..len]);
                        meta[count] = RecvMeta {
                            addr: src_virtual,
                            len,
                            stride: len,
                            ecn: None,
                            dst_ip: None,
                        };
                        count += 1;
                    }
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    return Poll::Pending;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.router.local_addr)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}
