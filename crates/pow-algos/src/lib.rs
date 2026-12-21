//! Proof-of-work hash functions for Keystead's four algorithms
//! (`docs/spec/multi-algo.md` §3), from audited or reference
//! implementations only:
//!
//! - SHA-256d stays in `keystead-consensus` (as today);
//! - **scrypt** with Litecoin's parameters, from RustCrypto's `scrypt`;
//! - **RandomX** from tevador's reference library (Monero's), through
//!   Tari's `randomx-rs` bindings;
//! - **KawPow** from Ravencoin's reference C++ (vendored, pinned and
//!   hashed; `vendor/README.md`).
//!
//! Nothing here decides validity: comparing a result with a target, which
//! byte order to read it in, and which header bytes go in are consensus
//! rules (§3), applied by `keystead-consensus` from P5-4c. Until then the
//! chain stays SHA-256d only (`header-v4.md`).

use std::ptr::NonNull;

/// Blocks per KawPow epoch, Ravencoin's `KAWPOW_EPOCH_LENGTH`.
pub const KAWPOW_EPOCH_LENGTH: u64 = 7_500;

/// The last epoch the reference handles: from 32,640 its item counts
/// (`2^23 + epoch × 2^16`, in `int`, ethash.cpp) overflow, which is
/// undefined behaviour. Upstream ethash caps it here too. Height 244,800,000,
/// about 465 years of KSTD blocks.
pub const KAWPOW_MAX_EPOCH: u64 = 32_639;

#[derive(Debug, thiserror::Error)]
pub enum PowError {
    #[error("RandomX: {0}")]
    RandomX(String),
    #[error("KawPow: height {0} is beyond the reference's block numbers (2^31)")]
    HeightTooLarge(u64),
    #[error("KawPow: the epoch {0} context couldn't be allocated")]
    ContextAllocation(u64),
    #[error("KawPow: epoch {0} is past the last one the reference handles ({KAWPOW_MAX_EPOCH})")]
    EpochTooLarge(u64),
    #[error("KawPow: height {height} isn't in epoch {epoch}")]
    WrongEpoch { height: u64, epoch: u64 },
}

// ---- scrypt -----------------------------------------------------------------

/// `scrypt(P = input, S = input, N = 1024, r = 1, p = 1, dkLen = 32)`:
/// Litecoin's proof-of-work function, with `input` in place of Litecoin's
/// 80-byte header.
pub fn scrypt_1024_1_1(input: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    // log2(N) = 10, r = 1, p = 1, 32 bytes: fixed and valid, so `new` and
    // `scrypt` can't fail (they only reject invalid parameters or lengths).
    let params = scrypt::Params::new(10, 1, 1, 32).expect("fixed, valid scrypt parameters");
    scrypt::scrypt(input, input, &params, &mut out).expect("32 bytes is a valid output length");
    out
}

// ---- RandomX ----------------------------------------------------------------

// RandomX's own C API (randomx.h), from the reference library randomx-rs
// builds and links (pinned by Cargo.lock). We call it directly rather than
// through randomx-rs's Rust layer, whose `calculate_hash` (1.6.0) has the
// library write into an array it declared immutable: undefined behaviour
// in Rust, on a consensus path.
use randomx_rs as _;

#[repr(C)]
struct RawCache {
    _private: [u8; 0],
}
#[repr(C)]
struct RawVm {
    _private: [u8; 0],
}

/// `randomx_flags`: a C enum, passed as an int.
type Flags = std::os::raw::c_int;
const FLAG_DEFAULT: Flags = 0;
/// `RANDOMX_FLAG_JIT`.
const FLAG_JIT: Flags = 8;

/// The fastest settings this CPU supports (JIT, hardware AES). With the
/// `no-jit` feature (sanitizer runs only: code the JIT writes at run time
/// is invisible to AddressSanitizer and ThreadSanitizer, and trips them),
/// the same without the JIT. Hashes are identical either way.
fn fastest_flags() -> Flags {
    // SAFETY: a plain query of the CPU's features.
    let flags = unsafe { randomx_get_flags() };
    if cfg!(feature = "no-jit") {
        flags & !FLAG_JIT
    } else {
        flags
    }
}

