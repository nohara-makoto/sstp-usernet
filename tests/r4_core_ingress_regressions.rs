// review 8264061416: ingress must reject invalid sources, stale port
// handles, and only the documented 802.1 last-nibble reserved range.
// On the pre-fix blob (2dc10d0) the first two tests fail; the third is
// already rejected through the Core handle generation in the enqueue path.
use std::sync::Arc;

use sstp_usernet::l2_core::{Core, Mac, Policy, PortId, SegmentId, VirtualClock};
use sstp_usernet::veb_policy::{DropCounter, PortConfig, Veb};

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

#[test]
fn core_invalid_source_does_not_forward() {
    let clock = Arc::new(VirtualClock::new());
    let mut core = Core::new(policy(), clock).unwrap();
    core.add_segment(SegmentId(1)).unwrap();
    let h1 = core.add_port(PortId(1), SegmentId(1)).unwrap();
    let h2 = core.add_port(PortId(2), SegmentId(1)).unwrap();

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
fn veb_stale_handle_ingress_rejected() {
    let clock = Arc::new(VirtualClock::new());
    let mut veb = Veb::new(policy(), clock, SegmentId(1)).unwrap();
    let cfg = PortConfig {
        pvid: 1,
        learning: false,
        ..PortConfig::default()
    };
    let h1a = veb.add_port(PortId(1), cfg.clone()).unwrap();
    let h2 = veb.add_port(PortId(2), cfg.clone()).unwrap();
    veb.remove_port(h1a).unwrap();
    let h1b = veb.add_port(PortId(1), cfg.clone()).unwrap();

    let r = veb.ingress(h1a, &frame(mac(2).0, mac(1).0));
    assert!(r.is_err(), "old handle must be rejected");

    // Current handle still works.
    let ok = veb.ingress(h1b, &frame(mac(2).0, mac(1).0)).unwrap();
    assert_eq!(ok.forward.accepted_copies, 1);
    assert!(veb.dequeue(h2).unwrap().is_some());
    let _ = h2;
}

#[test]
fn veb_reserved_last_octet_range() {
    let clock = Arc::new(VirtualClock::new());
    let mut veb = Veb::new(policy(), clock, SegmentId(1)).unwrap();
    let cfg = PortConfig {
        pvid: 1,
        learning: false,
        ..PortConfig::default()
    };
    let h1 = veb.add_port(PortId(1), cfg.clone()).unwrap();
    let h2 = veb.add_port(PortId(2), cfg.clone()).unwrap();
    let h1mac = mac(1).0;

    // 01:80:c2:00:00:10 is outside the reserved range; it must flood.
    let ten = Mac([0x01, 0x80, 0xc2, 0x00, 0x00, 0x10]);

    // It must forward to h2. Old code treats every 01:80:c2:00:00:xx as
    // reserved and drops it. No learning is needed: this is a destination
    // policy check on an unknown unicast frame.
    let r = veb.ingress(h1, &frame(h1mac, ten.0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert_eq!(r.dropped, None);
    assert!(veb.dequeue(h2).unwrap().is_some());

    // :0f is still reserved.
    let zero_f = Mac([0x01, 0x80, 0xc2, 0x00, 0x00, 0x0f]);
    let r = veb.ingress(h1, &frame(h1mac, zero_f.0)).unwrap();
    assert_eq!(r.dropped, Some(DropCounter::ReservedDst));
}
