//! Development check: prints the network card address that answers for an IP.
//!     cargo run -p homelink-core --example mac_lookup -- 192.168.1.20

fn main() {
    let ip: std::net::Ipv4Addr = std::env::args().nth(1).expect("an IP address").parse().expect("a valid IPv4 address");
    match homelink_core::wol::lookup_mac(ip) {
        Some(mac) => println!("{ip} is {}", homelink_core::wol::format_mac(&mac)),
        None => println!("{ip} did not answer"),
    }
}