extern "C" {
    fn randomx_get_flags() -> Flags;
    fn randomx_alloc_cache(flags: Flags) -> *mut RawCache;
    fn randomx_init_cache(cache: *mut RawCache, key: *const u8, key_size: usize);
    fn randomx_release_cache(cache: *mut RawCache);
    fn randomx_create_vm(flags: Flags, cache: *mut RawCache, dataset: *mut u8) -> *mut RawVm;
    fn randomx_destroy_vm(machine: *mut RawVm);
    fn randomx_calculate_hash(
        machine: *mut RawVm,
        input: *const u8,
        input_size: usize,
        output: *mut u8,
    );
}

/// A RandomX virtual machine for one key (seed), in light mode: the 256 MB
/// cache, no dataset. Light and fast modes give the same hashes; fast mode
/// (for mining) comes with the miner (P5-4f).
pub struct RandomX {
    vm: NonNull<RawVm>,
    cache: NonNull<RawCache>,
}

// RandomX's API forbids only concurrent use of one VM; its cache is read-only
// once initialised, and neither is tied to the thread that made it. So a
// `RandomX` may move between threads (Send), but not be shared (no Sync):
// `hash` takes `&mut self`.
unsafe impl Send for RandomX {}

impl RandomX {
    /// Builds the cache for `key` (about 1.4 s on a desktop), with the
    /// fastest settings this CPU supports (JIT, hardware AES).
    pub fn new(key: &[u8]) -> Result<Self, PowError> {
        Self::with_flags(key, fastest_flags())
    }

    /// The same, with RandomX's portable settings (interpreter, software
    /// AES): slower, and the same hashes, which tests check.
    pub fn new_portable(key: &[u8]) -> Result<Self, PowError> {
        Self::with_flags(key, FLAG_DEFAULT)
    }

    fn with_flags(key: &[u8], flags: Flags) -> Result<Self, PowError> {
        // SAFETY: allocation only; null means it failed.
        let cache = NonNull::new(unsafe { randomx_alloc_cache(flags) })
            .ok_or_else(|| PowError::RandomX("the cache couldn't be allocated".into()))?;
        // SAFETY: `cache` was just allocated; `key` is valid for its length.
        unsafe { randomx_init_cache(cache.as_ptr(), key.as_ptr(), key.len()) };
        // SAFETY: light mode (no FULL_MEM flag), so a null dataset is allowed.
        let vm = unsafe { randomx_create_vm(flags, cache.as_ptr(), std::ptr::null_mut()) };
        let Some(vm) = NonNull::new(vm) else {
            // SAFETY: allocated above and not used by any VM.
            unsafe { randomx_release_cache(cache.as_ptr()) };
            return Err(PowError::RandomX("the VM couldn't be created".into()));
        };
        Ok(RandomX { vm, cache })
    }

