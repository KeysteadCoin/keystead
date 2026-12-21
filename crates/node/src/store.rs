//! Key-value storage behind a small trait, so chain logic can be tested
//! against memory and run against RocksDB.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};

#[derive(Debug, thiserror::Error)]
#[error("storage error: {0}")]
pub struct StoreError(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Column {
    /// block hash -> block
    Blocks,
    /// block hash -> index entry (header, height, chain work, validity)
    Index,
    /// outpoint -> unspent output
    Utxo,
    /// block hash -> undo record (active-chain blocks only)
    Undo,
    /// singletons: tip, supply totals
    Meta,
    /// outpoint -> stake, for every unspent stake output. Kept in step with
    /// `Utxo` in the same atomic write, so voter snapshots never have to
    /// scan the whole coin set.
    Stakes,
    /// What light clients are served (header-v4 §5): each block's `Votes`
    /// reply and each voter period's `StakeDiff` and `StakeSet` pages,
    /// built when the block is connected (`crate::serve`).
    Serve,
    /// block hash -> its proof of work, for every stored block whose proof
    /// isn't native (multi-algo §2): served with its header, never deleted
    /// while the block is kept.
    Proofs,
    /// block hash -> the merged RandomX seed state after it (multi-algo
    /// §8.2), for blocks that name a merged seed; others point back to
    /// their latest such ancestor (`IndexEntry::last_merged`).
    Seeds,
    /// Delegation and service-node state (`docs/spec/delegation.md` §3):
    /// `n` + node key -> node, `e` + outpoint -> a stake's delegation,
    /// `t` + node key -> tombstone, `m` -> what the epoch needs. Kept in
    /// step with `Utxo` in the same atomic write.
    Delegation,
}

impl Column {
    const ALL: [Column; 10] = [
        Column::Blocks,
        Column::Index,
        Column::Utxo,
        Column::Undo,
        Column::Meta,
        Column::Stakes,
        Column::Serve,
        Column::Proofs,
        Column::Seeds,
        Column::Delegation,
    ];

    fn name(self) -> &'static str {
        match self {
            Column::Blocks => "blocks",
            Column::Index => "index",
            Column::Utxo => "utxo",
            Column::Undo => "undo",
            Column::Meta => "meta",
            Column::Stakes => "stakes",
            Column::Serve => "serve",
            Column::Proofs => "proofs",
            Column::Seeds => "seeds",
            Column::Delegation => "delegation",
        }
    }
}

pub type KeyValue = (Vec<u8>, Vec<u8>);

pub enum WriteOp {
    Put(Column, Vec<u8>, Vec<u8>),
    Delete(Column, Vec<u8>),
}

pub trait Store: Send {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;

    /// Applies all operations atomically: after a crash either every one is
    /// visible or none is.
    fn write(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError>;

    /// All entries of a column in key order.
    fn scan(&self, column: Column) -> Result<Vec<KeyValue>, StoreError>;

    /// A reader of stored blocks that needs no access to the store itself,
    /// so blocks are read for peers without the chain's lock (pentest F-15,
    /// ADR 0086 item 15). A block is stored under its own hash and never
    /// rewritten or deleted, so what such a reader returns is what the
    /// store holds. `None` (the default) has them read through the store.
    fn block_reader(&self) -> Option<Arc<dyn BlockReader>> {
        None
    }
}

/// Reads stored blocks by hash, alongside the store's own use.
pub trait BlockReader: Send + Sync {
    /// The bytes of the block stored under `hash`, if any.
    fn block_bytes(&self, hash: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;
}

type Entries = BTreeMap<(Column, Vec<u8>), Vec<u8>>;

/// A store in memory, for tests. Shared behind a lock of its own only so
/// it can offer a [`BlockReader`] as the RocksDB store does.
#[derive(Default)]
pub struct MemoryStore(Arc<RwLock<Entries>>);

impl MemoryStore {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Entries> {
        // A writer that panicked left no half-made change (each op is one
        // map call), so the data is still usable.
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }
}

impl Store for MemoryStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.read().get(&(column, key.to_vec())).cloned())
    }

    fn write(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        let mut entries = self.0.write().unwrap_or_else(|e| e.into_inner());
        for op in ops {
            match op {
                WriteOp::Put(c, k, v) => {
                    entries.insert((c, k), v);
                }
                WriteOp::Delete(c, k) => {
                    entries.remove(&(c, k));
                }
            }
        }
        Ok(())
    }

    fn scan(&self, column: Column) -> Result<Vec<KeyValue>, StoreError> {
        Ok(self
            .read()
            .iter()
            .filter(|((c, _), _)| *c == column)
            .map(|((_, k), v)| (k.clone(), v.clone()))
            .collect())
    }

    fn block_reader(&self) -> Option<Arc<dyn BlockReader>> {
        Some(Arc::new(MemoryStore(Arc::clone(&self.0))))
    }
}

