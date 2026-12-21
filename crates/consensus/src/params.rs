//! Per-network consensus parameters.
//!
//! OFF-LIMITS without the owner's sign-off: genesis values,
//! magic bytes, address prefixes, and the dev-fund / liquidity-pool locks.
//! The fund locks are listed with their public keys in `docs/ADDRESSES.md`.

use keystead_common::{Amount, Hash256, COIN};
use primitive_types::U512;

use crate::activation::Deployment;
use crate::block::{Block, BlockHeader, BLOCK_VERSION};
use crate::filter::filter_root;
use crate::tx::{LockHash, Tx, TX_VERSION};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    Mainnet,
    Testnet,
    Regtest,
}

impl Network {
    pub const ALL: [Network; 3] = [Network::Mainnet, Network::Testnet, Network::Regtest];

    pub fn params(self) -> &'static Params {
        match self {
            Network::Mainnet => &MAINNET,
            Network::Testnet => &TESTNET,
            Network::Regtest => &REGTEST,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
            Network::Regtest => "regtest",
        }
    }

    pub fn from_name(name: &str) -> Option<Network> {
        Network::ALL.into_iter().find(|n| n.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub network: Network,
    /// First bytes of every P2P message; also mixed into signatures so a
    /// transaction signed for one network is invalid on the others.
    pub magic: [u8; 4],
    /// Address prefix.
    pub hrp: &'static str,
    pub default_p2p_port: u16,
    pub default_rpc_port: u16,

    /// Easiest allowed target, in compact form, of the genesis block's
    /// algorithm (SHA-256d): `pow_limits[0]`.
    pub pow_limit_bits: u32,
    /// Each algorithm's easiest allowed target (multi-algo §10): SHA-256d,
    /// Scrypt, RandomX, KawPow.
    pub pow_limits: [u32; 4],
    /// Each algorithm's target for its first `start_hold` blocks, before its
    /// LWMA has enough solve times to measure (multi-algo §7; owner,
    /// 2026-12-18): the launch difficulty, so the first blocks aren't mined
    /// at the limit.
    /// Never easier than the algorithm's limit (`multi::next_bits` takes
    /// the harder of the two). Test networks start at their limits.
    pub start_bits: [u32; 4],
    /// A lane mines at its starting bits until it has this many blocks
    /// (multi-algo §7). Mainnet 11, so LWMA starts from 10 solve times,
    /// never from one, which a lucky or gamed timestamp could make hundreds
    /// of times too hard (separate review of 84e214c). The test networks 2:
    /// LWMA from a lane's third block, the rule their history was mined
    /// under (separate review of 9d99a64: 11 there would refuse testnet's
    /// existing blocks).
    pub start_hold: usize,
    /// From a lane's `start_hold + 1`-th block through its
    /// `multi::ALGO_LWMA_WINDOW + 1`-th, LWMA may
    /// change its target by at most this factor from the lane's previous
    /// block (multi-algo §7; owner, 2026-12-18): one block stamped ahead
    /// can't make a warming-up lane's next target tens of times too hard.
    /// 0: no limit (the test networks, so their history is unchanged).
    pub warmup_step_limit: u32,
    /// Target seconds between blocks of one algorithm (multi-algo §7): four
    /// algorithms at this spacing make `target_spacing` overall.
    pub algo_spacing: u64,
    /// A block stamped at least this long after its parent is exempt from
    /// the cap and adds no work (multi-algo §7, ADR 0056).
    pub cap_escape_secs: u64,
    /// Regtest only: every block uses `pow_limit_bits`.
    pub no_retarget: bool,
    /// Target seconds between blocks.
    pub target_spacing: u64,
    /// Number of solve times the LWMA difficulty averages over.
    pub lwma_window: u64,
    /// A block's timestamp may be at most this far ahead of the node's clock.
    pub max_future_secs: u64,

    pub halving_interval: u64,
    /// Total subsidy per block in the first era (PoW share + staking budget).
    pub initial_subsidy: Amount,
    /// Blocks a mining reward must wait before it can be spent.
    pub coinbase_maturity: u64,

    /// Blocks per staking epoch (about a day). Stake eligibility and, later,
    /// the staking rate are fixed for the length of an epoch.
    pub epoch_length: u64,
    /// Smallest amount that may be staked in one output.
    pub min_stake: Amount,
    /// Blocks a stake must wait before it counts.
    pub stake_age: u64,
    /// Blocks unstaked coins wait before they can be spent.
    pub unbonding_delay: u64,
    /// Blocks per voter period. The voter snapshot, and with it the staking
    /// rate, is retaken and absent stakes are judged at the start of each
    /// period. It divides `epoch_length`.
    pub voter_period: u64,
    /// Voting is in force only for voter periods whose snapshot holds at
    /// least this many stakes.
    pub min_voting_stakes: usize,
    /// No voter period starting below this height has voters (ADR 0036):
    /// the chain runs on mining alone until then, so staking starts with a
    /// wide set of stakers rather than a handful. Stakes may be created
    /// earlier; their age counts.
    pub voting_start_height: u64,
    /// First height whose transactions may carry delegation and
    /// service-node records (`docs/spec/delegation.md` §6); below it, a
    /// record makes its transaction invalid.
    pub delegation_height: u64,
    /// First height at which witness version 2 means a hash-locked coin
    /// (spec §3.7, ADR 0088); below it, version 2 is still reserved.
    pub hashlock_height: u64,
    /// One more backup voter becomes admissible per this many seconds
    /// between a block's timestamp and its child's.
    pub vote_step_secs: u64,
    /// Once a block's child is this many seconds later, it may carry fewer
    /// than the required votes.
    pub vote_timeout_secs: u64,
    /// A stake on the committee at least this many times in a voter period
    /// that never had a vote carried (as a committee member or a backup)
    /// sits out the next period.
    pub absence_min_slots: u32,
    /// The same bar for a period in which at least one block waited out the
    /// vote timeout: then even one silent seat is enough.
    pub absence_min_slots_after_timeout: u32,

    /// Blocks per signalling window, and how many of a window must signal
    /// a deployment for it to lock in (spec §4.9, ADR 0053).
    pub activation_window: u64,
    pub activation_threshold: u64,
    /// Upgrades that activate by signalling. None yet.
    pub deployments: &'static [Deployment],

    pub dev_fund_lock: LockHash,
    pub lp_lock: LockHash,

    pub genesis_time: u64,
    pub genesis_nonce: u64,
    /// The first height of header format 5 (ADR 0114): its block id covers
    /// its proof and its draws are seeded by its work. Below it, format 4.
    /// Never 0: every genesis stays format 4, so no genesis changes.
    pub proof_bound_id_height: u64,
    /// Finality's fork version (`finality.md` §1): part of every finality
    /// signing root, so nothing signed before a hard fork replays after it.
    pub fork_version: u32,
    /// Finality's other parameters (`finality.md` §11).
    pub ffg: FfgParams,
    /// The drand round block 1 must carry (ADR 0126): no chain can be
    /// mined before it is published. `None`: no such rule (test networks).
    pub launch_beacon: Option<crate::beacon::LaunchBeacon>,
    /// Where a light client may start (header-v4 §4.1). `None` means
    /// genesis, with the empty stake root: what every network uses until a
    /// release sets one.
    pub assumed_checkpoint: Option<AssumedCheckpoint>,
    /// The least chain work a chain must have before header sync treats it
    /// as the network's (ADR 0072): the work of a recent block on the real
    /// chain, set at each release like the assumed checkpoint. Zero until a
    /// release sets it. Node and light-client policy, not consensus.
    pub min_chain_work: U512,
}

/// Finality's parameters (`docs/spec/finality.md` §11), proposed for the
/// reviewers to tune. Epochs here are finality epochs of
/// `checkpoint_interval` blocks, not staking epochs.
#[derive(Clone, Copy, Debug)]
pub struct FfgParams {
    /// L: blocks per finality epoch.
    pub checkpoint_interval: u64,
    /// Blocks between an epoch's checkpoint and its first committee's slot.
    pub vote_delay: u64,
    /// Epochs from a deposit's queue exit to its weight counting.
    pub activation_delay: u64,
    /// Epochs from an exit until the coins can leave.
    pub withdrawal_delay: u64,
    pub churn_min: Amount,
    /// Blocks a new stake waits before it can be queued.
    pub bootstrap_depth: u64,
    /// Epochs the switch-on bars must hold, or fail, before finality turns
    /// on or off.
    pub hysteresis: u64,
    /// Churn per epoch in basis points of the active weight.
    pub churn_bp: u64,
    pub min_validators: usize,
    pub min_weight: Amount,
    /// Epochs without a vote before a key goes dormant (owner decision F1).
    pub dormant_epochs: u64,
    /// Epochs a validator waits to go dormant or return before those moves
    /// get half of each epoch's churn ahead of the queue (ADR 0078).
    pub move_wait_epochs: u64,
    pub inactivity_score_bias: u64,
    pub inactivity_score_recovery_rate: u64,
    pub min_epochs_to_inactivity_penalty: u64,
    pub leak_base: u64,
    pub max_attestations_per_block: usize,
    pub max_evidence_per_block: usize,
    /// Keys per vote in evidence.
    pub max_evidence_signers: usize,
    /// BLS verifications per block: attestations, two per evidence, each
    /// inline proof, each new Stake output's deposit signature.
    pub max_bls_per_block: usize,
    /// How deep a competing branch is evaluated by the divergence rule
    /// (owner decision F2), in blocks.
    pub fork_eval_depth: u64,
    pub fork_eval_min_work_bp: u64,
}

const MAINNET_FFG: FfgParams = FfgParams {
    checkpoint_interval: 20,
    vote_delay: 2,
    activation_delay: 4,
    // About 7 days.
    withdrawal_delay: 504,
    churn_min: Amount::from_units(10 * COIN),
    bootstrap_depth: 144,
    hysteresis: 8,
    // 0.02% per epoch, about 1.4% a day.
    churn_bp: 2,
    min_validators: 16,
    min_weight: Amount::from_units(100_000 * COIN),
    dormant_epochs: 8,
    move_wait_epochs: 4,
    inactivity_score_bias: 4,
    inactivity_score_recovery_rate: 16,
    min_epochs_to_inactivity_penalty: 4,
    leak_base: 4_096,
    max_attestations_per_block: 64,
    max_evidence_per_block: 4,
    max_evidence_signers: 64,
    max_bls_per_block: 512,
    fork_eval_depth: 2_880,
    fork_eval_min_work_bp: 5_000,
};

const TESTNET_FFG: FfgParams = FfgParams {
    // ADR 0080: low enough that a partition can't finalise both sides
    // within hours at testnet sizes (finality.md §8), at the cost of
    // slower activations and exits while it dominates.
    churn_min: Amount::from_units(50 * COIN),
    min_validators: 4,
    min_weight: Amount::from_units(1_000 * COIN),
    ..MAINNET_FFG
};

/// Short epochs and low bars, so tests reach finality in a few blocks.
const REGTEST_FFG: FfgParams = FfgParams {
    checkpoint_interval: 5,
    activation_delay: 1,
    withdrawal_delay: 4,
    bootstrap_depth: 10,
    hysteresis: 2,
    churn_bp: 5_000,
    min_validators: 3,
    min_weight: Amount::from_units(30 * COIN),
    dormant_epochs: 2,
    leak_base: 16,
    fork_eval_depth: 60,
    fork_eval_min_work_bp: 0,
    ..MAINNET_FFG
};

/// A recent point every release ships (header-v4 §4.1): a voter period's
/// first block, and the stake root governing votes in that period (taken
/// from the period before; the block's own `stake_root` is the next one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssumedCheckpoint {
    pub height: u64,
    pub hash: Hash256,
    pub root: crate::stake_root::StakeRoot,
    /// The new coins the checkpoint block's own coinbase issued: a light
    /// client starting there adds it to the minted total its next period's
    /// root commits (`docs/spec/delegation.md` §5), as it can't compute it
    /// without the voters of the period before.
    pub issued: keystead_common::Amount,
}

