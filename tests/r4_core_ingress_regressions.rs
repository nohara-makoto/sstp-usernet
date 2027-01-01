// review 8264061416: ingress must reject invalid sources, stale port
// handles, and only the documented 802.1 last-nibble reserved range.
// On the pre-fix blob (2dc10d0) the first two tests fail; the third is
// already rejected through the Core handle generation in the enqueue path.
//
// R4 simplification (review 8269499945): Core is the only L2 switch; there
// is no separate Veb body/port table/forward. These tests drive Core
// directly with per-port policy stored in Core's PortState.
use std::sync::Arc;

use sstp_usernet::l2_core::{
    Core, CoreError, Mac, Policy, PortHandle, PortId, SegmentId, VirtualClock,
};
use sstp_usernet::veb_policy::{DropCounter, PortConfig, Rule};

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
        max_rules_per_port: 8,
        max_source_macs_per_port: 16,
        max_protected_domains_per_port: 8,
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
fn core_multi_segment_known_unicast_is_isolated() {
    // Review 8272870575: the previous frame used mac8/mac7 as unknown
    // destinations, so it checked flood + MAC move, not known unicast.
    // Learn mac9 on one port per segment, then verify known unicast reaches
    // only the owner in the same segment, never another segment, and never
    // floods to a same-segment idle port.
    let mut core = core();
    core.add_segment(SegmentId(65537)).unwrap();
    let h1 = port(&mut core, 1, PortConfig::default()); // seg1
    let h2 = port(&mut core, 2, PortConfig::default()); // seg1
    let h5 = port(&mut core, 5, PortConfig::default()); // seg1 idle (no flood)
    let h3 = port_in(&mut core, 3, SegmentId(65537), PortConfig::default());
    let h4 = port_in(&mut core, 4, SegmentId(65537), PortConfig::default());

    // Learn mac9 in both segments with a broadcast from the intended owner.
    core.ingress(h1, &frame(mac(9).0, [0xff; 6])).unwrap();
    core.ingress(h3, &frame(mac(9).0, [0xff; 6])).unwrap();
    assert_eq!(core.lookup_port(SegmentId(1), mac(9)), Some(PortId(1)));
    assert_eq!(core.lookup_port(SegmentId(65537), mac(9)), Some(PortId(3)));
    // Drain the learning floods so delivery assertions are unambiguous.
    for h in [h1, h2, h3, h4, h5] {
        while core.dequeue(h).unwrap().is_some() {}
    }

    // Known unicast in seg1: h2 -> mac9 reaches h1 only, not h5 (no flood)
    // and not the segB owners h3/h4.
    let r = core.ingress(h2, &frame(mac(8).0, mac(9).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h1).unwrap().is_some());
    assert!(core.dequeue(h5).unwrap().is_none());
    assert!(core.dequeue(h3).unwrap().is_none());
    assert!(core.dequeue(h4).unwrap().is_none());

    // Known unicast in segB: h4 -> mac9 reaches h3 only, not seg1.
    let r = core.ingress(h4, &frame(mac(7).0, mac(9).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h3).unwrap().is_some());
    assert!(core.dequeue(h1).unwrap().is_none());
    assert!(core.dequeue(h2).unwrap().is_none());
    assert!(core.dequeue(h5).unwrap().is_none());

    // MAC move: mac9 moves from h1 to h5; the next known unicast follows it.
    core.ingress(h5, &frame(mac(9).0, [0xff; 6])).unwrap();
    for h in [h1, h2, h3, h4, h5] {
        while core.dequeue(h).unwrap().is_some() {}
    }
    let r = core.ingress(h2, &frame(mac(8).0, mac(9).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h5).unwrap().is_some());
    assert!(core.dequeue(h1).unwrap().is_none());

    // Stale handle after detach/reuse: old handle rejected; the new port 1
    // does not inherit mac9 and does not receive it.
    core.remove_port(h1).unwrap();
    let h1b = port(&mut core, 1, PortConfig::default());
    assert!(core.ingress(h1, &frame(mac(9).0, mac(6).0)).is_err());
    let r = core.ingress(h2, &frame(mac(8).0, mac(9).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h5).unwrap().is_some());
    assert!(core.dequeue(h1b).unwrap().is_none());

    // New generation on h1b learns and forwards its own MAC (mac10).
    core.ingress(h1b, &frame(mac(10).0, [0xff; 6])).unwrap();
    for h in [h2, h5] {
        while core.dequeue(h).unwrap().is_some() {}
    }
    let r = core.ingress(h2, &frame(mac(8).0, mac(10).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h1b).unwrap().is_some());
}

#[test]
fn core_known_unicast_policy_deny_does_not_flood() {
    let mut core = core();
    let h1 = port(&mut core, 1, PortConfig::default());
    let h2 = port(&mut core, 2, PortConfig::default());
    let h3 = port(&mut core, 3, PortConfig::default());

    // Learn mac2 on h2.
    core.ingress(h2, &frame(mac(2).0, [0xff; 6])).unwrap();
    for h in [h1, h2, h3] {
        while core.dequeue(h).unwrap().is_some() {}
    }

    // Deny the known destination on its owner port. Known unicast must not
    // fall back to flooding the segment to h3.
    core.set_rule_out(h2, Rule::block_dst(mac(2))).unwrap();
    let r = core.ingress(h1, &frame(mac(1).0, mac(2).0)).unwrap();
    assert_eq!(r.forward.accepted_copies, 0);
    assert_eq!(r.dropped, Some(DropCounter::RuleOut));
    assert!(r.forward.no_egress);
    assert!(core.dequeue(h2).unwrap().is_none());
    assert!(core.dequeue(h3).unwrap().is_none());
}

