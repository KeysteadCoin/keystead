//! The wallet's local history encrypted at rest (ADR 0122, option
//! (a); a mainnet gate).
//!
//! Every key here comes from one secret, the unlocked wallet's recovery
//! seed, as `safety.json` and `swaps.sealed` already do: HKDF-SHA256 with
//! the label [`ROOT_LABEL`] gives an at-rest root, and each file's key is
//! expanded from that root with its own label and the network. Nothing is
//! readable before the wallet is unlocked, and a password change re-keys
//! nothing (the seed does not change).
//!
//! - **SQLite stores** (`wallet.db`, Bitcoin's `btc.db` and Litecoin's
//!   `ltc.db`, BDK's store): SQLCipher, keyed with a raw 32-byte key
//!   (`PRAGMA key = "x'…'"`, so SQLCipher's own passphrase KDF is skipped:
//!   the key is already uniformly random). A store is checked to be
//!   SQLCipher before anything is read, so a build without it can never
//!   write history in plain while believing it encrypted.
//! - **JSON stores** (`sol_history.json`, `eth_history.json`,
//!   `xmr_scan.json`): sealed whole with [`crate::sealed`]
//!   (XChaCha20-Poly1305, an atomic replace), not moved into SQLite.
//!
//! **Migration.** A wallet from before this change has plain files. Until
//! its wallet file says its history is sealed (keystore format 3), a plain
//! store is encrypted where it lies: copied into a new encrypted file,
//! checked against the original table by table, then put in its place.
//! Once the wallet file says so, a plain store is never taken as history:
//! it was put there by someone else, or left by an older build, and the
//! caller sets it aside ([`AtRestError::Plain`]).
//!
//! **Known limits** (its review):
//! - Someone who can write to the folder and has an older copy of this
//!   wallet's own files (the format-2 wallet file, or older encrypted
//!   stores) can put them back: nothing here checks freshness. The
//!   rollback pin ([`crate::rollback`]) catches it where it matters: the safety
//!   settings, the finality and swap floors and the format are pinned in
//!   the OS keychain, so an older folder is reset (or, from before
//!   encryption, refused); older history stores only lack what a rescan
//!   brings back.
//! - What a store held in plain before it was encrypted may remain in
//!   freed disk sectors, shadow copies and backups; and a store set aside
//!   as damaged stays beside it, unencrypted, until the user deletes it.
//! - A plain store is migrated with `trusted_schema` off and refused if it
//!   holds a trigger or view, so nothing a planted file defines runs.
//!   SQLCipher here is 4.20 on SQLite 3.54.1 (RUSTSEC-2026-0459: BDK's
//!   bdk_chain is patched to rusqlite 0.43, `third_party/README.md`).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use hkdf::Hkdf;
use rusqlite::Connection;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::sealed::{SealedBlob, SealedError};

/// Whether this build encrypts history at rest (the `at-rest` feature).
pub const ENABLED: bool = cfg!(feature = "at-rest");

/// The HKDF label of the at-rest root, under the recovery seed.
const ROOT_LABEL: &str = "keystead/at-rest/v1";

/// What a sealed history file may hold. The XMR scan state keeps every
/// output's record and its rings; generous, but bounded so a planted file
/// can't make the app allocate without limit.
pub const MAX_HISTORY_LEN: usize = 64 * 1024 * 1024;

/// The first 16 bytes of every plain SQLite file.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// A migration's new file, beside the old one until it is checked.
const MIGRATING: &str = "at-rest-new";