impl Params {
    /// How far below its checked tip a light client reorganises without
    /// asking: the stakes that signed a block's votes stay locked at least
    /// this long after the snapshot that drew them (header-v4 §4.5).
    pub fn light_max_reorg(&self) -> u64 {
        self.unbonding_delay
            .saturating_sub(2 * self.voter_period)
            .saturating_sub(1)
    }

    /// The signing root of a finality message of `kind` (`finality.md` §1)
    /// on this network. Builds the genesis block each time: microseconds,
    /// beside the pairing every caller then spends on the signature.
    pub fn ffg_root(&self, kind: &str, data: &[u8]) -> keystead_common::Hash256 {
        crate::bls::signing_root(
            kind,
            self.magic,
            &self.genesis_block().id(),
            self.fork_version,
            data,
        )
    }

    /// The header format a block at `height` must have (ADR 0114): 5 from
    /// [`Params::proof_bound_id_height`], 4 below it.
    pub fn header_format_at(&self, height: u64) -> u32 {
        if height >= self.proof_bound_id_height {
            crate::block::ID_FORMAT
        } else {
            BLOCK_VERSION
        }
    }

    /// The genesis block. Its single transaction has no inputs and no
    /// outputs: nobody is paid anything. Always format 4 (ADR 0114).
    pub fn genesis_block(&self) -> Block {
        let tx = Tx {
            version: TX_VERSION,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lock_time: 0,
            extensions: Vec::new(),
        };
        let mut block = Block {
            pow_proof: crate::block::PowProof::Native,
            header: BlockHeader {
                version: BLOCK_VERSION,
                prev_hash: Hash256::ZERO,
                merkle_root: Hash256::ZERO,
                filter_root: Hash256::ZERO,
                reserved: Hash256::ZERO,
                // The first period's root: no stakes (spec §4.10).
                stake_root: crate::stake_root::StakeRoot::empty().hash(),
                algo: 0,
                extra: Hash256::ZERO,
                time: self.genesis_time,
                bits: self.pow_limit_bits,
                nonce: self.genesis_nonce,
            },
            txs: vec![tx],
            votes: Vec::new(),
            extensions: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        };
        block.header.merkle_root = block.compute_merkle_root();
        // Genesis has no parent: its filter chains onto zero.
        block.header.filter_root = filter_root(&block, &Hash256::ZERO);
        block
    }
}

