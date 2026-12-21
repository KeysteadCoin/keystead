//! GPU temperatures from the vendors' own driver libraries (ADR 0067: a hot
//! GPU pauses only the GPU lane). OpenCL reports no temperature, so the
//! reading comes from AMD's ADL (`atiadlxx.dll`) or NVIDIA's NVML
//! (`nvml.dll`), each loaded at run time from the installed driver: where
//! neither is present the temperature is simply unknown, and the lane says
//! so. A GPU is found by its PCI bus number, which OpenCL also gives.
//!
//! AMD's reading is the die's edge temperature (what the driver's own
//! panel shows); NVIDIA's is NVML's GPU core temperature. Only AMD's path
//! has been run on hardware so far (an RX 5700 XT); NVIDIA's is written to
//! NVML's documented interface and waits for an NVIDIA run before release.

use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::sync::{Mutex, OnceLock};

use libloading::{Library, Symbol};

/// ADL's sensor index for the die's edge temperature, and for its hottest
/// point (`adl_defines.h`, `ADL_PMLOG_SENSORS`).
const PMLOG_TEMPERATURE_EDGE: usize = 8;
const PMLOG_TEMPERATURE_HOTSPOT: usize = 27;
const ADL_PMLOG_MAX_SENSORS: usize = 256;
const ADL_MAX_PATH: usize = 256;
const ADL_OK: c_int = 0;
const NVML_SUCCESS: c_int = 0;
const NVML_TEMPERATURE_GPU: c_int = 0;

/// ADL's `AdapterInfo` (Windows layout, `adl_structures.h`).
#[repr(C)]
struct AdapterInfo {
    size: c_int,
    adapter_index: c_int,
    udid: [c_char; ADL_MAX_PATH],
    bus_number: c_int,
    device_number: c_int,
    function_number: c_int,
    vendor_id: c_int,
    adapter_name: [c_char; ADL_MAX_PATH],
    display_name: [c_char; ADL_MAX_PATH],
    present: c_int,
    exist: c_int,
    driver_path: [c_char; ADL_MAX_PATH],
    driver_path_ext: [c_char; ADL_MAX_PATH],
    pnp_string: [c_char; ADL_MAX_PATH],
    os_display_index: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SensorData {
    supported: c_int,
    value: c_int,
}

/// ADL's `ADLPMLogDataOutput`.
#[repr(C)]
struct PmLogData {
    size: c_int,
    sensors: [SensorData; ADL_PMLOG_MAX_SENSORS],
}

type AdlMalloc = unsafe extern "system" fn(c_int) -> *mut c_void;

/// ADL's allocation callback, for anything it returns to us. Nothing this
/// module calls returns a buffer ADL allocated, so whatever is asked for is
/// zeroed memory that lives as long as the process.
unsafe extern "system" fn adl_alloc(size: c_int) -> *mut c_void {
    let size = usize::try_from(size).unwrap_or(0).max(1);
    Box::leak(vec![0u8; size].into_boxed_slice())
        .as_mut_ptr()
        .cast()
}

struct Adl {
    // Kept loaded for as long as `context` is used.
    library: Library,
    context: *mut c_void,
    /// ADL's adapter index for each PCI bus with an AMD GPU.
    adapters: Vec<(u32, c_int)>,
}

// SAFETY: the ADL context is used only behind the `Mutex` in
// `Thermometer`, one call at a time.
unsafe impl Send for Adl {}

impl Adl {
    fn open() -> Option<Self> {
        let library = load_driver_library(Vendor::Amd)?;
        let mut context: *mut c_void = std::ptr::null_mut();
        // SAFETY: the signatures are ADL's (`adl_sdk.h`); each buffer is
        // sized as ADL asks.
        unsafe {
            let create: Symbol<unsafe extern "C" fn(AdlMalloc, c_int, *mut *mut c_void) -> c_int> =
                library.get(b"ADL2_Main_Control_Create\0").ok()?;
            if create(adl_alloc, 1, &mut context) != ADL_OK {
                return None;
            }
            let count_fn: Symbol<unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int> =
                library.get(b"ADL2_Adapter_NumberOfAdapters_Get\0").ok()?;
            let mut count: c_int = 0;
            if count_fn(context, &mut count) != ADL_OK || count <= 0 {
                return None;
            }
            let info_fn: Symbol<
                unsafe extern "C" fn(*mut c_void, *mut AdapterInfo, c_int) -> c_int,
            > = library.get(b"ADL2_Adapter_AdapterInfo_Get\0").ok()?;
            let count = usize::try_from(count).ok()?.min(256);
            let mut infos: Vec<AdapterInfo> = (0..count).map(|_| std::mem::zeroed()).collect();
            let bytes = c_int::try_from(count * std::mem::size_of::<AdapterInfo>()).ok()?;
            if info_fn(context, infos.as_mut_ptr(), bytes) != ADL_OK {
                return None;
            }
            // One GPU can have several adapter indices (one per output):
            // the first per bus is enough.
            let mut adapters: Vec<(u32, c_int)> = Vec::new();
            for info in &infos {
                let Ok(bus) = u32::try_from(info.bus_number) else {
                    continue;
                };
                if !adapters.iter().any(|(b, _)| *b == bus) {
                    adapters.push((bus, info.adapter_index));
                }
            }
            Some(Adl {
                library,
                context,
                adapters,
            })
        }
    }

