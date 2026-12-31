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
//!
//! Key representation: the C key packs a 16-bit VLAN id as `(vp<<48)|e64`.
//! This project requires a full 32-bit neutral segment id plus a 48-bit MAC,
//! so the key is the neutral pair `(SegmentId, Mac)` in a single `BTreeMap`.
//! No 16-bit truncation and no secondary bucket index is used: a single
//! ordered map gives uniqueness, exact membership and one source of truth.

use std::collections::BTreeMap;

/// Neutral 24-bit VNI/Segment identifier (24-bit VNI mapped to a neutral ID).
///
/// The public type is `u32` so the full neutral 32-bit id can be carried
/// without loss; the adapter is responsible for rejecting VNI >= 2^24.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct SegmentId(pub u32);

/// Ethernet destination/source hardware address.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    pub const ZERO: Mac = Mac([0u8; 6]);
    pub const BROADCAST: Mac = Mac([0xff; 6]);

    pub fn is_zero(self) -> bool {
        self.0 == [0u8; 6]
    }

    /// Group/multicast address (least significant bit of the first octet).
    pub fn is_group(self) -> bool {
        self.0[0] & 0x01 != 0
    }
}

/// Opaque port identifier owned by the caller/core (not by this module).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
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

/// The forwarding database for one bridge/segment namespace.
///
/// Invariants:
/// - `entries.len() == num` and `num <= max` (except during no public mutation).
/// - The key is the full `(SegmentId, Mac)` pair; a `BTreeMap` cannot
///   collapse two distinct pairs, and there is no 16/24-bit packing.
/// - Static entries never move or are overwritten by `map`.
/// - A dynamic entry is removed by `age` when `now - age >= max_age`;
///   `resolve` reports it unknown only when `now - age > max_age` (the C
///   boundary difference is preserved and covered by a test).
pub struct Fdb {
    entries: BTreeMap<(SegmentId, Mac), Entry>,
    /// Raw entry count per segment (static + dynamic, including expired
    /// dynamic entries not yet collected by `age`). Maintained on every
    /// mutation so normal learn/move/refresh never scans the table.
    segment_raw: BTreeMap<SegmentId, u32>,
    /// Raw dynamic entry count per port, including expired dynamic entries
    /// not yet collected. Maintained on every mutation.
    port_dynamic_raw: BTreeMap<PortId, u32>,
    num: u32,
    max: u32,
    max_age: u64,
}