/// floor(21,000,000 KSTD / (2 * 2,102,400 blocks)): the largest starting
/// subsidy whose halving series stays under the cap.
const INITIAL_SUBSIDY: Amount = Amount::from_units(499_429_223);
const HALVING_INTERVAL: u64 = 2_102_400;
const TARGET_SPACING: u64 = 60;
const LWMA_WINDOW: u64 = 60;
/// Each network's genesis timestamp is its own constant (ADR 0106), so
/// choosing mainnet's launch date can't move testnet's or regtest's genesis.
/// Testnet's and regtest's are 2026-10-13 00:00:00 UTC.
///
/// DECISION #71 (owner, 2026-12-20; checklist 1.4): mainnet's genesis is
/// 2026-12-24 17:00:00 UTC, the announced launch.
const MAINNET_GENESIS_TIME: u64 = 1_798_131_600;
/// Testnet's genesis, fixed: the public testnet's chain starts here.
const TESTNET_GENESIS_TIME: u64 = 1_791_849_600;
/// Regtest's genesis, fixed: development chains and the vectors use it.
const REGTEST_GENESIS_TIME: u64 = 1_791_849_600;

static MAINNET: Params = Params {
    network: Network::Mainnet,
    magic: *b"KSTM",
    hrp: "kstd",
    default_p2p_port: 19333,
    default_rpc_port: 19332,
    pow_limit_bits: 0x1d00ffff,
    pow_limits: [0x1d00ffff, 0x1e0fffff, 0x1f00ffff, 0x1f00ffff],
    // About 25% of the launch hashrate expected on each lane, at 240 s a
    // block (tools/multialgo-sim/launch.py, launch_tail.py; owner,
    // 2026-12-18): SHA-256d 2.83 TH/s, Scrypt 53 MH/s, RandomX 1.69 kH/s,
    // KawPow 9 MH/s.
    start_bits: [0x1a6a4796, 0x1c567089, 0x1e29410c, 0x1d01fd08],
    start_hold: 11,
    warmup_step_limit: 4,
    algo_spacing: 4 * TARGET_SPACING,
    cap_escape_secs: 600,
    no_retarget: false,
    target_spacing: TARGET_SPACING,
    lwma_window: LWMA_WINDOW,
    max_future_secs: 6 * TARGET_SPACING,
    halving_interval: HALVING_INTERVAL,
    initial_subsidy: INITIAL_SUBSIDY,
    coinbase_maturity: 100,
    epoch_length: 1_440,
    min_stake: Amount::from_units(10 * COIN),
    stake_age: 1_440,
    unbonding_delay: 1_440,
    voter_period: 144,
    min_voting_stakes: 16,
    // 14 epochs (ADR 0042): an epoch and voter-period boundary, so voting is
    // possible from exactly this block.
    voting_start_height: 20_160,
    // DECISION #13 (owner, 2026-11-28; checklist 1.5): delegation opens
    // with voting, at mainnet's voting_start_height (ADR 0042, 0075).
    delegation_height: 20_160,
    // Checklist 1.6 (owner, 2026-12-14; ADR 0088 §7): hash-locked coins
    // from genesis, so no funded coin ever sits under the reserved rule.
    // When swaps open is the app's gate, not this height.
    hashlock_height: 0,
    vote_step_secs: 30,
    vote_timeout_secs: 3_600,
    absence_min_slots: 4,
    absence_min_slots_after_timeout: 1,
    // A week; 70%, so no one of the four algorithms (a quarter of blocks
    // each) can veto an upgrade alone (ADR 0053).
    activation_window: 10_080,
    activation_threshold: 7_056,
    deployments: &[],
    // The launch key ceremony's 2-of-3 funds (2026-12-20, offline; checked
    // by verify-ceremony, OUT fingerprint 011076789ccc1265; docs/ADDRESSES.md).
    dev_fund_lock: LockHash(hex32(
        "5e7394926825e5b1af85abd7ba736b858152ace463c30c208f61aa89eeae1fff",
    )),
    lp_lock: LockHash(hex32(
        "e27ed1f1d650327cb03d71ea3070b8973622720a2e400829a8b5d4eed7d9e43c",
    )),
    genesis_time: MAINNET_GENESIS_TIME,
    // examples/mine_genesis.rs, 2026-12-20, for the launch time above.
    genesis_nonce: 387_171_213,
    proof_bound_id_height: 1,
    fork_version: 1,
    ffg: MAINNET_FFG,
    // Block 1 carries drand quicknet round 35109412, published at the
    // genesis time (ADR 0126; owner, 2026-12-20).
    launch_beacon: Some(crate::beacon::MAINNET_LAUNCH_BEACON),
    assumed_checkpoint: None,
    min_chain_work: U512([0; 8]),
};