    fn temperature(&self, bus: u32) -> Option<f32> {
        let index = self.adapters.iter().find(|(b, _)| *b == bus)?.1;
        // SAFETY: ADL's signature; the output is ours, sized and zeroed.
        unsafe {
            let query: Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut PmLogData) -> c_int> =
                self.library.get(b"ADL2_New_QueryPMLogData_Get\0").ok()?;
            let mut data: PmLogData = std::mem::zeroed();
            data.size = c_int::try_from(std::mem::size_of::<PmLogData>()).ok()?;
            if query(self.context, index, &mut data) != ADL_OK {
                return None;
            }
            [PMLOG_TEMPERATURE_EDGE, PMLOG_TEMPERATURE_HOTSPOT]
                .iter()
                .map(|&i| data.sensors[i])
                .find(|s| s.supported != 0 && s.value > 0)
                .map(|s| s.value as f32)
        }
    }
}

impl Drop for Adl {
    fn drop(&mut self) {
        // SAFETY: the context came from ADL2_Main_Control_Create and is
        // destroyed once.
        unsafe {
            if let Ok(destroy) = self
                .library
                .get::<unsafe extern "C" fn(*mut c_void) -> c_int>(b"ADL2_Main_Control_Destroy\0")
            {
                destroy(self.context);
            }
        }
    }
}

struct Nvml {
    library: Library,
}

impl Nvml {
    fn open() -> Option<Self> {
        let library = load_driver_library(Vendor::Nvidia)?;
        // SAFETY: NVML's documented signature; called once.
        unsafe {
            let init: Symbol<unsafe extern "C" fn() -> c_int> =
                library.get(b"nvmlInit_v2\0").ok()?;
            if init() != NVML_SUCCESS {
                return None;
            }
        }
        Some(Nvml { library })
    }

    fn temperature(&self, bus: u32) -> Option<f32> {
        // NVML names a device by its PCI address, domain 0, device 0,
        // function 0.
        let address = CString::new(format!("00000000:{bus:02X}:00.0")).ok()?;
        // SAFETY: NVML's documented signatures; the handle is opaque.
        unsafe {
            let by_bus: Symbol<unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int> =
                self.library
                    .get(b"nvmlDeviceGetHandleByPciBusId_v2\0")
                    .ok()?;
            let mut device: *mut c_void = std::ptr::null_mut();
            if by_bus(address.as_ptr(), &mut device) != NVML_SUCCESS {
                return None;
            }
            let read: Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut c_uint) -> c_int> =
                self.library.get(b"nvmlDeviceGetTemperature\0").ok()?;
            let mut celsius: c_uint = 0;
            if read(device, NVML_TEMPERATURE_GPU, &mut celsius) != NVML_SUCCESS {
                return None;
            }
            Some(celsius as f32)
        }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: balances the nvmlInit_v2 in `open`.
        unsafe {
            if let Ok(shutdown) = self
                .library
                .get::<unsafe extern "C" fn() -> c_int>(b"nvmlShutdown\0")
            {
                shutdown();
            }
        }
    }
}

/// Which vendor's library to ask for a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Amd,
    Nvidia,
}

/// Where a driver library is looked for (pentest F-35).
/// (Windows only, but the test of the list runs everywhere.)
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Search {
    /// By name, in System32 only: never the program's folder, the working
    /// directory or `PATH`, where anyone could drop a DLL of that name.
    System32,
    /// This exact path (and its own dependencies from System32).
    Exact,
}

/// Each vendor's driver library, in the order tried. NVIDIA installs NVML
/// in System32 on current drivers and under NVSMI on older ones.
#[cfg_attr(not(windows), allow(dead_code))]
fn driver_libraries(vendor: Vendor) -> &'static [(&'static str, Search)] {
    match vendor {
        Vendor::Amd => &[("atiadlxx.dll", Search::System32)],
        Vendor::Nvidia => &[
            ("nvml.dll", Search::System32),
            (
                r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
                Search::Exact,
            ),
        ],
    }
}

