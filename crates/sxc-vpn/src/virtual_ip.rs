use std::net::Ipv4Addr;

/// Deterministically derives a Radmin-style `26.x.y.z` virtual IPv4 address
/// from a peer's cryptographic EndpointId bytes using BLAKE3.
pub fn derive_virtual_ip(endpoint_id_bytes: &[u8]) -> Ipv4Addr {
    let hash = blake3::hash(endpoint_id_bytes);
    let b = hash.as_bytes();
    let x = b[0];
    let y = b[1];
    // Keep final host octet in 1..=254
    let z = (b[2] % 254) + 1;
    Ipv4Addr::new(26, x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_virtual_ip_is_deterministic_and_radmin_subnet() {
        let ip1 = derive_virtual_ip(b"peer-alpha-key");
        let ip1_again = derive_virtual_ip(b"peer-alpha-key");
        let ip2 = derive_virtual_ip(b"peer-beta-key");

        assert_eq!(ip1, ip1_again);
        assert_ne!(ip1, ip2);
        assert_eq!(ip1.octets()[0], 26);
        assert!((1..=254).contains(&ip1.octets()[3]));
        assert_eq!(ip2.octets()[0], 26);
        assert!((1..=254).contains(&ip2.octets()[3]));
    }
}
