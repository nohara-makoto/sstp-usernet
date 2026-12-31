//! Faithful Rust port of the OpenBSD `if_etherbridge` FDB core.
//!
//! Source (fixed blobs, verified by git blob SHA-1):
//! - `sys/net/if_etherbridge.c` blob `8159e1acd50a476b1bd0c51a53d52b709eb78fa6`
//! - `sys/net/if_etherbridge.h` blob `6002e72bcce654cdb5584b05a96467d285a09980`
//!
//! Copyright (c) 2018, 2021 David Gwynne <dlg@openbsd.org>
//!
//! Permission to use, copy, modify, and distribute this software for any
//! purpose with or without fee is hereby granted, provided that the above
//! copyright notice and this permission notice appear in all copies.
//!
//! THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
//! WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
//! MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
//! ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//! WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
//! ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
//! OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//!
//! This module contains only the forwarding database: key search, dynamic
//! learning/move, static pins, capacity, deletion, port detach, flush and
//! aging. It has no connector, queue, port ACL or socket knowledge; callers
//! own port identity and lifetime.
//!
//! Deliberate environment replacements are documented in
//! `docs/V0_2_0_FDB_PORT.md`: kernel SMR/mbuf/pool/timeout become Rust
//! ownership/BTreeMap/injected time, and `add_addr` uses the project's
//! approved finite cap (max entries, duplicate checked before capacity) instead
//! of the C `num+1 >= max` off-by-one.

use std::collections::BTreeMap;

/// Number of hash buckets (OpenBSD `ETHERBRIDGE_TABLE_BITS`).
pub const TABLE_BITS: u32 = 8;
pub const TABLE_SIZE: usize = 1usize << TABLE_BITS;
const TABLE_MASK: usize = TABLE_SIZE - 1;

/// Neutral 24-bit VNI/Segment identifier (24-bit VNI mapped to a neutral ID).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct SegmentId(pub u32);

/// Ethernet destination/source hardware address.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Mac(pub [u8; 6]);

/// Opaque port identifier owned by the caller/core (not by this module).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct PortId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryType {
    Dynamic,
    Static,
}

/// An FDB entry. Values are copied for callers; the map owns the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub port: PortId,
    pub created: u64,
    pub age: u64,
    pub kind: EntryType,
}

/// Errors mirror the C errno semantics where it matters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FdbError {
    /// `ENOSPC`: no free FDB slot.
    Enospc,
    /// `EADDRINUSE`: the (segment, MAC) key already exists and is not an
    /// idempotent re-add of the same static entry.
    Eaddrinuse,
    /// `ESRCH`: no such entry (delete/flush-by-key).
    Esrch,
    /// `EADDRNOTAVAIL`: multicast/any address cannot be an entry key.
    Eaddrnotavail,
}

/// Result of a learning (`etherbridge_map`) call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MapOutcome {
    /// New dynamic entry inserted.
    Created,
    /// Existing dynamic entry moved to another port; count unchanged.
    Moved,
    /// Existing entry (dynamic or static) refreshed in place; count unchanged.
    Refreshed,
    /// Existing static entry not replaced by a learning packet.
    StaticKept,
    /// New key refused because the table is full; nothing changed.
    Full,
    /// Multicast/any address; ignored, nothing changed.
    Ignored,
}

/// Flush selection for `etherbridge_flush`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flush {
    /// `IFBF_FLUSHALL`: remove every entry.
    All,
    /// `IFBF_FLUSHDYN`: remove dynamic entries, keep static pins.
    Dynamic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub entries: u32,
    pub dynamic: u32,
    pub static_: u32,
    pub max: u32,
    pub max_age: u64,
}

fn is_multicast(mac: Mac) -> bool {
    mac.0[0] & 0x01 != 0
}

fn is_any(mac: Mac) -> bool {
    mac.0 == [0u8; 6]
}

fn fdb_key(segment: SegmentId, mac: Mac) -> u64 {
    let mut addr = [0u8; 8];
    addr[2..].copy_from_slice(&mac.0);
    ((segment.0 as u64) << 48) | u64::from_be_bytes(addr)
}

