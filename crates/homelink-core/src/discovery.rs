//! LAN discovery: every device broadcasts a small beacon so others can list it
//! without anyone typing an IP address.

use std::net::{Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::proto::{Beacon, APP_TAG, PROTOCOL_VERSION};

/// Opens the shared discovery socket. Address reuse lets several instances run
/// on one PC (handy for testing) and all of them still hear broadcasts.
pub fn bind(port: u16) -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    socket
        .bind(&addr.into())
        .with_context(|| format!("cannot open discovery port {port}"))?;
    Ok(UdpSocket::from_std(socket.into())?)
}

/// One broadcast address per network adapter. Windows sends 255.255.255.255
/// out of a single adapter only, so each subnet is addressed explicitly too.
pub fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut targets = vec![SocketAddr::from((Ipv4Addr::BROADCAST, port))];
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = interface.addr {
                if v4.is_loopback() {
                    continue;
                }
                let broadcast = v4.broadcast.unwrap_or_else(|| {
                    Ipv4Addr::from(u32::from(v4.ip) | !u32::from(v4.netmask))
                });
                let target = SocketAddr::from((broadcast, port));
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
    }
    targets
}

pub async fn send_beacon(socket: &UdpSocket, beacon: &Beacon, port: u16) {
    let Ok(data) = serde_json::to_vec(beacon) else { return };
    for target in broadcast_targets(port) {
        // An adapter that is down just fails its own send; the others still go out.
        let _ = socket.send_to(&data, target).await;
    }
}

/// A HomeLink beacon of another protocol version: a PC that needs the same
/// program version before the two can work together.
pub fn parse_mismatched(data: &[u8]) -> Option<Beacon> {
    let beacon: Beacon = serde_json::from_slice(data).ok()?;
    (beacon.app == APP_TAG && beacon.v != PROTOCOL_VERSION).then_some(beacon)
}

/// Returns the beacon if the packet is a HomeLink beacon of this protocol version.
pub fn parse_beacon(data: &[u8]) -> Option<Beacon> {
    let beacon: Beacon = serde_json::from_slice(data).ok()?;
    (beacon.app == APP_TAG && beacon.v == PROTOCOL_VERSION).then_some(beacon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_foreign_packets() {
        assert!(parse_beacon(b"not json").is_none());
        assert!(parse_beacon(br#"{"app":"other","v":3,"id":"1","name":"x","port":1}"#).is_none());
        assert!(parse_beacon(br#"{"app":"homelink","v":99,"id":"1","name":"x","port":1}"#).is_none());
        let ok = parse_beacon(br#"{"app":"homelink","v":4,"id":"123","name":"pc","port":47801}"#);
        assert_eq!(ok.unwrap().port, 47801);
    }

    #[test]
    fn always_includes_limited_broadcast() {
        assert!(broadcast_targets(47800).contains(&SocketAddr::from((Ipv4Addr::BROADCAST, 47800))));
    }
}