impl BlockReader for MemoryStore {
    fn block_bytes(&self, hash: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.get(Column::Blocks, hash)
    }
}

pub struct RocksStore {
    // Shared with the block reader; RocksDB is safe to read from several
    // threads at once.
    db: Arc<DB>,
}

impl RocksStore {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        let db = DB::open_cf(&opts, path, Column::ALL.map(Column::name)).map_err(db_err)?;
        Ok(RocksStore { db: Arc::new(db) })
    }

    fn cf(&self, column: Column) -> Result<&rocksdb::ColumnFamily, StoreError> {
        cf(&self.db, column)
    }
}

fn cf(db: &DB, column: Column) -> Result<&rocksdb::ColumnFamily, StoreError> {
    db.cf_handle(column.name())
        .ok_or_else(|| StoreError(format!("missing column family {}", column.name())))
}

/// [`RocksStore`]'s block reader: the same database, blocks only.
struct RocksBlocks(Arc<DB>);

impl BlockReader for RocksBlocks {
    fn block_bytes(&self, hash: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.0
            .get_cf(cf(&self.0, Column::Blocks)?, hash)
            .map_err(db_err)
    }
}

fn db_err(e: rocksdb::Error) -> StoreError {
    StoreError(e.into_string())
}

impl Store for RocksStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.db.get_cf(self.cf(column)?, key).map_err(db_err)
    }

    fn write(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        let mut batch = WriteBatch::default();
        for op in &ops {
            match op {
                WriteOp::Put(c, k, v) => batch.put_cf(self.cf(*c)?, k, v),
                WriteOp::Delete(c, k) => batch.delete_cf(self.cf(*c)?, k),
            }
        }
        // fsync every commit: a tip that points at unwritten UTXO changes
        // would corrupt the chain state after a power cut.
        let mut write_opts = WriteOptions::default();
        write_opts.set_sync(true);
        self.db.write_opt(batch, &write_opts).map_err(db_err)
    }

    fn scan(&self, column: Column) -> Result<Vec<KeyValue>, StoreError> {
        self.db
            .iterator_cf(self.cf(column)?, IteratorMode::Start)
            .map(|item| {
                item.map(|(k, v)| (k.into_vec(), v.into_vec()))
                    .map_err(db_err)
            })
            .collect()
    }

    fn block_reader(&self) -> Option<Arc<dyn BlockReader>> {
        Some(Arc::new(RocksBlocks(Arc::clone(&self.db))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR 0086 item 15: a block reader taken when the store is opened (as
    /// the node takes it) sees blocks written afterwards, and nothing else.
    fn reader_sees_later_blocks(mut store: impl Store) {
        let reader = store.block_reader().unwrap();
        assert_eq!(reader.block_bytes(b"h").unwrap(), None);
        store
            .write(vec![
                WriteOp::Put(Column::Blocks, b"h".to_vec(), b"block".to_vec()),
                WriteOp::Put(Column::Index, b"i".to_vec(), b"entry".to_vec()),
            ])
            .unwrap();
        assert_eq!(reader.block_bytes(b"h").unwrap(), Some(b"block".to_vec()));
        assert_eq!(reader.block_bytes(b"i").unwrap(), None, "blocks only");
    }

    #[test]
    fn a_memory_store_reader_sees_later_blocks() {
        reader_sees_later_blocks(MemoryStore::default());
    }

    #[test]
    fn a_rocksdb_reader_sees_later_blocks() {
        let dir = tempfile::tempdir().unwrap();
        reader_sees_later_blocks(RocksStore::open(&dir.path().join("chain")).unwrap());
    }
}