/// SplitMix64 mixing for bucket distribution. Only the bucket distribution is
/// replaced; lookup correctness does not depend on the hash (the key map is
/// authoritative).
fn mix64(key: u64) -> u64 {
    let mut z = key.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The forwarding database for one bridge/segment namespace.
///
/// Invariants:
/// - `entries.len() == num` and `num <= max` (except during no public mutation).
/// - Every key in `entries` appears exactly once across `buckets`.
/// - Static entries never move or are overwritten by `map`.
/// - A dynamic entry is removed by `age` when `now - age >= max_age`;
///   `resolve` reports it unknown only when `now - age > max_age` (the C
///   boundary difference is preserved and covered by a test).
pub struct Fdb {
    entries: BTreeMap<u64, Entry>,
    buckets: Vec<Vec<u64>>,
    num: u32,
    max: u32,
    max_age: u64,
}

impl Fdb {
    pub fn new(max: u32, max_age: u64) -> Self {
        Self {
            entries: BTreeMap::new(),
            buckets: vec![Vec::new(); TABLE_SIZE],
            num: 0,
            max,
            max_age,
        }
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    pub fn max_age(&self) -> u64 {
        self.max_age
    }

    pub fn len(&self) -> u32 {
        self.num
    }

    pub fn is_empty(&self) -> bool {
        self.num == 0
    }

    fn bucket_index(&self, key: u64) -> usize {
        (mix64(key) as usize) & TABLE_MASK
    }

    fn remove_from_bucket(&mut self, key: u64) {
        let idx = self.bucket_index(key);
        if let Some(pos) = self.buckets[idx].iter().position(|&k| k == key) {
            self.buckets[idx].remove(pos);
        }
    }

    fn push_to_bucket(&mut self, key: u64) {
        let idx = self.bucket_index(key);
        self.buckets[idx].push(key);
    }

    fn rebuild_buckets(&mut self) {
        for bucket in self.buckets.iter_mut() {
            bucket.clear();
        }
        let keys: Vec<u64> = self.entries.keys().copied().collect();
        for key in keys {
            self.push_to_bucket(key);
        }
    }

    #[cfg(test)]
    fn check_buckets(&self) {
        let mut seen = vec![false; TABLE_SIZE];
        for (idx, bucket) in self.buckets.iter().enumerate() {
            for &key in bucket {
                assert!(!seen[idx], "duplicate bucket key");
                seen[idx] = true;
                assert!(self.entries.contains_key(&key), "bucket key without entry");
            }
        }
        assert_eq!(self.entries.len(), self.num as usize, "num != entries");
    }

    /// Learn/refresh/move an address, mirroring `etherbridge_map`.
    ///
    /// `now` is a monotonic timestamp in the same unit as `max_age`.
    pub fn map(&mut self, now: u64, port: PortId, segment: SegmentId, mac: Mac) -> MapOutcome {
        if is_multicast(mac) || is_any(mac) {
            return MapOutcome::Ignored;
        }
        let key = fdb_key(segment, mac);
        let existing = self.entries.get(&key).copied();

        let Some(existing) = existing else {
            if self.num >= self.max {
                return MapOutcome::Full;
            }
            self.entries.insert(
                key,
                Entry {
                    port,
                    created: now,
                    age: now,
                    kind: EntryType::Dynamic,
                },
            );
            self.push_to_bucket(key);
            self.num += 1;
            return MapOutcome::Created;
        };

        if existing.age != now {
            if let Some(slot) = self.entries.get_mut(&key) {
                slot.age = now;
            }
        }

        if existing.kind == EntryType::Dynamic && existing.port != port {
            // Existing dynamic entry: replace it in place, moving it to the
            // tail of its hash bucket (OpenBSD inserts the new entry and
            // removes the old one; the entry count does not change).
            self.remove_from_bucket(key);
            if let Some(slot) = self.entries.get_mut(&key) {
                *slot = Entry {
                    port,
                    created: now,
                    age: now,
                    kind: EntryType::Dynamic,
                };
            }
            self.push_to_bucket(key);
            return MapOutcome::Moved;
        }

        if existing.kind == EntryType::Static {
            if existing.port == port {
                MapOutcome::Refreshed
            } else {
                MapOutcome::StaticKept
            }
        } else {
            MapOutcome::Refreshed
        }
    }

    /// Resolve a key, mirroring `etherbridge_resolve_entry` (dynamic entries
    /// older than `max_age` are unknown; the boundary is `>`, not `>=`).
    pub fn resolve(&self, now: u64, segment: SegmentId, mac: Mac) -> Option<PortId> {
        if is_multicast(mac) || is_any(mac) {
            return None;
        }
        let entry = self.entries.get(&fdb_key(segment, mac))?;
        if entry.kind == EntryType::Dynamic && now.saturating_sub(entry.age) > self.max_age {
            return None;
        }
        Some(entry.port)
    }

    /// Add an explicit/static entry, mirroring `etherbridge_add_addr` with the
    /// project's approved finite-cap adaptation and same-handle idempotence.
    pub fn add_static(
        &mut self,
        now: u64,
        port: PortId,
        segment: SegmentId,
        mac: Mac,
    ) -> Result<(), FdbError> {
        if is_multicast(mac) || is_any(mac) {
            return Err(FdbError::Eaddrnotavail);
        }
        let key = fdb_key(segment, mac);
        if let Some(existing) = self.entries.get(&key) {
            if existing.kind == EntryType::Static && existing.port == port {
                return Ok(());
            }
            return Err(FdbError::Eaddrinuse);
        }
        if self.num >= self.max {
            return Err(FdbError::Enospc);
        }
        self.entries.insert(
            key,
            Entry {
                port,
                created: now,
                age: now,
                kind: EntryType::Static,
            },
        );
        self.push_to_bucket(key);
        self.num += 1;
        Ok(())
    }

    /// Remove one entry, mirroring `etherbridge_del_addr`.
    pub fn del(&mut self, segment: SegmentId, mac: Mac) -> Result<(), FdbError> {
        if is_multicast(mac) || is_any(mac) {
            return Err(FdbError::Esrch);
        }
        let key = fdb_key(segment, mac);
        if self.entries.remove(&key).is_none() {
            return Err(FdbError::Esrch);
        }
        self.remove_from_bucket(key);
        self.num -= 1;
        Ok(())
    }

    /// Remove every entry owned by `port` (dynamic and static), mirroring
    /// `etherbridge_detach_port`. Administrative, not per-frame.
    pub fn detach_port(&mut self, port: PortId) -> u32 {
        let before = self.num;
        self.entries.retain(|_, entry| entry.port != port);
        self.rebuild_buckets();
        self.num = self.entries.len() as u32;
        before - self.num
    }

    /// Flush all entries or dynamic entries only, mirroring `etherbridge_flush`.
    pub fn flush(&mut self, kind: Flush) -> u32 {
        let before = self.num;
        match kind {
            Flush::All => {
                self.entries.clear();
            }
            Flush::Dynamic => {
                self.entries
                    .retain(|_, entry| entry.kind == EntryType::Static);
            }
        }
        self.rebuild_buckets();
        self.num = self.entries.len() as u32;
        before - self.num
    }

    /// Periodic sweep: remove dynamic entries with `now - age >= max_age`,
    /// mirroring the 100 s `etherbridge_age` callback (the caller schedules it).
    /// Returns the number of reclaimed entries.
    pub fn age(&mut self, now: u64) -> u32 {
        let max_age = self.max_age;
        let before = self.num;
        self.entries.retain(|_, entry| {
            entry.kind == EntryType::Static || now.saturating_sub(entry.age) < max_age
        });
        self.rebuild_buckets();
        self.num = self.entries.len() as u32;
        before - self.num
    }

    pub fn stats(&self) -> Stats {
        let dynamic = self
            .entries
            .values()
            .filter(|entry| entry.kind == EntryType::Dynamic)
            .count() as u32;
        Stats {
            entries: self.num,
            dynamic,
            static_: self.num - dynamic,
            max: self.max,
            max_age: self.max_age,
        }
    }

    pub fn entry(&self, segment: SegmentId, mac: Mac) -> Option<Entry> {
        if is_multicast(mac) || is_any(mac) {
            return None;
        }
        self.entries.get(&fdb_key(segment, mac)).copied()
    }

    /// Test/diagnostic invariant check (bucket consistency and accounting).
    #[cfg(test)]
    pub fn check_invariants(&self) {
        self.check_buckets();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(byte: u8) -> Mac {
        Mac([0x02, 0x00, 0x00, 0x00, 0x00, byte])
    }

    fn segment(vni: u32) -> SegmentId {
        SegmentId(vni)
    }

    const P1: PortId = PortId(1);
    const P2: PortId = PortId(2);
    const P3: PortId = PortId(3);

    #[test]
    fn r3d_map_new_refresh_and_count() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(10, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(10, segment(100), mac(1)), Some(P1));
        assert_eq!(fdb.map(20, P1, segment(100), mac(1)), MapOutcome::Refreshed);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().age, 20);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_move_dynamic_keeps_count_and_updates_age() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(10, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(50, P2, segment(100), mac(1)), MapOutcome::Moved);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(50, segment(100), mac(1)), Some(P2));
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().port, P2);
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().created, 50);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_move_same_port_refreshes_only() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(10, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(20, P1, segment(100), mac(1)), MapOutcome::Refreshed);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().port, P1);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_new_key_refused_when_full() {
        let mut fdb = Fdb::new(2, 100);
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(2, P1, segment(100), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(3, P1, segment(100), mac(3)), MapOutcome::Full);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.resolve(3, segment(100), mac(3)), None);
        assert_eq!(fdb.entry(segment(100), mac(3)), None);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_full_table_still_allows_move() {
        let mut fdb = Fdb::new(2, 100);
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(2, P1, segment(100), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(3, P2, segment(100), mac(1)), MapOutcome::Moved);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.resolve(3, segment(100), mac(1)), Some(P2));
        assert_eq!(fdb.resolve(3, segment(100), mac(2)), Some(P1));
        fdb.check_invariants();
    }

    #[test]
    fn r3d_static_pin_not_overwritten_by_map() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(1, P1, segment(100), mac(1)).unwrap();
        assert_eq!(fdb.map(2, P2, segment(100), mac(1)), MapOutcome::StaticKept);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(2, segment(100), mac(1)), Some(P1));
        fdb.check_invariants();
    }

    #[test]
    fn r3d_static_same_port_refreshes_only() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(1, P1, segment(100), mac(1)).unwrap();
        assert_eq!(fdb.map(2, P1, segment(100), mac(1)), MapOutcome::Refreshed);
        assert_eq!(fdb.len(), 1);
        assert_eq!(
            fdb.entry(segment(100), mac(1)).unwrap().kind,
            EntryType::Static
        );
        fdb.check_invariants();
    }

    #[test]
    fn r3d_add_static_duplicate_idempotent_for_same_port() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.add_static(1, P1, segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.add_static(2, P1, segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().created, 1);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_add_static_duplicate_other_port_is_eaddrinuse() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(1, P1, segment(100), mac(1)).unwrap();
        assert_eq!(
            fdb.add_static(2, P2, segment(100), mac(1)),
            Err(FdbError::Eaddrinuse)
        );
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.entry(segment(100), mac(1)).unwrap().port, P1);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_add_static_duplicate_dynamic_is_eaddrinuse() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(
            fdb.add_static(2, P2, segment(100), mac(1)),
            Err(FdbError::Eaddrinuse)
        );
        assert_eq!(fdb.len(), 1);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_add_static_capacity_allows_max_and_adaptation() {
        let mut fdb = Fdb::new(2, 100);
        assert_eq!(fdb.add_static(1, P1, segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.add_static(2, P1, segment(100), mac(2)), Ok(()));
        assert_eq!(fdb.len(), 2);
        // Documented adaptation: capacity is `max` entries (C uses num+1 >= max).
        assert_eq!(
            fdb.add_static(3, P1, segment(100), mac(3)),
            Err(FdbError::Enospc)
        );
        // Documented adaptation: an idempotent re-add of the same static
        // entry/handle is Ok even at capacity; a different port is EADDRINUSE.
        assert_eq!(fdb.add_static(4, P1, segment(100), mac(1)), Ok(()));
        assert_eq!(
            fdb.add_static(5, P2, segment(100), mac(1)),
            Err(FdbError::Eaddrinuse)
        );
        assert_eq!(fdb.len(), 2);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_add_static_rejects_multicast_and_any() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(
            fdb.add_static(1, P1, segment(100), Mac([0xff, 0, 0, 0, 0, 1])),
            Err(FdbError::Eaddrnotavail)
        );
        assert_eq!(
            fdb.add_static(1, P1, segment(100), Mac([0, 0, 0, 0, 0, 0])),
            Err(FdbError::Eaddrnotavail)
        );
        assert_eq!(fdb.len(), 0);
    }

    #[test]
    fn r3d_del_esrch_and_count() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.del(segment(100), mac(1)), Err(FdbError::Esrch));
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.del(segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.del(segment(100), mac(1)), Err(FdbError::Esrch));
        assert_eq!(fdb.resolve(1, segment(100), mac(1)), None);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_del_then_relearn_is_created() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.del(segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.map(2, P2, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(2, segment(100), mac(1)), Some(P2));
        fdb.check_invariants();
    }

    #[test]
    fn r3d_detach_port_removes_dynamic_and_static() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(1, P1, segment(100), mac(1)).unwrap();
        assert_eq!(fdb.map(2, P1, segment(100), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(3, P2, segment(100), mac(3)), MapOutcome::Created);
        assert_eq!(fdb.len(), 3);
        assert_eq!(fdb.detach_port(P1), 2);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(3, segment(100), mac(1)), None);
        assert_eq!(fdb.resolve(3, segment(100), mac(2)), None);
        assert_eq!(fdb.resolve(3, segment(100), mac(3)), Some(P2));
        fdb.check_invariants();
    }

    #[test]
    fn r3d_flush_all_and_dynamic_only() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(1, P1, segment(100), mac(1)).unwrap();
        assert_eq!(fdb.map(2, P1, segment(100), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(3, P2, segment(100), mac(3)), MapOutcome::Created);

        assert_eq!(fdb.flush(Flush::Dynamic), 2);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(3, segment(100), mac(1)), Some(P1));
        assert_eq!(fdb.resolve(3, segment(100), mac(2)), None);

        assert_eq!(fdb.flush(Flush::All), 1);
        assert_eq!(fdb.len(), 0);
        assert!(fdb.is_empty());
        fdb.check_invariants();
    }

    #[test]
    fn r3d_age_boundary_resolve_gt_sweep_ge() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(0, P1, segment(100), mac(1)), MapOutcome::Created);

        // diff == max_age: resolve still returns the entry (C uses >).
        assert_eq!(fdb.resolve(100, segment(100), mac(1)), Some(P1));
        // The periodic sweep uses >= and reclaims it (C age behavior).
        assert_eq!(fdb.age(100), 1);
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.resolve(100, segment(100), mac(1)), None);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_age_ignores_static_and_respects_refresh() {
        let mut fdb = Fdb::new(8, 100);
        fdb.add_static(0, P1, segment(100), mac(1)).unwrap();
        assert_eq!(fdb.map(0, P1, segment(100), mac(2)), MapOutcome::Created);
        assert_eq!(
            fdb.map(150, P1, segment(100), mac(2)),
            MapOutcome::Refreshed
        );

        assert_eq!(fdb.age(200), 0);
        assert_eq!(fdb.resolve(200, segment(100), mac(1)), Some(P1));
        assert_eq!(fdb.resolve(200, segment(100), mac(2)), Some(P1));
        assert_eq!(fdb.len(), 2);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_multicast_and_any_ignored() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(
            fdb.map(1, P1, segment(100), Mac([0xff, 0, 0, 0, 0, 1])),
            MapOutcome::Ignored
        );
        assert_eq!(
            fdb.map(1, P1, segment(100), Mac([0, 0, 0, 0, 0, 0])),
            MapOutcome::Ignored
        );
        assert_eq!(fdb.len(), 0);
        assert_eq!(
            fdb.resolve(1, segment(100), Mac([0xff, 0, 0, 0, 0, 1])),
            None
        );
        assert_eq!(
            fdb.add_static(1, P1, segment(100), Mac([0, 0, 0, 0, 0, 0])),
            Err(FdbError::Eaddrnotavail)
        );
    }

    #[test]
    fn r3d_segments_are_independent() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(1, P1, segment(100), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(1, P2, segment(200), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.resolve(1, segment(100), mac(1)), Some(P1));
        assert_eq!(fdb.resolve(1, segment(200), mac(1)), Some(P2));

        assert_eq!(fdb.del(segment(100), mac(1)), Ok(()));
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.resolve(1, segment(100), mac(1)), None);
        assert_eq!(fdb.resolve(1, segment(200), mac(1)), Some(P2));
        fdb.check_invariants();
    }

    #[test]
    fn r3d_count_and_invariants_across_operations() {
        let mut fdb = Fdb::new(6, 50);
        let ops: [(u64, PortId, u8); 12] = [
            (1, P1, 1),
            (2, P1, 2),
            (3, P2, 1),
            (4, P2, 3),
            (5, P3, 2),
            (6, P3, 4),
            (7, P1, 1),
            (8, P2, 5),
            (9, P3, 6),
            (10, P1, 7),
            (11, P2, 2),
            (12, P3, 8),
        ];
        for (now, port, byte) in ops {
            let _ = fdb.map(now, port, segment(100), mac(byte));
            assert!(fdb.len() <= fdb.max());
            fdb.check_invariants();
        }
        let before = fdb.len();
        assert_eq!(fdb.age(1000), before);
        assert_eq!(fdb.len(), 0);
        fdb.check_invariants();
    }
}