/// Loads `vendor`'s driver library without the standard search order
/// (pentest F-35: by bare name, a DLL planted next to `kstd-miner.exe` ran
/// as the user once a GPU lane read a temperature).
#[cfg(windows)]
fn load_driver_library(vendor: Vendor) -> Option<Library> {
    use libloading::os::windows::{
        Library as WindowsLibrary, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    driver_libraries(vendor).iter().find_map(|&(name, search)| {
        let flags = match search {
            Search::System32 => LOAD_LIBRARY_SEARCH_SYSTEM32,
            Search::Exact => LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        // SAFETY: loading the vendor's own driver library from where its
        // installer puts it; its initialisation has no preconditions.
        unsafe { WindowsLibrary::load_with_flags(name, flags) }
            .ok()
            .map(Library::from)
    })
}

/// These are Windows libraries; elsewhere there is nothing to load (and a
/// bare-name `dlopen` would search `LD_LIBRARY_PATH`).
#[cfg(not(windows))]
fn load_driver_library(_vendor: Vendor) -> Option<Library> {
    None
}

/// One vendor's library, opened when a GPU of that vendor first asks:
/// never for a vendor that isn't here (pentest F-35: both were opened
/// whatever the GPU, so an AMD machine searched for `nvml.dll`).
struct Slot<T>(OnceLock<Mutex<Option<T>>>);

impl<T> Slot<T> {
    const fn new() -> Self {
        Slot(OnceLock::new())
    }

    fn with<R>(
        &self,
        open: impl FnOnce() -> Option<T>,
        read: impl FnOnce(&T) -> Option<R>,
    ) -> Option<R> {
        let slot = self.0.get_or_init(|| Mutex::new(open()));
        let guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read(guard.as_ref()?)
    }

    #[cfg(test)]
    fn opened(&self) -> bool {
        self.0.get().is_some()
    }
}

/// The vendors' libraries, shared by every GPU lane.
struct Thermometer {
    amd: Slot<Adl>,
    nvidia: Slot<Nvml>,
}

impl Thermometer {
    const fn new() -> Self {
        Thermometer {
            amd: Slot::new(),
            nvidia: Slot::new(),
        }
    }

    fn read(&self, vendor: Vendor, bus: u32) -> Option<f32> {
        match vendor {
            Vendor::Amd => self.amd.with(Adl::open, |adl| adl.temperature(bus)),
            Vendor::Nvidia => self.nvidia.with(Nvml::open, |nvml| nvml.temperature(bus)),
        }
    }
}

static THERMOMETER: Thermometer = Thermometer::new();

/// The temperature in degrees Celsius of the `vendor` GPU on PCI bus
/// `bus`, if its driver library is installed and reports one.
pub fn read(vendor: Vendor, bus: u32) -> Option<f32> {
    THERMOMETER.read(vendor, bus)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADL's structures must match its headers byte for byte.
    #[test]
    fn adl_layouts_match_the_headers() {
        // 9 ints and 6 strings of ADL_MAX_PATH.
        assert_eq!(std::mem::size_of::<AdapterInfo>(), 4 * 9 + 256 * 6);
        assert_eq!(std::mem::size_of::<PmLogData>(), 4 + 8 * 256);
    }

    /// Pentest F-35: no driver library is looked for by bare name in the
    /// standard search order: by name in System32 only, or by full path.
    #[test]
    fn driver_libraries_are_never_searched_for_by_bare_name() {
        for vendor in [Vendor::Amd, Vendor::Nvidia] {
            let list = driver_libraries(vendor);
            assert!(!list.is_empty());
            for &(name, search) in list {
                match search {
                    Search::System32 => assert!(!name.contains('\\'), "{name}"),
                    // A full Windows path, not a name to search for.
                    Search::Exact => assert!(name.starts_with(r"C:\"), "{name}"),
                }
            }
            // A bare name always comes first, in System32.
            assert_eq!(list[0].1, Search::System32);
        }
    }

    /// Pentest F-35: reading an AMD GPU opens only AMD's library; NVIDIA's
    /// isn't even looked for (and the other way round).
    #[test]
    fn only_the_vendor_asked_for_is_opened() {
        let t = Thermometer::new();
        let _ = t.read(Vendor::Amd, 9_999);
        assert!(t.amd.opened());
        assert!(!t.nvidia.opened());
        let t = Thermometer::new();
        let _ = t.read(Vendor::Nvidia, 9_999);
        assert!(t.nvidia.opened());
        assert!(!t.amd.opened());
    }

    /// On a machine with an AMD GPU, a plausible reading for each one
    /// OpenCL lists; elsewhere nothing to read, which is fine.
    #[test]
    fn an_amd_gpu_reports_a_plausible_temperature() {
        let buses = crate::opencl::gpu_buses();
        for (vendor, bus) in buses {
            let Some(celsius) = read(vendor, bus) else {
                eprintln!("no temperature for {vendor:?} GPU on bus {bus}");
                continue;
            };
            eprintln!("{vendor:?} GPU on bus {bus}: {celsius} °C");
            assert!((5.0..=120.0).contains(&celsius), "{celsius}");
        }
    }
}