#[derive(Debug, thiserror::Error)]
pub enum AtRestError {
    /// A plain store where the wallet file says history is sealed.
    #[error("{0} isn't encrypted, though this wallet's history is")]
    Plain(String),
    /// This build has no SQLCipher (built without the `at-rest` feature).
    #[error("this build can't encrypt the wallet's history")]
    NoCipher,
    /// The key does not open it: another wallet's, or damaged.
    #[error("{0} is damaged or isn't this wallet's")]
    WrongKeyOrDamaged(String),
    /// A plain store that could not be encrypted this time (busy, a file
    /// held open, a disk error); it is left as it was, to try again.
    #[error("{0} could not be encrypted: {1}")]
    Migration(String, String),
    /// A plain store that will never encrypt: damaged, too large, or
    /// holding schema objects no store of ours has (triggers, views). It is
    /// left as it was; the caller may set it aside.
    #[error("{0} is damaged and can't be encrypted: {1}")]
    Damaged(String, String),
    #[error("could not read or write {0}: {1}")]
    Io(String, String),
    #[error(transparent)]
    Sealed(#[from] SealedError),
}

/// The at-rest root for one wallet and network. Wiped when dropped.
#[derive(Clone)]
pub struct AtRest {
    root: Zeroizing<[u8; 32]>,
    network: String,
}

impl std::fmt::Debug for AtRest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtRest")
            .field("network", &self.network)
            .finish_non_exhaustive()
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether the file at `path` is a plain SQLite database. A missing or
/// empty file is not (it is made new, encrypted).
pub fn is_plain_sqlite(path: &Path) -> Result<bool, AtRestError> {
    let io = |e: std::io::Error| AtRestError::Io(name_of(path), e.to_string());
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io(e)),
    };
    let mut head = [0u8; 16];
    let mut read = 0;
    while read < head.len() {
        match file.read(&mut head[read..]).map_err(io)? {
            0 => break,
            n => read += n,
        }
    }
    Ok(read == head.len() && &head == SQLITE_HEADER)
}

/// SQLCipher 4.20 writes decryption and migration failures to stderr by
/// default (which store, which page, never the key). Its log level is one
/// setting for the whole process: turned off once, before any store here
/// is opened, migrated or keyed.
fn quiet_cipher_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Ok(db) = Connection::open_in_memory() {
            let _ = db.execute_batch("PRAGMA cipher_log_level = NONE;");
        }
    });
}

/// `path` with `suffix` added to its file name (`btc.db` → `btc.db-wal`).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Removes `path`'s journal files, if any.
fn remove_journals(path: &Path) -> Result<(), AtRestError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let journal = with_suffix(path, suffix);
        match fs::remove_file(&journal) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AtRestError::Io(name_of(&journal), e.to_string())),
        }
    }
    Ok(())
}

/// Every table's name, row count and a SHA-256 over its rows (every column,
/// in column order, rows sorted by every column), in name order: two
/// databases with the same digests hold the same rows.
fn table_digests(db: &Connection) -> rusqlite::Result<Vec<(String, i64, [u8; 32])>> {
    use rusqlite::types::ValueRef;
    use sha2::Digest;
    let counts = table_counts(db)?;
    counts
        .into_iter()
        .map(|(name, count)| {
            let quoted = name.replace('"', "\"\"");
            let columns: usize = db
                .prepare(&format!("SELECT * FROM \"{quoted}\" LIMIT 0"))?
                .column_count();
            let order = (1..=columns.max(1))
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let mut statement =
                db.prepare(&format!("SELECT * FROM \"{quoted}\" ORDER BY {order}"))?;
            let mut rows = statement.query([])?;
            let mut hash = Sha256::new();
            while let Some(row) = rows.next()? {
                for i in 0..columns {
                    match row.get_ref(i)? {
                        ValueRef::Null => hash.update([0]),
                        ValueRef::Integer(v) => {
                            hash.update([1]);
                            hash.update(v.to_le_bytes());
                        }
                        ValueRef::Real(v) => {
                            hash.update([2]);
                            hash.update(v.to_le_bytes());
                        }
                        ValueRef::Text(t) => {
                            hash.update([3]);
                            hash.update((t.len() as u64).to_le_bytes());
                            hash.update(t);
                        }
                        ValueRef::Blob(b) => {
                            hash.update([4]);
                            hash.update((b.len() as u64).to_le_bytes());
                            hash.update(b);
                        }
                    }
                }
            }
            Ok((name, count, hash.finalize().into()))
        })
        .collect()
}

/// Every table's name and row count, in name order.
fn table_counts(db: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    let names: Vec<String> = db
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    names
        .into_iter()
        .map(|name| {
            let quoted = name.replace('"', "\"\"");
            let count: i64 =
                db.query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |r| {
                    r.get(0)
                })?;
            Ok((name, count))
        })
        .collect()
}

