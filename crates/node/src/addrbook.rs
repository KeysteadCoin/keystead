//! The address book (ADR 0084, finished by ADR 0108): nodes this node has
//! heard of, to find peers without a fixed list. Everything in it came from
//! peers, so it is bounded and spread out: a few addresses per network
//! group, a share per source, private and local addresses refused (except
//! on regtest), so no one source can fill it with their own nodes and
//! surround this one.
//!
//! As Bitcoin's address manager does, addresses sit in two tables of
//! buckets, placed by a secret key only this node knows:
//! - **new** (heard of, never connected to): an address's bucket depends on
//!   its network group and its source's, and each source reaches only a few
//!   buckets, so even addresses relayed through many honest nodes can't
//!   fill the table;
//! - **tried** (connected to at least once): an address's bucket depends on
//!   its own group, and a tried address is only pushed out after a test
//!   connection to it fails (test-before-evict), so an attacker can't
//!   replace the peers this node has known to work.
//!
//! Not consensus: choices here use randomness and the clock freely.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use keystead_common::codec::write_vec;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
use keystead_wire::NetAddr;

use crate::node::{network_group, Family};

/// Addresses held at most: every place in both tables (review H2: the
/// tables alone bound the book, so a full book never pushes out an address
/// from someone else's buckets).
pub const MAX_ENTRIES: usize = ((NEW_BUCKETS + TRIED_BUCKETS) * BUCKET_SLOTS) as usize;
/// Addresses held from one network group (an IPv4 /16, an IPv6 /32).
pub const MAX_PER_GROUP: usize = 32;
/// Untried addresses held from one source's network group.
pub const MAX_PER_SOURCE: usize = 512;
/// The new table's buckets, and how many of them one source can reach.
const NEW_BUCKETS: u64 = 256;
const NEW_BUCKETS_PER_SOURCE: u64 = 32;
/// The tried table's buckets, and how many one network group can reach.
const TRIED_BUCKETS: u64 = 64;
const TRIED_BUCKETS_PER_GROUP: u64 = 8;
/// Places in each bucket.
const BUCKET_SLOTS: u64 = 64;
/// Addresses waiting for their tried place (test-before-evict), at most.
const MAX_COLLISIONS: usize = 16;
/// A tried address that worked this recently is never pushed out ...
const RECENT_SUCCESS_SECS: u64 = 4 * 60 * 60;
/// ... and one whose test hasn't happened in this long is (Bitcoin's 40
/// minutes).
const TEST_WINDOW_SECS: u64 = 40 * 60;
/// A test this recent may still be connecting: not judged yet.
const TEST_TIME_SECS: u64 = 60;
/// An address not heard of for this long is forgotten.
const FORGET_SECS: u64 = 30 * 24 * 60 * 60;
/// Addresses given in answer to `GetAddr` are seen within this.
const SHARE_SECS: u64 = 7 * 24 * 60 * 60;
/// Failed attempts after which an address is dropped: untried, and tried.
const DROP_UNTRIED: u8 = 3;
const DROP_TRIED: u8 = 10;
/// Seconds before an address is tried again, per failure so far.
const RETRY_SECS: u64 = 600;
/// What a relayed address's time is put back by (as Bitcoin does), so a
/// peer can't make its addresses look fresher than ones heard directly
/// (review M1).
const RELAY_PENALTY_SECS: u64 = 2 * 60 * 60;
/// Times in a `GetAddr` answer are rounded down to this, so the answer
/// doesn't tell when this node connected to each (review M3).
const SHARE_ROUNDING_SECS: u64 = 3 * 60 * 60;
/// A saved book larger than this is not read (20,480 entries of at most
/// about 60 bytes).
const MAX_FILE_BYTES: u64 = 2 << 20;
/// The saved book's first bytes since ADR 0108 (the secret key follows).
const FILE_MAGIC: &[u8; 4] = b"KAB2";
/// Outbound peers kept as anchors across a restart, at most.
pub const MAX_ANCHORS: usize = 2;

/// A place in one of the tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    tried: bool,
    bucket: u16,
    position: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    /// When it was last known to be there.
    seen: u64,
    /// The network group of whoever told us (ours for addresses we dialled
    /// ourselves).
    source: Vec<u8>,
    /// Connected to at least once: in the tried table.
    tried: bool,
    /// Attempts since the last success.
    failures: u8,
    last_try: u64,
    /// The last connection that worked; 0 for never.
    last_success: u64,
    slot: Slot,
}

#[derive(Debug)]
pub struct AddrBook {
    entries: BTreeMap<SocketAddr, Entry>,
    /// Which address holds each place.
    slots: BTreeMap<Slot, SocketAddr>,
    /// New addresses that worked but whose tried place is taken, with when
    /// that was found: the holder is tested first (test-before-evict).
    collisions: BTreeMap<SocketAddr, u64>,
    /// Places addresses; never leaves this node except in its own file.
    key: [u8; 32],
    /// Regtest: local addresses are fine (tests run on one machine).
    allow_local: bool,
    /// The network's port: addresses on any other are refused, so gossip
    /// can't send every node to dial some other service (review M4). 0 on
    /// regtest, where tests listen anywhere.
    port: u16,
}

impl Default for AddrBook {
    fn default() -> Self {
        AddrBook::new(0)
    }
}

/// Whether this node dials `addr`: an IPv6 one only when `v6` (IPv6 works
/// here, ADR 0121). Without it a dial only fails and counts against the
/// address, which would then be dropped and no longer passed on. An
/// IPv4-mapped address is IPv4.
fn dialable(addr: &SocketAddr, v6: bool) -> bool {
    v6 || Family::of(addr) == Family::V4
}

/// Whether `addr` is one a node elsewhere on the internet could reach: no
/// private, loopback, link-local, shared, documentation or multicast
/// address, no port 0.
pub fn is_routable(addr: &SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || o[0] == 0
                // 100.64.0.0/10, carrier-grade NAT.
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_routable(&SocketAddr::new(IpAddr::V4(v4), addr.port()));
            }
            let s = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // fc00::/7 unique local, fe80::/10 link-local, 2001:db8::/32
                // documentation.
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
    }
}

