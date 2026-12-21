//! The GPU lane's OpenCL backend (ADR 0073): our own KawPow kernel,
//! generated per ProgPoW period from the public specification and checked
//! against the CPU reference ([`crate::gpu::CpuKawPow`]). OpenCL is loaded
//! at run time: without it, there are simply no GPUs to offer.
//!
//! On Windows the OpenCL loader comes from System32 only (ADR 0086 item
//! 15, as pentest F-35's fix does for the temperature libraries): `opencl3`
//! opens `OpenCL.dll` by bare name, which searches the program's own
//! folder first, so a DLL planted next to `kstd-miner.exe` or the wallet
//! would run as the user. [`runtime_ready`] loads System32's copy first;
//! Windows then hands that already-loaded module to any later load by the
//! same bare name, before searching any folder.

use std::ffi::{c_char, c_void, CStr};
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use opencl3::command_queue::CommandQueue;
use opencl3::context::Context;
use opencl3::device::{get_all_devices, Device, CL_DEVICE_TYPE_GPU};
use opencl3::kernel::{ExecuteKernel, Kernel};
use opencl3::memory::{Buffer, CL_MEM_COPY_HOST_PTR, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE};
use opencl3::program::Program;
use opencl3::types::{cl_int, cl_uint, cl_ulong, CL_BLOCKING};
use primitive_types::U256;

use crate::gpu::GpuError;
use crate::gpu_temp::Vendor;
use crate::kawpow_cl::{kernel_source, GROUP_HASHES, GROUP_SIZE, PERIOD_LENGTH};
use keystead_pow_algos::KawPowContext;

/// A GPU OpenCL offers, as the user sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    /// Its place in OpenCL's list, to pick it by.
    pub index: usize,
    pub name: String,
    pub vendor: String,
    /// Device memory, in bytes (KawPow's DAG needs about 1 GB and grows
    /// 8 MB per epoch).
    pub memory: u64,
    /// Its vendor and PCI bus, where OpenCL gives them: how its
    /// temperature is found ([`crate::gpu_temp`]).
    pub bus: Option<(Vendor, u32)>,
}

/// The vendor and PCI bus of an OpenCL GPU, through AMD's or NVIDIA's
/// OpenCL extension.
fn bus_of(device: &Device, vendor: &str) -> Option<(Vendor, u32)> {
    let vendor_lower = vendor.to_ascii_lowercase();
    if vendor_lower.contains("advanced micro devices") || vendor_lower.contains("amd") {
        device.pci_bus_id_amd().ok().map(|bus| (Vendor::Amd, bus))
    } else if vendor_lower.contains("nvidia") {
        device.pci_bus_id_nv().ok().map(|bus| (Vendor::Nvidia, bus))
    } else {
        None
    }
}

/// The vendor and PCI bus of every GPU OpenCL lists that gives them.
pub fn gpu_buses() -> Vec<(Vendor, u32)> {
    gpus().into_iter().filter_map(|g| g.bus).collect()
}

/// Whether OpenCL may be used: on Windows, once System32's `OpenCL.dll`
/// is loaded and kept for the life of the process; elsewhere always (the
/// system's own search, unchanged). Decided once.
pub fn runtime_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(pin_runtime)
}

#[cfg(windows)]
fn pin_runtime() -> bool {
    // `opencl3` tries each path in this variable before the bare name; a
    // path of anyone's choosing is exactly what System32-only rules out.
    if std::env::var_os("OPENCL_DYLIB_PATH").is_some() {
        // Once (this runs once per process, `runtime_ready`), so the user
        // learns why no GPU is offered rather than guessing at drivers.
        eprintln!(
            "GPU mining is off: OPENCL_DYLIB_PATH is set, and OpenCL is only loaded from \
             System32; unset it to mine on the GPU"
        );
        return false;
    }
    static PINNED: OnceLock<Option<libloading::os::windows::Library>> = OnceLock::new();
    PINNED.get_or_init(|| load_system32("OpenCL.dll")).is_some()
}

#[cfg(not(windows))]
fn pin_runtime() -> bool {
    true
}

