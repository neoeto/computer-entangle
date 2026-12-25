//! Pure-Rust RFC 5389 STUN Binding Request builder and XOR-MAPPED-ADDRESS parser.
//!
//! Runs directly over our `MagicUdpSocket`'s underlying UDP socket so the discovered
//! `ServerReflexive` public `IP:Port` shares the exact same NAT mapping as QUIC.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use rand::RngCore;

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Build a 20-byte RFC 5389 STUN Binding Request with a random 96-bit transaction ID.
pub fn build_binding_request() -> ([u8; 12], [u8; 20]) {
    let mut txn_id = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut txn_id);
    let mut buf = [0u8; 20];
    buf[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    buf[2..4].copy_from_slice(&0u16.to_be_bytes()); // message length = 0
    buf[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    buf[8..20].copy_from_slice(&txn_id);
    (txn_id, buf)
}

/// Inspect a raw UDP packet to check if it is a STUN Binding Success Response.
/// Returns `Some((txn_id, mapped_socket_addr))` when valid.
pub fn parse_binding_response(pkt: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);

    if msg_type != STUN_BINDING_SUCCESS_RESPONSE || cookie != STUN_MAGIC_COOKIE {
        return None;
    }
    if 20 + msg_len > pkt.len() {
        return None;
    }

    let mut txn_id = [0u8; 12];
    txn_id.copy_from_slice(&pkt[8..20]);

    let mut pos = 20;
    let end = 20 + msg_len;
    let mut fallback_mapped: Option<SocketAddr> = None;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &pkt[pos..pos + attr_len];

        match attr_type {
            ATTR_XOR_MAPPED_ADDRESS => {
                if let Some(addr) = parse_xor_mapped_address(val, &txn_id) {
                    return Some((txn_id, addr));
                }
            }
            ATTR_MAPPED_ADDRESS => {
                if let Some(addr) = parse_mapped_address(val) {
                    fallback_mapped = Some(addr);
                }
            }
            _ => {}
        }

        // STUN attributes are padded to 4-byte boundaries
        let padded = (attr_len + 3) & !3;
        pos += padded;
    }

    fallback_mapped.map(|a| (txn_id, a))
}

fn parse_xor_mapped_address(val: &[u8], txn_id: &[u8; 12]) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let xport = u16::from_be_bytes([val[2], val[3]]);
    let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);

    match family {
        0x01 if val.len() >= 8 => {
            let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
            let ip = Ipv4Addr::new(
                val[4] ^ cookie_bytes[0],
                val[5] ^ cookie_bytes[1],
                val[6] ^ cookie_bytes[2],
                val[7] ^ cookie_bytes[3],
            );
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if val.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(txn_id);
            let mut ip_bytes = [0u8; 16];
            for i in 0..16 {
                ip_bytes[i] = val[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), port))
        }
        _ => None,
    }
}

fn parse_mapped_address(val: &[u8]) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let port = u16::from_be_bytes([val[2], val[3]]);
    match family {
        0x01 if val.len() >= 8 => {
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if val.len() >= 20 => {
            let ip_bytes: [u8; 16] = val[4..20].try_into().ok()?;
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), port))
        }
        _ => None,
    }
}

/// Parse a STUN URI such as `stun:stun.cloudflare.com:3478` into `(host, port)`.
pub fn parse_stun_uri(uri: &str) -> Option<(String, u16)> {
    let stripped = uri
        .trim()
        .strip_prefix("stun:")
        .or_else(|| uri.trim().strip_prefix("stuns:"))
        .unwrap_or(uri.trim());
    if let Some((host, port_str)) = stripped.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Some((host.to_string(), port));
    }
    if !stripped.is_empty() {
        return Some((stripped.to_string(), 3478));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc5389_xor_mapped_ipv4_response() {
        let (txn_id, req) = build_binding_request();
        assert_eq!(req.len(), 20);

        let expected = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)), 54321);
        let xport = expected.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        let cookie = STUN_MAGIC_COOKIE.to_be_bytes();
        let ip = [203u8, 0, 113, 42];

        let mut resp = Vec::new();
        resp.extend_from_slice(&STUN_BINDING_SUCCESS_RESPONSE.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes()); // 4-byte attr hdr + 8-byte val
        resp.extend_from_slice(&cookie);
        resp.extend_from_slice(&txn_id);
        // XOR-MAPPED-ADDRESS
        resp.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.push(0);
        resp.push(0x01); // IPv4
        resp.extend_from_slice(&xport.to_be_bytes());
        for i in 0..4 {
            resp.push(ip[i] ^ cookie[i]);
        }

        let (parsed_txn, parsed_addr) = parse_binding_response(&resp).unwrap();
        assert_eq!(parsed_txn, txn_id);
        assert_eq!(parsed_addr, expected);
    }
}
