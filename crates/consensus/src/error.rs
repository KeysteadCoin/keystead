use keystead_common::Hash256;

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum TxError {
    #[error("unsupported transaction version {0}")]
    BadVersion(u32),
    #[error("transaction is larger than the size limit")]
    TooLarge,
    #[error("too many inputs or outputs")]
    TooManyItems,
    #[error("transaction has no outputs")]
    NoOutputs,
    #[error("output amount is zero")]
    ZeroOutput,
    #[error("output total overflows or exceeds the supply cap")]
    OutputOverflow,
    #[error("the same coin is spent twice in one transaction")]
    DuplicateInput,
    #[error("spend condition is malformed")]
    BadCondition,
    #[error("signature list is malformed")]
    BadSignatureList,
    #[error("input {0} spends a coin that does not exist or is already spent")]
    MissingInput(usize),
    #[error("input {0} spends a mining reward that is not yet mature")]
    ImmatureCoinbase(usize),
    #[error("input {0} reveals a spend condition that does not match the coin")]
    WrongCondition(usize),
    #[error("input {0} has an invalid public key")]
    BadPubkey(usize),
    #[error("input {0} has an invalid signature")]
    BadSignature(usize),
    #[error("input total overflows")]
    InputOverflow,
    #[error("outputs are worth more than inputs")]
    Overspend,
    #[error("transaction is locked until a later block")]
    NotFinal,
    #[error("coinbase transaction outside the first position of a block")]
    UnexpectedCoinbase,
    #[error("a stake must be at least the minimum stake amount")]
    StakeTooSmall,
    #[error("a stake's voting key is not a valid public key")]
    BadVoteKey,
    #[error("a stake's finality key is not a valid BLS public key")]
    BadFfgKey,
    #[error("a stake's deposit signature doesn't verify under its finality key")]
    BadDepositSignature,
    #[error("an unstaking transaction spends stakes of more than one finality key")]
    StakesOfSeveralKeys,
    #[error("input {0} spends coins that are still unlocking from staking")]
    StillUnbonding(usize),
    #[error(
        "staked coins can only be moved into unlocking outputs, and not mixed with other coins"
    )]
    BadUnstake,
    #[error("only a transaction that unstakes coins may create unlocking outputs")]
    UnexpectedUnbonding,
    #[error("an unstaking transaction's fee is above the allowed maximum")]
    UnstakeFeeTooHigh,
    #[error("extensions are malformed: too many or too large, out of order, or on a version 2 transaction")]
    BadExtensions,
    #[error("{0}")]
    Record(#[from] crate::delegation::RecordError),
    #[error(
        "a data output must have amount zero and no lock, and a transaction may have at most one"
    )]
    BadDataOutput,
    #[error("input {0} spends a data output, which is never spendable")]
    SpendsData(usize),
    #[error("a witness is malformed: a policy branch out of place, a reserved version carrying more than its body, or anything but a plain witness on a version 2 transaction")]
    BadWitness,
    #[error("input {0} spends through a policy branch whose waiting period isn't over")]
    TooSoon(usize),
    #[error("input {0} unstakes through a branch with a wait, so every output must keep its lock")]
    UnstakeLeavesPolicy(usize),
    #[error(
        "a hash-locked spend is malformed: its program or its data isn't in the one valid form"
    )]
    BadHashLock,
    #[error("input {0} claims a hash-locked coin with the wrong secret")]
    WrongSecret(usize),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum BlockError {
    #[error("unsupported block version {0}")]
    BadVersion(u32),
    #[error("block does not build on the expected parent")]
    WrongParent,
    #[error("difficulty bits are malformed or easier than the network limit")]
    BadBits,
    #[error("difficulty bits {got:#010x} do not match the required {expected:#010x}")]
    WrongBits { got: u32, expected: u32 },
    #[error("block hash does not meet its difficulty target")]
    InsufficientWork,
    #[error("timestamp is not later than the median of recent blocks")]
    TimeTooOld,
    #[error("timestamp is too far in the future")]
    TimeTooNew,
    #[error("block has no transactions")]
    Empty,
    #[error("block is larger than the size limit")]
    TooLarge,
    #[error("merkle root does not match the transactions")]
    BadMerkleRoot,
    #[error("filter root does not match the block's contents and parent")]
    BadFilterRoot,
    #[error("unsupported proof-of-work algorithm {0}")]
    BadAlgo(u8),
    #[error("the header's extra field must be zero")]
    BadExtraField,
    #[error("a RandomX block names a seed other than the chain's (multi-algo §8.1)")]
    BadSeed,
    #[error("a KawPow block's mix doesn't match its header (multi-algo §3)")]
    BadMix,
    #[error("algorithm {0} would pass 40 of the last 100 blocks while the cap is in force")]
    CapExceeded(u8),
    #[error("the proof-of-work engine failed: {0}")]
    PowEngine(String),
    #[error("invalid merged-mining proof: {0}")]
    BadAuxPow(&'static str),
    #[error("invalid Monero merge-mining proof: {0}")]
    BadMoneroProof(&'static str),
    #[error("a merged RandomX seed introduced too soon after another (multi-algo §8.2)")]
    SeedNotAllowed,
    #[error("algorithm {0} can't be proven by this kind of proof (multi-algo §4)")]
    ProofNotAllowed(u8),
    #[error("a merged-mined block's header nonce must be zero (multi-algo §4)")]
    MergedNonce,
    #[error("the header's stake root does not match the chain's stake state")]
    BadStakeRoot,
    #[error("too many stake changes for one block")]
    TooManyStakeChanges,
    #[error("block extension area is over its limits or out of order")]
    BadExtensions,
    #[error("invalid finality data: {0}")]
    BadFinalityData(&'static str),
    #[error("first transaction is not a coinbase")]
    MissingCoinbase,
    #[error("coinbase height tag does not match the block height")]
    BadCoinbaseHeight,
    #[error("coinbase is missing the dev-fund and liquidity-pool outputs")]
    MissingFundOutputs,
    #[error("coinbase does not pay the dev fund exactly")]
    BadDevFundOutput,
    #[error("coinbase does not pay the liquidity pool exactly")]
    BadLpOutput,
    #[error("coinbase does not pay the block finder exactly their share")]
    BadFinderOutputs,
    #[error("coinbase outputs must be ordinary payments")]
    BadCoinbaseOutputKind,
    #[error("block 1 must end its coinbase with the launch beacon's drand signature")]
    BadLaunchBeacon,
    #[error("coinbase does not pay the block's voters exactly their staking rewards")]
    BadStakingOutputs,
    #[error("block carries votes although voting is not active")]
    VotesNotAllowed,
    #[error("block does not carry enough votes for its parent")]
    NotEnoughVotes,
    #[error("block carries more votes than allowed")]
    TooManyVotes,
    #[error("block carries a vote for a block other than its parent")]
    VoteForWrongBlock,
    #[error("block carries a vote from a stake that may not vote on its parent")]
    VoteNotAdmissible,
    #[error("votes are not in voting order, or a stake voted twice")]
    VotesOutOfOrder,
    #[error("block carries a vote with an invalid signature")]
    BadVoteSignature,
    #[error("a block that cancels its parent may contain only its coinbase")]
    CancellingBlockHasTransactions,
    #[error("reward or fee total overflows")]
    RewardOverflow,
    #[error("block would push total supply past the hard cap")]
    SupplyCapExceeded,
    #[error("transaction {index} ({txid}) is invalid: {source}")]
    Tx {
        index: usize,
        txid: Hash256,
        source: TxError,
    },
}