#[test]
fn core_finite_policy_limits_and_stale_setter() {
    let mut p = policy();
    p.max_rules_per_port = 1;
    p.max_source_macs_per_port = 1;
    p.max_protected_domains_per_port = 1;
    let mut core = Core::new(p, Arc::new(VirtualClock::new())).unwrap();
    core.add_segment(SegmentId(1)).unwrap();

    // add_port_config enforces the finite limits.
    let cfg = PortConfig {
        rules_in: vec![Rule::default(), Rule::default()],
        ..PortConfig::default()
    };
    assert_eq!(
        core.add_port_config(PortId(1), SegmentId(1), cfg)
            .unwrap_err(),
        CoreError::PolicyFull
    );

    let cfg = PortConfig {
        source_allow: Some([mac(1), mac(2)].into_iter().collect()),
        ..PortConfig::default()
    };
    assert_eq!(
        core.add_port_config(PortId(1), SegmentId(1), cfg)
            .unwrap_err(),
        CoreError::PolicyFull
    );

    let cfg = PortConfig {
        protected: [1, 2].into_iter().collect(),
        ..PortConfig::default()
    };
    assert_eq!(
        core.add_port_config(PortId(1), SegmentId(1), cfg)
            .unwrap_err(),
        CoreError::PolicyFull
    );

    // Updates enforce the same limits; a stale handle is rejected.
    let h1 = port(&mut core, 1, PortConfig::default());
    assert!(core.set_rule_in(h1, Rule::default()).is_ok());
    assert_eq!(
        core.set_rule_in(h1, Rule::default()).unwrap_err(),
        CoreError::PolicyFull
    );
    assert!(core.set_rule_out(h1, Rule::default()).is_ok());
    assert_eq!(
        core.set_rule_out(h1, Rule::default()).unwrap_err(),
        CoreError::PolicyFull
    );
    assert_eq!(
        core.set_source_allow(h1, Some([mac(1), mac(2)].into_iter().collect()))
            .unwrap_err(),
        CoreError::PolicyFull
    );

    core.remove_port(h1).unwrap();
    let h1b = port(&mut core, 1, PortConfig::default());
    assert_eq!(
        core.set_locked(h1, true).unwrap_err(),
        CoreError::StaleHandle
    );
    assert!(core.set_locked(h1b, true).is_ok());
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

// R5 B (review 8275636718): the ingress policy checks must be independent.
// A LOCKED port whose source is pinned/learned on the ingress port still has
// to be evaluated by the remaining ingress policies; the old else-if chain
// returned Locked (or skipped them) and masked these.
#[test]
fn core_locked_pinned_still_evaluates_ingress_rules() {
    let mut core = core();
    let h1 = port(&mut core, 1, PortConfig::default());
    let h3 = port(&mut core, 3, PortConfig::default());
    core.add_static(h1, mac(1)).unwrap();
    core.set_locked(h1, true).unwrap();
    core.set_source_allow(h1, Some([mac(1)].into_iter().collect()))
        .unwrap();
    core.set_rule_in(h1, Rule::block_src(mac(1))).unwrap();

    let r = core.ingress(h1, &frame(mac(1).0, mac(3).0)).unwrap();
    assert_eq!(r.dropped, Some(DropCounter::RuleIn));
    assert_eq!(r.forward.accepted_copies, 0);
    assert!(core.dequeue(h3).unwrap().is_none());

    let c = core.counters(PortId(1)).unwrap();
    assert_eq!(c.locked, 0, "LOCKED must not be the reported reason");
    assert_eq!(c.rule_in, 1);
    assert_eq!(c.source_denied, 0);
}

#[test]
fn core_locked_pinned_still_evaluates_source_allow() {
    let mut core = core();
    let h1 = port(&mut core, 1, PortConfig::default());
    let h3 = port(&mut core, 3, PortConfig::default());
    core.add_static(h1, mac(1)).unwrap();
    core.set_locked(h1, true).unwrap();
    core.set_source_allow(h1, Some([mac(2)].into_iter().collect()))
        .unwrap();

    let r = core.ingress(h1, &frame(mac(1).0, mac(3).0)).unwrap();
    assert_eq!(r.dropped, Some(DropCounter::SourceDenied));
    assert_eq!(r.forward.accepted_copies, 0);
    assert!(core.dequeue(h3).unwrap().is_none());

    let c = core.counters(PortId(1)).unwrap();
    assert_eq!(c.locked, 0, "LOCKED must not be the reported reason");
    assert_eq!(c.source_denied, 1);
    assert_eq!(c.rule_in, 0);
}

#[test]
fn core_locked_pinned_allowed_unicast_forwards() {
    let mut core = core();
    let h1 = port(&mut core, 1, PortConfig::default());
    let h3 = port(&mut core, 3, PortConfig::default());
    core.add_static(h1, mac(1)).unwrap();
    core.set_locked(h1, true).unwrap();
    core.set_source_allow(h1, Some([mac(1)].into_iter().collect()))
        .unwrap();

    let r = core.ingress(h1, &frame(mac(1).0, mac(3).0)).unwrap();
    assert_eq!(r.dropped, None);
    assert_eq!(r.forward.accepted_copies, 1);
    assert!(core.dequeue(h3).unwrap().is_some());
    assert_eq!(core.counters(PortId(1)).unwrap().locked, 0);
}
