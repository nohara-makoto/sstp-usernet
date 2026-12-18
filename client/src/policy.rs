//! Explicit egress authorization for C1.4 proxy fronts.
//!
//! The operator lists IPv4 CIDRs that may be reached. An empty list denies
//! every destination (fail closed). Domain targets are resolved and the
//! resolved IPv4 address must be covered by a listed CIDR; the first allowed
//! address is used. The list never consults OS routing/firewall state.

#![forbid(unsafe_code)]

use std::net::Ipv4Addr;

#[derive(Debug, Clone, Default)]
pub struct AllowList {
    nets: Vec<(Ipv4Addr, u8)>,
}

impl AllowList {
    pub fn parse(entries: &[String]) -> Result<Self, String> {
        let mut nets = Vec::new();
        for entry in entries {
            let (net, prefix) = parse_cidr(entry)
                .ok_or_else(|| format!("invalid IPv4 CIDR in allow list: {entry}"))?;
            nets.push((net, prefix));
        }
        Ok(Self { nets })
    }

    pub fn is_empty(&self) -> bool {
        self.nets.is_empty()
    }

    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        self.nets
            .iter()
            .any(|(net, prefix)| ip_in_net(ip, *net, *prefix))
    }
}

pub fn parse_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (addr, prefix) = s.split_once('/')?;
    let ip = addr.parse::<Ipv4Addr>().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    if prefix > 32 {
        return None;
    }
    Some((ip, prefix))
}

pub fn ip_in_net(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let ip = u32::from(ip);
    let net = u32::from(net);
    if prefix == 0 {
        return true;
    }
    let mask = if prefix == 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix)
    };
    (ip & mask) == (net & mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_exact_and_cidr() {
        let list = AllowList::parse(&["10.100.0.1/32".into(), "192.0.2.0/24".into()]).unwrap();
        assert!(list.allows("10.100.0.1".parse().unwrap()));
        assert!(list.allows("192.0.2.77".parse().unwrap()));
        assert!(!list.allows("192.0.3.1".parse().unwrap()));
        assert!(!list.allows("8.8.8.8".parse().unwrap()));

        let all = AllowList::parse(&["0.0.0.0/0".into()]).unwrap();
        assert!(all.allows("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn empty_denies_all() {
        let list = AllowList::parse(&[]).unwrap();
        assert!(list.is_empty());
        assert!(!list.allows("10.100.0.1".parse().unwrap()));
    }

    #[test]
    fn rejects_invalid_entries() {
        assert!(AllowList::parse(&["10.0.0.0/33".into()]).is_err());
        assert!(AllowList::parse(&["not-a-cidr".into()]).is_err());
        assert!(AllowList::parse(&["10.0.0.1".into()]).is_err());
    }
}
