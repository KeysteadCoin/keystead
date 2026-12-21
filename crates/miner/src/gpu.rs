//! The GPU lane's devices (ADR 0067): KawPow, searched in nonce ranges by a
//! backend. OpenCL is the first real backend (P5-4f); [`CpuKawPow`] is the
//! reference every backend's results are checked against, and what the
//! lane's tests run on.

use keystead_pow_algos::{kawpow_epoch, KawPowContext};
use primitive_types::U256;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct GpuError(pub String);

/// A device that searches KawPow nonces.
pub trait GpuBackend: Send + Sync {
    /// The device's name, as the user sees it.
    fn name(&self) -> String;
    /// The device's temperature in degrees Celsius, `None` if it can't be
    /// read (the lane then says so; ADR 0067).
    fn temperature(&self) -> Option<f32>;
    /// Nonces one search covers.
    fn batch(&self) -> u64;
    /// The device's memory in bytes, where known: an epoch whose dataset
    /// can't fit is refused before anything is built for it (pentest F-32).
    fn memory(&self) -> Option<u64> {
        None
    }
    /// Searches `start..start + count` for a nonce whose final hash, read
    /// big-endian, meets `target` at `height`, with `header_hash` the
    /// header's KawPow hash (`multi::kawpow_header_hash`). Returns the
    /// first winner found and its mix.
    fn search(
        &self,
        header_hash: &[u8; 32],
        height: u64,
        target: U256,
        start: u64,
        count: u64,
    ) -> Result<Option<(u64, [u8; 32])>, GpuError>;
}

/// The most device memory any epoch is allowed, whatever a device reports
/// or when it reports nothing (pentest F-32): 48 GiB is past every gaming
/// card made, and its epoch (about 6,000, some 85 years of blocks) keeps
/// the host's light cache under 800 MB. Before this, a node naming epoch
/// 32,639 made the miner build a 4.3 GB cache for a 274 GB dataset.
pub const MAX_KAWPOW_DEVICE_BYTES: u64 = 48 << 30;

/// An upper bound on KawPow's dataset (DAG) in bytes at `epoch`: ethash's
/// `2^30 + epoch × 2^23`, before it is rounded down to a prime number of
/// items. Its light cache is 1/64 of that.
pub fn kawpow_dag_bytes_upper_bound(epoch: u64) -> u64 {
    (1u64 << 30).saturating_add(epoch.saturating_mul(1 << 23))
}

/// Whether `epoch` may be built for a device with `memory` bytes (unknown:
/// [`MAX_KAWPOW_DEVICE_BYTES`]), checked before its cache is built.
pub fn check_kawpow_epoch(epoch: u64, memory: Option<u64>) -> Result<(), GpuError> {
    let room = memory
        .filter(|&m| m > 0)
        .unwrap_or(MAX_KAWPOW_DEVICE_BYTES)
        .min(MAX_KAWPOW_DEVICE_BYTES);
    let needs = kawpow_dag_bytes_upper_bound(epoch);
    if needs > room {
        return Err(GpuError(format!(
            "KawPow epoch {epoch} needs up to {} MB of GPU memory, more than the {} MB \
             this device has; not built",
            needs >> 20,
            room >> 20
        )));
    }
    Ok(())
}

/// KawPow on the CPU through Ravencoin's reference (light verification):
/// far too slow to mine for real, but exact. It's what GPU results are
/// checked against, and the GPU lane's test device.
pub struct CpuKawPow {
    context: std::sync::Mutex<Option<KawPowContext>>,
    batch: u64,
}

impl CpuKawPow {
    pub fn new(batch: u64) -> Self {
        CpuKawPow {
            context: std::sync::Mutex::new(None),
            batch: batch.max(1),
        }
    }
}

impl GpuBackend for CpuKawPow {
    fn name(&self) -> String {
        "the CPU reference (not a GPU)".into()
    }

    fn temperature(&self) -> Option<f32> {
        None
    }

    fn batch(&self) -> u64 {
        self.batch
    }

    fn search(
        &self,
        header_hash: &[u8; 32],
        height: u64,
        target: U256,
        start: u64,
        count: u64,
    ) -> Result<Option<(u64, [u8; 32])>, GpuError> {
        let epoch = kawpow_epoch(height);
        let mut context = self
            .context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if context.as_ref().map(KawPowContext::epoch) != Some(epoch) {
            *context = Some(KawPowContext::new(epoch).map_err(|e| GpuError(e.to_string()))?);
        }
        let Some(context) = context.as_ref() else {
            return Err(GpuError("no KawPow context".into()));
        };
        for nonce in start..start.saturating_add(count) {
            let result = context
                .hash(height, header_hash, nonce)
                .map_err(|e| GpuError(e.to_string()))?;
            if U256::from_big_endian(&result.final_hash) <= target {
                return Ok(Some((nonce, result.mix)));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_pow_algos::KAWPOW_MAX_EPOCH;

    /// The bound is above the real sizes the reference computes, so no
    /// honest epoch is refused for being bigger than it is.
    #[test]
    fn the_dag_bound_covers_the_real_dataset() {
        for epoch in [0, 1, 7] {
            let context = KawPowContext::new(epoch).unwrap();
            // 1024-bit items.
            let real = context.full_dataset_items() * 128;
            assert!(real <= kawpow_dag_bytes_upper_bound(epoch), "{epoch}");
            assert!(context.light_cache().len() as u64 * 64 <= kawpow_dag_bytes_upper_bound(epoch));
        }
    }

    /// Pentest F-32: the epoch a hostile node names is refused when its
    /// dataset can't fit the device, before any cache is built.
    #[test]
    fn an_epoch_too_big_for_the_device_is_refused() {
        let eight_gb = Some(8u64 << 30);
        assert!(check_kawpow_epoch(0, eight_gb).is_ok());
        assert!(check_kawpow_epoch(800, eight_gb).is_ok());
        assert!(check_kawpow_epoch(1_000, eight_gb).is_err());
        // The pentest's epoch: 4.3 GB of cache for a 274 GB dataset.
        let error = check_kawpow_epoch(KAWPOW_MAX_EPOCH, eight_gb).unwrap_err();
        assert!(error.0.contains("GPU memory"), "{}", error.0);
        // Unknown memory, or a huge device: the fixed ceiling holds.
        assert!(check_kawpow_epoch(KAWPOW_MAX_EPOCH, None).is_err());
        assert!(check_kawpow_epoch(KAWPOW_MAX_EPOCH, Some(0)).is_err());
        assert!(check_kawpow_epoch(KAWPOW_MAX_EPOCH, Some(u64::MAX)).is_err());
        assert!(check_kawpow_epoch(5_000, None).is_ok());
        // The ceiling's largest epoch keeps the light cache under 800 MB.
        let top = (0..=KAWPOW_MAX_EPOCH)
            .rev()
            .find(|&e| check_kawpow_epoch(e, None).is_ok())
            .unwrap();
        assert!(kawpow_dag_bytes_upper_bound(top) / 64 < 800 << 20);
        assert_eq!(kawpow_dag_bytes_upper_bound(u64::MAX), u64::MAX);
    }
}
