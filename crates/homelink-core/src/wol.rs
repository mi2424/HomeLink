//! Wake-on-LAN: switching on a PC that is off by sending its network card a
//! special packet. The PC must be set up to listen for it (BIOS and network
//! card settings), and it has to be on a cable, not Wi-Fi.

use std::net::{Ipv4Addr, SocketAddr};

use tokio::net::UdpSocket;

use crate::discovery;

pub type Mac = [u8; 6];

pub fn format_mac(mac: &Mac) -> String {
    mac.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-")
}

pub fn parse_mac(text: &str) -> Option<Mac> {
    let parts: Vec<&str> = text.split(['-', ':']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (slot, part) in mac.iter_mut().zip(parts) {
        *slot = u8::from_str_radix(part, 16).ok()?;
    }
    Some(mac)
}

/// Six bytes of 0xFF followed by the address sixteen times.
pub fn magic_packet(mac: &Mac) -> Vec<u8> {
    let mut packet = vec![0xFF; 6];
    for _ in 0..16 {
        packet.extend_from_slice(mac);
    }
    packet
}

/// Asks the network which hardware address answers for `ip`. Only works for a
/// PC on the same network that is switched on. Blocks for up to a few seconds.
pub fn lookup_mac(ip: Ipv4Addr) -> Option<Mac> {
    use windows_sys::Win32::NetworkManagement::IpHelper::SendARP;
    let mut mac = [0u8; 8];
    let mut len = mac.len() as u32;
    // SAFETY: the buffer and its length are passed together; SendARP writes at most `len` bytes.
    let result = unsafe {
        SendARP(u32::from_ne_bytes(ip.octets()), 0, mac.as_mut_ptr() as *mut _, &mut len)
    };
    if result != 0 || len != 6 || mac[..6] == [0; 6] {
        return None;
    }
    Some([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]])
}

/// Broadcasts the wake packet on every network adapter, a few times, since a
/// single lost packet would otherwise mean the PC stays off.
pub async fn wake(mac: &Mac) -> std::io::Result<()> {
    let socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await?;
    socket.set_broadcast(true)?;
    let packet = magic_packet(mac);
    let mut sent = false;
    for _ in 0..3 {
        // 9 and 7 are the two ports network cards conventionally listen on.
        for port in [9, 7] {
            for target in discovery::broadcast_targets(port) {
                sent |= socket.send_to(&packet, target).await.is_ok();
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if sent { Ok(()) } else { Err(std::io::Error::other("no network adapter accepted the packet")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_packet_and_reads_addresses() {
        let mac = parse_mac("a4-bb-6d-01-02-ff").unwrap();
        assert_eq!(mac, [0xA4, 0xBB, 0x6D, 0x01, 0x02, 0xFF]);
        assert_eq!(parse_mac("A4:BB:6D:01:02:FF"), Some(mac));
        assert_eq!(format_mac(&mac), "A4-BB-6D-01-02-FF");
        assert_eq!(parse_mac("A4-BB-6D-01-02"), None);
        assert_eq!(parse_mac("zz-BB-6D-01-02-FF"), None);

        let packet = magic_packet(&mac);
        assert_eq!(packet.len(), 102);
        assert!(packet[..6].iter().all(|b| *b == 0xFF));
        assert!(packet[6..].chunks(6).all(|chunk| chunk == mac));
    }
}