impl AtRest {
    /// The root for the wallet whose BIP-39 seed is `seed`, on `network`.
    pub fn from_seed(seed: &[u8], network: &str) -> Self {
        let mut root = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, seed)
            .expand(ROOT_LABEL.as_bytes(), root.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 length");
        AtRest {
            root,
            network: network.to_string(),
        }
    }

    /// The SQLCipher key for the store named `file`.
    fn db_key(&self, file: &str) -> Zeroizing<[u8; 32]> {
        let mut key = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, self.root.as_ref())
            .expand(
                format!("sqlcipher|{file}|{}", self.network).as_bytes(),
                key.as_mut(),
            )
            .expect("32 bytes is a valid HKDF-SHA256 length");
        key
    }

    /// `PRAGMA key`'s value for `file`: SQLCipher's raw-key form.
    fn key_text(&self, file: &str) -> Zeroizing<String> {
        // Built in wiped buffers: never an ordinary String holding the key.
        let mut digits = Zeroizing::new([0u8; 64]);
        hex::encode_to_slice(*self.db_key(file), digits.as_mut())
            .expect("64 hex digits for 32 bytes");
        let mut text = Zeroizing::new(String::with_capacity(67));
        text.push_str("x'");
        text.push_str(std::str::from_utf8(digits.as_ref()).expect("hex is ASCII"));
        text.push('\'');
        text
    }

    /// Opens the SQLite store at `path`, encrypted under its own key,
    /// making it new if there is none.
    ///
    /// `sealed`: the wallet file says this wallet's history is encrypted.
    /// Until it does, a plain store is encrypted in place first; after, a
    /// plain one is refused ([`AtRestError::Plain`]) for the caller to set
    /// aside or stop on.
    pub fn open_db(&self, path: &Path, sealed: bool) -> Result<Connection, AtRestError> {
        if !ENABLED {
            return Err(AtRestError::NoCipher);
        }
        quiet_cipher_log();
        let file = name_of(path);
        if is_plain_sqlite(path)? {
            if sealed {
                return Err(AtRestError::Plain(file));
            }
            self.migrate_db(path)?;
        }
        // A migration's new file left by a crash is only a copy: the store
        // in place is the one that counts.
        let _ = fs::remove_file(with_suffix(path, &format!(".{MIGRATING}")));
        let db =
            Connection::open(path).map_err(|e| AtRestError::Io(file.clone(), e.to_string()))?;
        self.key(&db, &file)?;
        Ok(db)
    }

    /// Keys `db` (just opened, nothing read) as the store named `file`,
    /// and checks it is SQLCipher and the key opens it.
    fn key(&self, db: &Connection, file: &str) -> Result<(), AtRestError> {
        db.pragma_update(None, "key", self.key_text(file).as_str())
            .map_err(|_| AtRestError::WrongKeyOrDamaged(file.to_string()))?;
        // Plain SQLite ignores `PRAGMA key` without a word: SQLCipher
        // answers with its version. Never carry on without it.
        let version: Option<String> = db.query_row("PRAGMA cipher_version", [], |r| r.get(0)).ok();
        if version.filter(|v| !v.is_empty()).is_none() {
            return Err(AtRestError::NoCipher);
        }
        db.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|_| AtRestError::WrongKeyOrDamaged(file.to_string()))?;
        Ok(())
    }

    /// Encrypts the plain store at `path` in place. The original is
    /// replaced only once the encrypted copy has been read back with its
    /// key and holds the same tables with the same rows (a digest of each
    /// table, row by row). A crash
    /// at any point leaves the plain original, or the checked copy in its
    /// place.
    fn migrate_db(&self, path: &Path) -> Result<(), AtRestError> {
        let file = name_of(path);
        let fail = |why: String| AtRestError::Migration(file.clone(), why);
        let fresh = with_suffix(path, &format!(".{MIGRATING}"));
        // A copy from an earlier attempt is thrown away and made again.
        for stale in [
            fresh.clone(),
            with_suffix(&fresh, "-wal"),
            with_suffix(&fresh, "-shm"),
            with_suffix(&fresh, "-journal"),
        ] {
            let _ = fs::remove_file(stale);
        }
        let counts = {
            // Default flags: the attached copy is created with the main
            // connection's flags, so they must allow creating it.
            let plain = Connection::open(path).map_err(|e| fail(e.to_string()))?;
            let damaged = |why: &str| AtRestError::Damaged(file.clone(), why.to_string());
            // A store another program holds is busy or locked, not damaged:
            // left for the next unlock, never set aside.
            let unreadable = |e: rusqlite::Error| match e.sqlite_error_code() {
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                    fail("another program has it open".into())
                }
                _ => damaged("it can't be read"),
            };
            // Nothing the file itself defines runs: the store may have been
            // put here by someone else.
            plain
                .execute_batch("PRAGMA trusted_schema = OFF;")
                .map_err(|e| fail(e.to_string()))?;
            let foreign: i64 = plain
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('trigger', 'view')",
                    [],
                    |r| r.get(0),
                )
                .map_err(unreadable)?;
            if foreign > 0 {
                return Err(damaged("it holds triggers or views no store of ours has"));
            }
            // Everything in the write-ahead log goes into the file first;
            // a store another program is writing to is left for later.
            let busy: i64 = plain
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                .map_err(|e| fail(e.to_string()))?;
            if busy != 0 {
                return Err(fail("another program has it open".into()));
            }
            let check: String = plain
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .map_err(unreadable)?;
            if check != "ok" {
                return Err(damaged("its integrity check failed"));
            }
            let counts = table_digests(&plain).map_err(|e| fail(e.to_string()))?;
            let user_version: i64 = plain
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .map_err(|e| fail(e.to_string()))?;
            let fresh_text = fresh.to_string_lossy().replace('\'', "''");
            let key = self.key_text(&file);
            let mut attach = Zeroizing::new(String::with_capacity(fresh_text.len() + 120));
            attach.push_str("ATTACH DATABASE '");
            attach.push_str(&fresh_text);
            attach.push_str("' AS at_rest KEY \"");
            attach.push_str(key.as_str());
            attach.push_str("\";");
            // `sqlcipher_export` copies the schema and every row; the
            // schema's version number it leaves out, so it is set by hand.
            plain
                .execute_batch(attach.as_str())
                // A fixed text: rusqlite's error can quote the statement,
                // and this one holds the key.
                .map_err(|_| fail("the encrypted copy could not be made".into()))?;
            let exported = plain
                .query_row("SELECT sqlcipher_export('at_rest')", [], |_| Ok(()))
                .and_then(|()| {
                    plain.execute_batch(&format!("PRAGMA at_rest.user_version = {user_version};"))
                });
            let detached = plain.execute_batch("DETACH DATABASE at_rest;");
            exported.map_err(|e| fail(e.to_string()))?;
            detached.map_err(|e| fail(e.to_string()))?;
            counts
        };
        // The copy, read back with its key, must hold what the original did.
        {
            let copy = Connection::open(&fresh).map_err(|e| fail(e.to_string()))?;
            self.key(&copy, &file).map_err(|e| fail(e.to_string()))?;
            let check: String = copy
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .map_err(|e| fail(e.to_string()))?;
            if check != "ok" {
                return Err(fail("the encrypted copy didn't check out".into()));
            }
            if table_digests(&copy).map_err(|e| fail(e.to_string()))? != counts {
                return Err(fail("the encrypted copy didn't match the original".into()));
            }
        }
        // On disk before it replaces the original.
        fs::OpenOptions::new()
            .write(true)
            .open(&fresh)
            .and_then(|f| f.sync_all())
            .map_err(|e| fail(e.to_string()))?;
        // The plain store's journals would be read as the new file's.
        remove_journals(path)?;
        fs::rename(&fresh, path).map_err(|e| fail(e.to_string()))?;
        remove_journals(&fresh)?;
        Ok(())
    }

    /// The sealed history file `file` in `dir` (one of the JSON stores).
    pub fn history_file(&self, dir: &Path, file: &str) -> Result<SealedHistory, AtRestError> {
        let blob = SealedBlob::new(
            dir,
            file,
            self.root.as_ref(),
            &format!("history|{file}"),
            &self.network,
        )?
        .with_max_len(MAX_HISTORY_LEN);
        Ok(SealedHistory { blob })
    }
}

