use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Only this machine's own programs listen there.
    Loopback,
    LocalNetwork,
    Internet,
}

pub fn place(address: IpAddr) -> Place {
    match plain(address) {
        address if address.is_loopback() || address.is_unspecified() => Place::Loopback,
        IpAddr::V4(address) if is_local_v4(address) => Place::LocalNetwork,
        IpAddr::V6(address) if is_local_v6(address) => Place::LocalNetwork,
        address if belongs_to_this_machine(address) => Place::LocalNetwork,
        _ => Place::Internet,
    }
}

/// The IPv4 address inside an IPv6 one that only wraps it.
pub fn plain(address: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = address else {
        return address;
    };

    let [a, b, c, d, e, f, g, h] = v6.segments();
    let wrapped = match (a, b, c, d, e, f) {
        (0x64, 0xff9b, 0, 0, 0, 0) => Some((g, h)),
        (0x2002, ..) => Some((b, c)),
        (0, 0, 0, 0, 0, 0) if g != 0 => Some((g, h)),
        _ => None,
    };
    match wrapped {
        Some((high, low)) => {
            let [a, b] = high.to_be_bytes();
            let [c, d] = low.to_be_bytes();
            IpAddr::V4(Ipv4Addr::new(a, b, c, d))
        }
        None => address.to_canonical(),
    }
}

fn is_local_v4(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    let shared = a == 100 && (64..128).contains(&b);
    let this_network = a == 0;
    let reserved = a >= 240;

    address.is_private()
        || address.is_link_local()
        || address.is_multicast()
        || shared
        || this_network
        || reserved
}

fn is_local_v6(address: Ipv6Addr) -> bool {
    let site_local = address.segments()[0] & 0xffc0 == 0xfec0;
    let local_translation = address.segments()[..3] == [0x64, 0xff9b, 1];

    address.is_unique_local()
        || address.is_unicast_link_local()
        || address.is_multicast()
        || site_local
        || local_translation
}

fn belongs_to_this_machine(address: IpAddr) -> bool {
    UdpSocket::bind((address, 0)).is_ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn addresses_are_placed_however_they_are_written() {
        let cases = [
            ("127.0.0.1", Place::Loopback),
            ("127.8.8.8", Place::Loopback),
            ("0.0.0.0", Place::Loopback),
            ("::1", Place::Loopback),
            ("::", Place::Loopback),
            ("::ffff:127.0.0.1", Place::Loopback),
            ("::127.0.0.1", Place::Loopback),
            ("64:ff9b::7f00:1", Place::Loopback),
            ("10.1.2.3", Place::LocalNetwork),
            ("172.16.0.1", Place::LocalNetwork),
            ("192.168.1.1", Place::LocalNetwork),
            ("169.254.169.254", Place::LocalNetwork),
            ("100.64.0.1", Place::LocalNetwork),
            ("224.0.0.1", Place::LocalNetwork),
            ("::ffff:192.168.1.1", Place::LocalNetwork),
            ("64:ff9b::c0a8:101", Place::LocalNetwork),
            ("2002:c0a8:101::1", Place::LocalNetwork),
            ("fd00::1", Place::LocalNetwork),
            ("fe80::1", Place::LocalNetwork),
            ("100.128.0.1", Place::Internet),
            ("192.0.2.1", Place::Internet),
            ("2001:db8::1", Place::Internet),
        ];

        for (text, expected) in cases {
            assert_eq!(place(text.parse().unwrap()), expected, "{text}");
        }
    }
}