impl Fdb {
    pub fn new(max: u32, max_age: u64) -> Self {
        Self {
            entries: BTreeMap::new(),
            segment_raw: BTreeMap::new(),
            port_dynamic_raw: BTreeMap::new(),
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

    /// Copy of every raw entry, keyed by its full neutral key. This is a
    /// diagnostic/admin iterator; it is not used on the normal ingress path.
    pub fn entries(&self) -> impl Iterator<Item = ((SegmentId, Mac), Entry)> + '_ {
        self.entries.iter().map(|(&key, &entry)| (key, entry))
    }

    /// Learn/refresh/move an address, mirroring `etherbridge_map`.
    ///
    /// An existing raw entry (including one that has aged past `max_age` but
    /// has not been swept) is refreshed in place or moved; it is never
    /// deleted and re-created as a new key. `now` is a monotonic timestamp
    /// in the same unit as `max_age`.
    pub fn map(&mut self, now: u64, port: PortId, segment: SegmentId, mac: Mac) -> MapOutcome {
        if is_multicast(mac) || is_any(mac) {
            return MapOutcome::Ignored;
        }
        let key = (segment, mac);
        let Some(existing) = self.entries.get(&key).copied() else {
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
            self.num += 1;
            self.inc_segment_raw(segment);
            self.inc_port_dynamic(port);
            return MapOutcome::Created;
        };

        if existing.kind == EntryType::Static {
            if existing.port == port {
                if let Some(slot) = self.entries.get_mut(&key) {
                    if slot.age != now {
                        slot.age = now;
                    }
                }
                MapOutcome::Refreshed
            } else {
                MapOutcome::StaticKept
            }
        } else if existing.port != port {
            // Dynamic move: the single map keeps one key, so the count and
            // the segment raw count are unchanged; only the owning port and
            // its per-port dynamic count change.
            self.dec_port_dynamic(existing.port);
            self.inc_port_dynamic(port);
            if let Some(slot) = self.entries.get_mut(&key) {
                *slot = Entry {
                    port,
                    created: now,
                    age: now,
                    kind: EntryType::Dynamic,
                };
            }
            MapOutcome::Moved
        } else {
            // Same port: refresh the age only. A raw entry that is already
            // past max_age stays raw and is refreshed rather than removed.
            if let Some(slot) = self.entries.get_mut(&key) {
                if slot.age != now {
                    slot.age = now;
                }
            }
            MapOutcome::Refreshed
        }
    }

    /// Resolve a key with the single active-entry judgment: a dynamic entry
    /// older than `max_age` is unknown; the boundary is `>`, not `>=`.
    /// `active_entry` exposes the same entry view used by Core forwarding.
    pub fn active_entry(&self, now: u64, segment: SegmentId, mac: Mac) -> Option<Entry> {
        if is_multicast(mac) || is_any(mac) {
            return None;
        }
        let entry = self.entries.get(&(segment, mac)).copied()?;
        if entry.kind == EntryType::Dynamic && now.saturating_sub(entry.age) > self.max_age {
            return None;
        }
        Some(entry)
    }

    /// Resolve a key, mirroring `etherbridge_resolve_entry` (dynamic entries
    /// older than `max_age` are unknown; the boundary is `>`, not `>=`).
    pub fn resolve(&self, now: u64, segment: SegmentId, mac: Mac) -> Option<PortId> {
        self.active_entry(now, segment, mac).map(|entry| entry.port)
    }

    /// Raw entry count per segment, including expired dynamic entries not
    /// yet collected. O(log n), no scan.
    pub fn segment_raw(&self, segment: SegmentId) -> u32 {
        self.segment_raw.get(&segment).copied().unwrap_or(0)
    }

    /// Raw dynamic entry count per port, including expired entries not yet
    /// collected. O(log n), no scan.
    pub fn port_dynamic_raw(&self, port: PortId) -> u32 {
        self.port_dynamic_raw.get(&port).copied().unwrap_or(0)
    }

    /// Read-only views of the maintained per-segment/per-port raw counts.
    pub fn segment_raw_map(&self) -> &BTreeMap<SegmentId, u32> {
        &self.segment_raw
    }

    pub fn port_dynamic_raw_map(&self) -> &BTreeMap<PortId, u32> {
        &self.port_dynamic_raw
    }

    /// Add an explicit/static entry, mirroring `etherbridge_add_addr` with the
    /// project's approved finite-cap adaptation and same-handle idempotence.
    /// Static entries do not contribute to per-port dynamic counts.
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
        let key = (segment, mac);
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
        self.num += 1;
        self.inc_segment_raw(segment);
        Ok(())
    }

    /// Remove one entry, mirroring `etherbridge_del_addr`.
    pub fn del(&mut self, segment: SegmentId, mac: Mac) -> Result<(), FdbError> {
        if is_multicast(mac) || is_any(mac) {
            return Err(FdbError::Esrch);
        }
        if self.remove_entry((segment, mac)).is_none() {
            return Err(FdbError::Esrch);
        }
        Ok(())
    }

    /// Remove a static entry explicitly owned by `port`. Returns `Ok(false)`
    /// when the key is absent or is dynamic / owned by another port; a
    /// different port never silently deletes an entry. Generation is a
    /// core/port-handle concern: detaching a port reclaims every entry on it,
    /// so a reused port id cannot inherit an old entry.
    pub fn remove_owned(
        &mut self,
        port: PortId,
        segment: SegmentId,
        mac: Mac,
    ) -> Result<bool, FdbError> {
        if is_multicast(mac) || is_any(mac) {
            return Ok(false);
        }
        let Some(entry) = self.entries.get(&(segment, mac)).copied() else {
            return Ok(false);
        };
        if entry.kind != EntryType::Static || entry.port != port {
            return Ok(false);
        }
        self.remove_entry((segment, mac));
        Ok(true)
    }

    /// Remove a dynamic entry explicitly owned by `port`, with the same
    /// ownership rule as [`Fdb::remove_owned`].
    pub fn remove_dynamic_owned(
        &mut self,
        port: PortId,
        segment: SegmentId,
        mac: Mac,
    ) -> Result<bool, FdbError> {
        if is_multicast(mac) || is_any(mac) {
            return Ok(false);
        }
        let Some(entry) = self.entries.get(&(segment, mac)).copied() else {
            return Ok(false);
        };
        if entry.kind != EntryType::Dynamic || entry.port != port {
            return Ok(false);
        }
        self.remove_entry((segment, mac));
        Ok(true)
    }

