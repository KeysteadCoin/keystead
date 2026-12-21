//! Delegation state in the node's store (`docs/spec/delegation.md` §3).
//!
//! The state lives in [`Column::Delegation`]. While blocks are connected or
//! disconnected it changes in a [`DelegOverlay`], written in the same atomic
//! write as the coin set. Each block records what it changed in two phases,
//! each a [`DelegChanges`] with old and new values:
//! - **votes:** seats recorded for its parent, the epoch boundary, the
//!   snapshot. A cancellation of the block never touches these;
//! - **body:** its transactions' records and the stakes they spend. A
//!   cancellation reverts these, and a restore writes them back.

use std::cell::RefCell;
use std::collections::BTreeMap;

use keystead_common::codec::write_vec;
use keystead_common::{Decode, DecodeError, Encode, Reader};
use keystead_consensus::delegation::{DelegMeta, DelegView, MapEntry, NodeKey, NodeState};
use keystead_consensus::OutPoint;

use crate::store::{Column, Store, StoreError, WriteOp};

const NODE: u8 = b'n';
const ENTRY: u8 = b'e';
const TOMB: u8 = b't';
const META: &[u8] = b"m";
/// Upper bound on changed keys of one kind in one phase, to bound decoding:
/// every unspent stake's entry can change at one boundary.
const MAX_CHANGES: usize = 10_000_000;

fn node_key(key: &NodeKey) -> Vec<u8> {
    let mut k = vec![NODE];
    k.extend_from_slice(key);
    k
}

fn entry_key(stake: &OutPoint) -> Vec<u8> {
    let mut k = vec![ENTRY];
    stake.encode(&mut k);
    k
}

fn tomb_key(key: &NodeKey) -> Vec<u8> {
    let mut k = vec![TOMB];
    k.extend_from_slice(key);
    k
}

/// Pending changes on top of the store. `None` marks a deletion.
#[derive(Clone, Debug, Default)]
pub struct DelegOverlay {
    pub nodes: BTreeMap<NodeKey, Option<NodeState>>,
    pub entries: BTreeMap<OutPoint, Option<MapEntry>>,
    pub tombs: BTreeMap<NodeKey, Option<u32>>,
    pub meta: Option<DelegMeta>,
}

impl DelegOverlay {
    /// The writes that put this overlay into the store.
    pub fn into_ops(self, ops: &mut Vec<WriteOp>) {
        for (key, node) in self.nodes {
            ops.push(match node {
                Some(n) => WriteOp::Put(Column::Delegation, node_key(&key), n.to_bytes()),
                None => WriteOp::Delete(Column::Delegation, node_key(&key)),
            });
        }
        for (stake, entry) in self.entries {
            ops.push(match entry {
                Some(e) => WriteOp::Put(Column::Delegation, entry_key(&stake), e.to_bytes()),
                None => WriteOp::Delete(Column::Delegation, entry_key(&stake)),
            });
        }
        for (key, seq) in self.tombs {
            ops.push(match seq {
                Some(s) => WriteOp::Put(Column::Delegation, tomb_key(&key), s.to_bytes()),
                None => WriteOp::Delete(Column::Delegation, tomb_key(&key)),
            });
        }
        if let Some(meta) = self.meta {
            ops.push(WriteOp::Put(
                Column::Delegation,
                META.to_vec(),
                meta.to_bytes(),
            ));
        }
    }

    /// Writes `changes`' old values (`forward` false) or new values.
    pub fn apply(&mut self, changes: &DelegChanges, forward: bool) {
        fn pick<T: Clone>(old: &T, new: &T, forward: bool) -> T {
            if forward { new } else { old }.clone()
        }
        for (key, old, new) in &changes.nodes {
            self.nodes.insert(*key, pick(old, new, forward));
        }
        for (stake, old, new) in &changes.entries {
            self.entries.insert(*stake, pick(old, new, forward));
        }
        for (key, old, new) in &changes.tombs {
            self.tombs.insert(*key, pick(old, new, forward));
        }
        if let Some((old, new)) = &changes.meta {
            self.meta = Some(pick(old, new, forward));
        }
    }
}

/// What one phase of one block changed: each key's value before and after.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelegChanges {
    pub nodes: Vec<(NodeKey, Option<NodeState>, Option<NodeState>)>,
    pub entries: Vec<(OutPoint, Option<MapEntry>, Option<MapEntry>)>,
    pub tombs: Vec<(NodeKey, Option<u32>, Option<u32>)>,
    pub meta: Option<(DelegMeta, DelegMeta)>,
}

impl DelegChanges {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
            && self.entries.is_empty()
            && self.tombs.is_empty()
            && self.meta.is_none()
    }
}

fn encode_opt<T: Encode>(out: &mut Vec<u8>, value: &Option<T>) {
    match value {
        Some(v) => {
            out.push(1);
            v.encode(out);
        }
        None => out.push(0),
    }
}