static TESTNET: Params = Params {
    network: Network::Testnet,
    magic: *b"KSTT",
    hrp: "tkstd",
    default_p2p_port: 29333,
    default_rpc_port: 29332,
    pow_limit_bits: 0x1e00ffff,
    pow_limits: [0x1e00ffff, 0x1e0fffff, 0x1f00ffff, 0x1f00ffff],
    // The running testnet's rule: its lanes start at their limits.
    start_bits: [0x1e00ffff, 0x1e0fffff, 0x1f00ffff, 0x1f00ffff],
    start_hold: 2,
    warmup_step_limit: 0,
    algo_spacing: 4 * TARGET_SPACING,
    cap_escape_secs: 600,
    no_retarget: false,
    target_spacing: TARGET_SPACING,
    lwma_window: LWMA_WINDOW,
    max_future_secs: 6 * TARGET_SPACING,
    halving_interval: HALVING_INTERVAL,
    initial_subsidy: INITIAL_SUBSIDY,
    coinbase_maturity: 100,
    epoch_length: 1_440,
    min_stake: Amount::from_units(10 * COIN),
    stake_age: 1_440,
    unbonding_delay: 1_440,
    voter_period: 144,
    min_voting_stakes: 16,
    voting_start_height: 2_016,
    delegation_height: 0,
    hashlock_height: 0,
    vote_step_secs: 30,
    vote_timeout_secs: 3_600,
    absence_min_slots: 4,
    absence_min_slots_after_timeout: 1,
    // 70%, as mainnet.
    activation_window: 1_440,
    activation_threshold: 1_008,
    deployments: &[],
    dev_fund_lock: LockHash(hex32(
        "bd0c0441dfa5b84c449d0bf6687d08eff99a5f9c5f46fa2f37c862d87f383c52",
    )),
    lp_lock: LockHash(hex32(
        "0f15434cd517256e07b56ec52e164a2cb8d790c8fe97d14d8000d9d0d6a22eb7",
    )),
    genesis_time: TESTNET_GENESIS_TIME,
    genesis_nonce: 10_378_553,
    // ADR 0114 (owner, 2026-11-22): set in 0.1.6, the release
    // that carries format 5. The testnet was at 5,838 when it was built;
    // plus 2,880 blocks (about 2 days, for testers to update), rounded up
    // to a whole voter period: 61 x 144.
    proof_bound_id_height: 8_784,
    fork_version: 1,
    ffg: TESTNET_FFG,
    launch_beacon: None,
    assumed_checkpoint: None,
    min_chain_work: U512([0; 8]),
};