    /// Remove every dynamic entry owned by `port`, keeping static entries and
    /// other ports. Returns the number removed. Used by the core's
    /// per-port dynamic flush; `detach_port` additionally reclaims static
    /// entries and is used on port removal.
    pub fn remove_port_dynamic(&mut self, port: PortId) -> u32 {
        let removed: Vec<(SegmentId, Mac)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.kind == EntryType::Dynamic && entry.port == port)
            .map(|(key, _)| *key)
            .collect();
        let count = removed.len() as u32;
        for key in removed {
            self.remove_entry(key);
        }
        count
    }

    /// Remove every entry in one segment and its segment raw count. Used by
    /// segment removal; returns the number removed.
    pub fn remove_segment(&mut self, segment: SegmentId) -> u32 {
        let removed: Vec<(SegmentId, Mac)> = self
            .entries
            .keys()
            .filter(|(key_segment, _)| *key_segment == segment)
            .copied()
            .collect();
        let count = removed.len() as u32;
        for key in removed {
            self.remove_entry(key);
        }
        self.segment_raw.remove(&segment);
        count
    }

    /// Remove every entry owned by `port` (dynamic and static), mirroring
    /// `etherbridge_detach_port`. Administrative, not per-frame.
    pub fn detach_port(&mut self, port: PortId) -> u32 {
        let removed: Vec<(SegmentId, Mac)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.port == port)
            .map(|(key, _)| *key)
            .collect();
        let count = removed.len() as u32;
        for key in removed {
            self.remove_entry(key);
        }
        count
    }

    /// Flush all entries or dynamic entries only, mirroring `etherbridge_flush`.
    pub fn flush(&mut self, kind: Flush) -> u32 {
        let removed: Vec<(SegmentId, Mac)> = match kind {
            Flush::All => self.entries.keys().copied().collect(),
            Flush::Dynamic => self
                .entries
                .iter()
                .filter(|(_, entry)| entry.kind == EntryType::Dynamic)
                .map(|(key, _)| *key)
                .collect(),
        };
        let count = removed.len() as u32;
        for key in removed {
            self.remove_entry(key);
        }
        count
    }

    /// Periodic sweep: remove dynamic entries with `now - age >= max_age`,
    /// mirroring the 100 s `etherbridge_age` callback (the caller schedules it).
    /// Returns the number of reclaimed entries.
    pub fn age(&mut self, now: u64) -> u32 {
        let max_age = self.max_age;
        let removed: Vec<(SegmentId, Mac)> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.kind == EntryType::Dynamic && now.saturating_sub(entry.age) >= max_age
            })
            .map(|(key, _)| *key)
            .collect();
        let count = removed.len() as u32;
        for key in removed {
            self.remove_entry(key);
        }
        count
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
        self.entries.get(&(segment, mac)).copied()
    }

    fn inc_segment_raw(&mut self, segment: SegmentId) {
        let count = self.segment_raw.entry(segment).or_insert(0);
        *count = count.saturating_add(1);
    }

    fn dec_segment_raw(&mut self, segment: SegmentId) {
        if let Some(count) = self.segment_raw.get_mut(&segment) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.segment_raw.remove(&segment);
            }
        }
    }

    fn inc_port_dynamic(&mut self, port: PortId) {
        let count = self.port_dynamic_raw.entry(port).or_insert(0);
        *count = count.saturating_add(1);
    }

    fn dec_port_dynamic(&mut self, port: PortId) {
        if let Some(count) = self.port_dynamic_raw.get_mut(&port) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.port_dynamic_raw.remove(&port);
            }
        }
    }

    /// Remove one entry and update every maintained counter atomically with
    /// the map mutation. Returns the removed entry (if any).
    fn remove_entry(&mut self, key: (SegmentId, Mac)) -> Option<Entry> {
        let entry = self.entries.remove(&key)?;
        self.num = self.num.saturating_sub(1);
        self.dec_segment_raw(key.0);
        if entry.kind == EntryType::Dynamic {
            self.dec_port_dynamic(entry.port);
        }
        Some(entry)
    }

    /// Test/diagnostic invariant check (accounting and key integrity).
    ///
    /// The single `BTreeMap` makes key uniqueness and exact membership
    /// structural; this check verifies the maintained `num`, rejects any
    /// multicast/any key that slipped in, and confirms every counter matches
    /// the entries. It also enforces the finite capacity.
    #[cfg(test)]
    pub fn check_invariants(&self) {
        assert_eq!(self.entries.len(), self.num as usize, "num != entries");
        assert!(self.num <= self.max, "num exceeds max");
        assert_eq!(
            self.segment_raw.values().sum::<u32>(),
            self.num,
            "segment raw sum != num"
        );
        let dynamic_total = self
            .entries
            .values()
            .filter(|entry| entry.kind == EntryType::Dynamic)
            .count() as u32;
        assert_eq!(
            self.port_dynamic_raw.values().sum::<u32>(),
            dynamic_total,
            "port dynamic sum != dynamic entries"
        );
        for (&(segment, mac), _) in &self.entries {
            assert!(
                self.entries.contains_key(&(segment, mac)),
                "key not present under its full pair"
            );
            assert!(
                !is_multicast(mac) && !is_any(mac),
                "multicast/any entry present"
            );
            let expected_segment = self.segment_raw(segment);
            assert_eq!(
                expected_segment,
                self.entries
                    .keys()
                    .filter(|(key_segment, _)| *key_segment == segment)
                    .count() as u32,
                "segment raw count mismatch"
            );
        }
        for (port, count) in &self.port_dynamic_raw {
            let expected = self
                .entries
                .values()
                .filter(|candidate| candidate.kind == EntryType::Dynamic && candidate.port == *port)
                .count() as u32;
            assert_eq!(*count, expected, "port dynamic count mismatch");
        }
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
    const P4: PortId = PortId(4);
    const P5: PortId = PortId(5);
    const P6: PortId = PortId(6);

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

    // R3d review 8252215435 blocker B: the old key packed the segment into
    // the top 16 bits of a u64 (`(segment << 48) | mac`), so SegmentId 1 and
    // 65537 with the same MAC collapsed into one entry. These fixtures are
    // RED against that implementation (they assert two distinct entries).
    #[test]
    fn r3d_key_full_32bit_segment_no_collapse() {
        // Each pair gets a fresh table so the overlapping segment ids in the
        // review list do not turn later pairs into moves.
        let pairs = [(1u32, 65537u32), (0x000001, 0xFF0001), (0xFFFFFE, 0xFFFFFF)];
        for (i, (a, b)) in pairs.iter().enumerate() {
            let mut fdb = Fdb::new(64, 100);
            let port_a = PortId(i as u32 + 1);
            let port_b = PortId(100 + i as u32);
            assert_eq!(
                fdb.map(10, port_a, segment(*a), mac(1)),
                MapOutcome::Created,
                "segment {a} should be a new entry"
            );
            assert_eq!(
                fdb.map(10, port_b, segment(*b), mac(1)),
                MapOutcome::Created,
                "segment {b} should be a new entry even with the same MAC"
            );
            assert_eq!(fdb.len(), 2);
            assert_eq!(fdb.resolve(10, segment(*a), mac(1)), Some(port_a));
            assert_eq!(fdb.resolve(10, segment(*b), mac(1)), Some(port_b));
            assert_eq!(fdb.entry(segment(*a), mac(1)).unwrap().port, port_a);
            assert_eq!(fdb.entry(segment(*b), mac(1)).unwrap().port, port_b);
            fdb.check_invariants();
        }
    }

    #[test]
    fn r3d_key_full_operations_isolated_per_segment() {
        let mut fdb = Fdb::new(16, 100);
        // Same MAC, different full segment ids.
        assert_eq!(fdb.map(100, P1, segment(1), mac(9)), MapOutcome::Created);
        assert_eq!(
            fdb.map(250, P2, segment(65537), mac(9)),
            MapOutcome::Created
        );

        // Move only the segment-1 entry.
        assert_eq!(fdb.map(300, P3, segment(1), mac(9)), MapOutcome::Moved);
        assert_eq!(fdb.resolve(300, segment(1), mac(9)), Some(P3));
        assert_eq!(fdb.resolve(300, segment(65537), mac(9)), Some(P2));
        assert_eq!(fdb.len(), 2);

        // Static/dynamic conflicts are per key/segment, not global.
        assert_eq!(fdb.add_static(300, P4, segment(1), mac(8)), Ok(()));
        assert_eq!(fdb.add_static(300, P5, segment(65537), mac(8)), Ok(()));
        assert_eq!(
            fdb.add_static(400, P4, segment(1), mac(9)),
            Err(FdbError::Eaddrinuse)
        );
        assert_eq!(
            fdb.add_static(400, P5, segment(65537), mac(9)),
            Err(FdbError::Eaddrinuse)
        );

        // Delete only the segment-1 dynamic entry; segment 65537 survives.
        assert_eq!(fdb.del(segment(1), mac(9)), Ok(()));
        assert_eq!(fdb.resolve(349, segment(1), mac(9)), None);
        assert_eq!(fdb.resolve(349, segment(65537), mac(9)), Some(P2));
        assert_eq!(fdb.len(), 3);

        // Expiry must not touch the other segment's dynamic entry. The
        // segment-1 dynamic entry was deleted; segment 65537 is young.
        assert_eq!(fdb.age(349), 0);
        assert_eq!(fdb.resolve(349, segment(1), mac(8)), Some(P4));
        assert_eq!(fdb.resolve(349, segment(65537), mac(9)), Some(P2));
        assert_eq!(fdb.len(), 3);

        // Now a genuinely expired entry in one segment is reclaimed while the
        // young entry in the other segment survives.
        assert_eq!(fdb.map(1, P6, segment(2), mac(7)), MapOutcome::Created);
        // Refresh the other segment's dynamic entry so it is still young at
        // the sweep time; otherwise the sweep would legitimately expire it.
        assert_eq!(
            fdb.map(350, P2, segment(65537), mac(9)),
            MapOutcome::Refreshed
        );
        assert_eq!(fdb.age(400), 1);
        assert_eq!(fdb.resolve(400, segment(2), mac(7)), None);
        assert_eq!(fdb.resolve(400, segment(1), mac(8)), Some(P4));
        assert_eq!(fdb.resolve(400, segment(65537), mac(9)), Some(P2));
        assert_eq!(fdb.len(), 3);

        // Detach only port P4 (the segment-1 static pin); the other
        // segment's entries and the dynamic entry on P2 survive.
        assert_eq!(fdb.detach_port(P4), 1);
        assert_eq!(fdb.resolve(400, segment(1), mac(8)), None);
        assert_eq!(fdb.resolve(400, segment(65537), mac(8)), Some(P5));
        assert_eq!(fdb.resolve(400, segment(65537), mac(9)), Some(P2));
        assert_eq!(fdb.len(), 2);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_key_full_cap_count_and_reclaim() {
        let mut fdb = Fdb::new(3, 100);
        assert_eq!(fdb.map(1, P1, segment(1), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(1, P2, segment(65537), mac(1)), MapOutcome::Created);
        assert_eq!(
            fdb.map(1, P3, segment(0xFFFFFE), mac(1)),
            MapOutcome::Created
        );
        assert_eq!(fdb.len(), 3);
        assert_eq!(fdb.stats().entries, 3);
        assert_eq!(fdb.map(2, P1, segment(0xFFFFFF), mac(1)), MapOutcome::Full);
        assert_eq!(fdb.len(), 3);

        // Reclaim one port, then a new key fits and the count matches the map.
        assert_eq!(fdb.detach_port(P2), 1);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.stats().entries, 2);
        assert_eq!(
            fdb.map(3, P4, segment(0xFFFFFF), mac(2)),
            MapOutcome::Created
        );
        assert_eq!(fdb.len(), 3);
        assert_eq!(fdb.stats().entries, 3);
        fdb.check_invariants();
    }

    #[test]
    fn r3d_invariants_many_keys_including_full_segment_ids() {
        let mut fdb = Fdb::new(400, 100);
        // 300 keys spread over segments that the old 16-bit packing would
        // collide (1/65537, 0x000001/0xFF0001, 0xFFFFFE/0xFFFFFF) plus a
        // dense range. The old bucket check could also mistake a normal
        // same-bucket pair for a duplicate; there is no bucket index now.
        for i in 0..300u32 {
            let seg = if i < 3 {
                [1u32, 65537, 0x000001][i as usize]
            } else if i < 6 {
                [0xFF0001u32, 0xFFFFFE, 0xFFFFFF][i as usize - 3]
            } else {
                1000 + i
            };
            let mac = mac((i % 251) as u8);
            let port = PortId(1 + (i % 7) as u32);
            let outcome = fdb.map(i as u64 + 1, port, segment(seg), mac);
            assert!(matches!(
                outcome,
                MapOutcome::Created | MapOutcome::Moved | MapOutcome::Refreshed
            ));
            fdb.check_invariants();
        }
        assert_eq!(fdb.len(), 300);
        assert_eq!(fdb.stats().entries, 300);

        // Exercise move/refresh/static/del/age across the full key space.
        for i in 0..100u32 {
            let seg = if i < 3 {
                [1u32, 65537, 0x000001][i as usize]
            } else if i < 6 {
                [0xFF0001u32, 0xFFFFFE, 0xFFFFFF][i as usize - 3]
            } else {
                1000 + i
            };
            let mac = mac((i % 251) as u8);
            let out = fdb.map(1000 + i as u64, PortId(50), segment(seg), mac);
            assert!(matches!(out, MapOutcome::Moved | MapOutcome::Refreshed));
            fdb.check_invariants();
        }
        assert_eq!(fdb.len(), 300);
        assert_eq!(fdb.stats().entries, 300);

        // Age everything, then verify the table is empty and consistent.
        assert_eq!(fdb.age(10000), 300);
        assert_eq!(fdb.len(), 0);
        assert!(fdb.is_empty());
        fdb.check_invariants();
    }

    #[test]
    fn r3e_counters_track_move_static_del_age_detach_and_segment_removal() {
        let mut fdb = Fdb::new(8, 100);
        assert_eq!(fdb.map(1, P1, segment(10), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.len(), 1);
        assert_eq!(fdb.segment_raw(segment(10)), 1);
        assert_eq!(fdb.port_dynamic_raw(P1), 1);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);

        assert_eq!(fdb.map(2, P2, segment(10), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.segment_raw(segment(10)), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 1);
        assert_eq!(fdb.port_dynamic_raw(P2), 1);

        assert_eq!(fdb.map(3, P2, segment(10), mac(1)), MapOutcome::Moved);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.segment_raw(segment(10)), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        assert_eq!(fdb.port_dynamic_raw(P2), 2);

        assert_eq!(fdb.map(4, P2, segment(10), mac(2)), MapOutcome::Refreshed);
        assert_eq!(fdb.port_dynamic_raw(P2), 2);

        assert_eq!(fdb.add_static(5, P1, segment(10), mac(3)), Ok(()));
        assert_eq!(fdb.len(), 3);
        assert_eq!(fdb.segment_raw(segment(10)), 3);
        assert_eq!(fdb.port_dynamic_raw(P1), 0, "static on P1 is not dynamic");
        assert_eq!(fdb.stats().dynamic, 2);
        assert_eq!(fdb.stats().static_, 1);

        assert_eq!(fdb.del(segment(10), mac(3)), Ok(()));
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.segment_raw(segment(10)), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 0, "removed entry was static");

        // Both dynamic entries are past max_age and still raw; the sweep
        // reclaims them and updates both per-port and per-segment counts.
        assert_eq!(fdb.age(104), 2);
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.segment_raw(segment(10)), 0);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);
        assert_eq!(fdb.stats().entries, 0);
        fdb.check_invariants();

        assert_eq!(fdb.remove_segment(segment(10)), 0);
        assert_eq!(fdb.segment_raw(segment(10)), 0);
        fdb.check_invariants();

        // remove_port_dynamic keeps static entries and other ports.
        assert_eq!(fdb.add_static(6, P1, segment(20), mac(1)), Ok(()));
        assert_eq!(fdb.map(7, P1, segment(20), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(8, P2, segment(20), mac(3)), MapOutcome::Created);
        assert_eq!(fdb.remove_port_dynamic(P1), 1);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        assert_eq!(fdb.port_dynamic_raw(P2), 1);
        assert_eq!(fdb.segment_raw(segment(20)), 2);
        assert_eq!(fdb.resolve(8, segment(20), mac(1)), Some(P1));
        assert_eq!(fdb.resolve(8, segment(20), mac(2)), None);
        assert_eq!(fdb.resolve(8, segment(20), mac(3)), Some(P2));
        fdb.check_invariants();

        assert_eq!(fdb.remove_segment(segment(20)), 2);
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.segment_raw(segment(20)), 0);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);
        fdb.check_invariants();
    }

    #[test]
    fn r3e_expired_raw_refreshes_or_moves_without_delete() {
        let mut fdb = Fdb::new(4, 100);
        assert_eq!(fdb.map(0, P1, segment(1), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(0, P1, segment(1), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.map(0, P2, segment(1), mac(3)), MapOutcome::Created);
        assert_eq!(fdb.len(), 3);

        // Past max_age but not swept: same-port refresh and cross-port move
        // keep the same keys and counts, updating created/age/owner.
        assert_eq!(fdb.map(101, P1, segment(1), mac(1)), MapOutcome::Refreshed);
        assert_eq!(fdb.map(101, P2, segment(1), mac(2)), MapOutcome::Moved);
        assert_eq!(fdb.len(), 3);
        assert_eq!(fdb.segment_raw(segment(1)), 3);
        assert_eq!(fdb.port_dynamic_raw(P1), 1);
        assert_eq!(fdb.port_dynamic_raw(P2), 2);
        assert_eq!(fdb.resolve(101, segment(1), mac(1)), Some(P1));
        assert_eq!(fdb.resolve(101, segment(1), mac(2)), Some(P2));
        // mac(3) was not touched and is still past the resolve boundary.
        assert_eq!(fdb.resolve(101, segment(1), mac(3)), None);

        assert_eq!(fdb.map(102, P2, segment(1), mac(3)), MapOutcome::Refreshed);
        assert_eq!(fdb.resolve(102, segment(1), mac(3)), Some(P2));
        assert_eq!(fdb.len(), 3);
        fdb.check_invariants();

        assert_eq!(fdb.age(202), 3);
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.segment_raw(segment(1)), 0);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);
        fdb.check_invariants();
    }

    #[test]
    fn r3e_full_allows_refresh_move_but_new_refused() {
        let mut fdb = Fdb::new(2, 100);
        assert_eq!(fdb.map(0, P1, segment(1), mac(1)), MapOutcome::Created);
        assert_eq!(fdb.map(0, P2, segment(1), mac(2)), MapOutcome::Created);
        assert_eq!(fdb.len(), 2);

        // Existing keys are refresh/move-able even at the raw cap.
        assert_eq!(fdb.map(101, P1, segment(1), mac(1)), MapOutcome::Refreshed);
        assert_eq!(fdb.map(101, P1, segment(1), mac(2)), MapOutcome::Moved);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 2);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);
        assert_eq!(fdb.segment_raw(segment(1)), 2);

        // A new key is refused without mutation.
        assert_eq!(fdb.map(102, P1, segment(1), mac(3)), MapOutcome::Full);
        assert_eq!(fdb.len(), 2);
        assert_eq!(fdb.port_dynamic_raw(P1), 2);
        assert_eq!(fdb.port_dynamic_raw(P2), 0);
        assert_eq!(
            fdb.add_static(103, P3, segment(1), mac(4)),
            Err(FdbError::Enospc)
        );
        assert_eq!(fdb.len(), 2);
        fdb.check_invariants();

        assert_eq!(fdb.age(202), 2);
        assert_eq!(fdb.len(), 0);
        assert_eq!(fdb.segment_raw(segment(1)), 0);
        assert_eq!(fdb.port_dynamic_raw(P1), 0);
        fdb.check_invariants();
    }

    #[test]
    fn r3e_active_entry_matches_resolve_and_exact_timeout() {
        let mut fdb = Fdb::new(4, 60);
        assert_eq!(fdb.map(10, P1, segment(1), mac(1)), MapOutcome::Created);

        // Exact max_age: resolve/active_entry still know it (`>` boundary).
        assert_eq!(fdb.resolve(70, segment(1), mac(1)), Some(P1));
        assert_eq!(fdb.active_entry(70, segment(1), mac(1)).unwrap().age, 10);
        assert_eq!(fdb.active_entry(71, segment(1), mac(1)), None);

        // The periodic sweep uses `>=` and removes it at the same time.
        assert_eq!(fdb.age(70), 1);
        assert_eq!(fdb.resolve(70, segment(1), mac(1)), None);
        assert_eq!(fdb.active_entry(70, segment(1), mac(1)), None);
        fdb.check_invariants();
    }
}