    /// `RandomX(key, input)`. Any input, empty included.
    pub fn hash(&mut self, input: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        // SAFETY: the VM is live and used by this `&mut self` only; `input`
        // is valid for its length (RandomX accepts zero); `out` is the 32
        // bytes (RANDOMX_HASH_SIZE) the function writes. It saves and
        // restores the floating-point environment it changes.
        unsafe {
            randomx_calculate_hash(
                self.vm.as_ptr(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
            )
        };
        out
    }
}

impl Drop for RandomX {
    fn drop(&mut self) {
        // SAFETY: created in `with_flags`, freed once: the VM before the
        // cache it uses.
        unsafe {
            randomx_destroy_vm(self.vm.as_ptr());
            randomx_release_cache(self.cache.as_ptr());
        }
    }
}

// ---- RandomX for mining (P5-4f) -------------------------------------------

#[repr(C)]
struct RawDataset {
    _private: [u8; 0],
}

/// RandomX's fast mode: the 2 GB dataset, built from the cache.
const FLAG_FULL_MEM: Flags = 4;
/// Memory in large pages (2 MB, or 1 GB): fewer TLB misses, about a fifth
/// more hashes on most machines. Needs the "Lock pages in memory" right on
/// Windows (the library enables it if granted) or reserved huge pages on
/// Linux; without them the allocation fails and normal pages are used.
const FLAG_LARGE_PAGES: Flags = 1;

extern "C" {
    fn randomx_alloc_dataset(flags: Flags) -> *mut RawDataset;
    fn randomx_dataset_item_count() -> std::os::raw::c_ulong;
    fn randomx_init_dataset(
        dataset: *mut RawDataset,
        cache: *mut RawCache,
        start_item: std::os::raw::c_ulong,
        item_count: std::os::raw::c_ulong,
    );
    fn randomx_release_dataset(dataset: *mut RawDataset);
}

/// About what fast mode needs: the dataset (2,080 MiB) plus the cache it's
/// built from (256 MiB), which is freed after.
pub const RANDOMX_FAST_MODE_BYTES: u64 = (2_080 + 256) * 1024 * 1024;

/// A RandomX cache for one key, shared read-only by any number of VMs
/// (light mode), or used to build a dataset (fast mode).
pub struct RandomXCache {
    cache: NonNull<RawCache>,
    flags: Flags,
}

// Read-only once initialised: RandomX allows any number of VMs on one cache,
// from any threads.
unsafe impl Send for RandomXCache {}
unsafe impl Sync for RandomXCache {}

impl RandomXCache {
    /// Builds the cache for `key` with this CPU's fastest settings.
    pub fn new(key: &[u8]) -> Result<Self, PowError> {
        let flags = fastest_flags();
        // SAFETY: allocation only; null means it failed.
        let cache = NonNull::new(unsafe { randomx_alloc_cache(flags) })
            .ok_or_else(|| PowError::RandomX("the cache couldn't be allocated".into()))?;
        // SAFETY: `cache` was just allocated; `key` is valid for its length.
        unsafe { randomx_init_cache(cache.as_ptr(), key.as_ptr(), key.len()) };
        Ok(RandomXCache { cache, flags })
    }
}

impl Drop for RandomXCache {
    fn drop(&mut self) {
        // SAFETY: allocated in `new`, freed once; every VM using it holds an
        // `Arc` to it, so none is left.
        unsafe { randomx_release_cache(self.cache.as_ptr()) };
    }
}

/// RandomX's fast-mode dataset for one key, shared read-only by the VMs of
/// every mining thread.
pub struct RandomXDataset {
    dataset: NonNull<RawDataset>,
    flags: Flags,
}

// Read-only once initialised, like the cache.
unsafe impl Send for RandomXDataset {}
unsafe impl Sync for RandomXDataset {}

/// A pointer handed to the threads that fill a dataset's parts.
struct SendPtr<T>(*mut T);
// SAFETY: each thread writes only its own range of dataset items, as
// RandomX's API allows; the pointers outlive the threads (scoped).
unsafe impl<T> Send for SendPtr<T> {}

impl RandomXDataset {
    /// Builds the dataset from `cache` on `threads` threads (about 2 GB;
    /// tens of seconds on one thread, a few on eight). With `large_pages`
    /// it's tried in large pages first, then in normal pages if the
    /// machine doesn't allow them; [`Self::large_pages`] says which.
    pub fn new(cache: &RandomXCache, threads: usize, large_pages: bool) -> Result<Self, PowError> {
        let normal = cache.flags | FLAG_FULL_MEM;
        // SAFETY: allocation only; null means it failed (not enough memory,
        // or large pages not allowed).
        let large = large_pages
            .then(|| NonNull::new(unsafe { randomx_alloc_dataset(normal | FLAG_LARGE_PAGES) }))
            .flatten();
        let (dataset, flags) = match large {
            Some(dataset) => (dataset, normal | FLAG_LARGE_PAGES),
            // SAFETY: as above.
            None => (
                NonNull::new(unsafe { randomx_alloc_dataset(normal) }).ok_or_else(|| {
                    PowError::RandomX("the 2 GB dataset couldn't be allocated".into())
                })?,
                normal,
            ),
        };
        // SAFETY: a constant of the library.
        let items = unsafe { randomx_dataset_item_count() };
        let threads = threads.clamp(1, 64) as std::os::raw::c_ulong;
        let per = items / threads;
        std::thread::scope(|scope| {
            for t in 0..threads {
                let start = t * per;
                let count = if t + 1 == threads { items - start } else { per };
                let (d, c) = (SendPtr(dataset.as_ptr()), SendPtr(cache.cache.as_ptr()));
                scope.spawn(move || {
                    let (d, c) = (d, c);
                    // SAFETY: disjoint item ranges of a live dataset, from a
                    // live, initialised cache (see `SendPtr`).
                    unsafe { randomx_init_dataset(d.0, c.0, start, count) };
                });
            }
        });
        Ok(RandomXDataset { dataset, flags })
    }
}

impl RandomXDataset {
    /// Whether the dataset is in large pages.
    pub fn large_pages(&self) -> bool {
        self.flags & FLAG_LARGE_PAGES != 0
    }
}

impl Drop for RandomXDataset {
    fn drop(&mut self) {
        // SAFETY: allocated in `new`, freed once; VMs on it hold an `Arc`.
        unsafe { randomx_release_dataset(self.dataset.as_ptr()) };
    }
}

/// What a mining VM runs on, kept alive as long as it (held, never read).
#[allow(dead_code)]
enum Backing {
    Light(std::sync::Arc<RandomXCache>),
    Fast(std::sync::Arc<RandomXDataset>),
}

/// One mining thread's RandomX VM, on a shared cache (light mode) or a
/// shared dataset (fast mode). Both give the same hashes.
pub struct RandomXVm {
    vm: NonNull<RawVm>,
    _backing: Backing,
}

// One VM per thread: it may move (Send) but not be shared (`hash` takes
// `&mut self`).
unsafe impl Send for RandomXVm {}

impl RandomXVm {
    /// A light-mode VM on `cache` (256 MB shared; slow).
    pub fn light(cache: std::sync::Arc<RandomXCache>) -> Result<Self, PowError> {
        // SAFETY: light mode with a live cache, no dataset.
        let vm =
            unsafe { randomx_create_vm(cache.flags, cache.cache.as_ptr(), std::ptr::null_mut()) };
        let vm = NonNull::new(vm)
            .ok_or_else(|| PowError::RandomX("the VM couldn't be created".into()))?;
        Ok(RandomXVm {
            vm,
            _backing: Backing::Light(cache),
        })
    }