static REGTEST: Params = Params {
    network: Network::Regtest,
    magic: *b"KSTR",
    hrp: "rkstd",
    default_p2p_port: 39333,
    default_rpc_port: 39332,
    pow_limit_bits: 0x207fffff,
    pow_limits: [0x207fffff; 4],
    start_bits: [0x207fffff; 4],
    start_hold: 2,
    warmup_step_limit: 0,
    algo_spacing: 4 * TARGET_SPACING,
    cap_escape_secs: 600,
    no_retarget: true,
    target_spacing: TARGET_SPACING,
    lwma_window: LWMA_WINDOW,
    // Generous, because regtest mines hundreds of blocks per second and
    // each must be later than the median of the previous eleven.
    max_future_secs: 2 * 60 * 60,
    // Short eras so tests can cross a halving.
    halving_interval: 150,
    initial_subsidy: INITIAL_SUBSIDY,
    coinbase_maturity: 100,
    // Short, so tests can cross epochs and delays in a few blocks.
    epoch_length: 20,
    min_stake: Amount::from_units(10 * COIN),
    stake_age: 20,
    // At least 2 voter periods + 1, so a stake drawn for the next period
    // stays locked until it is paid (header-v4 §2); 31 also leaves a light
    // client a depth limit of 10 (`light_max_reorg`).
    unbonding_delay: 31,
    // Low, so a test can reach active voting with a handful of stakes.
    voter_period: 10,
    min_voting_stakes: 3,
    voting_start_height: 0,
    delegation_height: 0,
    hashlock_height: 0,
    vote_step_secs: 30,
    vote_timeout_secs: 3_600,
    absence_min_slots: 4,
    absence_min_slots_after_timeout: 1,
    // 70% (rounded up), as mainnet.
    activation_window: 144,
    activation_threshold: 101,
    deployments: &[],
    dev_fund_lock: LockHash(hex32(
        "89c3f97bbebdcbad5be319db6a9412f379d1d70614d4812af136d0dd401b3de8",
    )),
    lp_lock: LockHash(hex32(
        "d1ccb5c652adfd17d1061faca670d457aa0bdc5df0a7b31a43b7089908ea8c4a",
    )),
    genesis_time: REGTEST_GENESIS_TIME,
    genesis_nonce: 1,
    proof_bound_id_height: 1,
    fork_version: 1,
    ffg: REGTEST_FFG,
    launch_beacon: None,
    assumed_checkpoint: None,
    min_chain_work: U512([0; 8]),
};

