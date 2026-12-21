//! What the miner needs to know about the machine it runs on, so it can
//! back off: is it on battery, and how hot is the processor?

use std::sync::Mutex;

use starship_battery::{Manager, State};
use sysinfo::Components;

pub trait Environment: Send + Sync {
    /// `Some(true)` when running on battery power. `None` if unknown (most
    /// desktops have no battery at all).
    fn on_battery(&self) -> Option<bool>;
    /// Hottest processor sensor in degrees Celsius. `None` if the system
    /// exposes no readable sensor, which is common on Windows.
    fn cpu_temperature(&self) -> Option<f32>;
    /// Memory free for a new allocation, in bytes: whether RandomX's 2.3 GB
    /// fast mode fits (ADR 0067). `None` if unknown.
    fn available_memory(&self) -> Option<u64> {
        None
    }
}

/// Reads the real machine. Sensor handles are kept between calls because
/// re-enumerating them every few seconds is slow.
pub struct SystemEnvironment {
    components: Mutex<Components>,
}

impl SystemEnvironment {
    pub fn new() -> Self {
        SystemEnvironment {
            components: Mutex::new(Components::new_with_refreshed_list()),
        }
    }
}

impl Default for SystemEnvironment {
    fn default() -> Self {
        Self::new()
    }
}

impl Environment for SystemEnvironment {
    fn on_battery(&self) -> Option<bool> {
        let batteries = Manager::new().ok()?.batteries().ok()?;
        let mut any = false;
        for battery in batteries.flatten() {
            any = true;
            if battery.state() == State::Discharging {
                return Some(true);
            }
        }
        // No battery present means mains power, but say "unknown" rather
        // than claim something we did not measure.
        any.then_some(false)
    }

    fn cpu_temperature(&self) -> Option<f32> {
        let mut components = self
            .components
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        components.refresh();
        components
            .iter()
            .filter(|c| {
                let label = c.label().to_lowercase();
                label.contains("cpu") || label.contains("core") || label.contains("package")
            })
            .map(|c| c.temperature())
            .filter(|t| t.is_finite() && *t > 0.0)
            .fold(None, |hottest: Option<f32>, t| {
                Some(hottest.map_or(t, |h| h.max(t)))
            })
    }

    fn available_memory(&self) -> Option<u64> {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        Some(system.available_memory()).filter(|&m| m > 0)
    }
}

/// A fixed answer, for tests and for running with safety checks disabled.
#[derive(Clone, Copy, Debug, Default)]
pub struct FixedEnvironment {
    pub on_battery: Option<bool>,
    pub cpu_temperature: Option<f32>,
    pub available_memory: Option<u64>,
}

impl Environment for FixedEnvironment {
    fn on_battery(&self) -> Option<bool> {
        self.on_battery
    }

    fn cpu_temperature(&self) -> Option<f32> {
        self.cpu_temperature
    }

    fn available_memory(&self) -> Option<u64> {
        self.available_memory
    }
}
