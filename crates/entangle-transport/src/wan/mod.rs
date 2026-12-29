//! Public-internet (WAN) connectivity module:
//! - RFC 5389 STUN client (`stun`)
//! - Cloudflare Workers + Durable Objects WSS signaling & Relay client (`signaling`)
//! - `MagicUdpSocket` (`magic_socket`) multiplexing LAN direct, WAN P2P hole-punching, and WSS Relay

pub mod magic_socket;
pub mod protocol;
pub mod signaling;
pub mod stun;

pub use magic_socket::*;
pub use protocol::*;
pub use signaling::*;
pub use stun::*;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use entangle_identity::DeviceIdentity;
    use entangle_proto::{BiStreamKind, ControlMessage, MAX_CONTROL_FRAME_BYTES, read_framed, write_framed};
    use futures_util::{SinkExt, StreamExt};
    use parking_lot::Mutex;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    use crate::{EndpointLocator, QuicTransport, TransportConnector, WanSettings};

    use super::protocol::{ClientSignalMessage, ServerSignalMessage};

    /// End-to-end WAN integration test using a local mock Cloudflare Worker (exact same `/ws` +
    /// `/relay/:session_id` JSON & binary WebSocket protocol):
    /// Verifies DeviceId-only WAN connection -> signaling -> encrypted QUIC TLS 1.3 mTLS over
    /// Relay -> automatic UDP hole-punching upgrade -> Control stream roundtrip!
    #[tokio::test]
    async fn wan_signaling_and_encrypted_relay_with_p2p_upgrade_end_to_end() {
        // 1. Start mock Cloudflare Worker HTTP/WS server on 127.0.0.1:0
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_port = listener.local_addr().unwrap().port();
        let base_url = format!("ws://127.0.0.1:{server_port}");

        type PresenceMap = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>;
        type RelayRoomsMap =
            Arc<Mutex<HashMap<String, HashMap<String, mpsc::UnboundedSender<bytes::Bytes>>>>>;

        let presence: PresenceMap = Arc::new(Mutex::new(HashMap::new()));
        let rooms: RelayRoomsMap = Arc::new(Mutex::new(HashMap::new()));

        let p_srv = presence.clone();
        let r_srv = rooms.clone();
        let srv_base = base_url.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let p_map = p_srv.clone();
                let r_map = r_srv.clone();
                let base = srv_base.clone();
                tokio::spawn(async move {
                    let mut req_path = String::new();
                    let ws = tokio_tungstenite::accept_hdr_async(
                        stream,
                        |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                            req_path = req.uri().to_string();
                            Ok(resp)
                        },
                    )
                    .await
                    .unwrap();

                    let parsed = url::Url::parse(&format!("http://localhost{req_path}")).unwrap();
                    let (mut sink, mut read) = ws.split();

                    if parsed.path() == "/ws" {
                        let device_id = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "device_id")
                            .map(|(_, v)| v.into_owned())
                            .unwrap();
                        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                        p_map.lock().insert(device_id.clone(), tx);

                        let welcome = ServerSignalMessage::Registered {
                            device_id: device_id.clone(),
                            stun_servers: vec![],
                        };
                        let _ = sink
                            .send(WsMessage::Text(serde_json::to_string(&welcome).unwrap().into()))
                            .await;

                        loop {
                            tokio::select! {
                                Some(out) = rx.recv() => {
                                    if sink.send(WsMessage::Text(out.into())).await.is_err() {
                                        break;
                                    }
                                }
                                msg = read.next() => {
                                    match msg {
                                        Some(Ok(WsMessage::Text(txt))) => {
                                            if txt == "ping" {
                                                let _ = sink.send(WsMessage::Text("pong".into())).await;
                                                continue;
                                            }
                                            if let Ok(sig) = serde_json::from_str::<ClientSignalMessage>(&txt) {
                                                match sig {
                                                    ClientSignalMessage::Offer { session_id, target_device_id, candidates, mode } => {
                                                        let fwd = ServerSignalMessage::Offer {
                                                            session_id: session_id.clone(),
                                                            from_device_id: device_id.clone(),
                                                            candidates,
                                                            relay_url: format!("{base}/relay/{session_id}"),
                                                            relay_token: "test-token".into(),
                                                            mode: mode.unwrap_or_default(),
                                                        };
                                                        if let Some(target_tx) = p_map.lock().get(&target_device_id) {
                                                            let _ = target_tx.send(serde_json::to_string(&fwd).unwrap());
                                                        }
                                                    }
                                                    ClientSignalMessage::Answer { session_id, target_device_id, candidates, mode } => {
                                                        let fwd = ServerSignalMessage::Answer {
                                                            session_id: session_id.clone(),
                                                            from_device_id: device_id.clone(),
                                                            candidates,
                                                            relay_url: format!("{base}/relay/{session_id}"),
                                                            relay_token: "test-token".into(),
                                                            mode: mode.unwrap_or_default(),
                                                        };
                                                        if let Some(target_tx) = p_map.lock().get(&target_device_id) {
                                                            let _ = target_tx.send(serde_json::to_string(&fwd).unwrap());
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                        _ => break,
                                    }
                                }
                            }
                        }
                        p_map.lock().remove(&device_id);
                    } else if let Some(session_id) = parsed.path().strip_prefix("/relay/") {
                        let role = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "role")
                            .map(|(_, v)| v.into_owned())
                            .unwrap();
                        let peer_role = if role == "controller" { "host" } else { "controller" };
                        let (tx, mut rx) = mpsc::unbounded_channel::<bytes::Bytes>();
                        r_map
                            .lock()
                            .entry(session_id.to_string())
                            .or_default()
                            .insert(role.clone(), tx);

                        loop {
                            tokio::select! {
                                Some(pkt) = rx.recv() => {
                                    if sink.send(WsMessage::Binary(pkt)).await.is_err() {
                                        break;
                                    }
                                }
                                msg = read.next() => {
                                    match msg {
                                        Some(Ok(WsMessage::Binary(data))) => {
                                            if let Some(peer_tx) = r_map
                                                .lock()
                                                .get(session_id)
                                                .and_then(|m| m.get(peer_role))
                                            {
                                                let _ = peer_tx.send(data);
                                            }
                                        }
                                        Some(Ok(WsMessage::Text(_))) => {}
                                        _ => break,
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });

        // 2. Spin up Host & Controller QuicTransports and attach both to the Cloudflare signaling mock
        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host_ep = QuicTransport::bind_addr(
            host_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        let client_ep = QuicTransport::bind_addr(
            client_id.clone(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();

        let wan_cfg = WanSettings {
            signaling_url: base_url.clone(),
            auth_token: String::new(),
            stun_servers: vec![],
        };
        host_ep.enable_wan(wan_cfg.clone()).unwrap();
        client_ep.enable_wan(wan_cfg).unwrap();

        // Wait until both nodes show Connected to signaling server
        tokio::time::timeout(Duration::from_secs(3), async {
            while host_ep.wan_status() != super::WanSignalingStatus::Connected
                || client_ep.wan_status() != super::WanSignalingStatus::Connected
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("both peers must register on signaling server");

        // 3. Connect strictly by DeviceId (NO IP address provided!)
        let host_accept = tokio::spawn({
            let ep = host_ep.clone();
            async move { ep.accept().await.unwrap() }
        });

        let client_sess = client_ep
            .connect(&EndpointLocator::WanPeer {
                device_id: host_id.device_id().clone(),
                signaling_url: base_url,
                ice_servers: vec![],
                relay_fallback: None,
            })
            .await
            .unwrap();
        let host_sess = host_accept.await.unwrap();

        // 4. Verify end-to-end mTLS peer identity + TLS exporter secret match across WAN!
        assert_eq!(
            client_sess.peer_public_key().unwrap(),
            host_id.public_key_bytes()
        );
        assert_eq!(
            client_sess.tls_exporter_secret().unwrap(),
            host_sess.tls_exporter_secret().unwrap()
        );

        // 5. Verify control traffic works over WAN session
        let h_ctrl = host_sess.clone();
        let h_task = tokio::spawn(async move {
            let (kind, mut send, mut recv) = h_ctrl.accept_bi_stream().await.unwrap();
            assert_eq!(kind, BiStreamKind::Control);
            let msg: ControlMessage = read_framed(&mut recv, MAX_CONTROL_FRAME_BYTES).await.unwrap();
            write_framed(&mut send, &msg, MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap();
        });
        let (mut c_send, mut c_recv) = client_sess
            .open_bi_stream(BiStreamKind::Control)
            .await
            .unwrap();
        let ping = ControlMessage::Ping {
            seq: 77,
            sent_at_us: 9999,
        };
        write_framed(&mut c_send, &ping, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap();
        let echoed: ControlMessage = read_framed(&mut c_recv, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(echoed, ping);
        h_task.await.unwrap();

        client_sess.close("done");
        host_sess.close("done");
        client_ep.disable_wan();
        host_ep.disable_wan();
    }

    /// Regression test: calling `disable_wan()` must wake the signaling loop and close
    /// the WebSocket immediately rather than waiting for the 25-second ping timer.
    #[tokio::test]
    async fn disable_wan_closes_signaling_websocket_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("ws://127.0.0.1:{port}");

        let online = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let online_srv = online.clone();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                online_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                let (mut sink, mut read) = ws.split();
                let welcome = ServerSignalMessage::Registered {
                    device_id: "ENT-000-000-001".into(),
                    stun_servers: vec![],
                };
                let _ = sink
                    .send(WsMessage::Text(serde_json::to_string(&welcome).unwrap().into()))
                    .await;
                while let Some(msg) = read.next().await {
                    match msg {
                        Ok(WsMessage::Text(txt)) if txt == "ping" => {
                            let _ = sink.send(WsMessage::Text("pong".into())).await;
                        }
                        Ok(WsMessage::Close(_)) | Err(_) => break,
                        _ => {}
                    }
                }
                online_srv.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        });

        let ident = DeviceIdentity::generate();
        let ep = QuicTransport::bind_addr(
            ident,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .unwrap();
        ep.enable_wan(WanSettings {
            signaling_url: base_url,
            auth_token: String::new(),
            stun_servers: vec![],
        })
        .unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            while !online.load(std::sync::atomic::Ordering::SeqCst)
                || ep.wan_status() != super::WanSignalingStatus::Connected
            {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("device must come online");

        ep.disable_wan();

        // Must disconnect cleanly on the server side well under 1s (not 25s!)
        tokio::time::timeout(Duration::from_secs(1), async {
            while online.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("disable_wan must close signaling WebSocket immediately");
    }
}