/// An address as bytes for placing it: the IP's octets, then the port.
fn addr_bytes(addr: &SocketAddr) -> Vec<u8> {
    let mut out = match addr.ip() {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    };
    out.extend_from_slice(&addr.port().to_le_bytes());
    out
}

/// What placing a new address did: the terrible address it pushed out, if
/// any; `Err` if its place was kept by another.
type Placed = Result<Option<(SocketAddr, Entry)>, ()>;

impl AddrBook {
    /// A book for a network on `port` (0: any port, and local addresses
    /// allowed: regtest), with a fresh secret key.
    pub fn new(port: u16) -> Self {
        let mut key = [0u8; 32];
        let _ = getrandom::getrandom(&mut key);
        AddrBook::with_key(port, key)
    }

    /// A book placing addresses by `key` (tests use a fixed one).
    pub fn with_key(port: u16, key: [u8; 32]) -> Self {
        AddrBook {
            entries: BTreeMap::new(),
            slots: BTreeMap::new(),
            collisions: BTreeMap::new(),
            key,
            allow_local: port == 0,
            port,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Addresses in the tried table.
    pub fn tried_len(&self) -> usize {
        self.entries.values().filter(|e| e.tried).count()
    }

    fn usable(&self, addr: &SocketAddr) -> bool {
        addr.port() != 0
            && (self.port == 0 || addr.port() == self.port)
            && (self.allow_local || is_routable(addr))
    }

    /// The keyed hash placements are made with: no outsider can work out
    /// where an address will land, so none can aim at a bucket.
    fn keyed(&self, parts: &[&[u8]]) -> u64 {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"KSTD/addrbook/v1");
        buf.extend_from_slice(&self.key);
        for part in parts {
            // Length-prefixed, so no two lists of parts hash alike.
            buf.extend_from_slice(&(part.len() as u32).to_le_bytes());
            buf.extend_from_slice(part);
        }
        let h = Hash256::sha256(&buf);
        let mut first = [0u8; 8];
        first.copy_from_slice(&h.as_bytes()[..8]);
        u64::from_le_bytes(first)
    }

    fn position(&self, tried: bool, bucket: u64, addr: &SocketAddr) -> Slot {
        let pos = self.keyed(&[
            b"pos",
            &[u8::from(tried)],
            &bucket.to_le_bytes(),
            &addr_bytes(addr),
        ]) % BUCKET_SLOTS;
        // Both fit: the bucket counts are under 2^16, the slots under 2^8.
        Slot {
            tried,
            bucket: bucket as u16,
            position: pos as u8,
        }
    }

    /// Where `addr`, heard of from `source` (a network group), goes in the
    /// new table: one of the source's few buckets, picked by the address's
    /// group.
    fn new_slot(&self, addr: &SocketAddr, source: &[u8]) -> Slot {
        let group = network_group(addr);
        let within = self.keyed(&[b"new1", &group, source]) % NEW_BUCKETS_PER_SOURCE;
        let bucket = self.keyed(&[b"new2", source, &within.to_le_bytes()]) % NEW_BUCKETS;
        self.position(false, bucket, addr)
    }

    /// Where `addr` goes in the tried table: one of its group's few buckets.
    fn tried_slot(&self, addr: &SocketAddr) -> Slot {
        let group = network_group(addr);
        let within = self.keyed(&[b"tried1", &addr_bytes(addr)]) % TRIED_BUCKETS_PER_GROUP;
        let bucket = self.keyed(&[b"tried2", &group, &within.to_le_bytes()]) % TRIED_BUCKETS;
        self.position(true, bucket, addr)
    }

    /// Not worth keeping: unheard of for 30 days, or never reached after
    /// several tries.
    fn is_terrible(e: &Entry, now: u64) -> bool {
        now.saturating_sub(e.seen) > FORGET_SECS
            || (e.last_success == 0 && e.failures >= DROP_UNTRIED)
            || e.failures >= DROP_TRIED
    }

    /// Removes `addr` from the book, its place and any collision.
    fn remove(&mut self, addr: &SocketAddr) -> Option<Entry> {
        let entry = self.entries.remove(addr)?;
        if self.slots.get(&entry.slot) == Some(addr) {
            self.slots.remove(&entry.slot);
        }
        self.collisions.remove(addr);
        Some(entry)
    }

    /// Puts a new address in its new-table place: free, or holding a
    /// terrible new address, which goes and is returned. `Err` if the place
    /// is kept by another.
    fn place_new(&mut self, addr: SocketAddr, mut entry: Entry, now: u64) -> Placed {
        let slot = self.new_slot(&addr, &entry.source);
        let mut evicted = None;
        if let Some(holder) = self.slots.get(&slot).copied() {
            let keep = self
                .entries
                .get(&holder)
                .is_some_and(|h| h.tried || !Self::is_terrible(h, now));
            if keep {
                return Err(());
            }
            evicted = self.remove(&holder).map(|e| (holder, e));
        }
        entry.tried = false;
        entry.slot = slot;
        self.slots.insert(slot, addr);
        self.entries.insert(addr, entry);
        Ok(evicted)
    }

    /// Adds addresses a peer passed on from others: their times are put
    /// back by two hours first (review M1).
    pub fn add_relayed(
        &mut self,
        addrs: &[NetAddr],
        source: &SocketAddr,
        now: u64,
    ) -> Vec<NetAddr> {
        let penalised: Vec<NetAddr> = addrs
            .iter()
            .map(|a| NetAddr {
                addr: a.addr,
                seen: a.seen.min(now).saturating_sub(RELAY_PENALTY_SECS),
            })
            .collect();
        self.add(&penalised, source, now)
    }

    /// Adds addresses `source` told us of. Returns those that were new, for
    /// passing on. Each group, each source and the whole book stay within
    /// their caps, and each address only takes its own place in the new
    /// table; an address already held only has its time moved on.
    pub fn add(&mut self, addrs: &[NetAddr], source: &SocketAddr, now: u64) -> Vec<NetAddr> {
        let source = network_group(source);
        let mut added = Vec::new();
        // Counted once per call, then kept up to date (review L1).
        let mut per_group: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
        let mut from_source = 0usize;
        for (k, e) in &self.entries {
            *per_group.entry(network_group(k)).or_default() += 1;
            if !e.tried && e.source == source {
                from_source += 1;
            }
        }
        let forget = |gone: &SocketAddr,
                      entry: &Entry,
                      per_group: &mut BTreeMap<Vec<u8>, usize>,
                      from_source: &mut usize| {
            if let Some(n) = per_group.get_mut(&network_group(gone)) {
                *n = n.saturating_sub(1);
            }
            if !entry.tried && entry.source == source {
                *from_source = from_source.saturating_sub(1);
            }
        };
        for a in addrs {
            // A time in the future is taken as now; one too old, ignored.
            let seen = a.seen.min(now);
            if !self.usable(&a.addr) || now.saturating_sub(seen) > FORGET_SECS {
                continue;
            }
            if let Some(e) = self.entries.get_mut(&a.addr) {
                e.seen = e.seen.max(seen);
                continue;
            }
            let group = network_group(&a.addr);
            if per_group.get(&group).copied().unwrap_or(0) >= MAX_PER_GROUP
                || from_source >= MAX_PER_SOURCE
            {
                continue;
            }
            let entry = Entry {
                seen,
                source: source.clone(),
                tried: false,
                failures: 0,
                last_try: 0,
                last_success: 0,
                slot: Slot {
                    tried: false,
                    bucket: 0,
                    position: 0,
                },
            };
            if let Ok(evicted) = self.place_new(a.addr, entry, now) {
                if let Some((gone, entry)) = evicted {
                    forget(&gone, &entry, &mut per_group, &mut from_source);
                }
                *per_group.entry(group).or_default() += 1;
                from_source += 1;
                added.push(NetAddr { addr: a.addr, seen });
            }
        }
        added
    }

    /// Forgets addresses not heard of for 30 days.
    pub fn expire(&mut self, now: u64) {
        let old: Vec<SocketAddr> = self
            .entries
            .iter()
            .filter(|(_, e)| now.saturating_sub(e.seen) > FORGET_SECS)
            .map(|(k, _)| *k)
            .collect();
        for addr in old {
            self.remove(&addr);
        }
    }

    /// A connection to `addr` worked: it moves to the tried table. If its
    /// tried place is held by another address, it waits as a collision
    /// until that one has been tested ([`AddrBook::resolve_collisions`]).
    pub fn good(&mut self, addr: &SocketAddr, now: u64) {
        if !self.usable(addr) {
            return;
        }
        if !self.entries.contains_key(addr) {
            let entry = Entry {
                seen: now,
                source: network_group(addr),
                tried: false,
                failures: 0,
                last_try: now,
                last_success: now,
                slot: Slot {
                    tried: false,
                    bucket: 0,
                    position: 0,
                },
            };
            // Its new place may be kept by another; it can still go
            // straight to tried below.
            if self.place_new(*addr, entry.clone(), now).is_err() {
                let slot = self.tried_slot(addr);
                if self.slots.contains_key(&slot) {
                    return;
                }
                self.entries.insert(*addr, Entry { slot, ..entry });
                self.slots.insert(slot, *addr);
            }
        }
        let Some(e) = self.entries.get_mut(addr) else {
            return;
        };
        e.failures = 0;
        e.seen = now;
        e.last_try = now;
        e.last_success = now;
        if e.tried {
            return;
        }
        let target = self.tried_slot(addr);
        match self.slots.get(&target).copied() {
            Some(holder) if holder != *addr => {
                if self.collisions.len() < MAX_COLLISIONS {
                    self.collisions.entry(*addr).or_insert(now);
                }
            }
            _ => self.promote(addr, target),
        }
    }

    /// The outbound peers connected now are working: their last success is
    /// now, so a collision can't push out a long-lived peer that no feeler
    /// tests because it is connected (review M4).
    pub fn still_connected(&mut self, peers: &[SocketAddr], now: u64) {
        for addr in peers {
            if let Some(e) = self.entries.get_mut(addr) {
                e.last_success = now;
                e.seen = now;
            }
        }
    }

    /// Moves `addr` (in the new table) to `target`, a free tried place.
    fn promote(&mut self, addr: &SocketAddr, target: Slot) {
        let Some(e) = self.entries.get_mut(addr) else {
            return;
        };
        let old = e.slot;
        e.slot = target;
        e.tried = true;
        if self.slots.get(&old) == Some(addr) {
            self.slots.remove(&old);
        }
        self.slots.insert(target, *addr);
        self.collisions.remove(addr);
    }

    /// Settles waiting collisions: a holder that worked lately keeps its
    /// place (the newcomer stays in the new table); one whose test failed,
    /// or wasn't tested within the window, goes back to the new table and
    /// the newcomer takes its place.
    pub fn resolve_collisions(&mut self, now: u64) {
        let waiting: Vec<(SocketAddr, u64)> =
            self.collisions.iter().map(|(a, t)| (*a, *t)).collect();
        for (addr, since) in waiting {
            let Some(entry) = self.entries.get(&addr) else {
                self.collisions.remove(&addr);
                continue;
            };
            if entry.tried {
                self.collisions.remove(&addr);
                continue;
            }
            let target = self.tried_slot(&addr);
            let Some(holder) = self.slots.get(&target).copied() else {
                self.promote(&addr, target);
                continue;
            };
            let Some(h) = self.entries.get(&holder).cloned() else {
                self.slots.remove(&target);
                self.promote(&addr, target);
                continue;
            };
            if now.saturating_sub(h.last_success) < RECENT_SUCCESS_SECS {
                // The holder worked lately: it keeps its place.
                self.collisions.remove(&addr);
                continue;
            }
            let tried_lately =
                h.last_try >= since && now.saturating_sub(h.last_try) < TEST_WINDOW_SECS;
            let replace = if tried_lately {
                // Tested since the collision: replaced only once the test
                // has had time to finish and didn't succeed (review M3).
                now.saturating_sub(h.last_try) >= TEST_TIME_SECS
            } else {
                // Not tested within the window: replaced.
                now.saturating_sub(since) >= TEST_WINDOW_SECS
            };
            if replace {
                // Out of tried, back to new if its new place is free.
                self.remove(&holder);
                let _ = self.place_new(holder, h, now);
                self.promote(&addr, target);
            }
        }
    }

    /// An address to test with a short feeler connection: first the holder
    /// of a place a collision waits for (test-before-evict), then a random
    /// new address that is ready to be tried. Feelers move working
    /// addresses into the tried table without using an outbound slot for
    /// long.
    pub fn feeler(
        &self,
        connected: &BTreeSet<SocketAddr>,
        now: u64,
        pick: u64,
        v6: bool,
    ) -> Option<SocketAddr> {
        let ready = |k: &SocketAddr, e: &Entry| {
            dialable(k, v6)
                && !connected.contains(k)
                && now.saturating_sub(e.last_try) >= RETRY_SECS * u64::from(e.failures.max(1))
        };
        for addr in self.collisions.keys() {
            let Some(holder) = self.slots.get(&self.tried_slot(addr)) else {
                continue;
            };
            if let Some(h) = self.entries.get(holder) {
                if ready(holder, h) {
                    return Some(*holder);
                }
            }
        }
        let untried: Vec<SocketAddr> = self
            .entries
            .iter()
            .filter(|(k, e)| !e.tried && ready(k, e))
            .map(|(k, _)| *k)
            .collect();
        if untried.is_empty() {
            return None;
        }
        Some(untried[(pick % untried.len() as u64) as usize])
    }

    /// An attempt on `addr` is starting: counted as failed until
    /// [`AddrBook::good`] says otherwise, and dropped after too many.
    pub fn attempt(&mut self, addr: &SocketAddr, now: u64) {
        let Some(e) = self.entries.get_mut(addr) else {
            return;
        };
        e.failures = e.failures.saturating_add(1);
        e.last_try = now;
        let limit = if e.tried { DROP_TRIED } else { DROP_UNTRIED };
        if e.failures > limit {
            self.remove(addr);
        }
    }

    /// An address to dial: not connected, not in a network group already
    /// dialled, not tried too recently; a tried one or an untried one about
    /// equally often. `pick` chooses among candidates (random in use).
    /// IPv6 addresses only when `v6` (this computer has an IPv6 route, ADR
    /// 0121): without one, dialling them only spends the attempt.
    pub fn pick(
        &self,
        connected: &BTreeSet<SocketAddr>,
        groups: &BTreeSet<Vec<u8>>,
        now: u64,
        pick: u64,
        v6: bool,
    ) -> Option<SocketAddr> {
        let ready = |(k, e): &(&SocketAddr, &Entry)| {
            dialable(k, v6)
                && !connected.contains(k)
                && !groups.contains(&network_group(k))
                && now.saturating_sub(e.last_try) >= RETRY_SECS * u64::from(e.failures)
        };
        let tried: Vec<SocketAddr> = self
            .entries
            .iter()
            .filter(|p| p.1.tried && ready(p))
            .map(|(k, _)| *k)
            .collect();
        let untried: Vec<SocketAddr> = self
            .entries
            .iter()
            .filter(|p| !p.1.tried && ready(p))
            .map(|(k, _)| *k)
            .collect();
        let from = match (tried.is_empty(), untried.is_empty()) {
            (true, true) => return None,
            (false, true) => &tried,
            (true, false) => &untried,
            _ if pick & 1 == 0 => &tried,
            _ => &untried,
        };
        // Fewer than 2^32 entries, so the index fits.
        Some(from[((pick >> 1) % from.len() as u64) as usize])
    }

    /// Up to `max` addresses seen within the week, in an order `seed`
    /// shuffles, for answering `GetAddr`.
    pub fn sample(&self, max: usize, now: u64, seed: u64) -> Vec<NetAddr> {
        let mut fresh: Vec<NetAddr> = self
            .entries
            .iter()
            .filter(|(_, e)| now.saturating_sub(e.seen) <= SHARE_SECS)
            .map(|(k, e)| NetAddr {
                addr: *k,
                seen: e.seen - e.seen % SHARE_ROUNDING_SECS,
            })
            .collect();
        // A small deterministic shuffle from `seed` (xorshift): order only.
        let mut x = seed | 1;
        for i in (1..fresh.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            fresh.swap(i, (x % (i as u64 + 1)) as usize);
        }
        fresh.truncate(max);
        fresh
    }

    /// Reads a saved book; a missing or unreadable file gives an empty one
    /// (it holds only what peers can tell us again). A book saved before
    /// ADR 0108 (no key) is read too, and placed afresh under a new key.
    pub fn load(path: &Path, port: u16, now: u64) -> Self {
        let mut book = AddrBook::new(port);
        if std::fs::metadata(path).map_or(true, |m| m.len() > MAX_FILE_BYTES) {
            return book;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return book;
        };
        let saved: Vec<Saved> = if bytes.starts_with(FILE_MAGIC) && bytes.len() >= 36 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes[4..36]);
            book = AddrBook::with_key(port, key);
            let mut r = Reader::new(&bytes[36..]);
            match r.vec::<Saved>(MAX_ENTRIES) {
                Ok(saved) => saved,
                Err(_) => return AddrBook::new(port),
            }
        } else {
            let mut r = Reader::new(&bytes);
            match r.vec::<SavedV1>(MAX_ENTRIES) {
                Ok(saved) => saved.into_iter().map(Saved::from).collect(),
                Err(_) => return book,
            }
        };
        // Tried ones first, so they get their tried places before new
        // addresses take any new ones.
        let (tried, untried): (Vec<Saved>, Vec<Saved>) = saved.into_iter().partition(|s| s.tried);
        for s in tried.into_iter().chain(untried) {
            if !book.usable(&s.addr.addr)
                || now.saturating_sub(s.addr.seen) > FORGET_SECS
                || book.entries.contains_key(&s.addr.addr)
            {
                continue;
            }
            let entry = Entry {
                seen: s.addr.seen.min(now),
                source: s.source,
                tried: false,
                failures: s.failures,
                last_try: 0,
                last_success: s.last_success.min(now),
                slot: Slot {
                    tried: false,
                    bucket: 0,
                    position: 0,
                },
            };
            let addr = s.addr.addr;
            if s.tried {
                let slot = book.tried_slot(&addr);
                if let std::collections::btree_map::Entry::Vacant(free) = book.slots.entry(slot) {
                    free.insert(addr);
                    book.entries.insert(
                        addr,
                        Entry {
                            tried: true,
                            slot,
                            ..entry
                        },
                    );
                    continue;
                }
            }
            let _ = book.place_new(addr, entry, now);
        }
        book
    }

    /// Saves the book with its key: written beside it, then renamed over
    /// it. The file is the node's own (in its user-only data folder).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let saved: Vec<Saved> = self
            .entries
            .iter()
            .map(|(k, e)| Saved {
                addr: NetAddr {
                    addr: *k,
                    seen: e.seen,
                },
                source: e.source.clone(),
                tried: e.tried,
                failures: e.failures,
                last_success: e.last_success,
            })
            .collect();
        let mut out = Vec::new();
        out.extend_from_slice(FILE_MAGIC);
        out.extend_from_slice(&self.key);
        write_vec(&mut out, &saved);
        write_replacing(path, &out)
    }
}