fn decode_opt<T: Decode>(r: &mut Reader<'_>) -> Result<Option<T>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(T::decode(r)?)),
        _ => Err(DecodeError::Invalid("option flag")),
    }
}

struct Change<K, V>(K, Option<V>, Option<V>);

impl<K: Encode, V: Encode> Encode for Change<K, V> {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        encode_opt(out, &self.1);
        encode_opt(out, &self.2);
    }
}

impl<K: Decode, V: Decode> Decode for Change<K, V> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Change(K::decode(r)?, decode_opt(r)?, decode_opt(r)?))
    }
}

impl Encode for DelegChanges {
    fn encode(&self, out: &mut Vec<u8>) {
        let nodes: Vec<Change<NodeKey, NodeState>> = self
            .nodes
            .iter()
            .map(|(k, o, n)| Change(*k, o.clone(), n.clone()))
            .collect();
        write_vec(out, &nodes);
        let entries: Vec<Change<OutPoint, MapEntry>> = self
            .entries
            .iter()
            .map(|(k, o, n)| Change(*k, *o, *n))
            .collect();
        write_vec(out, &entries);
        let tombs: Vec<Change<NodeKey, u32>> = self
            .tombs
            .iter()
            .map(|(k, o, n)| Change(*k, *o, *n))
            .collect();
        write_vec(out, &tombs);
        match &self.meta {
            Some((old, new)) => {
                out.push(1);
                old.encode(out);
                new.encode(out);
            }
            None => out.push(0),
        }
    }
}

impl Decode for DelegChanges {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let nodes: Vec<Change<NodeKey, NodeState>> = r.vec(MAX_CHANGES)?;
        let entries: Vec<Change<OutPoint, MapEntry>> = r.vec(MAX_CHANGES)?;
        let tombs: Vec<Change<NodeKey, u32>> = r.vec(MAX_CHANGES)?;
        let meta = match r.u8()? {
            0 => None,
            1 => Some((DelegMeta::decode(r)?, DelegMeta::decode(r)?)),
            _ => return Err(DecodeError::Invalid("meta flag")),
        };
        Ok(DelegChanges {
            nodes: nodes.into_iter().map(|c| (c.0, c.1, c.2)).collect(),
            entries: entries.into_iter().map(|c| (c.0, c.1, c.2)).collect(),
            tombs: tombs.into_iter().map(|c| (c.0, c.1, c.2)).collect(),
            meta,
        })
    }
}

/// The delegation state as stored, read whole and decoded, in key order.
#[derive(Default)]
struct Stored {
    nodes: BTreeMap<NodeKey, NodeState>,
    entries: BTreeMap<OutPoint, MapEntry>,
    tombs: BTreeMap<NodeKey, u32>,
}

fn read_stored(store: &dyn Store) -> Result<Stored, StoreError> {
    let bad = |what: &str| StoreError(format!("corrupt delegation {what}"));
    let mut stored = Stored::default();
    for (key, value) in store.scan(Column::Delegation)? {
        match key.split_first() {
            Some((&NODE, rest)) => {
                let k: NodeKey = rest.try_into().map_err(|_| bad("node key"))?;
                stored
                    .nodes
                    .insert(k, NodeState::from_bytes(&value).map_err(|_| bad("node"))?);
            }
            Some((&ENTRY, rest)) => {
                let stake = OutPoint::from_bytes(rest).map_err(|_| bad("entry key"))?;
                stored.entries.insert(
                    stake,
                    MapEntry::from_bytes(&value).map_err(|_| bad("entry"))?,
                );
            }
            Some((&TOMB, rest)) => {
                let k: NodeKey = rest.try_into().map_err(|_| bad("tomb key"))?;
                stored
                    .tombs
                    .insert(k, u32::from_bytes(&value).map_err(|_| bad("tomb"))?);
            }
            _ => {}
        }
    }
    Ok(stored)
}

/// The delegation state as `store` plus `overlay`, recording the first
/// value seen of every key it changes, so the phase's [`DelegChanges`] can
/// be taken at the end. A store read error, or a value that doesn't
/// decode, is kept and reported by [`Self::finish`] (the consensus view's
/// reads can't fail), so the block is never judged on a partial read.
pub struct ChainDeleg<'a> {
    store: &'a dyn Store,
    overlay: &'a mut DelegOverlay,
    before: DelegOverlay,
    meta_before: Option<DelegMeta>,
    error: RefCell<Option<StoreError>>,
    /// The stored state, read whole the first time a full listing is
    /// needed: the store doesn't change while a phase runs (its writes go
    /// to the overlay), so one read serves every listing (review H2).
    stored: RefCell<Option<std::rc::Rc<Stored>>>,
}

