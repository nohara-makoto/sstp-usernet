// review 8264061416: ingress must reject invalid sources, stale port
// handles, and only the documented 802.1 last-nibble reserved range.
// On the pre-fix blob (2dc10d0) the first two tests fail; the third is
// already rejected through the Core handle generation in the enqueue path.
//
// R4 simplification (review 8269499945): Core is the only L2 switch; there
// is no separate Veb body/port table/forward. These tests drive Core
// directly with per-port policy stored in Core's PortState.
use std::sync::Arc;

use sstp_usernet::l2_core::{Core, Mac, Policy, PortHandle, PortId, SegmentId, VirtualClock};
use sstp_usernet::veb_policy::{DropCounter, PortConfig};

fn mac(n: u8) -> Mac {
    Mac([0x02, 0, 0, 0, 0, n])
}

fn frame(src: [u8; 6], dst: [u8; 6]) -> Vec<u8> {
    let mut f = Vec::with_capacity(14);
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&0x0800u16.to_be_bytes());
    f
}

fn policy() -> Policy {
    Policy {
        max_segments: 4,
        max_ports: 8,
        max_ports_per_segment: None,
        max_fdb: 256,
        max_macs_per_port: None,
        max_fdb_per_segment: None,
        dynamic_timeout: 60,
        max_frame_len: 1514,
        per_port_max_frames: 64,
        per_port_max_bytes: 65536,
        global_max_frames: 256,
        global_max_bytes: 1 << 20,
    }
}

fn core() -> Core {
    let clock = Arc::new(VirtualClock::new());
    let mut core = Core::new(policy(), clock).unwrap();
    core.add_segment(SegmentId(1)).unwrap();
    core
}

fn port(core: &mut Core, n: u32, cfg: PortConfig) -> PortHandle {
    core.add_port_config(PortId(n), SegmentId(1), cfg).unwrap()
}

fn port_in(core: &mut Core, n: u32, segment: SegmentId, cfg: PortConfig) -> PortHandle {
    core.add_port_config(PortId(n), segment, cfg).unwrap()
}

#[test]
fn core_multi_segment_same_mac_is_isolated() {
    // Review 8269499945: one Core must hold multiple segments with the same
    // MAC and keep policy/forwarding per segment. There is no second port
    // table or fixed segment to drift apart.
    let mut core = core();
    core.add_segment(SegmentId(65537)).unwrap();
    let h1 = port(&mut core, 1, PortConfig::default()); // seg 1
    let h2 = port(&mut core, 2, PortConfig::default()); // seg 1
    let h3 = port_in(&mut core, 3, SegmentId(65537), PortConfig::default());
    let h4 = port_in(&mut core, 4, SegmentId(65537), PortConfig::default());

    // Same MAC learned in both segments.
    core.ingress_learn(h1, &frame(mac(9).0, [0xff; 6])).unwrap();
    core.ingress_learn(h3, &frame(mac(9).0, [0xff; 6])).unwrap();
    assert_eq!(core.lookup_port(SegmentId(1), mac(9)), Some(PortId(1)));
    assert_eq!(core.lookup_port(SegmentId(65537), mac(9)), Some(PortId(3)));

    // Drain the learning floods so the delivery assertions are unambiguous.
    for h in [h1, h2, h3, h4] {
        while core.dequeue(h).unwrap().is_some() {}
    }

    // Seg 1 delivery must not cross into seg 65537.
    let r = core.ingress(h2, &frame(mac(9).0, mac(8).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h1).unwrap().is_some());
    assert!(core.dequeue(h3).unwrap().is_none());
    assert!(core.dequeue(h4).unwrap().is_none());

    // Seg 65537 delivery must not cross into seg 1.
    let r = core.ingress(h4, &frame(mac(9).0, mac(7).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h3).unwrap().is_some());
    assert!(core.dequeue(h1).unwrap().is_none());
    assert!(core.dequeue(h2).unwrap().is_none());

    // Stale handle: detach/reuse port 1 in seg 1; the old handle must be
    // rejected and the new generation still works in its own segment.
    core.remove_port(h1).unwrap();
    let h1b = port(&mut core, 1, PortConfig::default());
    assert!(core.ingress(h1, &frame(mac(9).0, mac(6).0)).is_err());
    let r = core.ingress(h1b, &frame(mac(9).0, mac(6).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h2).unwrap().is_some());
}

#[test]
fn core_invalid_source_does_not_forward() {
    let mut core = core();
    let h1 = port(&mut core, 1, PortConfig::default());
    let h2 = port(&mut core, 2, PortConfig::default());

    // Learn mac(2) on h2.
    core.ingress(h2, &frame(mac(2).0, mac(3).0)).unwrap();

    // Zero source to a known destination must not deliver.
    let report = core
        .ingress_report(h1, &frame([0x00, 0, 0, 0, 0, 0], mac(2).0))
        .unwrap();
    assert_eq!(report.forward.accepted_copies, 0);
    assert!(report.forward.no_egress);
}

#[test]
fn core_stale_handle_ingress_rejected() {
    let mut core = core();
    let cfg = PortConfig {
        pvid: 1,
        learning: false,
        ..PortConfig::default()
    };
    let h1a = port(&mut core, 1, cfg.clone());
    let h2 = port(&mut core, 2, cfg.clone());
    core.remove_port(h1a).unwrap();
    let h1b = port(&mut core, 1, cfg.clone());

    let r = core.ingress(h1a, &frame(mac(2).0, mac(1).0));
    assert!(r.is_err(), "old handle must be rejected");

    // Current handle still works.
    let ok = core.ingress(h1b, &frame(mac(2).0, mac(1).0)).unwrap();
    assert_eq!(ok.forward.accepted_copies, 1);
    assert!(core.dequeue(h2).unwrap().is_some());
    let _ = h2;
}

#[test]
fn core_reserved_last_octet_range() {
    let mut core = core();
    let cfg = PortConfig {
        pvid: 1,
        learning: false,
        ..PortConfig::default()
    };
    let h1 = port(&mut core, 1, cfg.clone());
    let h2 = port(&mut core, 2, cfg.clone());
    let h1mac = mac(1).0;

    // 01:80:c2:00:00:10 is outside the reserved range; it must flood.
    let ten = Mac([0x01, 0x80, 0xc2, 0x00, 0x00, 0x10]);

    // It must forward to h2. Old code treats every 01:80:c2:00:00:xx as
    // reserved and drops it. No learning is needed: this is a destination
    // policy check on an unknown unicast frame.
    let r = core.ingress(h1, &frame(h1mac, ten.0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert_eq!(r.dropped, None);
    assert!(core.dequeue(h2).unwrap().is_some());

    // :0f is still reserved.
    let zero_f = Mac([0x01, 0x80, 0xc2, 0x00, 0x00, 0x0f]);
    let r = core.ingress(h1, &frame(h1mac, zero_f.0)).unwrap();
    assert_eq!(r.dropped, Some(DropCounter::ReservedDst));
}