/// Loads `name` from System32 and nowhere else; `None` if it isn't there
/// or doesn't load.
#[cfg(windows)]
pub(crate) fn load_system32(name: &str) -> Option<libloading::os::windows::Library> {
    use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: a system library from System32 (the OpenCL ICD loader the
    // GPU driver installs); loading it runs only its own initialisation,
    // which has no preconditions.
    unsafe { Library::load_with_flags(name, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()
}

/// The GPUs on this computer, empty where OpenCL is missing (or, on
/// Windows, not in System32) or offers none.
pub fn gpus() -> Vec<GpuInfo> {
    gpus_if(runtime_ready())
}

/// [`gpus`], given whether the OpenCL runtime may be used.
fn gpus_if(ready: bool) -> Vec<GpuInfo> {
    if !ready {
        return Vec::new();
    }
    let Ok(ids) = get_all_devices(CL_DEVICE_TYPE_GPU) else {
        return Vec::new();
    };
    ids.into_iter()
        .enumerate()
        .map(|(index, id)| {
            let device = Device::new(id);
            let vendor = device.vendor().unwrap_or_default();
            GpuInfo {
                index,
                name: device.name().unwrap_or_else(|_| "an unnamed GPU".into()),
                bus: bus_of(&device, &vendor),
                vendor,
                memory: device.global_mem_size().unwrap_or(0),
            }
        })
        .collect()
}

/// Keccak-f[1600] and the ethash dataset item, in OpenCL C. Written from
/// the Keccak and ethash specifications (and Ravencoin's Apache-2.0
/// reference, `ethash.cpp`), checked item by item against that reference.
const DAG_SOURCE: &str = r#"
__constant ulong KECCAK_RC[24] = {
    0x0000000000000001UL, 0x0000000000008082UL, 0x800000000000808AUL, 0x8000000080008000UL,
    0x000000000000808BUL, 0x0000000080000001UL, 0x8000000080008081UL, 0x8000000000008009UL,
    0x000000000000008AUL, 0x0000000000000088UL, 0x0000000080008009UL, 0x000000008000000AUL,
    0x000000008000808BUL, 0x800000000000008BUL, 0x8000000000008089UL, 0x8000000000008003UL,
    0x8000000000008002UL, 0x8000000000000080UL, 0x000000000000800AUL, 0x800000008000000AUL,
    0x8000000080008081UL, 0x8000000000008080UL, 0x0000000080000001UL, 0x8000000080008008UL};
__constant uint KECCAK_ROTC[24] = {1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14,
                                   27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44};
__constant uint KECCAK_PILN[24] = {10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4,
                                   15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1};

void keccak_f1600(ulong st[25]) {
    ulong bc[5], t;
    for (uint r = 0; r < 24; r++) {
        for (uint i = 0; i < 5; i++)
            bc[i] = st[i] ^ st[i + 5] ^ st[i + 10] ^ st[i + 15] ^ st[i + 20];
        for (uint i = 0; i < 5; i++) {
            t = bc[(i + 4) % 5] ^ rotate(bc[(i + 1) % 5], (ulong)1);
            for (uint j = 0; j < 25; j += 5) st[j + i] ^= t;
        }
        t = st[1];
        for (uint i = 0; i < 24; i++) {
            uint j = KECCAK_PILN[i];
            bc[0] = st[j];
            st[j] = rotate(t, (ulong)KECCAK_ROTC[i]);
            t = bc[0];
        }
        for (uint j = 0; j < 25; j += 5) {
            for (uint i = 0; i < 5; i++) bc[i] = st[j + i];
            for (uint i = 0; i < 5; i++) st[j + i] ^= (~bc[(i + 1) % 5]) & bc[(i + 2) % 5];
        }
        st[0] ^= KECCAK_RC[r];
    }
}

/* Keccak-512 (original padding) of 64 bytes, in place, as 16 words. */
void keccak512_64(uint w[16]) {
    ulong st[25];
    for (uint i = 0; i < 25; i++) st[i] = 0;
    for (uint i = 0; i < 8; i++) st[i] = (ulong)w[2 * i] | ((ulong)w[2 * i + 1] << 32);
    /* 0x01 right after the input, 0x80 at the end of the 72-byte rate. */
    st[8] = 0x8000000000000001UL;
    keccak_f1600(st);
    for (uint i = 0; i < 8; i++) {
        w[2 * i] = (uint)st[i];
        w[2 * i + 1] = (uint)(st[i] >> 32);
    }
}

#define FNV_PRIME 0x01000193u
uint fnv1(uint u, uint v) { return (u * FNV_PRIME) ^ v; }

/* ethash's 512-bit dataset item `index` (512 parents), for items
   start .. start + get_global_size(0). */
__kernel void dag_items(__global const uint* cache, uint cache_items,
                        __global uint* dag, uint start) {
    uint index = start + get_global_id(0);
    uint mix[16];
    uint c = index % cache_items;
    for (uint i = 0; i < 16; i++) mix[i] = cache[c * 16 + i];
    mix[0] ^= index;
    keccak512_64(mix);
    for (uint j = 0; j < 512; j++) {
        uint parent = fnv1(index ^ j, mix[j % 16]) % cache_items;
        for (uint i = 0; i < 16; i++) mix[i] = fnv1(mix[i], cache[parent * 16 + i]);
    }
    keccak512_64(mix);
    for (uint i = 0; i < 16; i++) dag[(ulong)index * 16 + i] = mix[i];
}
"#;

/// 512-bit items built per dispatch: kept well under Windows' 2-second GPU
/// watchdog.
const DAG_CHUNK: usize = 1 << 16;

/// An OpenCL object (context, queue, program, kernel or buffer) the lane
/// holds. Counted in its device's tally while it lives ([`Live`]), and
/// released by the raw call when dropped: `opencl3`'s own `Drop` panics
/// when a release fails, as it may once the driver has faulted, and a
/// panic there ended the lane's thread for good (RTX 4060 report,
/// 2026-12-19). A failed release is ignored: the object is gone either way
/// as far as the lane is concerned, and nothing else can be done with it.
struct Cl<T: Release> {
    inner: ManuallyDrop<T>,
    live: Live,
}

/// How many OpenCL objects one GPU backend holds, across every rebuild of
/// its device: what the leak check reads ([`OpenClKawPow::live_objects`]).
#[derive(Clone, Default)]
struct Live(Arc<AtomicUsize>);

impl Live {
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl<T: Release> Cl<T> {
    fn new(inner: T, live: &Live) -> Self {
        live.0.fetch_add(1, Ordering::SeqCst);
        Cl {
            inner: ManuallyDrop::new(inner),
            live: live.clone(),
        }
    }
}

impl<T: Release> Deref for Cl<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: Release> Drop for Cl<T> {
    fn drop(&mut self) {
        // SAFETY: taken exactly once, here, and `inner` is never used again.
        let inner = unsafe { ManuallyDrop::take(&mut self.inner) };
        let _ = inner.release();
        self.live.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Releasing an OpenCL object by its raw handle, returning the driver's
/// error instead of panicking; the `opencl3` wrapper is forgotten so its
/// own (panicking) release never runs as well.
trait Release {
    fn release(self) -> Result<(), cl_int>;
}

impl<T> Release for Buffer<T> {
    fn release(self) -> Result<(), cl_int> {
        use opencl3::memory::ClMem;
        let raw = self.get();
        std::mem::forget(self);
        // SAFETY: this wrapper's one reference, released once; the wrapper
        // is forgotten, so nothing uses or releases the handle again.
        unsafe { opencl3::memory::release_mem_object(raw) }
    }
}

impl Release for Kernel {
    fn release(self) -> Result<(), cl_int> {
        let raw = self.get();
        std::mem::forget(self);
        // SAFETY: as for a buffer.
        unsafe { opencl3::kernel::release_kernel(raw) }
    }
}

impl Release for Program {
    fn release(self) -> Result<(), cl_int> {
        let raw = self.get();
        // The wrapper's copy of its kernel names (a short string) goes with
        // it, as the context's device list does below.
        std::mem::forget(self);
        // SAFETY: as for a buffer.
        unsafe { opencl3::program::release_program(raw) }
    }
}

impl Release for CommandQueue {
    fn release(self) -> Result<(), cl_int> {
        let raw = self.get();
        std::mem::forget(self);
        // SAFETY: as for a buffer.
        unsafe { opencl3::command_queue::release_command_queue(raw) }
    }
}

impl Release for Context {
    fn release(self) -> Result<(), cl_int> {
        let raw = self.get();
        // The wrapper's list of its one device (a few bytes of host memory)
        // goes with it: `opencl3` offers no way to free it without running
        // its panicking release. Bytes per rebuild (and, for programs, per
        // ProgPoW period kernel replaced, about every 3 blocks): some
        // kilobytes a day, against a panic that ended the lane.
        std::mem::forget(self);
        // SAFETY: as for a buffer.
        unsafe { opencl3::context::context::release_context(raw) }
    }
}

/// The driver's own words about its last error on any of our contexts,
/// from OpenCL's context callback: a driver says there what a bare error
/// code doesn't ("CL_OUT_OF_RESOURCES error executing clFinish on ...").
/// Taken by the next failure's message ([`driver_note`]).
static DRIVER_NOTE: Mutex<Option<String>> = Mutex::new(None);

/// What a driver's note may hold: printable ASCII only (it is shown in the
/// wallet and printed by `kstd-miner`; pentest F-36), and not much of it.
const DRIVER_NOTE_CHARS: usize = 300;

/// OpenCL's context callback. Runs on a driver thread: it must not panic
/// (it would abort the process across the C boundary), so it only copies
/// the text, and a poisoned lock just loses the note.
unsafe extern "C" fn note_driver_error(
    errinfo: *const c_char,
    _private_info: *const c_void,
    _cb: usize,
    _user_data: *mut c_void,
) {
    if errinfo.is_null() {
        return;
    }
    // SAFETY: OpenCL passes a NUL-terminated string, valid for this call.
    let text = unsafe { CStr::from_ptr(errinfo) }.to_bytes();
    let text: String = text
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { ' ' })
        .take(DRIVER_NOTE_CHARS)
        .collect();
    if let Ok(mut note) = DRIVER_NOTE.lock() {
        *note = Some(text.trim().to_string());
    }
}

/// The driver's note since the last one taken, as `" (the driver says:
/// ...)"`, or nothing.
fn driver_note() -> String {
    let note = DRIVER_NOTE.lock().ok().and_then(|mut n| n.take());
    match note {
        Some(text) if !text.is_empty() => format!(" (the driver says: {text})"),
        _ => String::new(),
    }
}

/// The light cache on the device, as the little-endian 32-bit words the
/// DAG kernel reads. On a little-endian host the cache's bytes already are
/// those words, so OpenCL copies them straight from the context (pentest
/// F-32: a second full host copy, gigabytes at a hostile epoch, was made
/// first and again on every retry).
fn cache_buffer(
    context: &Context,
    cache: &[u8],
    live: &Live,
) -> Result<Cl<Buffer<cl_uint>>, GpuError> {
    let count = cache.len() / 4;
    let buffer = if cfg!(target_endian = "little") {
        // SAFETY: COPY_HOST_PTR only reads `count` words from the pointer,
        // during this call, and `cache` holds that many (it lives as long
        // as the context it came from, borrowed here). OpenCL copies byte
        // for byte, so the pointer needs no word alignment. The `*mut` is
        // what the C signature asks for; nothing writes through it.
        unsafe {
            Buffer::<cl_uint>::create(
                context,
                CL_MEM_READ_ONLY | CL_MEM_COPY_HOST_PTR,
                count,
                cache.as_ptr().cast_mut().cast(),
            )
        }
        .map_err(cl)
    } else {
        let mut words: Vec<cl_uint> = cache
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        // SAFETY: a read-only device copy of `words` (COPY_HOST_PTR reads it
        // during the call only).
        unsafe {
            Buffer::<cl_uint>::create(
                context,
                CL_MEM_READ_ONLY | CL_MEM_COPY_HOST_PTR,
                words.len(),
                words.as_mut_ptr().cast(),
            )
        }
        .map_err(cl)
    }?;
    Ok(Cl::new(buffer, live))
}

/// One OpenCL GPU, set up for KawPow. Fields drop in the order written:
/// what runs on the queue first, the queue, and the context last.
pub struct OpenClDevice {
    pub info: GpuInfo,
    /// Search kernels, by ProgPoW period (each compiled once; a period is
    /// 3 blocks).
    kernels: Vec<(u64, Cl<Kernel>, Cl<Program>)>,
    /// The epoch's dataset on the device: its epoch, the buffer, and its
    /// size in 512-bit items.
    dag: Option<(u64, Cl<Buffer<cl_uint>>, u64)>,
    dag_kernel: Cl<Kernel>,
    queue: Cl<CommandQueue>,
    context: Cl<Context>,
    /// The tally every object above is counted in.
    live: Live,
}

/// Search kernels kept: the current period's and a couple more.
const KERNELS_KEPT: usize = 3;
/// Winners one dispatch reports at most (one is all a miner needs; more
/// are counted, see [`SearchOutput::truncated`]).
const MAX_RESULTS: usize = 64;
/// Hashes per dispatch: kept well under Windows' 2-second GPU watchdog.
const SEARCH_CHUNK: u64 = 1 << 18;

/// What a search found: winning nonces, and with `record`, every hash's
/// final and mix words (16 words a nonce, in nonce order).
pub struct SearchOutput {
    pub winners: Vec<u64>,
    pub recorded: Vec<u32>,
    /// A dispatch found more winners than it could report.
    pub truncated: bool,
}

fn cl(e: impl std::fmt::Display) -> GpuError {
    GpuError(format!("OpenCL: {e}"))
}

/// [`cl`], naming the step that failed: an error code alone ("out of
/// resources") doesn't say whether the dataset, a search or a read did.
fn cl_at(step: &'static str) -> impl Fn(opencl3::error_codes::ClError) -> GpuError {
    move |e| GpuError(format!("OpenCL, {step}: {e}"))
}

impl OpenClDevice {
    /// Opens the GPU `index` of [`gpus`].
    pub fn open(index: usize) -> Result<Self, GpuError> {
        OpenClDevice::open_counted(index, &Live::default())
    }

    /// [`Self::open`], counting its objects in `live`.
    fn open_counted(index: usize, live: &Live) -> Result<Self, GpuError> {
        let info = gpus()
            .into_iter()
            .find(|g| g.index == index)
            .ok_or_else(|| GpuError(format!("no OpenCL GPU number {index}")))?;
        // A note left from before (another card's, or the device just torn
        // down) must not be read as this device's.
        let _ = driver_note();
        let ids = get_all_devices(CL_DEVICE_TYPE_GPU).map_err(cl_at("listing the GPUs"))?;
        let id = *ids
            .get(index)
            .ok_or_else(|| GpuError(format!("no OpenCL GPU number {index}")))?;
        let context =
            Context::from_devices(&[id], &[], Some(note_driver_error), std::ptr::null_mut())
                .map_err(cl_at("making a context"))?;
        let context = Cl::new(context, live);
        let queue = CommandQueue::create_default_with_properties(&context, 0, 0)
            .map_err(cl_at("making a command queue"))?;
        let queue = Cl::new(queue, live);
        let program = Program::create_and_build_from_source(&context, DAG_SOURCE, "")
            .map_err(|log| GpuError(format!("the DAG kernel didn't build: {log}")))?;
        let program = Cl::new(program, live);
        let dag_kernel = Cl::new(Kernel::create(&program, "dag_items").map_err(cl)?, live);
        Ok(OpenClDevice {
            info,
            kernels: Vec::new(),
            dag: None,
            dag_kernel,
            queue,
            context,
            live: live.clone(),
        })
    }

    /// Builds the epoch's dataset on the device (about 1 GB at epoch 0),
    /// unless it's there already. Returns its size in 512-bit items.
    pub fn prepare_dag(&mut self, epoch: &KawPowContext) -> Result<u64, GpuError> {
        if let Some((e, _, items)) = &self.dag {
            if *e == epoch.epoch() {
                return Ok(*items);
            }
        }
        // The old dataset goes first: two never fit together.
        self.dag = None;
        let cache = epoch.light_cache();
        let cache_items = (cache.len() / 64) as cl_uint;
        let cache_buffer = cache_buffer(&self.context, cache, &self.live)?;
        let items = epoch.full_dataset_items() * 2;
        let total = usize::try_from(items).map_err(cl)?;
        let words_needed = total * 16;
        // SAFETY: a fresh device buffer, no host pointer.
        let dag = unsafe {
            Buffer::<cl_uint>::create(
                &self.context,
                CL_MEM_READ_WRITE,
                words_needed,
                std::ptr::null_mut(),
            )
        }
        .map_err(|e| {
            GpuError(format!(
                "the GPU hasn't room for the {} MB dataset: {e}",
                (words_needed * 4) >> 20
            ))
        })?;
        let dag = Cl::new(dag, &self.live);
        let mut start = 0usize;
        while start < total {
            let count = DAG_CHUNK.min(total - start);
            let start_arg = start as cl_uint;
            // SAFETY: the arguments match the kernel's signature (the
            // buffers themselves, `&*`, not their wrappers); each work item
            // writes only its own item, inside the buffer.
            unsafe {
                ExecuteKernel::new(&self.dag_kernel)
                    .set_arg(&*cache_buffer)
                    .set_arg(&cache_items)
                    .set_arg(&*dag)
                    .set_arg(&start_arg)
                    .set_global_work_size(count)
                    .enqueue_nd_range(&self.queue)
            }
            .map_err(cl_at("building the dataset"))?;
            self.queue
                .finish()
                .map_err(cl_at("waiting for the dataset"))?;
            start += count;
        }
        self.dag = Some((epoch.epoch(), dag, items));
        Ok(items)
    }

    /// The search kernel for a ProgPoW period, compiled once.
    fn kernel_for(&mut self, period: u64) -> Result<usize, GpuError> {
        if let Some(i) = self.kernels.iter().position(|(p, _, _)| *p == period) {
            return Ok(i);
        }
        let program =
            Program::create_and_build_from_source(&self.context, &kernel_source(period), "")
                .map_err(|log| GpuError(format!("the KawPow kernel didn't build: {log}")))?;
        let program = Cl::new(program, &self.live);
        let kernel = Cl::new(Kernel::create(&program, "search").map_err(cl)?, &self.live);
        if self.kernels.len() >= KERNELS_KEPT {
            self.kernels.remove(0);
        }
        self.kernels.push((period, kernel, program));
        Ok(self.kernels.len() - 1)
    }

    // The kernel's own inputs, one each: grouping them would only hide that.
    #[allow(clippy::too_many_arguments)]
    /// Hashes `count` nonces from `start` at `height` (rounded up to a whole
    /// group of 16), reporting those whose final hash meets `target`. The
    /// epoch's dataset must be prepared ([`Self::prepare_dag`]).
    pub fn search(
        &mut self,
        epoch: &KawPowContext,
        header_hash: &[u8; 32],
        height: u64,
        target: U256,
        start: u64,
        count: u64,
        record: bool,
    ) -> Result<SearchOutput, GpuError> {
        self.prepare_dag(epoch)?;
        let index = self.kernel_for(height / PERIOD_LENGTH)?;
        let Some((_, dag, items)) = &self.dag else {
            return Err(GpuError("no dataset on the device".into()));
        };
        let dag_items = u32::try_from(items / 4).map_err(cl)?;
        let kernel = &self.kernels[index].1;
        let live = &self.live;
        let mut header: Vec<cl_uint> = header_hash
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        let mut target_be = [0u8; 32];
        target.to_big_endian(&mut target_be);
        let mut target_words: Vec<cl_uint> = target_be
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_be_bytes(*b))
            .collect();
        // SAFETY: read-only device copies of the host vectors.
        let header_buf = unsafe {
            Buffer::<cl_uint>::create(
                &self.context,
                CL_MEM_READ_ONLY | CL_MEM_COPY_HOST_PTR,
                8,
                header.as_mut_ptr().cast(),
            )
        }
        .map_err(cl_at("copying the header"))?;
        let header_buf = Cl::new(header_buf, live);
        // SAFETY: as above.
        let target_buf = unsafe {
            Buffer::<cl_uint>::create(
                &self.context,
                CL_MEM_READ_ONLY | CL_MEM_COPY_HOST_PTR,
                8,
                target_words.as_mut_ptr().cast(),
            )
        }
        .map_err(cl_at("copying the target"))?;
        let target_buf = Cl::new(target_buf, live);
        let count = count.div_ceil(GROUP_HASHES as u64) * GROUP_HASHES as u64;
        let mut winners = Vec::new();
        let mut recorded = Vec::new();
        let mut truncated = false;
        let mut done = 0u64;
        while done < count {
            let chunk = SEARCH_CHUNK.min(count - done);
            let chunk_start = start.wrapping_add(done);
            let mut results = vec![0 as cl_uint; 1 + 2 * MAX_RESULTS];
            // SAFETY: a device copy of the zeroed results.
            let results_buf = unsafe {
                Buffer::<cl_uint>::create(
                    &self.context,
                    CL_MEM_READ_WRITE | CL_MEM_COPY_HOST_PTR,
                    results.len(),
                    results.as_mut_ptr().cast(),
                )
            }
            .map_err(cl_at("making the results buffer"))?;
            let results_buf = Cl::new(results_buf, live);
            let record_words = if record {
                usize::try_from(chunk).map_err(cl)? * 16
            } else {
                1
            };
            // SAFETY: a fresh device buffer, no host pointer.
            let recorded_buf = unsafe {
                Buffer::<cl_uint>::create(
                    &self.context,
                    CL_MEM_READ_WRITE,
                    record_words,
                    std::ptr::null_mut(),
                )
            }
            .map_err(cl_at("making the record buffer"))?;
            let recorded_buf = Cl::new(recorded_buf, live);
            let start_arg: cl_ulong = chunk_start;
            let max_results = MAX_RESULTS as cl_uint;
            let record_arg = cl_uint::from(record);
            let groups = usize::try_from(chunk).map_err(cl)? / GROUP_HASHES;
            // SAFETY: the arguments match the kernel's signature (the
            // buffers themselves, `&*`, not their wrappers): each group
            // reads the dataset within `dag_items` items and writes its own
            // results slots and recorded words.
            unsafe {
                ExecuteKernel::new(kernel)
                    .set_arg(&**dag)
                    .set_arg(&dag_items)
                    .set_arg(&*header_buf)
                    .set_arg(&start_arg)
                    .set_arg(&*target_buf)
                    .set_arg(&*results_buf)
                    .set_arg(&max_results)
                    .set_arg(&*recorded_buf)
                    .set_arg(&record_arg)
                    .set_global_work_size(groups * GROUP_SIZE)
                    .set_local_work_size(GROUP_SIZE)
                    .enqueue_nd_range(&self.queue)
            }
            .map_err(cl_at("starting a search"))?;
            // SAFETY: blocking reads into host buffers of the same sizes.
            unsafe {
                self.queue
                    .enqueue_read_buffer(&*results_buf, CL_BLOCKING, 0, &mut results, &[])
                    .map_err(cl_at("reading a search's results"))?;
            }
            truncated |= results[0] as usize > MAX_RESULTS;
            let found = (results[0] as usize).min(MAX_RESULTS);
            for k in 0..found {
                winners.push(u64::from(results[1 + 2 * k]) | (u64::from(results[2 + 2 * k]) << 32));
            }
            if record {
                let mut words = vec![0 as cl_uint; record_words];
                // SAFETY: as above.
                unsafe {
                    self.queue
                        .enqueue_read_buffer(&*recorded_buf, CL_BLOCKING, 0, &mut words, &[])
                        .map_err(cl_at("reading recorded hashes"))?;
                }
                recorded.extend_from_slice(&words);
            }
            done += chunk;
        }
        winners.sort_unstable();
        Ok(SearchOutput {
            winners,
            recorded,
            truncated,
        })
    }

    /// The 2048-bit dataset item `index` (four 512-bit items) as the device
    /// holds it, for checking against the reference.
    pub fn read_dataset_item(&self, index: u32) -> Result<[u8; 256], GpuError> {
        let Some((_, dag, items)) = &self.dag else {
            return Err(GpuError("no dataset on the device".into()));
        };
        if u64::from(index) >= items / 4 {
            return Err(GpuError(format!("no dataset item {index}")));
        }
        let mut words = [0 as cl_uint; 64];
        // SAFETY: a blocking read of 64 words at item `index`'s offset,
        // inside the buffer (checked above).
        unsafe {
            self.queue.enqueue_read_buffer(
                &**dag,
                CL_BLOCKING,
                usize::try_from(index).map_err(cl)? * 256,
                &mut words,
                &[],
            )
        }
        .map_err(cl)?;
        let mut out = [0u8; 256];
        for (i, w) in words.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        Ok(out)
    }
}

/// The GPU lane's OpenCL device (ADR 0073). Every winner the GPU reports
/// is recomputed with the CPU reference before it's used: a GPU answer the
/// reference doesn't confirm is an error (a release blocker), never a
/// block.
pub struct OpenClKawPow {
    /// Its place in OpenCL's list, to open it again after a failure.
    index: usize,
    name: String,
    bus: Option<(Vendor, u32)>,
    /// Device memory in bytes, as OpenCL reports it (0 if it didn't).
    memory: u64,
    device: Recovering<OpenClDevice>,
    /// Every OpenCL object this backend holds, across rebuilds.
    live: Live,
    /// The CPU reference's context for the current epoch: the light cache
    /// the dataset is built from, and the check of every winner. Kept over
    /// a rebuild: it is host memory, and still right.
    epoch: Mutex<Option<KawPowContext>>,
    batch: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A device that is opened when needed and, after any failure (an error
/// or a panic in the driver's wrapper), torn down whole and opened afresh
/// on the next try. A driver can leave a context unusable after a fault (a
/// GPU reset, running out of resources): retrying on it failed forever,
/// until the app was restarted (RTX 4060 report, 2026-12-19). Dropping
/// the device releases everything it held (its buffers, dataset, kernels,
/// queue and context), so a rebuild starts from an empty card.
struct Recovering<D> {
    slot: Mutex<Option<D>>,
    /// Times the device has been opened.
    opened: AtomicU64,
}

impl<D> Recovering<D> {
    fn new(device: Option<D>) -> Self {
        Recovering {
            opened: AtomicU64::new(u64::from(device.is_some())),
            slot: Mutex::new(device),
        }
    }

    /// Runs `work` on the device, opening it with `open` first if it isn't
    /// open. A failed `work` leaves no device behind.
    fn run<R>(
        &self,
        open: impl FnOnce() -> Result<D, GpuError>,
        work: impl FnOnce(&mut D) -> Result<R, GpuError>,
    ) -> Result<R, GpuError> {
        let mut slot = lock(&self.slot);
        // Opening runs inside the guard too: a faulted driver can fail a
        // reopen (a program that won't build) through the same panicking
        // release, and that must not end the lane's thread either.
        let result = catch_unwind(AssertUnwindSafe(|| {
            let device = match slot.take() {
                Some(device) => device,
                None => {
                    let device = open()?;
                    self.opened.fetch_add(1, Ordering::SeqCst);
                    device
                }
            };
            work(slot.insert(device))
        }))
        .unwrap_or_else(|_| {
            Err(GpuError(
                "the GPU driver's interface failed unexpectedly".into(),
            ))
        });
        if result.is_err() {
            // Released now, before the back-off's wait, so the card's
            // memory is free for the next try (and for anything else).
            *slot = None;
        }
        result
    }

    /// Drops the device; the next [`Self::run`] opens it again.
    fn reset(&self) {
        *lock(&self.slot) = None;
    }

    fn opened(&self) -> u64 {
        self.opened.load(Ordering::SeqCst)
    }
}

impl OpenClKawPow {
    /// Opens GPU `index` of [`gpus`]; `batch` nonces per search.
    pub fn open(index: usize, batch: u64) -> Result<Self, GpuError> {
        let live = Live::default();
        let device = OpenClDevice::open_counted(index, &live)?;
        Ok(OpenClKawPow {
            index,
            name: device.info.name.clone(),
            bus: device.info.bus,
            memory: device.info.memory,
            device: Recovering::new(Some(device)),
            live,
            epoch: Mutex::new(None),
            batch: batch.max(GROUP_HASHES as u64),
        })
    }

    /// OpenCL objects this backend holds now (contexts, queues, programs,
    /// kernels, buffers): none once its device is torn down.
    pub fn live_objects(&self) -> usize {
        self.live.get()
    }

    /// Times the device has been opened: once, plus once per rebuild after
    /// a failure.
    pub fn times_opened(&self) -> u64 {
        self.device.opened()
    }

    /// Tears the device down as a failure does; the next search opens it
    /// again. For the leak check.
    pub fn reset_device(&self) {
        self.device.reset();
    }

    /// Opens the device again. A driver reset can reorder OpenCL's list, so
    /// the card is found by its PCI bus where the driver gives it (two
    /// identical cards share a name), and by its old place otherwise; a
    /// card of another name there is refused, not mined on.
    fn reopen(&self) -> Result<OpenClDevice, GpuError> {
        let index = match self.bus {
            Some(bus) => gpus()
                .into_iter()
                .find(|g| g.bus == Some(bus))
                .map(|g| g.index)
                .ok_or_else(|| {
                    GpuError(format!(
                        "{} is no longer in OpenCL's list of GPUs",
                        self.name
                    ))
                })?,
            None => self.index,
        };
        let device = OpenClDevice::open_counted(index, &self.live)?;
        if device.info.name != self.name {
            return Err(GpuError(format!(
                "the graphics card list changed: GPU {index} is now {}, not {}",
                device.info.name, self.name
            )));
        }
        Ok(device)
    }
}

impl crate::gpu::GpuBackend for OpenClKawPow {
    fn name(&self) -> String {
        self.name.clone()
    }

    /// From the vendor's driver library ([`crate::gpu_temp`]); OpenCL
    /// reports none. `None` where neither is installed (ADR 0067: the lane
    /// says it can't read it).
    fn temperature(&self) -> Option<f32> {
        let (vendor, bus) = self.bus?;
        crate::gpu_temp::read(vendor, bus)
    }

    fn batch(&self) -> u64 {
        self.batch
    }

    fn memory(&self) -> Option<u64> {
        (self.memory > 0).then_some(self.memory)
    }

    fn search(
        &self,
        header_hash: &[u8; 32],
        height: u64,
        target: U256,
        start: u64,
        count: u64,
    ) -> Result<Option<(u64, [u8; 32])>, GpuError> {
        let epoch_number = keystead_pow_algos::kawpow_epoch(height);
        let mut epoch = lock(&self.epoch);
        if epoch.as_ref().map(KawPowContext::epoch) != Some(epoch_number) {
            // Here too, not only where the job is made: this is what
            // builds the cache (pentest F-32).
            crate::gpu::check_kawpow_epoch(epoch_number, self.memory())?;
            *epoch = None;
            *epoch = Some(KawPowContext::new(epoch_number).map_err(|e| GpuError(e.to_string()))?);
        }
        let Some(epoch) = epoch.as_ref() else {
            return Err(GpuError("no KawPow context".into()));
        };
        let searched = self.device.run(
            || self.reopen(),
            |device| {
                let found =
                    device.search(epoch, header_hash, height, target, start, count, false)?;
                // The first winner is all a block needs; it must be the
                // reference's. A wrong answer counts as the device failing:
                // it is set up afresh too.
                let Some(&nonce) = found.winners.first() else {
                    return Ok(None);
                };
                let check = epoch
                    .hash(height, header_hash, nonce)
                    .map_err(|e| GpuError(e.to_string()))?;
                if U256::from_big_endian(&check.final_hash) <= target {
                    return Ok(Some((nonce, check.mix)));
                }
                Err(GpuError(format!(
                    "the GPU's answer for nonce {nonce} differs from the CPU reference, \
                     so nothing it finds is used (please report it)"
                )))
            },
        );
        // The driver's own words, where it gave any, with the error.
        searched.map_err(|e| GpuError(format!("{}{}", e.0, driver_note())))
    }
}

/// Hashes per second on GPU `index`, over about `seconds` (the epoch-0
/// dataset is built first and not timed).
pub fn benchmark_kawpow(index: usize, seconds: f32) -> Result<u64, GpuError> {
    let epoch = KawPowContext::new(0).map_err(|e| GpuError(e.to_string()))?;
    let mut device = OpenClDevice::open(index)?;
    device.prepare_dag(&epoch)?;
    let header = [0x5au8; 32];
    // Warm up (the kernel's first build), then time.
    device.search(&epoch, &header, 1, U256::zero(), 0, 1 << 16, false)?;
    let started = std::time::Instant::now();
    let mut hashes = 0u64;
    let mut start = 1u64 << 32;
    while started.elapsed().as_secs_f32() < seconds {
        device.search(&epoch, &header, 1, U256::zero(), start, SEARCH_CHUNK, false)?;
        hashes += SEARCH_CHUNK;
        start += SEARCH_CHUNK;
    }
    let secs = started.elapsed().as_secs_f64().max(0.001);
    Ok((hashes as f64 / secs) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    use opencl3::command_queue::CommandQueue;
    use opencl3::context::Context;
    use opencl3::kernel::{ExecuteKernel, Kernel};
    use opencl3::memory::{Buffer, CL_MEM_WRITE_ONLY};
    use opencl3::program::Program;
    use opencl3::types::{cl_uint, CL_BLOCKING};

    /// A stand-in OpenCL object whose release fails, as a faulted
    /// driver's may.
    struct FailingRelease(Arc<AtomicUsize>);
    impl Release for FailingRelease {
        fn release(self) -> Result<(), cl_int> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(-5) // CL_OUT_OF_RESOURCES
        }
    }

    /// Every object is counted while held and uncounted when dropped, and
    /// a failed release is ignored, never a panic (`opencl3`'s own `Drop`
    /// panics there, which ended the lane's thread).
    #[test]
    fn a_dropped_object_is_released_once_and_a_failed_release_does_not_panic() {
        let live = Live::default();
        let released = Arc::new(AtomicUsize::new(0));
        let objects: Vec<_> = (0..5)
            .map(|_| Cl::new(FailingRelease(Arc::clone(&released)), &live))
            .collect();
        assert_eq!(live.get(), 5);
        drop(objects);
        assert_eq!(live.get(), 0);
        assert_eq!(released.load(Ordering::SeqCst), 5);
    }

    /// A stand-in device that counts how many exist.
    struct FakeDevice(Arc<AtomicUsize>);
    impl FakeDevice {
        fn new(count: &Arc<AtomicUsize>) -> Self {
            count.fetch_add(1, Ordering::SeqCst);
            FakeDevice(Arc::clone(count))
        }
    }
    impl Drop for FakeDevice {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The lane's recovery, without a GPU: after every failure (an error,
    /// a panic in the driver's wrapper, a failed reopen) no device is left
    /// holding anything, and the next try opens a fresh one; a working
    /// device is kept, never reopened. Before, a failed device was kept and
    /// retried as it was, forever.
    #[test]
    fn a_failed_device_is_dropped_and_opened_afresh_on_the_next_try() {
        let count = Arc::new(AtomicUsize::new(0));
        let recovering = Recovering::new(Some(FakeDevice::new(&count)));
        let open = || Ok(FakeDevice::new(&count));
        let failed = || Err::<(), _>(GpuError("CL_OUT_OF_RESOURCES".into()));

        // Working: kept.
        for _ in 0..3 {
            recovering.run(open, |_| Ok(())).unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
        assert_eq!(recovering.opened(), 1);

        // A hundred failures in a row, of every kind: nothing is left
        // behind after any of them, and each try opened one device.
        for round in 0..100u64 {
            let error = match round % 3 {
                0 => recovering.run(open, |_| failed()).unwrap_err(),
                1 => recovering
                    .run(open, |_| -> Result<(), GpuError> {
                        panic!("clReleaseMemObject failed")
                    })
                    .unwrap_err(),
                _ => recovering
                    .run(
                        || Err(GpuError("no OpenCL GPU number 0".into())),
                        |_| Ok(()),
                    )
                    .unwrap_err(),
            };
            assert!(!error.0.is_empty());
            assert_eq!(count.load(Ordering::SeqCst), 0, "round {round}");
        }
        // 67 rounds failed in the work (34 errors, 33 panics): the first on
        // the device already open, each later one on a device opened for
        // it. The 33 failed opens opened nothing.
        assert_eq!(recovering.opened(), 1 + 66);

        // A reopen that panics (a program build failing through the
        // wrapper's panicking release) is an error too, never a dead lane.
        let error = recovering
            .run(
                || -> Result<FakeDevice, GpuError> { panic!("clReleaseProgram failed") },
                |_| Ok(()),
            )
            .unwrap_err();
        assert!(error.0.contains("failed unexpectedly"), "{}", error.0);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert_eq!(recovering.opened(), 1 + 66);

        // Working again: one device opened, then kept.
        recovering.run(open, |_| Ok(())).unwrap();
        recovering.run(open, |_| Ok(())).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(recovering.opened(), 1 + 66 + 1);
        drop(recovering);
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    /// The leak check on a real card: the lane's device torn down and set
    /// up again, dataset and all, again and again. Every OpenCL object is
    /// released each time (none held after a teardown, the same number
    /// after each rebuild), and the card never runs out of memory, which
    /// a kept 1 GB dataset per rebuild would make it do on an 8 GB card
    /// well before the tenth. Run where there's a GPU:
    /// `cargo test -p keystead-miner -- --ignored --nocapture rebuilds`.
    #[test]
    #[ignore = "ten dataset builds on the GPU, about a minute"]
    fn repeated_rebuilds_free_every_opencl_object() {
        use crate::gpu::GpuBackend;
        if gpus().is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        let backend = OpenClKawPow::open(0, 1 << 12).unwrap();
        let header = [9u8; 32];
        let mut held = None;
        for round in 0..10u64 {
            let started = std::time::Instant::now();
            match backend.search(&header, 5, U256::zero(), round << 20, 1 << 12) {
                Ok(None) => {}
                other => panic!("round {round}: {other:?}"),
            }
            let now = backend.live_objects();
            eprintln!(
                "round {round}: {now} OpenCL objects held, set up and searched in {:.1} s",
                started.elapsed().as_secs_f32()
            );
            assert!(now > 0);
            assert_eq!(*held.get_or_insert(now), now, "round {round}: objects grew");
            backend.reset_device();
            assert_eq!(backend.live_objects(), 0, "round {round}: left behind");
        }
        // Opened at first, then once for each of the nine rebuilds.
        assert_eq!(backend.times_opened(), 1 + 9);
    }

    /// ADR 0086 item 15: without a usable OpenCL runtime there are no
    /// GPUs to offer, and nothing is called into.
    #[test]
    fn without_the_runtime_there_are_no_gpus() {
        assert!(gpus_if(false).is_empty());
        if !runtime_ready() {
            assert!(gpus().is_empty());
        }
    }

    /// ADR 0086 item 15: a library is taken from System32 or not at all. A
    /// file of that name planted next to the program (where a bare-name
    /// load looks first) is never loaded; a real System32 library is.
    #[cfg(windows)]
    #[test]
    fn libraries_load_from_system32_only() {
        let exe_dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let name = "keystead-planted-opencl-test.dll";
        let planted = exe_dir.join(name);
        std::fs::write(&planted, b"not a library").unwrap();
        let loaded = load_system32(name);
        let _ = std::fs::remove_file(&planted);
        assert!(loaded.is_none());
        assert!(load_system32("keystead-no-such-opencl.dll").is_none());
        assert!(load_system32("version.dll").is_some());
    }
    /// The toolchain end to end on whatever GPU is here: build a kernel,
    /// run it, read back. Passes with a note where there's no GPU (CI).
    /// The GPU's dataset equals the reference's, item for item: the first,
    /// the last, and a spread between (ADR 0073).
    #[test]
    fn the_gpu_dataset_matches_the_reference() {
        if gpus().is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        let epoch = KawPowContext::new(0).unwrap();
        let mut device = OpenClDevice::open(0).unwrap();
        let started = std::time::Instant::now();
        let items = device.prepare_dag(&epoch).unwrap();
        eprintln!(
            "DAG: {} MB in {:.1} s",
            (items * 64) >> 20,
            started.elapsed().as_secs_f32()
        );
        let last = u32::try_from(items / 4 - 1).unwrap();
        for index in [0, 1, 2, 7, 8, 1_000, 123_456, last / 2, last - 1, last] {
            assert_eq!(
                device.read_dataset_item(index).unwrap(),
                epoch.dataset_item(index),
                "item {index}"
            );
        }
        // Built once per epoch.
        assert_eq!(device.prepare_dag(&epoch).unwrap(), items);
    }

    /// ADR 0073's check: the GPU's final and mix hashes equal the CPU
    /// reference's for every nonce, across periods (each its own program).
    #[test]
    fn the_gpu_hashes_match_the_reference_nonce_for_nonce() {
        if gpus().is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        let epoch = KawPowContext::new(0).unwrap();
        let mut device = OpenClDevice::open(0).unwrap();
        let header = *b"a KSTD KawPow header hash, 32 b!";
        for height in [0u64, 1, 3, 1_234, 7_499] {
            let start = 0x0123_4567_89ab_0000 + height;
            let out = device
                .search(&epoch, &header, height, U256::zero(), start, 64, true)
                .unwrap();
            assert!(out.winners.is_empty());
            for k in 0..64u64 {
                let want = epoch.hash(height, &header, start + k).unwrap();
                let words = &out.recorded[k as usize * 16..k as usize * 16 + 16];
                let mut final_hash = [0u8; 32];
                let mut mix = [0u8; 32];
                for i in 0..8 {
                    final_hash[i * 4..i * 4 + 4].copy_from_slice(&words[i].to_le_bytes());
                    mix[i * 4..i * 4 + 4].copy_from_slice(&words[8 + i].to_le_bytes());
                }
                assert_eq!(mix, want.mix, "height {height} nonce {k}: mix");
                assert_eq!(
                    final_hash, want.final_hash,
                    "height {height} nonce {k}: final"
                );
            }
        }
    }

    /// A search reports exactly the nonces whose final hash meets the
    /// target, as the reference says.
    #[test]
    fn the_gpu_finds_the_winners_the_reference_finds() {
        if gpus().is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        let epoch = KawPowContext::new(0).unwrap();
        let mut device = OpenClDevice::open(0).unwrap();
        let header = [7u8; 32];
        let height = 42;
        // About one nonce in 16 wins.
        let target = U256::MAX >> 4;
        let out = device
            .search(&epoch, &header, height, target, 1_000, 256, false)
            .unwrap();
        let want: Vec<u64> = (1_000..1_256)
            .filter(|&n| {
                let r = epoch.hash(height, &header, n).unwrap();
                U256::from_big_endian(&r.final_hash) <= target
            })
            .collect();
        assert!(!want.is_empty());
        assert!(!out.truncated);
        assert_eq!(out.winners, want);
        // Every nonce winning: the count overflows the slots, and says so.
        let all = device
            .search(&epoch, &header, height, U256::MAX, 0, 256, false)
            .unwrap();
        assert!(all.truncated);
        assert_eq!(all.winners.len(), MAX_RESULTS);
    }

    /// The backend the GPU lane uses: a winner comes back with its mix,
    /// confirmed by the reference.
    #[test]
    fn the_opencl_backend_returns_confirmed_winners() {
        use crate::gpu::GpuBackend;
        if gpus().is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        let backend = OpenClKawPow::open(0, 1 << 12).unwrap();
        let header = [3u8; 32];
        let target = U256::MAX >> 8;
        let (nonce, mix) = backend
            .search(&header, 10, target, 0, 1 << 12)
            .unwrap()
            .expect("one in 256 wins; 4,096 tried");
        let reference = KawPowContext::new(0)
            .unwrap()
            .hash(10, &header, nonce)
            .unwrap();
        assert_eq!(mix, reference.mix);
        assert!(U256::from_big_endian(&reference.final_hash) <= target);
    }

    /// The speed, for the record (`--ignored --nocapture`).
    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure_kawpow_speed() {
        if gpus().is_empty() {
            return;
        }
        let rate = benchmark_kawpow(0, 5.0).unwrap();
        eprintln!(
            "KawPow on {}: {:.2} MH/s",
            gpus()[0].name,
            rate as f64 / 1e6
        );
    }

    #[test]
    fn a_kernel_runs_on_the_gpu() {
        let Some(gpu) = gpus().into_iter().next() else {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        };
        eprintln!(
            "GPU: {} ({}), {} MB",
            gpu.name,
            gpu.vendor,
            gpu.memory >> 20
        );
        let ids = get_all_devices(CL_DEVICE_TYPE_GPU).unwrap();
        let device = Device::new(ids[gpu.index]);
        let context = Context::from_device(&device).unwrap();
        let queue = CommandQueue::create_default_with_properties(&context, 0, 0).unwrap();
        let source = "__kernel void square(__global uint* out) {
            uint i = get_global_id(0);
            out[i] = i * i;
        }";
        let program = Program::create_and_build_from_source(&context, source, "").unwrap();
        let kernel = Kernel::create(&program, "square").unwrap();
        const N: usize = 1024;
        // SAFETY: a fresh device buffer of N uints, no host pointer.
        let out = unsafe {
            Buffer::<cl_uint>::create(&context, CL_MEM_WRITE_ONLY, N, std::ptr::null_mut()).unwrap()
        };
        // SAFETY: the kernel's one argument is that buffer, N work items.
        unsafe {
            ExecuteKernel::new(&kernel)
                .set_arg(&out)
                .set_global_work_size(N)
                .enqueue_nd_range(&queue)
                .unwrap();
        }
        let mut host = vec![0 as cl_uint; N];
        // SAFETY: a blocking read of N uints into a host buffer of N.
        unsafe {
            queue
                .enqueue_read_buffer(&out, CL_BLOCKING, 0, &mut host, &[])
                .unwrap();
        }
        for (i, v) in host.iter().enumerate() {
            assert_eq!(*v, (i * i) as cl_uint);
        }
    }
}
