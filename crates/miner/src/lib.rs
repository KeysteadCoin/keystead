//! Keystead's mining core: one implementation, two front ends (the wallet's
//! miner tab and the `kstd-miner` command-line tool).
//!
//! A miner is one lane: RandomX on CPU threads (fast or light mode, ADR
//! 0067), or SHA-256d for tests. KawPow on the GPU is the second lane
//! (P5-4f).
//!
//! Mining is always opt-in: nothing here starts on its own.

pub mod config;
pub mod cpu_cache;
pub mod engine;
pub mod environment;
pub mod gpu;
pub mod gpu_temp;
pub mod hasher;
pub mod kawpow_cl;
pub mod node_dir;
pub mod official_pool;
pub mod opencl;
pub mod pool;
pub mod rpc;
pub mod tls;
pub mod work;

pub use config::ConfigFile;
pub use engine::{
    benchmark, benchmark_randomx, default_threads, physical_cores, tenths_of_gb, MemoryShortfall,
    Miner, MinerConfig, MinerStatus, PauseReason, RandomXMode, Rig, Threads, FAST_MODE_NEEDS_BYTES,
};
pub use environment::{Environment, FixedEnvironment, SystemEnvironment};
pub use work::{WorkError, WorkSource};