impl<'a> ChainDeleg<'a> {
    pub fn new(store: &'a dyn Store, overlay: &'a mut DelegOverlay) -> Self {
        ChainDeleg {
            store,
            overlay,
            before: DelegOverlay::default(),
            meta_before: None,
            error: RefCell::new(None),
            stored: RefCell::new(None),
        }
    }

    fn fail(&self, e: StoreError) {
        self.error.borrow_mut().get_or_insert(e);
    }

    fn get<T: Decode>(&self, key: &[u8]) -> Option<T> {
        match self.store.get(Column::Delegation, key) {
            Ok(Some(bytes)) => T::from_bytes(&bytes)
                .map_err(|e| self.fail(StoreError(format!("corrupt delegation state: {e}"))))
                .ok(),
            Ok(None) => None,
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    fn stored(&self) -> std::rc::Rc<Stored> {
        if let Some(stored) = self.stored.borrow().as_ref() {
            return std::rc::Rc::clone(stored);
        }
        let stored = std::rc::Rc::new(read_stored(self.store).unwrap_or_else(|e| {
            self.fail(e);
            Stored::default()
        }));
        *self.stored.borrow_mut() = Some(std::rc::Rc::clone(&stored));
        stored
    }

    /// Undoes everything this view changed in the overlay: each key it
    /// touched goes back to the value it first read (review N1), so a
    /// failed trial costs its own changes, not a copy of the overlay.
    pub fn rollback(self) -> Result<(), StoreError> {
        if let Some(e) = self.error.into_inner() {
            return Err(e);
        }
        for (key, old) in self.before.nodes {
            self.overlay.nodes.insert(key, old);
        }
        for (stake, old) in self.before.entries {
            self.overlay.entries.insert(stake, old);
        }
        for (key, old) in self.before.tombs {
            self.overlay.tombs.insert(key, old);
        }
        if let Some(meta) = self.meta_before {
            self.overlay.meta = Some(meta);
        }
        Ok(())
    }

    /// The first store error met so far, if any (taken: a later
    /// [`Self::finish`] won't report it again).
    pub fn take_error(&self) -> Option<StoreError> {
        self.error.borrow_mut().take()
    }

    /// What this phase changed, or the first store error it met.
    pub fn finish(self) -> Result<DelegChanges, StoreError> {
        if let Some(e) = self.error.into_inner() {
            return Err(e);
        }
        let mut changes = DelegChanges::default();
        let current = |o: &Option<NodeState>| o.clone();
        for (key, old) in &self.before.nodes {
            let new = self.overlay.nodes.get(key).map(current).unwrap_or(None);
            if new != *old {
                changes.nodes.push((*key, old.clone(), new));
            }
        }
        for (stake, old) in &self.before.entries {
            let new = self.overlay.entries.get(stake).copied().flatten();
            if new != *old {
                changes.entries.push((*stake, *old, new));
            }
        }
        for (key, old) in &self.before.tombs {
            let new = self.overlay.tombs.get(key).copied().flatten();
            if new != *old {
                changes.tombs.push((*key, *old, new));
            }
        }
        if let (Some(old), Some(new)) = (self.meta_before, self.overlay.meta) {
            if old != new {
                changes.meta = Some((old, new));
            }
        }
        Ok(changes)
    }
}

impl DelegView for ChainDeleg<'_> {
    fn node(&self, key: &NodeKey) -> Option<NodeState> {
        if let Some(node) = self.overlay.nodes.get(key) {
            return node.clone();
        }
        self.get(&node_key(key))
    }

    fn set_node(&mut self, key: NodeKey, node: Option<NodeState>) {
        if !self.before.nodes.contains_key(&key) {
            let old = self.node(&key);
            self.before.nodes.insert(key, old);
        }
        self.overlay.nodes.insert(key, node);
    }

    fn entry(&self, stake: &OutPoint) -> Option<MapEntry> {
        if let Some(entry) = self.overlay.entries.get(stake) {
            return *entry;
        }
        self.get(&entry_key(stake))
    }

    fn set_entry(&mut self, stake: OutPoint, entry: Option<MapEntry>) {
        if !self.before.entries.contains_key(&stake) {
            let old = self.entry(&stake);
            self.before.entries.insert(stake, old);
        }
        self.overlay.entries.insert(stake, entry);
    }

    fn tomb(&self, key: &NodeKey) -> Option<u32> {
        if let Some(seq) = self.overlay.tombs.get(key) {
            return *seq;
        }
        self.get(&tomb_key(key))
    }

    fn set_tomb(&mut self, key: NodeKey, seq: Option<u32>) {
        if !self.before.tombs.contains_key(&key) {
            let old = self.tomb(&key);
            self.before.tombs.insert(key, old);
        }
        self.overlay.tombs.insert(key, seq);
    }

    fn meta(&self) -> DelegMeta {
        if let Some(meta) = self.overlay.meta {
            return meta;
        }
        self.get(META).unwrap_or_default()
    }

    fn set_meta(&mut self, meta: DelegMeta) {
        if self.meta_before.is_none() {
            self.meta_before = Some(self.meta());
        }
        self.overlay.meta = Some(meta);
    }

    fn all_nodes(&self) -> Vec<(NodeKey, NodeState)> {
        let mut nodes = self.stored().nodes.clone();
        for (key, node) in &self.overlay.nodes {
            match node {
                Some(n) => nodes.insert(*key, n.clone()),
                None => nodes.remove(key),
            };
        }
        nodes.into_iter().collect()
    }

    fn all_entries(&self) -> Vec<(OutPoint, MapEntry)> {
        let mut entries = self.stored().entries.clone();
        for (stake, entry) in &self.overlay.entries {
            match entry {
                Some(e) => entries.insert(*stake, *e),
                None => entries.remove(stake),
            };
        }
        entries.into_iter().collect()
    }

    fn all_tombs(&self) -> Vec<(NodeKey, u32)> {
        let mut tombs = self.stored().tombs.clone();
        for (key, seq) in &self.overlay.tombs {
            match seq {
                Some(s) => tombs.insert(*key, *s),
                None => tombs.remove(key),
            };
        }
        tombs.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;
    use keystead_common::{Amount, Hash256};
    use keystead_consensus::delegation::Pending;
    use keystead_consensus::LockHash;

    fn node(seq: u32) -> NodeState {
        NodeState {
            seq,
            reward_lock: LockHash([1; 32]),
            commission: 100,
            services: 0,
            address: vec![1, 2],
            pending_fields: None,
            pending_commission: None,
            new: false,
            retiring: false,
            active: true,
            met_min: Amount::from_units(5),
            grace_until: None,
            inactive_epochs: 0,
            seats: 0,
            carried: 0,
            degraded: false,
            degraded_epochs: 0,
        }
    }

    #[test]
    fn changes_record_old_and_new_and_undo_exactly() {
        let mut store = MemoryStore::default();
        let stake = OutPoint {
            txid: Hash256([4; 32]),
            vout: 300,
        };
        // Something already stored.
        let mut base = DelegOverlay::default();
        base.nodes.insert([2; 33], Some(node(1)));
        let mut ops = Vec::new();
        base.into_ops(&mut ops);
        store.write(ops).unwrap();

        let mut overlay = DelegOverlay::default();
        let mut view = ChainDeleg::new(&store, &mut overlay);
        view.set_node([2; 33], Some(node(2)));
        view.set_node([2; 33], Some(node(3)));
        view.set_node([3; 33], Some(node(1)));
        view.set_node([3; 33], None);
        view.set_entry(
            stake,
            Some(MapEntry {
                seq: 1,
                current: None,
                pending: Some(Pending::To([2; 33])),
            }),
        );
        view.set_tomb([5; 33], Some(4));
        view.set_meta(DelegMeta {
            min_self_stake: Amount::from_units(7),
            active_count: 1,
        });
        assert_eq!(view.all_nodes().len(), 1);
        let changes = view.finish().unwrap();
        // The node set and removed in one phase is no change at all.
        assert_eq!(changes.nodes, vec![([2; 33], Some(node(1)), Some(node(3)))]);
        assert_eq!(changes.entries.len(), 1);
        assert_eq!(changes.tombs, vec![([5; 33], None, Some(4))]);
        assert_eq!(
            DelegChanges::from_bytes(&changes.to_bytes()),
            Ok(changes.clone())
        );

        // A view rolled back leaves the overlay as it found it.
        let saved = overlay.clone();
        let mut trial = ChainDeleg::new(&store, &mut overlay);
        trial.set_node([2; 33], None);
        trial.set_node([8; 33], Some(node(9)));
        trial.set_tomb([5; 33], None);
        trial.set_meta(DelegMeta::default());
        trial.rollback().unwrap();
        let after = ChainDeleg::new(&store, &mut overlay);
        let reread = |v: &ChainDeleg<'_>| (v.all_nodes(), v.all_entries(), v.all_tombs(), v.meta());
        let mut saved_overlay = saved.clone();
        let original = ChainDeleg::new(&store, &mut saved_overlay);
        assert_eq!(reread(&after), reread(&original));
        drop(after);

        // Undo puts back exactly what was there.
        overlay.apply(&changes, false);
        let view = ChainDeleg::new(&store, &mut overlay);
        assert_eq!(view.node(&[2; 33]), Some(node(1)));
        assert_eq!(view.entry(&stake), None);
        assert_eq!(view.tomb(&[5; 33]), None);
        assert_eq!(view.meta(), DelegMeta::default());
    }
}