/// One JSON history file sealed whole ([`AtRest::history_file`]).
pub struct SealedHistory {
    blob: SealedBlob,
}

/// What [`SealedHistory::load`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// No file: a fresh store.
    Missing,
    /// The file's contents.
    Contents(Zeroizing<Vec<u8>>),
    /// A file that isn't this wallet's sealed history (plain where it must
    /// be sealed, damaged, another wallet's): moved aside, never read.
    SetAside,
}

impl SealedHistory {
    fn name(&self) -> String {
        name_of(self.blob.path())
    }

    /// Whether the file in place is plain JSON (written before this
    /// change): sealed files start with their format byte, never `{`. Reads
    /// only the start of the file.
    fn is_plain(&self) -> Result<bool, AtRestError> {
        let io = |e: std::io::Error| AtRestError::Io(self.name(), e.to_string());
        let file = match fs::File::open(self.blob.path()) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io(e)),
        };
        // The first 4 KiB at most: JSON of ours starts at once, and a
        // planted file of spaces is not read to its end.
        let mut head = Vec::with_capacity(4096);
        file.take(4096).read_to_end(&mut head).map_err(io)?;
        let first = head.iter().find(|b| !b.is_ascii_whitespace());
        Ok(matches!(first, Some(b'{') | Some(b'[')))
    }

    /// Moves the file aside, beside it with the time in its name.
    fn set_aside(&self, why: &str) -> Result<(), AtRestError> {
        let path = self.blob.path();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let aside = with_suffix(path, &format!(".{why}-{stamp}"));
        fs::rename(path, aside).map_err(|e| AtRestError::Io(self.name(), e.to_string()))
    }

    /// Encrypts a plain file in place (before the wallet file says history
    /// is sealed): sealed, read back and compared, then in place of the
    /// plain one (the sealed write is an atomic replace). Nothing to do for
    /// a missing or already sealed file. Whether it encrypted one.
    pub fn migrate(&self) -> Result<bool, AtRestError> {
        if !self.is_plain()? {
            return Ok(false);
        }
        let fail = |why: String| AtRestError::Migration(self.name(), why);
        let len = fs::metadata(self.blob.path())
            .map_err(|e| fail(e.to_string()))?
            .len();
        if len > MAX_HISTORY_LEN as u64 {
            return Err(AtRestError::Damaged(self.name(), "it is too large".into()));
        }
        let plain = Zeroizing::new(fs::read(self.blob.path()).map_err(|e| fail(e.to_string()))?);
        self.blob.save(&plain).map_err(|e| fail(e.to_string()))?;
        match self.blob.load() {
            Ok(Some(back)) if back.as_slice() == plain.as_slice() => Ok(true),
            _ => Err(fail("the sealed copy didn't read back".into())),
        }
    }

    /// The contents. `sealed`: the wallet file says history is encrypted,
    /// so a plain file is not history (set aside); before that, a plain
    /// file is encrypted first.
    pub fn load(&self, sealed: bool) -> Result<Loaded, AtRestError> {
        if self.is_plain()? {
            if sealed {
                self.set_aside("plain")?;
                return Ok(Loaded::SetAside);
            }
            self.migrate()?;
        }
        match self.blob.load() {
            Ok(None) => Ok(Loaded::Missing),
            Ok(Some(bytes)) => Ok(Loaded::Contents(bytes)),
            Err(SealedError::Tampered(_)) => {
                self.set_aside("damaged")?;
                Ok(Loaded::SetAside)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Replaces the contents, sealed (an atomic replace). Never over a
    /// plain original that hasn't been encrypted yet: that would lose what
    /// it holds if its migration failed.
    pub fn save(&self, contents: &[u8]) -> Result<(), AtRestError> {
        if self.is_plain()? {
            return Err(AtRestError::Migration(
                self.name(),
                "the plain file is still in place".into(),
            ));
        }
        self.blob.save(contents).map_err(Into::into)
    }

    /// Moves a file that won't encrypt aside, kept beside it, so one
    /// damaged store doesn't hold the wallet's mark back for good.
    pub fn set_aside_damaged(&self) -> Result<(), AtRestError> {
        self.set_aside("damaged")
    }
}

/// A plain copy of the encrypted store at `path` (tests that rebuild a
/// wallet folder as an older build left it).
#[cfg(all(any(test, feature = "test-util"), feature = "at-rest"))]
pub fn decrypt_for_tests(at_rest: &AtRest, path: &Path, plain: &Path) {
    let db = Connection::open(path).unwrap();
    at_rest.key(&db, &name_of(path)).unwrap();
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let plain_text = plain.to_string_lossy().replace('\'', "''");
    db.execute_batch(&format!(
        "ATTACH DATABASE '{plain_text}' AS plain KEY ''; SELECT sqlcipher_export('plain');
         PRAGMA plain.user_version = {version}; DETACH DATABASE plain;"
    ))
    .unwrap();
}

#[cfg(all(test, feature = "at-rest"))]
mod tests {
    use super::*;

    fn keys(seed: u8, network: &str) -> AtRest {
        AtRest::from_seed(&[seed; 64], network)
    }

    /// A plain store as builds before history at rest left it: tables, rows,
    /// a schema version, and rows still only in the write-ahead log.
    fn plain_store(path: &Path) -> Vec<(String, i64)> {
        // Built beside it, then copied with its log while still open: what
        // a crash leaves on disk.
        let staging = with_suffix(path, ".staging");
        let db = Connection::open(&staging).unwrap();
        db.execute_batch(
            r#"PRAGMA journal_mode = WAL; PRAGMA user_version = 7;
             CREATE TABLE history (txid BLOB PRIMARY KEY, amount INTEGER);
             CREATE TABLE "odd ""name" (x);
             CREATE INDEX history_amount ON history (amount);"#,
        )
        .unwrap();
        for i in 0..500i64 {
            db.execute(
                "INSERT INTO history VALUES (?1, ?2)",
                rusqlite::params![i.to_le_bytes().to_vec(), i * 3],
            )
            .unwrap();
        }
        db.execute(r#"INSERT INTO "odd ""name" VALUES (1)"#, [])
            .unwrap();
        let counts = table_counts(&db).unwrap();
        fs::copy(&staging, path).unwrap();
        fs::copy(with_suffix(&staging, "-wal"), with_suffix(path, "-wal")).unwrap();
        drop(db);
        counts
    }

    #[test]
    fn a_plain_store_is_encrypted_in_place_with_nothing_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        let counts = plain_store(&path);
        assert!(with_suffix(&path, "-wal").exists(), "rows wait in the log");
        let k = keys(1, "testnet");
        assert!(is_plain_sqlite(&path).unwrap());

        let db = k.open_db(&path, false).unwrap();
        assert!(!is_plain_sqlite(&path).unwrap());
        assert_eq!(table_counts(&db).unwrap(), counts);
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 7, "the schema version is kept");
        let sum: i64 = db
            .query_row("SELECT SUM(amount) FROM history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sum, (0..500).map(|i| i * 3).sum::<i64>());
        drop(db);
        assert!(!with_suffix(&path, ".at-rest-new").exists());
        let raw = fs::read(&path).unwrap();
        assert!(
            !raw.windows(7).any(|w| w == b"history"),
            "table names are not readable"
        );

        // Opened again, marked or not: the same, and nothing migrates twice.
        for sealed in [false, true] {
            let db = k.open_db(&path, sealed).unwrap();
            assert_eq!(table_counts(&db).unwrap(), counts);
        }
    }

    #[test]
    fn only_its_own_key_opens_a_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        plain_store(&path);
        drop(keys(1, "testnet").open_db(&path, false).unwrap());
        for other in [keys(2, "testnet"), keys(1, "mainnet")] {
            assert!(matches!(
                other.open_db(&path, true),
                Err(AtRestError::WrongKeyOrDamaged(_))
            ));
        }
        // Each store has its own key: the same file renamed doesn't open.
        let renamed = dir.path().join("ltc.db");
        fs::copy(&path, &renamed).unwrap();
        assert!(keys(1, "testnet").open_db(&renamed, true).is_err());
        assert_ne!(
            *keys(1, "testnet").db_key("btc.db"),
            *keys(1, "testnet").db_key("ltc.db")
        );
    }

    #[test]
    fn once_history_is_sealed_a_plain_store_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        plain_store(&path);
        let _ = fs::remove_file(with_suffix(&path, "-wal"));
        let _ = fs::remove_file(with_suffix(&path, "-shm"));
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            keys(1, "testnet").open_db(&path, true),
            Err(AtRestError::Plain(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_crash_mid_migration_leaves_the_original_and_is_redone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        let counts = plain_store(&path);
        // A half-written copy from a crash before the rename.
        fs::write(with_suffix(&path, ".at-rest-new"), b"half a file").unwrap();
        fs::write(with_suffix(&path, ".at-rest-new-wal"), b"junk").unwrap();
        let k = keys(1, "testnet");
        let db = k.open_db(&path, false).unwrap();
        assert_eq!(table_counts(&db).unwrap(), counts);
        drop(db);
        // A leftover copy beside a store already encrypted is just removed.
        fs::write(with_suffix(&path, ".at-rest-new"), b"stale").unwrap();
        let db = k.open_db(&path, true).unwrap();
        assert_eq!(table_counts(&db).unwrap(), counts);
        assert!(!with_suffix(&path, ".at-rest-new").exists());
    }

    #[test]
    fn a_damaged_plain_store_is_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        plain_store(&path);
        // Its rows into the file, then a page past the header scribbled on.
        {
            let db = Connection::open(&path).unwrap();
            db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        }
        let _ = fs::remove_file(with_suffix(&path, "-wal"));
        let _ = fs::remove_file(with_suffix(&path, "-shm"));
        let mut bytes = fs::read(&path).unwrap();
        assert!(bytes.len() > 8192);
        for b in &mut bytes[4096..8192] {
            *b = 0xA5;
        }
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            keys(1, "testnet").open_db(&path, false),
            Err(AtRestError::Damaged(..))
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes, "the original is untouched");
    }

    #[test]
    fn json_history_is_sealed_in_place_and_a_plain_one_later_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let k = keys(1, "testnet");
        let file = "sol_history.json";
        let plain = br#"{"address":"me","seen":[1,2,3]}"#;
        fs::write(dir.path().join(file), plain).unwrap();
        let store = k.history_file(dir.path(), file).unwrap();

        // Before the mark: encrypted where it lies, contents kept.
        assert!(store.migrate().unwrap());
        let raw = fs::read(dir.path().join(file)).unwrap();
        assert_ne!(raw.first(), Some(&b'{'));
        assert!(!raw.windows(7).any(|w| w == b"address"));
        assert!(!store.migrate().unwrap(), "nothing to do twice");
        assert_eq!(
            store.load(true).unwrap(),
            Loaded::Contents(Zeroizing::new(plain.to_vec()))
        );

        // After the mark: a plain file is not this wallet's history.
        fs::write(dir.path().join(file), br#"{"planted":true}"#).unwrap();
        assert_eq!(store.load(true).unwrap(), Loaded::SetAside);
        assert!(!dir.path().join(file).exists());
        assert_eq!(store.load(true).unwrap(), Loaded::Missing);

        // Another wallet's or network's sealed file is set aside too.
        for other in [keys(2, "testnet"), keys(1, "mainnet")] {
            k.history_file(dir.path(), file)
                .unwrap()
                .save(b"{}")
                .unwrap();
            let theirs = other.history_file(dir.path(), file).unwrap();
            assert_eq!(theirs.load(true).unwrap(), Loaded::SetAside);
        }
        // One file's key isn't another's: renamed, it doesn't open.
        k.history_file(dir.path(), file)
            .unwrap()
            .save(b"{}")
            .unwrap();
        fs::rename(dir.path().join(file), dir.path().join("eth_history.json")).unwrap();
        let eth = k.history_file(dir.path(), "eth_history.json").unwrap();
        assert_eq!(eth.load(true).unwrap(), Loaded::SetAside);
    }

    #[test]
    fn a_plain_store_with_triggers_or_views_is_never_run_or_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("btc.db");
        plain_store(&path);
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE log (x); CREATE TRIGGER t AFTER INSERT ON history \
                 BEGIN INSERT INTO log VALUES (1); END;",
            )
            .unwrap();
        }
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            keys(1, "testnet").open_db(&path, false),
            Err(AtRestError::Damaged(..))
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!with_suffix(&path, ".at-rest-new").exists());
    }

    #[test]
    fn the_copy_is_checked_row_by_row_not_only_counted() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        for (path, value) in [(&a, 1), (&b, 2)] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE t (x);").unwrap();
            db.execute("INSERT INTO t VALUES (?1)", [value]).unwrap();
        }
        let digests = |p: &Path| table_digests(&Connection::open(p).unwrap()).unwrap();
        assert_eq!(
            table_counts(&Connection::open(&a).unwrap()).unwrap(),
            table_counts(&Connection::open(&b).unwrap()).unwrap()
        );
        assert_ne!(digests(&a), digests(&b), "same counts, different rows");
    }

    #[test]
    fn a_json_file_that_cant_be_read_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let k = keys(1, "testnet");
        let file = "xmr_scan.json";
        // A plain original not yet encrypted: no save goes over it.
        fs::write(dir.path().join(file), br#"{"address":"me","sends":[1]}"#).unwrap();
        let store = k.history_file(dir.path(), file).unwrap();
        assert!(store.save(b"{}").is_err());
        assert_eq!(
            fs::read(dir.path().join(file)).unwrap(),
            br#"{"address":"me","sends":[1]}"#
        );
        // One that can't be opened at all (here a folder in its place):
        // loading fails, saving fails, and it is still there.
        fs::remove_file(dir.path().join(file)).unwrap();
        fs::create_dir(dir.path().join(file)).unwrap();
        assert!(store.load(false).is_err());
        assert!(store.save(b"{}").is_err());
        assert!(dir.path().join(file).is_dir());
    }

    #[test]
    fn every_key_comes_from_the_one_seed_and_differs_by_use() {
        let a = keys(1, "testnet");
        // The same seed gives the same keys (a restore reads its history).
        assert_eq!(
            *a.db_key("wallet.db"),
            *keys(1, "testnet").db_key("wallet.db")
        );
        assert_ne!(
            *a.db_key("wallet.db"),
            *keys(2, "testnet").db_key("wallet.db")
        );
        // Never the root itself.
        assert_ne!(*a.db_key("wallet.db"), *a.root);
        // The Debug form shows no key.
        let shown = format!("{a:?}");
        assert!(!shown.contains(&hex::encode(*a.root)));
        assert!(!shown.contains(&hex::encode(*a.db_key("wallet.db"))));
    }
}

/// RUSTSEC-2026-0459 (review of history at rest, M4): the SQLite every store in this
/// process runs on is 3.54 or later, and with the feature its SQLCipher is
/// 4.20 or later on that SQLite. A dependency that drags it back fails here.
#[cfg(test)]
mod engine_tests {
    use rusqlite::Connection;

    fn at_least(found: &str, want: (u32, u32)) -> bool {
        let mut parts = found
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty());
        let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        (major, minor) >= want
    }

    #[test]
    fn the_sqlite_in_this_process_has_the_wal_fix() {
        let db = Connection::open_in_memory().unwrap();
        let version: String = db
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))
            .unwrap();
        assert!(at_least(&version, (3, 54)), "SQLite {version}");
        assert!(
            at_least(rusqlite::version(), (3, 54)),
            "{}",
            rusqlite::version()
        );
        if super::ENABLED {
            let cipher: String = db
                .query_row("PRAGMA cipher_version", [], |r| r.get(0))
                .unwrap();
            assert!(at_least(&cipher, (4, 20)), "SQLCipher {cipher}");
        }
    }
}
