//! Wake-on-LAN (WoL) Magic Packet builder, sender, and local primary MAC address discovery.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use crate::TransportError;

/// Parse a MAC address in `AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF`, or `AABBCCDDEEFF` form.
pub fn parse_mac_address(input: &str) -> Option<[u8; 6]> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let hex_only: String = trimmed
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.' | ' '))
        .collect();
    if hex_only.len() != 12 || !hex_only.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }

    let mut mac = [0u8; 6];
    for (i, slot) in mac.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    if mac == [0u8; 6] || mac == [0xFF; 6] {
        return None;
    }
    Some(mac)
}

/// Format a 6-byte MAC address as uppercase colon-separated hex (`AA:BB:CC:DD:EE:FF`).
pub fn format_mac_address(mac: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Build the standard 102-byte Wake-on-LAN Magic Packet:
/// `6 x 0xFF` synchronization stream followed by 16 repetitions of the target 6-byte MAC address.
pub fn build_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Send a Wake-on-LAN Magic Packet over UDP port 9 to `255.255.255.255` and every active local
/// IPv4 subnet directed broadcast address (or an explicit custom broadcast IP if provided).
pub fn send_wake_on_lan(
    mac_str: &str,
    custom_broadcast: Option<&str>,
) -> Result<usize, TransportError> {
    let mac = parse_mac_address(mac_str)
        .ok_or_else(|| TransportError::Discovery(format!("无效的 MAC 地址: {mac_str}")))?;
    let packet = build_magic_packet(mac);

    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
    socket.set_broadcast(true)?;

    let mut targets: Vec<Ipv4Addr> = Vec::new();
    if let Some(custom) = custom_broadcast.map(str::trim).filter(|s| !s.is_empty()) {
        let ip: Ipv4Addr = custom.parse().map_err(|_| {
            TransportError::Discovery(format!("无效的广播地址: {custom}"))
        })?;
        targets.push(ip);
    } else {
        targets.push(Ipv4Addr::BROADCAST);
        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            for iface in ifaces {
                if iface.is_loopback() {
                    continue;
                }
                if let if_addrs::IfAddr::V4(v4) = iface.addr {
                    let ip_u32 = u32::from(v4.ip);
                    let mask_u32 = u32::from(v4.netmask);
                    let bcast = Ipv4Addr::from((ip_u32 & mask_u32) | !mask_u32);
                    if !targets.contains(&bcast) {
                        targets.push(bcast);
                    }
                }
            }
        }
    }

    let mut sent = 0usize;
    for target_ip in targets {
        // Send to both standard WoL ports (9 and 7) for maximum NIC/router compatibility.
        for port in [9u16, 7u16] {
            if socket
                .send_to(&packet, SocketAddr::new(IpAddr::V4(target_ip), port))
                .is_ok()
            {
                sent += 1;
            }
        }
    }

    if sent == 0 {
        return Err(TransportError::Discovery(
            "未能发送 Wake-on-LAN 唤醒数据包（请检查网络权限）".into(),
        ));
    }

    tracing::info!(
        mac = %format_mac_address(mac),
        packets = sent,
        "sent Wake-on-LAN magic packet"
    );
    Ok(sent)
}

/// Best-effort lookup of this machine's primary non-loopback LAN interface MAC address.
pub fn primary_local_mac_address() -> Option<String> {
    platform::primary_mac().map(format_mac_address)
}

#[cfg(target_os = "macos")]
mod platform {
    use std::collections::HashSet;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr;

    const AF_LINK: u8 = 18;

    #[repr(C)]
    struct SockAddr {
        sa_len: u8,
        sa_family: u8,
        sa_data: [c_char; 14],
    }

