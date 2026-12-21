//! Keystead full node: chain storage, mempool, P2P networking, and RPC.

// The `forging` feature switches off a validity check for tests; it must
// never reach a release build.
#[cfg(all(feature = "forging", not(debug_assertions)))]
compile_error!("the `forging` feature is for tests only");

pub mod addrbook;
pub mod attest;
pub mod chain;
pub mod clock;
pub mod deleg;
pub mod evidence;
pub mod ffg_signer;
pub mod finality;
pub mod first_watch;
pub mod kept;
pub mod key;
pub mod launch_beacon;
pub mod limits;
pub mod mempool;
pub mod merge_mining;
pub mod message;
pub mod miner;
pub mod natpmp;
pub mod netstats;
pub mod node;
pub mod outbox;
pub mod portmap;
pub mod presync;
pub mod private_file;
pub mod release_checkpoint;
pub mod rpc;
pub mod seed_nodes;
pub mod serve;
pub mod service;
pub mod source;
pub mod store;
pub mod work;

/// Name of the RPC token file inside the data directory.
pub const COOKIE_FILE: &str = ".cookie";