/// Writes `bytes` beside `path`, then renames it over `path`.
fn write_replacing(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

/// Saves the outbound peers to dial first after a restart (anchors, as
/// Bitcoin's `anchors.dat`): whoever surrounds a node while it is down
/// still can't take the peers it had.
pub fn save_anchors(path: &Path, anchors: &[SocketAddr]) -> std::io::Result<()> {
    let list: Vec<NetAddr> = anchors
        .iter()
        .take(MAX_ANCHORS)
        .map(|a| NetAddr { addr: *a, seen: 0 })
        .collect();
    let mut out = Vec::new();
    write_vec(&mut out, &list);
    write_replacing(path, &out)
}

/// Reads the anchors saved at the last shutdown and empties the file, so
/// they are used once: an anchor that has gone isn't dialled forever.
pub fn take_anchors(path: &Path) -> Vec<SocketAddr> {
    if std::fs::metadata(path).map_or(true, |m| m.len() > 4_096) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let _ = save_anchors(path, &[]);
    let mut r = Reader::new(&bytes);
    r.vec::<NetAddr>(MAX_ANCHORS)
        .map(|list| list.into_iter().map(|a| a.addr).collect())
        .unwrap_or_default()
}

/// One saved entry.
struct Saved {
    addr: NetAddr,
    source: Vec<u8>,
    tried: bool,
    failures: u8,
    last_success: u64,
}

impl Encode for Saved {
    fn encode(&self, out: &mut Vec<u8>) {
        self.addr.encode(out);
        keystead_common::codec::write_bytes(out, &self.source);
        out.push(u8::from(self.tried));
        out.push(self.failures);
        self.last_success.encode(out);
    }
}

impl Decode for Saved {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Saved {
            addr: NetAddr::decode(r)?,
            source: r.bytes(17)?,
            tried: r.u8()? != 0,
            failures: r.u8()?,
            last_success: u64::decode(r)?,
        })
    }
}