/// Decodes a 64-character hex literal at compile time. A malformed literal
/// fails the build instead of producing a wrong constant.
const fn hex32(s: &str) -> [u8; 32] {
    let bytes = s.as_bytes();
    assert!(bytes.len() == 64, "hex32 needs exactly 64 hex characters");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (hex_digit(bytes[2 * i]) << 4) | hex_digit(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

const fn hex_digit(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("hex32 accepts lowercase hex only"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pow::check_pow;
    use crate::subsidy::block_subsidy;

    #[test]
    fn networks_are_distinguishable() {
        for a in Network::ALL {
            for b in Network::ALL {
                if a != b {
                    let (pa, pb) = (a.params(), b.params());
                    assert_ne!(pa.magic, pb.magic);
                    assert_ne!(pa.hrp, pb.hrp);
                    assert_ne!(pa.default_p2p_port, pb.default_p2p_port);
                    assert_ne!(pa.genesis_block().id(), pb.genesis_block().id());
                    assert_ne!(pa.dev_fund_lock, pb.dev_fund_lock);
                    assert_ne!(pa.lp_lock, pb.lp_lock);
                }
            }
            assert_eq!(Network::from_name(a.name()), Some(a));
        }
    }

    /// Checklist 1.5 and 1.6: mainnet's delegation opens exactly with
    /// voting, and hash locks are on from genesis.
    #[test]
    fn mainnet_launch_heights() {
        let p = Network::Mainnet.params();
        assert_eq!(p.delegation_height, p.voting_start_height);
        assert_eq!(p.delegation_height, 20_160);
        assert_eq!(p.hashlock_height, 0);
        // An epoch and voter-period boundary, as ADR 0042 requires of the
        // voting start.
        assert_eq!(p.delegation_height % p.epoch_length, 0);
        assert_eq!(p.delegation_height % p.voter_period, 0);
    }

    #[test]
    fn multi_algo_parameters_hold() {
        for net in Network::ALL {
            let p = net.params();
            // Genesis is SHA-256d, at that algorithm's limit.
            assert_eq!(p.pow_limit_bits, p.pow_limits[0], "{}", net.name());
            // Four algorithms at algo_spacing make target_spacing overall.
            assert_eq!(p.algo_spacing, 4 * p.target_spacing, "{}", net.name());
            for bits in p.pow_limits {
                assert!(
                    crate::pow::compact_to_target(bits).is_some(),
                    "{}",
                    net.name()
                );
            }
            // An escape block can't be stamped without waiting (§10); regtest
            // keeps its long future window for tests.
            if net != Network::Regtest {
                assert!(p.cap_escape_secs > p.max_future_secs, "{}", net.name());
            }
        }
    }

    /// Every network's starting bits are valid and never easier than its
    /// limit (multi-algo §7, §10); the test networks start at their limits.
    #[test]
    fn starting_bits_are_never_easier_than_the_limits() {
        for net in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let p = net.params();
            for a in 0..4 {
                let start = crate::pow::compact_to_target(p.start_bits[a]).unwrap();
                let limit = crate::pow::compact_to_target(p.pow_limits[a]).unwrap();
                assert!(start <= limit, "{} algo {a}", net.name());
            }
        }
        assert_eq!(
            Network::Testnet.params().start_bits,
            Network::Testnet.params().pow_limits
        );
        assert_eq!(
            Network::Regtest.params().start_bits,
            Network::Regtest.params().pow_limits
        );
    }

    #[test]
    fn genesis_hashes_are_pinned() {
        // Changing any genesis input must be a deliberate, visible act.
        let expected = [
            "00000000578af6519795d1ac2238882c4fb73dca5c11a4f1d6efa6a49ccba3b1",
            "00000004a25022ef21958fb96dbb8b9d913ba8c2058cdb44e03d64aedb5c44fb",
            "1948d490fdec791a9b7a21f0b4da12966353951c61d9fa30579066a89cf946ad",
        ];
        for (net, hash) in Network::ALL.into_iter().zip(expected) {
            assert_eq!(net.params().genesis_block().id().to_string(), hash);
        }
    }

    #[test]
    fn each_network_has_its_own_genesis_time() {
        // ADR 0106: testnet's and regtest's are unchanged; mainnet's is the
        // launch, 2026-12-24 17:00:00 UTC (DECISION #71, owner 2026-12-20) ...
        assert_eq!(MAINNET.genesis_time, 1_798_131_600);
        assert_eq!(TESTNET.genesis_time, 1_791_849_600);
        assert_eq!(REGTEST.genesis_time, 1_791_849_600);
        // ... and a new mainnet launch date moves only mainnet's genesis.
        let mut mainnet = MAINNET.clone();
        mainnet.genesis_time += 86_400;
        assert_ne!(mainnet.genesis_block().id(), MAINNET.genesis_block().id());
        assert_eq!(
            Network::Testnet.params().genesis_block().id().to_string(),
            "00000004a25022ef21958fb96dbb8b9d913ba8c2058cdb44e03d64aedb5c44fb"
        );
        assert_eq!(
            Network::Regtest.params().genesis_block().id().to_string(),
            "1948d490fdec791a9b7a21f0b4da12966353951c61d9fa30579066a89cf946ad"
        );
    }

    #[test]
    fn staking_parameters_are_consistent() {
        for net in Network::ALL {
            let p = net.params();
            // A period's snapshot is fixed a period early (header-v4 §2):
            // a stake eligible for the period existed when it was fixed, so
            // new stakes vote from the same height as before ...
            assert!(p.stake_age > p.voter_period, "{}", net.name());
            // ... and a stake spent just after the snapshot point stays
            // drawable and paid for up to two periods, so its coins must
            // stay locked until its last possible vote is paid.
            assert!(p.unbonding_delay > 2 * p.voter_period, "{}", net.name());
            // A light client's reorganisation limit: at least a period, and
            // shallower than any stake a private branch could create for
            // its own snapshot.
            assert!(p.light_max_reorg() >= p.voter_period, "{}", net.name());
            assert!(
                p.stake_age - p.voter_period >= p.light_max_reorg(),
                "{}",
                net.name()
            );
            // Two periods fit before voting can start, so every voting
            // period's snapshot is fixed at a block after genesis.
            assert!(p.epoch_length >= 2 * p.voter_period, "{}", net.name());
            // Voter periods tile epochs exactly.
            assert!(
                p.voter_period > 0 && p.epoch_length.is_multiple_of(p.voter_period),
                "{}",
                net.name()
            );
            // The vote timeout must dwarf the slack a miner has in choosing
            // timestamps: a parent back-dated to the median of the last 11
            // blocks (about 6 block times) and a child stamped as far ahead
            // as nodes accept. Otherwise votes could be skipped at will.
            let slack = p.max_future_secs + 6 * p.target_spacing;
            if !p.no_retarget {
                assert!(p.vote_timeout_secs >= 4 * slack, "{}", net.name());
            }
            assert!(p.vote_step_secs > 0 && p.min_voting_stakes >= 3);
            // Voting can only start at a voter period boundary at or after
            // the start height; the first such boundary is where it begins.
            let first = crate::stake::first_voting_height(p);
            assert!(first >= p.voting_start_height, "{}", net.name());
            assert!(crate::stake::voting_possible(first, p), "{}", net.name());
            assert!(
                !crate::stake::voting_possible(first - 1, p),
                "{}",
                net.name()
            );
        }
    }

    #[test]
    fn dev_and_lp_locks_are_set_and_distinct() {
        for net in Network::ALL {
            let p = net.params();
            assert_ne!(
                p.dev_fund_lock.0,
                [0u8; 32],
                "{} dev lock unset",
                net.name()
            );
            assert_ne!(p.lp_lock.0, [0u8; 32], "{} lp lock unset", net.name());
            assert_ne!(p.dev_fund_lock, p.lp_lock);
        }
    }

    /// The launch key ceremony's funds (2026-12-20; verify-ceremony, OUT
    /// fingerprint 011076789ccc1265, confirmed by the owner): each lock is
    /// the published address's, so the coinbase pays exactly those.
    #[test]
    fn mainnet_funds_are_the_ceremony_funds() {
        let address = |lock: &LockHash| keystead_common::address::encode("kstd", &lock.0).unwrap();
        assert_eq!(
            address(&MAINNET.dev_fund_lock),
            "kstd1qp0889yjdqj7tvd0sk4a0wnndwzcz54vu33uxrpq3as64z0w4c0l7gpa5f4"
        );
        assert_eq!(
            address(&MAINNET.lp_lock),
            "kstd1qr38a5036egryl9s84c75vrshztnvgnjpghyqzpf4z6afmkhm8jrc7fz8ac"
        );
    }

    #[test]
    fn genesis_has_no_premine_and_valid_work() {
        for net in Network::ALL {
            let p = net.params();
            let genesis = p.genesis_block();
            assert_eq!(genesis.txs.len(), 1);
            assert!(genesis.txs[0].outputs.is_empty(), "genesis must pay nobody");
            assert_eq!(block_subsidy(0, p), Amount::ZERO);
            assert_eq!(genesis.header.merkle_root, genesis.compute_merkle_root());
            assert_eq!(
                crate::validate::check_block(&genesis, &Hash256::ZERO),
                Ok(())
            );
            assert_eq!(
                check_pow(&genesis.header.commitment(), genesis.header.bits, p),
                Ok(()),
                "{} genesis nonce does not meet its target",
                net.name()
            );
        }
    }
}