    /// A fast-mode VM on `dataset`. On a dataset in large pages its
    /// scratchpad is tried in large pages too, else in normal pages.
    pub fn fast(dataset: std::sync::Arc<RandomXDataset>) -> Result<Self, PowError> {
        let create = |flags| {
            // SAFETY: fast mode (FULL_MEM) with a live dataset; the cache
            // may be null then.
            NonNull::new(unsafe {
                randomx_create_vm(
                    flags,
                    std::ptr::null_mut(),
                    dataset.dataset.as_ptr() as *mut u8,
                )
            })
        };
        let vm = create(dataset.flags)
            .or_else(|| create(dataset.flags & !FLAG_LARGE_PAGES))
            .ok_or_else(|| PowError::RandomX("the VM couldn't be created".into()))?;
        Ok(RandomXVm {
            vm,
            _backing: Backing::Fast(dataset),
        })
    }

    /// `RandomX(key, input)`.
    pub fn hash(&mut self, input: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        // SAFETY: as `RandomX::hash`: a live VM used by this `&mut self`
        // only, `input` valid for its length, 32 bytes written to `out`.
        unsafe {
            randomx_calculate_hash(
                self.vm.as_ptr(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
            )
        };
        out
    }
}

impl Drop for RandomXVm {
    fn drop(&mut self) {
        // SAFETY: created in `light`/`fast`, freed once, before its backing
        // (dropped after this, as a field).
        unsafe { randomx_destroy_vm(self.vm.as_ptr()) };
    }
}

// ---- KawPow -----------------------------------------------------------------

#[repr(C)]
struct RawContext {
    _private: [u8; 0],
}

extern "C" {
    fn kstd_kawpow_context_new(epoch_number: i32) -> *mut RawContext;
    fn kstd_kawpow_light_cache(
        context: *const RawContext,
        data: *mut *const u8,
        num_items: *mut std::os::raw::c_int,
    );
    fn kstd_kawpow_full_items(context: *const RawContext) -> std::os::raw::c_int;
    fn kstd_kawpow_dataset_item(context: *const RawContext, index: u32, out: *mut u8);
    fn kstd_kawpow_context_free(context: *mut RawContext);
    fn kstd_kawpow_hash(
        context: *const RawContext,
        block_number: i32,
        header_hash: *const u8,
        nonce: u64,
        mix_out: *mut u8,
        final_out: *mut u8,
    );
    fn kstd_kawpow_final(
        block_number: i32,
        header_hash: *const u8,
        mix: *const u8,
        nonce: u64,
        final_out: *mut u8,
    );
}

/// KawPow's mix and final hashes for one header hash and nonce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KawPowResult {
    pub mix: [u8; 32],
    pub final_hash: [u8; 32],
}

/// KawPow's light context for one epoch (its cache, about 16 MB at epoch 0
/// and growing slowly).
pub struct KawPowContext {
    raw: NonNull<RawContext>,
    epoch: u64,
}

// The reference's light context is read-only after creation: the shim
// passes the base `ethash_epoch_context`, so `progpow::hash` takes the light
// overload, which only reads it. The full-dataset overload fills its dataset
// lazily without locking: never put a full context under these impls.
unsafe impl Send for KawPowContext {}
unsafe impl Sync for KawPowContext {}

/// A KawPow epoch: `height / 7,500`.
pub fn kawpow_epoch(height: u64) -> u64 {
    height / KAWPOW_EPOCH_LENGTH
}

fn block_number(height: u64) -> Result<i32, PowError> {
    i32::try_from(height).map_err(|_| PowError::HeightTooLarge(height))
}

impl KawPowContext {
    /// Builds the context for `epoch` (a second or so at low epochs).
    pub fn new(epoch: u64) -> Result<Self, PowError> {
        if epoch > KAWPOW_MAX_EPOCH {
            return Err(PowError::EpochTooLarge(epoch));
        }
        // At most 32,639: fits an int, and so does its first block.
        let number = i32::try_from(epoch).map_err(|_| PowError::EpochTooLarge(epoch))?;
        // SAFETY: a plain call; null means the allocation failed.
        let raw = unsafe { kstd_kawpow_context_new(number) };
        let raw = NonNull::new(raw).ok_or(PowError::ContextAllocation(epoch))?;
        Ok(KawPowContext { raw, epoch })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The epoch's light cache: 64-byte items, what a GPU builds the
    /// dataset (DAG) from.
    pub fn light_cache(&self) -> &[u8] {
        let mut data: *const u8 = std::ptr::null();
        let mut items: std::os::raw::c_int = 0;
        // SAFETY: the context is live; the shim writes the cache's address
        // and item count, which live as long as the context (and `&self`).
        unsafe {
            kstd_kawpow_light_cache(self.raw.as_ptr(), &mut data, &mut items);
            std::slice::from_raw_parts(data, usize::try_from(items).unwrap_or(0) * 64)
        }
    }

    /// The full dataset's size in 1024-bit items (the DAG is twice that in
    /// 512-bit items, and half in the 2048-bit items ProgPoW reads).
    pub fn full_dataset_items(&self) -> u64 {
        // SAFETY: a read of the live context.
        u64::try_from(unsafe { kstd_kawpow_full_items(self.raw.as_ptr()) }).unwrap_or(0)
    }

    /// The reference's 2048-bit dataset item `index`, as ProgPoW looks it
    /// up: what a GPU's dataset is checked against.
    pub fn dataset_item(&self, index: u32) -> [u8; 256] {
        let mut out = [0u8; 256];
        // SAFETY: the context is live; the shim writes exactly 256 bytes.
        unsafe { kstd_kawpow_dataset_item(self.raw.as_ptr(), index, out.as_mut_ptr()) };
        out
    }

    /// KawPow at `height` (which must be in this context's epoch).
    pub fn hash(
        &self,
        height: u64,
        header_hash: &[u8; 32],
        nonce: u64,
    ) -> Result<KawPowResult, PowError> {
        if kawpow_epoch(height) != self.epoch {
            return Err(PowError::WrongEpoch {
                height,
                epoch: self.epoch,
            });
        }
        let number = block_number(height)?;
        let mut mix = [0u8; 32];
        let mut final_hash = [0u8; 32];
        // SAFETY: the context is live (owned by self); every pointer is to a
        // 32-byte buffer, as the shim reads and writes exactly 32 bytes.
        unsafe {
            kstd_kawpow_hash(
                self.raw.as_ptr(),
                number,
                header_hash.as_ptr(),
                nonce,
                mix.as_mut_ptr(),
                final_hash.as_mut_ptr(),
            );
        }
        Ok(KawPowResult { mix, final_hash })
    }
}

impl Drop for KawPowContext {
    fn drop(&mut self) {
        // SAFETY: created by kstd_kawpow_context_new, freed exactly once.
        unsafe { kstd_kawpow_context_free(self.raw.as_ptr()) }
    }
}

/// KawPow's final hash from a claimed mix, without a context: the cheap
/// pre-check before the full verification (multi-algo.md §3). It doesn't
/// prove the mix; `KawPowContext::hash` does.
pub fn kawpow_final(
    height: u64,
    header_hash: &[u8; 32],
    mix: &[u8; 32],
    nonce: u64,
) -> Result<[u8; 32], PowError> {
    let number = block_number(height)?;
    let mut out = [0u8; 32];
    // SAFETY: every pointer is to a 32-byte buffer; no context is involved.
    unsafe {
        kstd_kawpow_final(
            number,
            header_hash.as_ptr(),
            mix.as_ptr(),
            nonce,
            out.as_mut_ptr(),
        );
    }
    Ok(out)
}