/// One entry of a book saved before ADR 0108.
struct SavedV1 {
    addr: NetAddr,
    source: Vec<u8>,
    tried: bool,
    failures: u8,
}

impl Decode for SavedV1 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SavedV1 {
            addr: NetAddr::decode(r)?,
            source: r.bytes(17)?,
            tried: r.u8()? != 0,
            failures: r.u8()?,
        })
    }
}

impl From<SavedV1> for Saved {
    fn from(v1: SavedV1) -> Self {
        Saved {
            // A tried address from before counts as having worked then.
            last_success: if v1.tried { v1.addr.seen } else { 0 },
            addr: v1.addr,
            source: v1.source,
            tried: v1.tried,
            failures: v1.failures,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const KEY: [u8; 32] = [7; 32];

    fn book() -> AddrBook {
        AddrBook::with_key(29333, KEY)
    }

    fn at(ip: &str) -> NetAddr {
        NetAddr {
            addr: format!("{ip}:29333").parse().unwrap(),
            seen: NOW,
        }
    }

    fn sock(ip: &str) -> SocketAddr {
        at(ip).addr
    }

    fn source(ip: &str) -> SocketAddr {
        format!("{ip}:5000").parse().unwrap()
    }

    /// Every entry sits in its own place, and every place names its entry.
    fn assert_consistent(book: &AddrBook) {
        assert_eq!(book.slots.len(), book.entries.len());
        for (addr, e) in &book.entries {
            assert_eq!(book.slots.get(&e.slot), Some(addr), "{addr}");
            assert_eq!(e.slot.tried, e.tried);
            let expected = if e.tried {
                book.tried_slot(addr)
            } else {
                book.new_slot(addr, &e.source)
            };
            assert_eq!(e.slot, expected, "{addr} is out of its place");
        }
    }

    #[test]
    fn local_and_private_addresses_are_refused_except_on_regtest() {
        let mut book = book();
        let added = book.add(
            &[
                at("10.0.0.1"),
                at("192.168.1.2"),
                at("127.0.0.1"),
                at("100.64.0.1"),
                at("192.0.2.7"),
                at("[fd00::1]"),
                at("[fe80::1]"),
                at("8.8.8.8"),
                at("[2a00:1450::1]"),
            ],
            &source("1.2.3.4"),
            NOW,
        );
        let added: Vec<String> = added.iter().map(|a| a.addr.ip().to_string()).collect();
        assert_eq!(added, ["8.8.8.8", "2a00:1450::1"]);
        let mut regtest = AddrBook::with_key(0, KEY);
        assert_eq!(
            regtest
                .add(&[at("127.0.0.1")], &source("1.2.3.4"), NOW)
                .len(),
            1
        );
    }

    #[test]
    fn only_the_networks_port_is_taken_and_relayed_times_are_put_back() {
        let mut book = book();
        let other_port = NetAddr {
            addr: "8.8.8.8:25".parse().unwrap(),
            seen: NOW,
        };
        assert!(book.add(&[other_port], &source("1.2.3.4"), NOW).is_empty());
        let added = book.add_relayed(&[at("8.8.8.8")], &source("1.2.3.4"), NOW);
        assert_eq!(added[0].seen, NOW - RELAY_PENALTY_SECS);
        // Forgotten after 30 days.
        book.expire(NOW + FORGET_SECS + RELAY_PENALTY_SECS + 1);
        assert!(book.is_empty());
        assert!(book.slots.is_empty());
    }

    #[test]
    fn one_group_and_one_source_are_capped() {
        let mut book = book();
        // 100 addresses in one /16 from one source: one bucket of 64
        // places, and at most MAX_PER_GROUP kept.
        let one_group: Vec<NetAddr> = (0..100).map(|i| at(&format!("5.6.{i}.1"))).collect();
        book.add(&one_group, &source("1.2.3.4"), NOW);
        assert_eq!(book.len(), MAX_PER_GROUP);
        assert_consistent(&book);
        // 2,000 addresses in different groups from one source: capped.
        let mut book = AddrBook::with_key(29333, KEY);
        let spread: Vec<NetAddr> = (0..2_000u32)
            .map(|i| at(&format!("{}.{}.0.1", 11 + i / 200, i % 200)))
            .collect();
        book.add(&spread, &source("1.2.3.4"), NOW);
        assert_eq!(book.len(), MAX_PER_SOURCE);
        // ... all in the source's few buckets.
        let buckets: BTreeSet<u16> = book.entries.values().map(|e| e.slot.bucket).collect();
        assert!(buckets.len() as u64 <= NEW_BUCKETS_PER_SOURCE);
        // Another source can still add.
        assert_eq!(book.add(&[at("9.9.9.9")], &source("4.3.2.1"), NOW).len(), 1);
        assert_consistent(&book);
    }

    #[test]
    fn the_book_stays_bounded_and_keeps_tried_addresses() {
        let mut book = book();
        let tried = sock("8.8.8.8");
        book.good(&tried, NOW);
        for s in 0..20u32 {
            let addrs: Vec<NetAddr> = (0..400u32)
                .map(|i| at(&format!("{}.{}.{}.1", 11 + s, i / 200, i % 200)))
                .collect();
            book.add(&addrs, &source(&format!("200.{s}.0.1")), NOW);
        }
        assert!(book.len() <= MAX_ENTRIES);
        assert!(book.entries[&tried].tried);
        assert_consistent(&book);
    }

    #[test]
    fn placement_depends_on_the_secret_key() {
        let addrs: Vec<NetAddr> = (0..200u32)
            .map(|i| at(&format!("{}.{}.0.1", 11 + i / 50, i % 50)))
            .collect();
        let mut a = AddrBook::with_key(29333, [1; 32]);
        let mut b = AddrBook::with_key(29333, [2; 32]);
        a.add(&addrs, &source("1.2.3.4"), NOW);
        b.add(&addrs, &source("1.2.3.4"), NOW);
        let places = |book: &AddrBook| -> Vec<(SocketAddr, Slot)> {
            book.entries.iter().map(|(k, e)| (*k, e.slot)).collect()
        };
        assert_ne!(places(&a), places(&b));
        // Two fresh books get different keys.
        assert_ne!(AddrBook::new(29333).key, AddrBook::new(29333).key);
    }

    /// The eclipse case ADR 0084 left open: an attacker's addresses, from
    /// many network groups, passed on by many honest nodes. Each honest
    /// source reaches only its own few buckets, so the attacker's share of
    /// the new table stays bounded, and none of it reaches the tried table
    /// (only a connection that worked does).
    #[test]
    fn addresses_relayed_through_many_sources_cant_fill_the_tables() {
        let mut book = book();
        // The node's own good peers.
        let good: Vec<SocketAddr> = (0..30u32).map(|i| sock(&format!("60.{i}.0.1"))).collect();
        for g in &good {
            book.good(g, NOW);
        }
        let tried_before: Vec<SocketAddr> = book
            .entries
            .iter()
            .filter(|(_, e)| e.tried)
            .map(|(k, _)| *k)
            .collect();
        assert!(tried_before.len() >= 25, "{}", tried_before.len());
        // And addresses it heard of from honest nodes, not tried yet.
        let honest: Vec<NetAddr> = (0..200u32)
            .map(|i| at(&format!("{}.{}.0.1", 150 + i / 40, i % 40)))
            .collect();
        let mut heard = Vec::new();
        for (n, chunk) in honest.chunks(20).enumerate() {
            heard.extend(book.add(chunk, &source(&format!("80.{n}.0.1")), NOW));
        }
        assert!(heard.len() >= 150, "{}", heard.len());
        // 50 honest sources each pass on 1,000 attacker addresses in 100
        // groups.
        for s in 0..50u32 {
            let attack: Vec<NetAddr> = (0..1_000u32)
                .map(|i| {
                    at(&format!(
                        "{}.{}.{}.{}",
                        100 + i % 100,
                        s,
                        i / 100,
                        1 + s % 200
                    ))
                })
                .collect();
            book.add_relayed(&attack, &source(&format!("70.{s}.0.1")), NOW);
        }
        assert!(book.len() <= MAX_ENTRIES);
        // Every tried address is still one of ours.
        let tried_after: Vec<SocketAddr> = book
            .entries
            .iter()
            .filter(|(_, e)| e.tried)
            .map(|(k, _)| *k)
            .collect();
        assert_eq!(tried_after, tried_before);
        // No honest address heard of was pushed out (review H2): the flood
        // only filled its own sources' buckets.
        assert!(heard.iter().all(|a| book.entries.contains_key(&a.addr)));
        // Each source used only its own buckets.
        let mut per_source: BTreeMap<Vec<u8>, BTreeSet<u16>> = BTreeMap::new();
        for e in book.entries.values().filter(|e| !e.tried) {
            per_source
                .entry(e.source.clone())
                .or_default()
                .insert(e.slot.bucket);
        }
        assert!(per_source
            .values()
            .all(|b| b.len() as u64 <= NEW_BUCKETS_PER_SOURCE));
        assert_consistent(&book);
        // A pick is a tried (good) address about half the time.
        let nobody: BTreeSet<SocketAddr> = BTreeSet::new();
        let no_groups: BTreeSet<Vec<u8>> = BTreeSet::new();
        let ours = (0..200u64)
            .filter_map(|p| book.pick(&nobody, &no_groups, NOW, p, true))
            .filter(|a| good.contains(a))
            .count();
        assert!(ours >= 80, "{ours}");
    }

    /// An address whose tried place is taken by another tried address.
    fn colliding_with(book: &AddrBook, holder: &SocketAddr) -> SocketAddr {
        let target = book.tried_slot(holder);
        (0..u32::MAX)
            .map(|i| {
                sock(&format!(
                    "{}.{}.{}.{}",
                    1 + (i >> 24) % 200,
                    (i >> 16) & 255,
                    (i >> 8) & 255,
                    1 + (i & 127)
                ))
            })
            .find(|a| a != holder && book.tried_slot(a) == target)
            .unwrap()
    }

    #[test]
    fn a_tried_address_is_pushed_out_only_after_a_failed_test() {
        let mut book = book();
        let holder = sock("8.8.8.8");
        book.good(&holder, NOW);
        assert!(book.entries[&holder].tried);
        let newcomer = colliding_with(&book, &holder);
        book.add(
            &[NetAddr {
                addr: newcomer,
                seen: NOW,
            }],
            &source("1.2.3.4"),
            NOW,
        );
        // The newcomer works, but its tried place is held: it waits.
        book.good(&newcomer, NOW + 10);
        assert!(!book.entries[&newcomer].tried);
        assert!(book.collisions.contains_key(&newcomer));
        // The feeler tests the holder first.
        let none = BTreeSet::new();
        assert_eq!(
            book.feeler(&none, NOW + RETRY_SECS + 10, 0, true),
            Some(holder)
        );
        // The holder answered lately: it keeps its place.
        book.resolve_collisions(NOW + 20);
        assert!(book.entries[&holder].tried);
        assert!(!book.entries[&newcomer].tried);
        assert!(book.collisions.is_empty());
        assert_consistent(&book);

        // Later the newcomer works again and the holder's test fails: the
        // newcomer takes the place and the holder goes back to new.
        let later = NOW + RECENT_SUCCESS_SECS + 100;
        book.good(&newcomer, later);
        assert!(book.collisions.contains_key(&newcomer));
        book.attempt(&holder, later + 1);
        // While the test may still be connecting, nothing is judged
        // (review M3) ...
        book.resolve_collisions(later + 2);
        assert!(book.entries[&holder].tried);
        // ... once it had time and didn't succeed, the holder goes.
        book.resolve_collisions(later + 1 + TEST_TIME_SECS);
        assert!(book.entries[&newcomer].tried);
        assert!(book.entries.get(&holder).is_none_or(|e| !e.tried));
        assert_consistent(&book);
    }

    #[test]
    fn an_untested_holder_goes_after_the_test_window() {
        let mut book = book();
        let holder = sock("8.8.8.8");
        book.good(&holder, NOW);
        let newcomer = colliding_with(&book, &holder);
        let later = NOW + RECENT_SUCCESS_SECS + 100;
        book.good(&newcomer, later);
        // Within the window nothing changes ...
        book.resolve_collisions(later + TEST_WINDOW_SECS - 1);
        assert!(book.entries[&holder].tried);
        // ... after it, the newcomer takes the place.
        book.resolve_collisions(later + TEST_WINDOW_SECS);
        assert!(book.entries[&newcomer].tried);
        assert_consistent(&book);
    }

    /// A peer connected for hours is never tested by a feeler, so being
    /// connected counts as working (review M4).
    #[test]
    fn a_connected_holder_keeps_its_place() {
        let mut book = book();
        let holder = sock("8.8.8.8");
        book.good(&holder, NOW);
        let newcomer = colliding_with(&book, &holder);
        let later = NOW + RECENT_SUCCESS_SECS + 100;
        book.good(&newcomer, later);
        book.still_connected(&[holder], later + 10);
        book.resolve_collisions(later + TEST_WINDOW_SECS);
        assert!(book.entries[&holder].tried);
        assert!(!book.entries[&newcomer].tried);
        assert_consistent(&book);
    }

    #[test]
    fn picks_avoid_connected_addresses_and_used_groups_and_back_off() {
        let mut book = book();
        book.add(&[at("8.8.8.8"), at("9.9.9.9")], &source("1.2.3.4"), NOW);
        let a = sock("8.8.8.8");
        let b = sock("9.9.9.9");
        let none = BTreeSet::new();
        let connected: BTreeSet<SocketAddr> = [a].into();
        for pick in 0..10 {
            assert_eq!(book.pick(&connected, &none, NOW, pick, true), Some(b));
        }
        let groups: BTreeSet<Vec<u8>> = [network_group(&b)].into();
        assert_eq!(book.pick(&connected, &groups, NOW, 0, true), None);
        // A failed attempt waits before the next.
        book.attempt(&b, NOW);
        assert_eq!(book.pick(&connected, &none, NOW + 1, 0, true), None);
        assert_eq!(
            book.pick(&connected, &none, NOW + RETRY_SECS, 0, true),
            Some(b)
        );
        // Too many failures: dropped.
        for _ in 0..DROP_UNTRIED {
            book.attempt(&b, NOW);
        }
        assert!(!book.entries.contains_key(&b));
        // A success resets the count and marks it tried.
        book.attempt(&a, NOW);
        book.good(&a, NOW);
        assert!(book.entries[&a].tried && book.entries[&a].failures == 0);
        assert_consistent(&book);
    }

    /// ADR 0121: a computer where IPv6 doesn't work dials no IPv6 address,
    /// as a peer or as a feeler (review M1: a failed feeler would count
    /// against the address until it was dropped); one where it works
    /// dials both families. An IPv4-mapped address is IPv4.
    #[test]
    fn ipv6_addresses_are_dialled_only_where_ipv6_works() {
        let mut book = book();
        book.add(&[at("[2a00:1450::1]")], &source("1.2.3.4"), NOW);
        let nobody: BTreeSet<SocketAddr> = BTreeSet::new();
        let no_groups: BTreeSet<Vec<u8>> = BTreeSet::new();
        assert_eq!(book.pick(&nobody, &no_groups, NOW, 0, false), None);
        let later = NOW + RETRY_SECS;
        assert_eq!(book.feeler(&nobody, later, 0, false), None);
        assert_eq!(
            book.pick(&nobody, &no_groups, NOW, 0, true),
            Some(sock("[2a00:1450::1]"))
        );
        assert_eq!(
            book.feeler(&nobody, later, 0, true),
            Some(sock("[2a00:1450::1]"))
        );
        book.add(&[at("8.8.8.8")], &source("1.2.3.4"), NOW);
        for pick in 0..10 {
            assert_eq!(
                book.pick(&nobody, &no_groups, NOW, pick, false),
                Some(sock("8.8.8.8"))
            );
            assert_eq!(
                book.feeler(&nobody, later, pick, false),
                Some(sock("8.8.8.8"))
            );
        }
        assert!(dialable(&sock("[::ffff:8.8.4.4]"), false));
        assert!(!dialable(&sock("[2a00:1450::1]"), false));
    }

    #[test]
    fn samples_are_recent_and_bounded() {
        let mut book = book();
        let addrs: Vec<NetAddr> = (0..50u32)
            .map(|i| at(&format!("{}.1.0.1", 11 + i)))
            .collect();
        book.add(&addrs, &source("1.2.3.4"), NOW);
        let held = book.len();
        assert!(held >= 40, "{held}");
        let mut old = at("99.1.0.1");
        old.seen = NOW - SHARE_SECS - 1;
        book.add(&[old], &source("1.2.3.4"), NOW);
        let sample = book.sample(1_000, NOW, 7);
        assert_eq!(sample.len(), held);
        assert!(!sample.contains(&old));
        assert_eq!(book.sample(10, NOW, 7).len(), 10);
        // Times are rounded, so an answer doesn't date our connections.
        assert!(sample.iter().all(|a| a.seen % SHARE_ROUNDING_SECS == 0));
        assert_ne!(book.sample(held, NOW, 1), book.sample(held, NOW, 2));
    }

    /// Everything but when each was last tried (a restart may try at once).
    fn shape(b: &AddrBook) -> Vec<(SocketAddr, u64, bool, u8, Slot)> {
        b.entries
            .iter()
            .map(|(k, e)| (*k, e.seen, e.tried, e.failures, e.slot))
            .collect()
    }

    #[test]
    fn the_book_is_saved_and_read_back_with_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peers.dat");
        let mut book = AddrBook::new(29333);
        book.add(
            &[at("8.8.8.8"), at("[2a00:1450::1]")],
            &source("1.2.3.4"),
            NOW,
        );
        book.good(&sock("9.9.9.9"), NOW);
        book.save(&path).unwrap();
        let back = AddrBook::load(&path, 29333, NOW);
        assert_eq!(back.key, book.key);
        assert_eq!(shape(&back), shape(&book));
        assert_consistent(&back);
        // A damaged file reads as empty.
        std::fs::write(&path, b"\xff\xff\xff").unwrap();
        assert!(AddrBook::load(&path, 29333, NOW).is_empty());
        let mut bad = FILE_MAGIC.to_vec();
        bad.extend_from_slice(&[0; 32]);
        bad.extend_from_slice(b"\xff\xff");
        std::fs::write(&path, bad).unwrap();
        assert!(AddrBook::load(&path, 29333, NOW).is_empty());
    }

    #[test]
    fn a_book_saved_before_the_buckets_is_read_and_placed() {
        struct V1 {
            addr: NetAddr,
            tried: bool,
        }
        impl Encode for V1 {
            fn encode(&self, out: &mut Vec<u8>) {
                self.addr.encode(out);
                keystead_common::codec::write_bytes(out, &network_group(&source("1.2.3.4")));
                out.push(u8::from(self.tried));
                out.push(0);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peers.dat");
        let old = vec![
            V1 {
                addr: at("8.8.8.8"),
                tried: true,
            },
            V1 {
                addr: at("9.9.9.9"),
                tried: false,
            },
        ];
        let mut out = Vec::new();
        write_vec(&mut out, &old);
        std::fs::write(&path, out).unwrap();
        let book = AddrBook::load(&path, 29333, NOW);
        assert_eq!(book.len(), 2);
        assert!(book.entries[&sock("8.8.8.8")].tried);
        assert!(!book.entries[&sock("9.9.9.9")].tried);
        assert_consistent(&book);
    }

    #[test]
    fn anchors_are_used_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("anchors.dat");
        assert!(take_anchors(&path).is_empty());
        let peers = [sock("8.8.8.8"), sock("9.9.9.9"), sock("1.1.1.1")];
        save_anchors(&path, &peers).unwrap();
        assert_eq!(take_anchors(&path), peers[..MAX_ANCHORS].to_vec());
        assert!(take_anchors(&path).is_empty());
    }
}