    #[repr(C)]
    struct SockAddrDl {
        sdl_len: u8,
        sdl_family: u8,
        sdl_index: u16,
        sdl_type: u8,
        sdl_nlen: u8,
        sdl_alen: u8,
        sdl_slen: u8,
        sdl_data: [u8; 46],
    }

    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *mut c_char,
        ifa_flags: u32,
        ifa_addr: *mut SockAddr,
        ifa_netmask: *mut SockAddr,
        ifa_dstaddr: *mut SockAddr,
        ifa_data: *mut c_void,
    }

    unsafe extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> c_int;
        fn freeifaddrs(ifa: *mut IfAddrs);
    }

    pub fn primary_mac() -> Option<[u8; 6]> {
        // Prefer interfaces that currently have a non-loopback IPv4 LAN address.
        let active_v4_ifaces: HashSet<String> = if_addrs::get_if_addrs()
            .ok()
            .into_iter()
            .flatten()
            .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
            .map(|i| i.name)
            .collect();

        let mut head: *mut IfAddrs = ptr::null_mut();
        if unsafe { getifaddrs(&mut head) } != 0 || head.is_null() {
            return None;
        }

        let mut preferred: Option<[u8; 6]> = None;
        let mut fallback: Option<[u8; 6]> = None;

        let mut cur = head;
        while !cur.is_null() {
            unsafe {
                let ifa = &*cur;
                if !ifa.ifa_addr.is_null()
                    && !ifa.ifa_name.is_null()
                    && (*ifa.ifa_addr).sa_family == AF_LINK
                {
                    let sdl = &*(ifa.ifa_addr as *const SockAddrDl);
                    if sdl.sdl_alen == 6 {
                        let start = sdl.sdl_nlen as usize;
                        if start + 6 <= sdl.sdl_data.len() {
                            let mut mac = [0u8; 6];
                            mac.copy_from_slice(&sdl.sdl_data[start..start + 6]);
                            if mac != [0u8; 6] && mac != [0xFF; 6] {
                                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                                if active_v4_ifaces.contains(name.as_ref()) {
                                    if name == "en0" {
                                        preferred = Some(mac);
                                        break;
                                    }
                                    preferred.get_or_insert(mac);
                                } else if name.starts_with("en") {
                                    fallback.get_or_insert(mac);
                                }
                            }
                        }
                    }
                }
                cur = ifa.ifa_next;
            }
        }

        unsafe {
            freeifaddrs(head);
        }
        preferred.or(fallback)
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ptr;

    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    const NO_ERROR: u32 = 0;
    const MIB_IF_TYPE_ETHERNET: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;

    #[repr(C)]
    struct IpAddrString {
        next: *mut IpAddrString,
        ip_address: [u8; 16],
        ip_mask: [u8; 16],
        context: u32,
    }

    #[repr(C)]
    struct IpAdapterInfo {
        next: *mut IpAdapterInfo,
        combo_index: u32,
        adapter_name: [u8; 260],
        description: [u8; 132],
        address_length: u32,
        address: [u8; 8],
        index: u32,
        adapter_type: u32,
        dhcp_enabled: u32,
        current_ip_address: *mut IpAddrString,
        ip_address_list: IpAddrString,
        gateway_list: IpAddrString,
        dhcp_server: IpAddrString,
        have_wins: i32,
        primary_wins_server: IpAddrString,
        secondary_wins_server: IpAddrString,
        lease_obtained: i64,
        lease_expires: i64,
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetAdaptersInfo(adapter_info: *mut IpAdapterInfo, size_pointer: *mut u32) -> u32;
    }

    pub fn primary_mac() -> Option<[u8; 6]> {
        let mut size: u32 = 0;
        let rc = unsafe { GetAdaptersInfo(ptr::null_mut(), &mut size) };
        if rc != ERROR_BUFFER_OVERFLOW || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let rc2 = unsafe { GetAdaptersInfo(buf.as_mut_ptr().cast::<IpAdapterInfo>(), &mut size) };
        if rc2 != NO_ERROR {
            return None;
        }

        let mut preferred: Option<[u8; 6]> = None;
        let mut fallback: Option<[u8; 6]> = None;
        let mut cur = buf.as_ptr().cast::<IpAdapterInfo>();

        while !cur.is_null() {
            unsafe {
                let info = &*cur;
                if info.address_length == 6
                    && (info.adapter_type == MIB_IF_TYPE_ETHERNET
                        || info.adapter_type == IF_TYPE_IEEE80211)
                {
                    let mut mac = [0u8; 6];
                    mac.copy_from_slice(&info.address[..6]);
                    if mac != [0u8; 6] && mac != [0xFF; 6] {
                        let ip_str = std::str::from_utf8(&info.ip_address_list.ip_address)
                            .unwrap_or("")
                            .trim_end_matches('\0');
                        if !ip_str.is_empty() && ip_str != "0.0.0.0" {
                            preferred.get_or_insert(mac);
                        } else {
                            fallback.get_or_insert(mac);
                        }
                    }
                }
                cur = info.next;
            }
        }
        preferred.or(fallback)
    }
}

/// Parse Linux `/sys/class/net` style directory to discover the primary physical NIC MAC address.
/// Filters loopback and common virtual interfaces (`docker*`, `veth*`, `br-*`, `virbr*`, `tailscale*`,
/// `wg*`, `tun*`, `tap*`), preferring interfaces whose `operstate` is `"up"`.
#[cfg(any(target_os = "linux", test))]
fn discover_linux_sysfs_mac(sysfs_net_root: &std::path::Path) -> Option<[u8; 6]> {
    let entries = std::fs::read_dir(sysfs_net_root).ok()?;
    let mut candidates: Vec<(bool, bool, String, [u8; 6])> = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_ignored_linux_iface(&name) {
            continue;
        }
        let dir = entry.path();
        let Ok(raw_mac) = std::fs::read_to_string(dir.join("address")) else {
            continue;
        };
        let Some(mac) = parse_mac_address(&raw_mac) else {
            continue;
        };
        let is_up = std::fs::read_to_string(dir.join("operstate"))
            .map(|s| s.trim().eq_ignore_ascii_case("up"))
            .unwrap_or(false);
        let is_physical = dir.join("device").exists();
        candidates.push((is_up, is_physical, name, mac));
    }

    // Rank: UP first, then physical device, then deterministic interface name order.
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    candidates.first().map(|c| c.3)
}

#[cfg(any(target_os = "linux", test))]
fn is_ignored_linux_iface(name: &str) -> bool {
    name == "lo"
        || name.starts_with("docker")
        || name.starts_with("veth")
        || name.starts_with("br-")
        || name.starts_with("virbr")
        || name.starts_with("tailscale")
        || name.starts_with("wg")
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("podman")
        || name.starts_with("cni")
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;

    pub fn primary_mac() -> Option<[u8; 6]> {
        super::discover_linux_sysfs_mac(Path::new("/sys/class/net"))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    pub fn primary_mac() -> Option<[u8; 6]> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_builds_standard_102_byte_magic_packet() {
        let mac = parse_mac_address("aa:bb-cc:11:22:33").expect("valid mac");
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
        assert_eq!(format_mac_address(mac), "AA:BB:CC:11:22:33");
        assert_eq!(parse_mac_address("AABBCC112233"), Some(mac));
        assert!(parse_mac_address("00:00:00:00:00:00").is_none());
        assert!(parse_mac_address("FF:FF:FF:FF:FF:FF").is_none());
        assert!(parse_mac_address("not-a-mac").is_none());

        let pkt = build_magic_packet(mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..6 + (i + 1) * 6], &mac);
        }
    }

    #[test]
    fn linux_sysfs_mac_discovery_prefers_up_physical_nic_over_virtual() {
        let tmp = std::env::temp_dir().join(format!(
            "entangle-wol-sysfs-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("lo")).unwrap();
        std::fs::write(tmp.join("lo/address"), "00:00:00:00:00:00\n").unwrap();
        std::fs::write(tmp.join("lo/operstate"), "unknown\n").unwrap();

        std::fs::create_dir_all(tmp.join("docker0")).unwrap();
        std::fs::write(tmp.join("docker0/address"), "02:42:ac:11:00:01\n").unwrap();
        std::fs::write(tmp.join("docker0/operstate"), "up\n").unwrap();

        std::fs::create_dir_all(tmp.join("enp3s0/device")).unwrap();
        std::fs::write(tmp.join("enp3s0/address"), "a4:bb:6d:12:34:56\n").unwrap();
        std::fs::write(tmp.join("enp3s0/operstate"), "down\n").unwrap();

        std::fs::create_dir_all(tmp.join("wlp4s0/device")).unwrap();
        std::fs::write(tmp.join("wlp4s0/address"), "b8:27:eb:aa:bb:cc\n").unwrap();
        std::fs::write(tmp.join("wlp4s0/operstate"), "up\n").unwrap();

        let mac = discover_linux_sysfs_mac(&tmp).expect("must pick up physical NIC");
        assert_eq!(mac, [0xB8, 0x27, 0xEB, 0xAA, 0xBB, 0xCC]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
