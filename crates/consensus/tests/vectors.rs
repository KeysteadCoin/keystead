//! Checks the implementation against the hand-computed vectors in
//! `tests/vectors/`.

use keystead_common::Amount;
use keystead_consensus::reward::{
    apr_basis_points, staking_pool, vote_pay, StakingPayouts, VoteShare,
};
use keystead_consensus::subsidy::{block_subsidy, coinbase_split, subsidy_parts};
use keystead_consensus::vote::DrawSeed;
use keystead_consensus::Network;
use serde_json::Value;

const VECTORS: &str = include_str!("../../../tests/vectors/reward_split.json");

fn field(v: &Value, name: &str) -> u64 {
    v[name]
        .as_u64()
        .unwrap_or_else(|| panic!("vector field `{name}` missing or not a u64"))
}

#[test]
fn coinbase_split_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let cases = vectors["coinbase_split"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let split = coinbase_split(Amount::from_units(field(case, "total")));
        assert_eq!(split.dev_fund.units(), field(case, "dev_fund"), "{case}");
        assert_eq!(
            split.liquidity_pool.units(),
            field(case, "liquidity_pool"),
            "{case}"
        );
        assert_eq!(split.finder.units(), field(case, "finder"), "{case}");
    }
}

#[test]
fn subsidy_vectors() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let cases = vectors["mainnet_subsidy"].as_array().unwrap();
    assert!(!cases.is_empty());
    let params = Network::Mainnet.params();
    for case in cases {
        let height = field(case, "height");
        let parts = subsidy_parts(height, params);
        assert_eq!(
            block_subsidy(height, params).units(),
            field(case, "total"),
            "{case}"
        );
        assert_eq!(parts.pow.units(), field(case, "pow"), "{case}");
        assert_eq!(parts.staking.units(), field(case, "staking"), "{case}");
    }
}

#[test]
fn block_filter_vectors() {
    use keystead_common::{Encode, Hash256};
    use keystead_consensus::filter::{chain_filter_hash, BlockFilter};
    use std::collections::BTreeSet;

    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/block_filter.json")).unwrap();
    let text = |name: &str| v[name].as_str().unwrap().to_string();

    let key: Hash256 = text("key").parse().unwrap();
    let items: BTreeSet<Vec<u8>> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| hex::decode(i.as_str().unwrap()).unwrap())
        .collect();
    let filter = BlockFilter::build(&key, &items);
    assert_eq!(hex::encode(filter.to_bytes()), text("filter"));
    assert_eq!(filter.hash().to_string(), text("filter_hash"));
    assert_eq!(
        chain_filter_hash(&filter.hash(), &Hash256::ZERO).to_string(),
        text("filter_root_on_zero_parent")
    );

    let empty = BlockFilter::build(&Hash256::ZERO, &BTreeSet::new());
    assert_eq!(hex::encode(empty.to_bytes()), text("empty_filter"));
    assert_eq!(empty.hash().to_string(), text("empty_filter_hash"));
    // Genesis holds no outputs and no inputs, on every network.
    for network in Network::ALL {
        assert_eq!(
            network
                .params()
                .genesis_block()
                .header
                .filter_root
                .to_string(),
            text("genesis_filter_root")
        );
    }
}

#[test]
fn output_kind_encoding_vectors() {
    use keystead_common::{Decode, Encode};
    use keystead_consensus::stake::{MAX_UNSTAKE_FEE_PER_BYTE, MAX_UNSTAKE_FEE_PER_INPUT};
    use keystead_consensus::{LockHash, OutputKind, TxOut};

    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/staking.json")).unwrap();
    let mut vote_key = [0x22u8; 33];
    vote_key[0] = 0x02;
    for case in v["outputs"].as_array().unwrap() {
        let name = case["kind"].as_str().unwrap();
        let kind = match name {
            "pay" => OutputKind::Pay,
            "unbonding" => OutputKind::Unbonding,
            "stake" => OutputKind::Stake {
                vote_key,
                reward_lock: LockHash([0x33; 32]),
                ffg_key: [0x44; 48],
                deposit_sig: [0x55; 96],
            },
            other => panic!("unknown kind {other}"),
        };
        let output = TxOut {
            amount: Amount::from_units(1_200_000_000),
            lock: LockHash([0x11; 32]),
            kind,
        };
        let expected = case["hex"].as_str().unwrap();
        assert_eq!(hex::encode(output.to_bytes()), expected, "{name}");
        assert_eq!(
            output.to_bytes().len() as u64,
            field(&v["sizes"], name),
            "{name}"
        );
        assert_eq!(
            TxOut::from_bytes(&hex::decode(expected).unwrap()),
            Ok(output)
        );
    }
    assert_eq!(
        MAX_UNSTAKE_FEE_PER_BYTE,
        field(&v, "max_unstake_fee_per_byte")
    );
    assert_eq!(
        MAX_UNSTAKE_FEE_PER_INPUT,
        field(&v, "max_unstake_fee_per_input")
    );
}

#[test]
fn voting_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::stake::Stake;
    use keystead_consensus::vote::{Snapshot, Vote};
    use keystead_consensus::{LockHash, OutPoint};

    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/voting.json")).unwrap();
    let params = Network::Mainnet.params();
    let stakes: Vec<Stake> = (1u8..=6)
        .map(|n| Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&[n]),
                vout: u32::from(n),
            },
            amount: Amount::from_units(u64::from(n) * 10 * 100_000_000),
            lock: LockHash([7; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([n; 32]),
            height: 0,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        })
        .collect();
    let block: Hash256 = v["block"].as_str().unwrap().parse().unwrap();
    let snapshot = Snapshot::at_period_start(stakes.clone(), 10_000, params);
    let order: Vec<u64> = snapshot
        .ranking(&block, 6)
        .iter()
        .map(|s| u64::from(s.outpoint.vout))
        .collect();
    let expected: Vec<u64> = v["voting_order_by_vout"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_u64().unwrap())
        .collect();
    assert_eq!(order, expected);
    // A late block adds no work: from 600 s after its parent by the cap
    // escape's literal wording (multi-algo §7, every period), which also
    // covers ADR 0036/0054's vote timeout (3,600 s); whatever it carries
    // (hand-computed rows).
    {
        use keystead_consensus::block::BlockHeader;
        let params = Network::Mainnet.params();
        for row in v["late_block_counts_mainnet"].as_array().unwrap() {
            let parent = BlockHeader {
                time: 1_800_000_000,
                ..params.genesis_block().header
            };
            let child = BlockHeader {
                time: parent.time + row["gap"].as_u64().unwrap(),
                ..parent
            };
            // ADR 0054: the votes a late block carries no longer matter;
            // the rows keep them to show it.
            let work = keystead_consensus::validate::header_work(
                &child,
                &parent,
                row["parent_height"].as_u64().unwrap(),
                &keystead_consensus::multi::Ancestry::default(),
                params,
            )
            .unwrap();
            assert_eq!(!work.is_zero(), row["counts"].as_bool().unwrap(), "{row}");
        }
    }
    // ADR 0036: where voting can first be active, per network (hand-
    // computed: the first voter-period boundary at or after the start
    // height, and past epoch 0).
    for net in Network::ALL {
        assert_eq!(
            keystead_consensus::stake::first_voting_height(net.params()),
            v["first_voting_height"][net.name()].as_u64().unwrap(),
            "{}",
            net.name()
        );
    }
    // header-v4 §2: which block fixes the voters of a block's period (hand-
    // computed: the first block of the period before, none where the
    // period can't have voters or would be fixed at or before genesis).
    for row in v["snapshot_fixed_at"].as_array().unwrap() {
        let net = Network::ALL
            .into_iter()
            .find(|n| n.name() == row["network"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            keystead_consensus::stake::snapshot_fixed_at(
                row["height"].as_u64().unwrap(),
                net.params()
            ),
            row["fixed_at"].as_u64(),
            "{row}"
        );
    }
    // ADR 0042: the mainnet activation boundary, block by block (hand-
    // computed: 20,160 is 14 epochs of 1,440 and 140 periods of 144).
    for row in v["activation_boundary_mainnet"].as_array().unwrap() {
        let height = row["height"].as_u64().unwrap();
        assert_eq!(
            keystead_consensus::stake::voting_possible(height, params),
            row["voting_possible"].as_bool().unwrap(),
            "{height}"
        );
        assert_eq!(
            keystead_consensus::stake::voter_period_start(height, params),
            row["voter_period_start"].as_u64().unwrap(),
            "{height}"
        );
        assert_eq!(
            keystead_consensus::stake::epoch_of(height, params),
            row["epoch"].as_u64().unwrap(),
            "{height}"
        );
    }
    // The order does not depend on the order the stakes were supplied in.
    let mut shuffled = stakes.clone();
    shuffled.reverse();
    let again: Vec<u64> = Snapshot::at_period_start(shuffled, 10_000, params)
        .ranking(&block, 6)
        .iter()
        .map(|s| u64::from(s.outpoint.vout))
        .collect();
    assert_eq!(again, expected);

    let digest =
        |approve| Vote::digest(params.magic, &stakes[0].outpoint, &block, approve, 0).to_string();
    assert_eq!(
        digest(true),
        v["mainnet_vote_digest_stake1_approve"].as_str().unwrap()
    );
    assert_eq!(
        digest(false),
        v["mainnet_vote_digest_stake1_reject"].as_str().unwrap()
    );
}

#[test]
fn staking_reward_vectors() {
    let vectors: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/staking_rewards.json")).unwrap();
    let params = Network::Mainnet.params();
    let budget = Amount::from_units(field(&vectors, "budget"));
    assert_eq!(budget, subsidy_parts(1, params).staking);
    let cases = vectors["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 5);
    for case in cases {
        let staked = Amount::from_units(field(case, "staked"));
        let pool = staking_pool(
            budget,
            staked,
            Amount::from_units(field(case, "reserve")),
            params,
        );
        assert_eq!(pool.units(), field(case, "pool"), "{case}");
        let pay = vote_pay(pool);
        assert_eq!(pay.gross.units(), field(case, "gross"), "{case}");
        assert_eq!(pay.fund_fee.units(), field(case, "fund_fee"), "{case}");
        assert_eq!(pay.net.units(), field(case, "net"), "{case}");
        assert_eq!(
            apr_basis_points(pool, staked, params),
            field(case, "apr_basis_points"),
            "{case}"
        );
    }
}

#[test]
fn pow_scaling_vectors() {
    let vectors: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/pow_scaling.json")).unwrap();
    let parts = subsidy_parts(1, Network::Mainnet.params());
    assert_eq!(parts.pow.units(), field(&vectors, "pow"));
    assert_eq!(parts.staking.units(), field(&vectors, "staking"));
    let fees = Amount::from_units(field(&vectors, "fees"));
    let cases = vectors["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 7);
    for case in cases {
        let payouts = StakingPayouts {
            pow_share: Some(VoteShare {
                carried: field(case, "carried") as usize,
                possible: field(case, "possible") as usize,
            }),
            ..StakingPayouts::none()
        };
        let issued = payouts.pow_issued(parts.pow);
        assert_eq!(issued.units(), field(case, "issued"), "{case}");
        let split = coinbase_split(issued.checked_add(fees).unwrap());
        assert_eq!(split.dev_fund.units(), field(case, "dev"), "{case}");
        assert_eq!(split.liquidity_pool.units(), field(case, "dev"), "{case}");
        assert_eq!(split.finder.units(), field(case, "finder"), "{case}");
        let reserved = parts.staking.units() + (parts.pow.units() - issued.units());
        assert_eq!(reserved, field(case, "reserved"), "{case}");
    }
    // A parent nobody voted on leaves the subsidy whole.
    assert_eq!(StakingPayouts::none().pow_issued(parts.pow), parts.pow);
}

/// Transaction format version 3 and the data and extension output kinds
/// (ADR 0047): the bytes are fixed, both ways, and the txid covers the
/// extensions.
#[test]
fn tx_format_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::{LockHash, OutputKind, Tx, TxExtension, TxOut, TX_VERSION_EXTENSIONS};
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/tx_format.json")).unwrap();
    let hex = |field: &Value| hex::decode(field.as_str().unwrap()).unwrap();
    // The data output.
    let data = TxOut::data(&hex(&v["data_output"]["bytes"])).unwrap();
    assert_eq!(data.to_bytes(), hex(&v["data_output"]["hex"]));
    assert_eq!(TxOut::from_bytes(&hex(&v["data_output"]["hex"])), Ok(data));
    // An extension output.
    let e = &v["extension_output"];
    let ext = TxOut {
        amount: Amount::from_units(field(e, "amount")),
        lock: LockHash([field(e, "lock_byte") as u8; 32]),
        kind: OutputKind::extension(field(e, "kind") as u8, &hex(&e["payload"])).unwrap(),
    };
    assert_eq!(ext.to_bytes(), hex(&e["hex"]));
    assert_eq!(TxOut::from_bytes(&hex(&e["hex"])), Ok(ext));
    // Version 3 with two extensions, and the same as version 2 without.
    for (name, version) in [("tx_v3", TX_VERSION_EXTENSIONS), ("tx_v2", 2)] {
        let case = &v[name];
        let tx = Tx::from_bytes(&hex(&case["hex"])).unwrap();
        assert_eq!(tx.version, version);
        assert_eq!(tx.to_bytes(), hex(&case["hex"]), "{name}");
        assert_eq!(
            tx.txid(),
            Hash256::tagged("KSTD/txid/v1", &hex(&case["stripped"])),
            "{name}"
        );
        if version == TX_VERSION_EXTENSIONS {
            assert_eq!(
                tx.extensions,
                vec![
                    TxExtension {
                        kind: 1,
                        data: vec![1]
                    },
                    TxExtension {
                        kind: 2,
                        data: vec![]
                    },
                ]
            );
        } else {
            assert!(tx.extensions.is_empty());
        }
    }
    // Over their limits: refused when read.
    for case in v["refused"].as_array().unwrap() {
        assert!(TxOut::from_bytes(&hex(&case["hex"])).is_err(), "{case}");
    }
}

/// Policies (ADR 0050): branch and lock hashes are the tagged hashes of the
/// hand-written preimages, and a policy witness and a reserved one encode
/// exactly as spec §3.6 lays them out.
#[test]
fn policy_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::{
        Branch, IndexedSig, OutPoint, Policy, SpendCondition, SpendPath, Tx, TxIn, Witness,
        TX_VERSION_EXTENSIONS,
    };
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/policy.json")).unwrap();
    let hex = |field: &Value| hex::decode(field.as_str().unwrap()).unwrap();
    let cond = |b: u8| SpendCondition {
        threshold: 1,
        pubkeys: vec![[b; 33]],
    };
    let after = field(&v, "branch1_after") as u32;
    let owner = Branch {
        condition: cond(2),
        after: 0,
    };
    let heir = Branch {
        condition: cond(3),
        after,
    };
    // Branch hashes from their preimages.
    let h0 = Hash256::tagged("KSTD/branch/v1", &hex(&v["branch0_preimage"])).0;
    let h1 = Hash256::tagged("KSTD/branch/v1", &hex(&v["branch1_preimage"])).0;
    assert_eq!(owner.hash(), h0);
    assert_eq!(heir.hash(), h1);
    assert_eq!(h0.to_vec(), hex(&v["branch0_hash"]));
    assert_eq!(h1.to_vec(), hex(&v["branch1_hash"]));
    // The lock: count, then the hashes in order.
    let mut pre = vec![2u8];
    pre.extend_from_slice(&h0);
    pre.extend_from_slice(&h1);
    // (Keys aren't checked for a hash; `Policy::new` would.)
    let policy = Policy {
        branches: vec![owner, heir],
    };
    assert_eq!(
        policy.lock_hash().0,
        Hash256::tagged("KSTD/lock/v1", &pre).0
    );
    assert_eq!(policy.lock_hash().0.to_vec(), hex(&v["lock"]));
    // The witness spending branch 1, inside a version 3 transaction.
    let (_, path) = policy.path(1).unwrap();
    let witness = Witness {
        condition: cond(3),
        sigs: vec![IndexedSig {
            key_index: 0,
            sig: [9; 64],
        }],
        path,
    };
    assert_eq!(witness.lock_hash(), policy.lock_hash());
    let mut expected = hex(&v["witness_prefix"]);
    expected.extend_from_slice(&h0);
    expected.extend(hex(&v["witness_suffix"]));
    let tx = |witness: Witness| Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: OutPoint {
                txid: Hash256::ZERO,
                vout: 0,
            },
            witness,
        }],
        outputs: Vec::new(),
        lock_time: 0,
        extensions: Vec::new(),
    };
    let with = |w: Witness| {
        let full = tx(w).to_bytes();
        let stripped = tx(Witness::direct(cond(3), Vec::new())).to_bytes();
        // What follows the stripped part (the same for both): the witness.
        let start = stripped.len() - (1 + 1 + 4 + 33 + 4);
        full[start..].to_vec()
    };
    assert_eq!(with(witness.clone()), expected);
    // And it reads back as the same witness.
    let mut full = tx(witness.clone()).to_bytes();
    let start = full.len() - expected.len();
    full.truncate(start);
    full.extend_from_slice(&expected);
    assert_eq!(Tx::from_bytes(&full).unwrap().inputs[0].witness, witness);
    // A reserved version: its byte, its program and its data.
    let r = &v["reserved"];
    let reserved = Witness {
        condition: SpendCondition {
            threshold: 0,
            pubkeys: Vec::new(),
        },
        sigs: Vec::new(),
        path: SpendPath::Reserved {
            version: field(r, "version") as u8,
            program: hex(&r["program"]),
            data: r["data"].as_array().unwrap().iter().map(hex).collect(),
        },
    };
    assert_eq!(reserved.lock_hash().0.to_vec(), hex(&r["lock"]));
    assert_eq!(with(reserved.clone()), hex(&r["witness_hex"]));
    let mut full = tx(reserved.clone()).to_bytes();
    let start = full.len() - hex(&r["witness_hex"]).len();
    full.truncate(start);
    full.extend(hex(&r["witness_hex"]));
    assert_eq!(Tx::from_bytes(&full).unwrap().inputs[0].witness, reserved);
}

const BLOCK_EXTENSIONS: &str = include_str!("../../../tests/vectors/block_extensions.json");

/// ADR 0053: the extension area's encoding, leaf and place in the merkle
/// tree, and header signal bits, against a separate implementation.
#[test]
fn block_extension_vectors() {
    use keystead_common::{Encode, Hash256};
    use keystead_consensus::activation::signals;
    use keystead_consensus::block::{
        extensions_leaf, header_format, stake_change_leaf, votes_leaf, BlockExtension, StakeChanges,
    };
    use keystead_consensus::merkle_root;

    let v: Value = serde_json::from_str(BLOCK_EXTENSIONS).unwrap();
    let hash = |name: &str| {
        let bytes = hex::decode(v[name].as_str().unwrap()).unwrap();
        Hash256(bytes.try_into().unwrap())
    };
    let extensions: Vec<BlockExtension> = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| BlockExtension {
            kind: u32::try_from(field(e, "kind")).unwrap(),
            data: hex::decode(e["data"].as_str().unwrap()).unwrap(),
        })
        .collect();
    let mut encoding = Vec::new();
    keystead_common::codec::write_vec(&mut encoding, &extensions);
    assert_eq!(
        hex::encode(&encoding),
        v["extensions_encoding"].as_str().unwrap()
    );
    assert_eq!(extensions[0].to_bytes()[..4], 1u32.to_le_bytes());
    assert_eq!(extensions_leaf(&extensions), hash("extensions_leaf"));
    assert_eq!(votes_leaf(&[]), hash("empty_votes_leaf"));
    let changes = stake_change_leaf(&StakeChanges::default());
    assert_eq!(changes, hash("empty_stake_change_leaf"));
    let wtxid = hash("wtxid");
    // The finality leaves, in every block (finality.md §3).
    let (att, ev) = (
        keystead_consensus::ffg::attestations_leaf(&[]),
        keystead_consensus::ffg::evidence_leaf(&[]),
    );
    assert_eq!(
        merkle_root(&[
            wtxid,
            changes,
            extensions_leaf(&extensions),
            att,
            ev,
            votes_leaf(&[])
        ]),
        hash("merkle_root_with_extensions")
    );
    assert_eq!(
        merkle_root(&[wtxid, changes, att, ev, votes_leaf(&[])]),
        hash("merkle_root_without_extensions")
    );
    for case in v["header_versions"].as_array().unwrap() {
        let version = u32::try_from(field(case, "version")).unwrap();
        assert_eq!(u64::from(header_format(version)), field(case, "format"));
        let expected: Vec<u8> = case["signals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| u8::try_from(b.as_u64().unwrap()).unwrap())
            .collect();
        let found: Vec<u8> = (0..32).filter(|b| signals(version, *b)).collect();
        assert_eq!(found, expected, "{case}");
    }
}

/// Header v4 (spec §4, §4.1), from a separate implementation
/// (`tests/vectors/header_v4.py`): the 217-byte encoding and hash, the
/// stake-change leaf and its order, and a merkle root carrying it.
#[test]
fn header_v4_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::block::{
        stake_change_leaf, votes_leaf, BlockHeader, StakeChanges, HEADER_SIZE,
    };
    use keystead_consensus::merkle_root;
    use keystead_consensus::tx::OutPoint;

    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/header_v4.json")).unwrap();
    let h32 = |x: &Value| {
        Hash256(
            hex::decode(x.as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    for case in v["headers"].as_array().unwrap() {
        let f = &case["header"];
        let header = BlockHeader {
            version: u32::try_from(field(f, "version")).unwrap(),
            prev_hash: h32(&f["prev_hash"]),
            merkle_root: h32(&f["merkle_root"]),
            filter_root: h32(&f["filter_root"]),
            stake_root: h32(&f["stake_root"]),
            reserved: h32(&f["reserved"]),
            time: field(f, "time"),
            bits: u32::try_from(field(f, "bits")).unwrap(),
            algo: u8::try_from(field(f, "algo")).unwrap(),
            nonce: field(f, "nonce"),
            extra: h32(&f["extra"]),
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_SIZE);
        assert_eq!(
            hex::encode(&bytes),
            case["encoding"].as_str().unwrap(),
            "{case}"
        );
        assert_eq!(header.commitment(), h32(&case["hash"]), "{case}");
        assert_eq!(BlockHeader::from_bytes(&bytes).unwrap(), header);
        // The ones marked refused fail §4.3 rule 1, before anything that
        // needs a real parent.
        if case["name"].as_str().unwrap().contains("refused") {
            let params = keystead_consensus::Network::Regtest.params();
            let ancestry = keystead_consensus::multi::Ancestry::default();
            let context = keystead_consensus::validate::HeaderContext {
                recent: &[],
                ancestry: &ancestry,
                native_seed: Hash256::ZERO,
            };
            let result = keystead_consensus::validate::check_header_contextual(
                &header,
                &keystead_consensus::block::PowProof::Native,
                &header.prev_hash,
                &context,
                &mut keystead_consensus::multi::PowCache::default(),
                0,
                params,
            );
            assert!(
                matches!(
                    result,
                    Err(keystead_consensus::BlockError::BadAlgo(_)
                        | keystead_consensus::BlockError::BadExtraField)
                ),
                "{case}: {result:?}"
            );
        }
    }
    let outpoints = |x: &Value| -> Vec<OutPoint> {
        x.as_array()
            .unwrap()
            .iter()
            .map(|o| OutPoint {
                txid: h32(&o["txid"]),
                vout: u32::try_from(field(o, "vout")).unwrap(),
            })
            .collect()
    };
    let ordered = |x: &Value| -> Vec<OutPoint> {
        x.as_array()
            .unwrap()
            .iter()
            .map(|o| OutPoint {
                txid: h32(&o[0]),
                vout: u32::try_from(o[1].as_u64().unwrap()).unwrap(),
            })
            .collect()
    };
    for case in v["stake_changes"].as_array().unwrap() {
        let mut changes = StakeChanges {
            spent: outpoints(&case["spent"]),
            created: outpoints(&case["created"]),
            records: case["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(h32)
                .collect(),
        };
        // Blocks sort both lists (Block::stake_changes); Rust's outpoint
        // order must be the spec's.
        changes.spent.sort_unstable();
        changes.created.sort_unstable();
        assert_eq!(changes.spent, ordered(&case["spent_order"]), "{case}");
        assert_eq!(changes.created, ordered(&case["created_order"]), "{case}");
        assert_eq!(stake_change_leaf(&changes), h32(&case["leaf"]), "{case}");
    }
    // Genesis, rebuilt from its parameters by the separate implementation.
    assert_eq!(
        keystead_consensus::stake_root::StakeRoot::empty().hash(),
        h32(&v["empty_stake_root"])
    );
    for case in v["genesis"].as_array().unwrap() {
        let network = match case["network"].as_str().unwrap() {
            "mainnet" => keystead_consensus::Network::Mainnet,
            "testnet" => keystead_consensus::Network::Testnet,
            _ => keystead_consensus::Network::Regtest,
        };
        let header = network.params().genesis_block().header;
        let f = &case["header"];
        assert_eq!(
            header.merkle_root,
            h32(&f["merkle_root"]),
            "{}",
            case["network"]
        );
        assert_eq!(header.filter_root, h32(&f["filter_root"]));
        assert_eq!(header.stake_root, h32(&f["stake_root"]));
        assert_eq!(header.nonce, field(f, "nonce"));
        assert_eq!(
            header.commitment(),
            h32(&case["hash"]),
            "{}",
            case["network"]
        );
    }
    let m = &v["merkle"];
    let mut leaves: Vec<Hash256> = m["wtxids"].as_array().unwrap().iter().map(h32).collect();
    assert_eq!(votes_leaf(&[]), h32(&m["votes_leaf"]));
    leaves.push(h32(&m["stake_change_leaf"]));
    leaves.push(keystead_consensus::ffg::attestations_leaf(&[]));
    leaves.push(keystead_consensus::ffg::evidence_leaf(&[]));
    leaves.push(votes_leaf(&[]));
    assert_eq!(merkle_root(&leaves), h32(&m["root"]));
}

/// Tail proofs (header-v4 §5), from a separate implementation
/// (`tests/vectors/tail_proof.py`): the proof the node builds, and the root
/// the light client's check recomputes from it.
#[test]
fn tail_proof_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::block::{root_from_tail_proof, tail_proof};
    use keystead_consensus::merkle_root;
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/tail_proof.json")).unwrap();
    let h32 = |x: &Value| {
        Hash256(
            hex::decode(x.as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    for case in v["cases"].as_array().unwrap() {
        let count = usize::try_from(field(case, "count")).unwrap();
        let tail = usize::try_from(field(case, "tail")).unwrap();
        let leaves: Vec<Hash256> = (0..count as u32)
            .map(|i| Hash256::sha256(&[&b"leaf"[..], &i.to_le_bytes()].concat()))
            .collect();
        let proof: Vec<Hash256> = case["proof"].as_array().unwrap().iter().map(h32).collect();
        let root = h32(&case["root"]);
        assert_eq!(merkle_root(&leaves), root);
        assert_eq!(
            tail_proof(&leaves, tail).unwrap(),
            proof,
            "count {count} tail {tail}"
        );
        assert_eq!(
            root_from_tail_proof(&leaves[count - tail..], count, &proof),
            Some(root)
        );
    }
}

/// ADR 0054, from a separate implementation (`tests/vectors/voting_fixes.py`):
/// the capped absence walk and the admissible-rank cap.
#[test]
fn voting_fix_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::tx::OutPoint;
    use keystead_consensus::vote::{admissible_ranks, capped_absence, AbsentStake};
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/voting_fixes.json")).unwrap();
    let outpoint = |n: u64| OutPoint {
        txid: Hash256::sha256(&[n as u8]),
        vout: 0,
    };
    let kstd = |n: u64| Amount::from_units(n * 100_000_000);
    for case in v["absence"].as_array().unwrap() {
        let stakes = case["stakes"].as_array().unwrap();
        let amount_of = |n: u64| {
            stakes
                .iter()
                .find(|s| s["n"].as_u64() == Some(n))
                .map(|s| kstd(s["kstd"].as_u64().unwrap()))
                .unwrap()
        };
        let total = stakes
            .iter()
            .map(|s| s["kstd"].as_u64().unwrap())
            .sum::<u64>();
        let absent: Vec<AbsentStake> = case["absent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let n = a["n"].as_u64().unwrap();
                AbsentStake {
                    outpoint: outpoint(n),
                    timed_out_seats: a["timed_out_seats"].as_u64().unwrap() as u32,
                    seats: a["seats"].as_u64().unwrap() as u32,
                    amount: amount_of(n),
                }
            })
            .collect();
        let expected: std::collections::BTreeSet<OutPoint> = case["left_out"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| outpoint(n.as_u64().unwrap()))
            .collect();
        assert_eq!(
            capped_absence(
                &absent,
                kstd(total),
                stakes.len(),
                case["min_voting_stakes"].as_u64().unwrap() as usize,
            ),
            expected,
            "{}",
            case["name"]
        );
    }
    // ADR 0053: the vote format v2, signals signed.
    {
        use keystead_common::Encode;
        use keystead_consensus::vote::Vote;
        let block: Hash256 = "8d678e5046f5729e7cbc809a25d6cf8e22338c570adcc8475c43099066f2dbec"
            .parse()
            .unwrap();
        let stake = OutPoint {
            txid: Hash256::sha256(&[1]),
            vout: 1,
        };
        for row in v["vote_digests"].as_array().unwrap() {
            let magic: [u8; 4] = row["magic"]
                .as_str()
                .unwrap()
                .as_bytes()
                .try_into()
                .unwrap();
            let digest = Vote::digest(
                magic,
                &stake,
                &block,
                row["approve"].as_bool().unwrap(),
                row["signals"].as_u64().unwrap() as u32,
            );
            assert_eq!(digest.to_string(), row["digest"].as_str().unwrap(), "{row}");
        }
        // Encoding: stake | block | approve | signals (LE) | sig, 141 bytes.
        let vote = Vote {
            stake,
            block,
            approve: true,
            signals: 0x0102_0304,
            sig: [7; 64],
        };
        let bytes = vote.to_bytes();
        assert_eq!(bytes.len(), 36 + 32 + 1 + 4 + 64);
        assert_eq!(&bytes[69..73], &[4, 3, 2, 1]);
    }
    for net in Network::ALL {
        for row in v["admissible_ranks"].as_array().unwrap() {
            assert_eq!(
                admissible_ranks(
                    0,
                    row["gap"].as_u64().unwrap(),
                    row["snapshot_len"].as_u64().unwrap() as usize,
                    net.params(),
                ),
                row["admissible"].as_u64().unwrap() as usize,
                "{} {row}",
                net.name()
            );
        }
    }
}

/// Spec §4.10 (header-v4 §3, delegation §5), from a separate implementation
/// (`tests/vectors/stake_root.py`): roots, the drawn set's order, and every
/// leaf's branch and offset.
#[test]
fn stake_root_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::stake::Stake;
    use keystead_consensus::stake_root::{
        branch, leaf_hash, verify_branch, BranchStep, RootExtras, StakeRoot,
    };
    use keystead_consensus::tx::{LockHash, OutPoint};
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/stake_root.json")).unwrap();
    let hash = |s: &Value| -> Hash256 { s.as_str().unwrap().parse().unwrap() };
    let bytes = |s: &Value| hex::decode(s.as_str().unwrap()).unwrap();
    // Lists committed in chunks (ADR 0082), at the chunk boundaries.
    let lists = v["chunked_lists"].as_array().unwrap();
    assert_eq!(lists.len(), 8);
    for list in lists {
        use keystead_consensus::chunks::ChunkedList;
        use keystead_consensus::stake_root::REST_TAGS;
        let n = list["count"].as_u64().unwrap() as u32;
        let ours = ChunkedList::of(REST_TAGS, (0..n).map(u32::to_le_bytes));
        assert_eq!(ours.hash(REST_TAGS), hash(&list["hash"]), "{n}");
    }
    let stake = |s: &Value| Stake {
        outpoint: OutPoint {
            txid: hash(&s["txid"]),
            vout: s["vout"].as_u64().unwrap() as u32,
        },
        amount: Amount::from_units(s["amount"].as_u64().unwrap()),
        lock: LockHash(bytes(&s["lock"]).try_into().unwrap()),
        vote_key: bytes(&s["vote_key"]).try_into().unwrap(),
        reward_lock: LockHash(bytes(&s["reward_lock"]).try_into().unwrap()),
        height: s["height"].as_u64().unwrap(),
        voter_key: bytes(&s["voter_key"]).try_into().unwrap(),
        commission: s["commission"].as_u64().unwrap() as u16,
        node_reward_lock: LockHash(bytes(&s["node_reward_lock"]).try_into().unwrap()),
        ffg_key: bytes(&s["ffg_key"]).try_into().unwrap(),
        deposit_sig: bytes(&s["deposit_sig"]).try_into().unwrap(),
    };
    for case in v["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let drawn: Vec<Stake> = case["drawn"]
            .as_array()
            .unwrap()
            .iter()
            .map(stake)
            .collect();
        let rest: Vec<Stake> = case["rest"].as_array().unwrap().iter().map(stake).collect();
        let e = &case["expected"];
        let extras = RootExtras {
            minted: case["minted"].as_u64().unwrap(),
            registry: hash(&case["registry"]),
            registry_count: case["registry_count"].as_u64().unwrap() as u32,
            ffg: hash(&case["ffg"]),
        };
        let root =
            StakeRoot::compute(&drawn, &rest, case["active"].as_bool().unwrap(), extras).unwrap();
        assert_eq!(root.top, hash(&e["top"]), "{name}");
        assert_eq!(root.total, e["total"].as_u64().unwrap(), "{name}");
        assert_eq!(
            u64::from(root.count),
            e["count"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(root.rest, hash(&e["rest"]), "{name}");
        assert_eq!(
            u64::from(root.rest_count),
            e["rest_count"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(root.hash(), hash(&e["root"]), "{name}");
        // The drawn set in outpoint order, as the tree holds it.
        let mut sorted = drawn.clone();
        sorted.sort_unstable_by_key(|s| s.outpoint);
        let order: Vec<(Hash256, u64)> = e["drawn_order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (hash(&p[0]), p[1].as_u64().unwrap()))
            .collect();
        assert_eq!(
            sorted
                .iter()
                .map(|s| (s.outpoint.txid, u64::from(s.outpoint.vout)))
                .collect::<Vec<_>>(),
            order,
            "{name}"
        );
        let leaves: Vec<(Hash256, u64)> = sorted
            .iter()
            .map(|s| (leaf_hash(s), s.amount.units()))
            .collect();
        for b in e["branches"].as_array().unwrap() {
            let i = b["index"].as_u64().unwrap() as usize;
            let steps: Vec<BranchStep> = b["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| BranchStep {
                    hash: hash(&s["hash"]),
                    sum: s["sum"].as_u64().unwrap(),
                })
                .collect();
            assert_eq!(branch(&leaves, i).unwrap(), steps, "{name} {i}");
            assert_eq!(
                verify_branch(&root, &sorted[i], i, &steps),
                b["offset"].as_u64(),
                "{name} {i}"
            );
        }
    }
}

/// Delegation §5, from a separate implementation (`tests/vectors/
/// registry.py`): every node field in its pinned layout, the delegation map
/// with each kind of pending change, tombstones and the epoch's figures,
/// each committed exactly.
#[test]
fn registry_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::delegation::{
        registry_root, DelegMeta, MapEntry, MemoryDeleg, NodeState, Pending, PendingCommission,
        PendingFields,
    };
    use keystead_consensus::tx::{LockHash, OutPoint};
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/registry.json")).unwrap();
    let hex33 = |s: &Value| -> [u8; 33] {
        hex::decode(s.as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    };
    let lock = |s: &Value| {
        LockHash(
            hex::decode(s.as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    let num = |s: &Value| s.as_u64().unwrap();
    let flag = |s: &Value| num(s) == 1;
    for case in v["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut state = MemoryDeleg {
            meta: DelegMeta {
                min_self_stake: Amount::from_units(num(&case["min_self_stake"])),
                active_count: num(&case["active_count"]) as u32,
            },
            ..MemoryDeleg::default()
        };
        for n in case["nodes"].as_array().unwrap() {
            let node = NodeState {
                seq: num(&n["seq"]) as u32,
                reward_lock: lock(&n["reward_lock"]),
                commission: num(&n["commission"]) as u16,
                services: num(&n["services"]) as u32,
                address: hex::decode(n["address"].as_str().unwrap()).unwrap(),
                pending_fields: n["pending_fields"].as_object().map(|f| PendingFields {
                    reward_lock: lock(&f["reward_lock"]),
                    services: num(&f["services"]) as u32,
                    address: hex::decode(f["address"].as_str().unwrap()).unwrap(),
                }),
                pending_commission: n["pending_commission"].as_object().map(|c| {
                    PendingCommission {
                        commission: num(&c["commission"]) as u16,
                        from: num(&c["from"]),
                    }
                }),
                new: flag(&n["new"]),
                retiring: flag(&n["retiring"]),
                active: flag(&n["active"]),
                met_min: Amount::from_units(num(&n["met_min"])),
                grace_until: n["grace_until"].as_u64(),
                inactive_epochs: num(&n["inactive_epochs"]) as u8,
                seats: num(&n["seats"]) as u32,
                carried: num(&n["carried"]) as u32,
                degraded: flag(&n["degraded"]),
                degraded_epochs: num(&n["degraded_epochs"]) as u8,
            };
            state.nodes.insert(hex33(&n["node_key"]), node);
        }
        for e in case["entries"].as_array().unwrap() {
            let stake = OutPoint {
                txid: e["stake"]["txid"]
                    .as_str()
                    .unwrap()
                    .parse::<Hash256>()
                    .unwrap(),
                vout: num(&e["stake"]["vout"]) as u32,
            };
            let pending = match e["pending"].as_str() {
                None => None,
                Some("revoke") => Some(Pending::Revoke),
                Some(_) => Some(Pending::To(hex33(&e["pending"]))),
            };
            let entry = MapEntry {
                seq: num(&e["seq"]) as u32,
                current: e["current"].as_str().map(|_| hex33(&e["current"])),
                pending,
            };
            state.entries.insert(stake, entry);
        }
        for t in case["tombs"].as_array().unwrap() {
            state
                .tombs
                .insert(hex33(&t["node_key"]), num(&t["seq"]) as u32);
        }
        let (root, count) = registry_root(&state);
        assert_eq!(
            root.to_string(),
            case["registry"].as_str().unwrap(),
            "{name}"
        );
        assert_eq!(u64::from(count), num(&case["count"]), "{name}");
    }
}

const FFG_BLOCK: &str = include_str!("../../../tests/vectors/ffg_block.json");

/// `finality.md` §3 and §8: attestations' and evidence's encodings, their
/// leaves, and their place in the merkle tree (after the stake-change and
/// extension leaves, before the votes leaf), against a separate
/// implementation.
#[test]
fn ffg_block_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::block::{stake_change_leaf, votes_leaf, StakeChanges};
    use keystead_consensus::ffg::{
        attestations_leaf, evidence_leaf, Attestation, Evidence, IndexedVote, Pop, VoteData,
    };
    use keystead_consensus::merkle_root;

    let v: Value = serde_json::from_str(FFG_BLOCK).unwrap();
    let hex_of = |name: &str| hex::decode(v[name].as_str().unwrap()).unwrap();
    let hash = |name: &str| Hash256(hex_of(name).try_into().unwrap());
    let data = |slot_height, target_hash| VoteData {
        slot_height,
        source_epoch: 2,
        source_hash: Hash256([0x21; 32]),
        target_epoch: 3,
        target_hash: Hash256([target_hash; 32]),
    };
    let attestation = Attestation {
        committee: 7,
        data: data(62, 0x31),
        bits: vec![0b101],
        sig: [0x41; 96],
    };
    let evidence = Evidence {
        first: IndexedVote {
            keys: vec![[0x51; 48], [0x52; 48]],
            data: data(62, 0x31),
            sig: [0x61; 96],
        },
        second: IndexedVote {
            keys: vec![[0x52; 48]],
            data: data(63, 0x32),
            sig: [0x62; 96],
        },
        pops: vec![Pop {
            key: [0x51; 48],
            pop: [0x71; 96],
        }],
    };
    assert_eq!(attestation.to_bytes(), hex_of("attestation"));
    assert_eq!(evidence.to_bytes(), hex_of("evidence"));
    assert_eq!(
        Attestation::from_bytes(&hex_of("attestation")),
        Ok(attestation.clone())
    );
    assert_eq!(
        Evidence::from_bytes(&hex_of("evidence")),
        Ok(evidence.clone())
    );
    let att_leaf = attestations_leaf(std::slice::from_ref(&attestation));
    let ev_leaf = evidence_leaf(std::slice::from_ref(&evidence));
    assert_eq!(att_leaf, hash("attestations_leaf"));
    assert_eq!(ev_leaf, hash("evidence_leaf"));
    let changes = stake_change_leaf(&StakeChanges::default());
    let wtxid = hash("wtxid");
    assert_eq!(
        merkle_root(&[wtxid, changes, att_leaf, ev_leaf, votes_leaf(&[])]),
        hash("merkle_root_with_both")
    );
    let empty_att = attestations_leaf(&[]);
    assert_eq!(
        merkle_root(&[wtxid, changes, empty_att, ev_leaf, votes_leaf(&[])]),
        hash("merkle_root_with_evidence_only")
    );
    let ext_leaf = keystead_consensus::block::extensions_leaf(&[]);
    assert_eq!(
        merkle_root(&[wtxid, changes, ext_leaf, att_leaf, ev_leaf, votes_leaf(&[])]),
        hash("merkle_root_with_extension_and_both")
    );
    // The signed messages (§1, §2).
    let deposit = keystead_consensus::tx::deposit_data(
        &[0x51; 48],
        &keystead_consensus::tx::LockHash([0x91; 32]),
        &keystead_consensus::tx::LockHash([0x92; 32]),
        keystead_common::Amount::from_units(10 * keystead_common::COIN),
    );
    assert_eq!(deposit, hex_of("deposit_data"));
    let genesis = Hash256([0x81; 32]);
    let root = |kind, data: &[u8]| {
        keystead_consensus::bls::signing_root(kind, *b"KSTR", &genesis, 1, data)
    };
    assert_eq!(root("deposit", &deposit), hash("deposit_root"));
    assert_eq!(root("vote", &data(62, 0x31).to_bytes()), hash("vote_root"));

    // A block puts them in that order, even when empty, and its tail proof
    // carries them.
    let mut block = Network::Regtest.params().genesis_block();
    let wtxid = block.txs[0].wtxid();
    block.evidence = vec![evidence];
    assert_eq!(
        block.compute_merkle_root(),
        merkle_root(&[wtxid, changes, empty_att, ev_leaf, votes_leaf(&[])])
    );
    block.attestations = vec![attestation];
    assert_eq!(
        block.compute_merkle_root(),
        merkle_root(&[wtxid, changes, att_leaf, ev_leaf, votes_leaf(&[])])
    );
    block.header.merkle_root = block.compute_merkle_root();
    let tail = block.tail_proof();
    assert_eq!(
        (tail.attestations_leaf, tail.evidence_leaf),
        (att_leaf, ev_leaf)
    );
    assert!(keystead_consensus::block::tail_matches_header(
        &block.header,
        &[],
        &tail
    ));
    let mut wrong = tail.clone();
    wrong.attestations_leaf = empty_att;
    assert!(!keystead_consensus::block::tail_matches_header(
        &block.header,
        &[],
        &wrong
    ));
    // The f2 review's attack: pass the attestations leaf off as the
    // extension leaf, the evidence leaf as the attestations leaf, and claim
    // no evidence. With both finality leaves always present, it fails.
    let mut relabelled = tail.clone();
    relabelled.extensions_leaf = Some(att_leaf);
    relabelled.attestations_leaf = ev_leaf;
    relabelled.evidence_leaf = evidence_leaf(&[]);
    assert!(!keystead_consensus::block::tail_matches_header(
        &block.header,
        &[],
        &relabelled
    ));
    assert_eq!(
        keystead_consensus::block::TailProof::from_bytes(&tail.to_bytes()),
        Ok(tail)
    );
}

const FFG_STATE: &str = include_str!("../../../tests/vectors/ffg_state.json");

/// `finality.md` §3's shuffle (phase0's `compute_shuffled_index`) and the
/// seed, and §14's state commitment, against a separate implementation.
#[test]
fn ffg_state_vectors() {
    use keystead_common::Hash256;
    use keystead_consensus::ffg_state::{
        flag, shuffled_index, stake_state, Ancestors, Checkpoint, FfgState, StakeEntry,
        UnbondingEntry, Validator, UNSET,
    };
    use keystead_consensus::tx::OutPoint;

    let v: Value = serde_json::from_str(FFG_STATE).unwrap();
    let hash = |name: &str| {
        Hash256(
            hex::decode(v[name].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    // The seed of epoch 5 on regtest (L = 5) is the block at height 20's
    // draw seed (ADR 0114); the vector gives it as 0x77 bytes.
    struct At20;
    impl Ancestors for At20 {
        fn hash_at(&self, height: u64) -> Option<Hash256> {
            (height == 20).then_some(Hash256([0x11; 32]))
        }
        fn seed_at(&self, height: u64) -> Option<DrawSeed> {
            (height == 20).then_some(DrawSeed::from_stored(Hash256([0x77; 32])))
        }
    }
    let params = Network::Regtest.params();
    let seed = FfgState::seed(params, 5, &At20).unwrap();
    assert_eq!(seed, hash("seed"));
    for case in v["shuffles"].as_array().unwrap() {
        let count = field(case, "count");
        let order: Vec<u64> = case["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap())
            .collect();
        let ours: Vec<u64> = (0..count)
            .map(|i| shuffled_index(i, count, &seed))
            .collect();
        assert_eq!(ours, order, "count {count}");
    }

    assert_eq!(FfgState::genesis().commitment(), hash("empty_state"));

    let h = |n: u8| Hash256([n; 32]);
    let op = |n: u8, vout: u32| OutPoint { txid: h(n), vout };
    let checkpoint = |epoch, n, frontier| Checkpoint {
        epoch,
        hash: h(n),
        frontier,
    };
    let mut state = FfgState::genesis();
    state.on = true;
    state.hysteresis = 1;
    state.first_on = Some(2);
    state.previous_justified = checkpoint(3, 0x31, 15);
    state.current_justified = checkpoint(4, 0x41, 20);
    state.justification_bits = 0b0011;
    state.finalized = checkpoint(3, 0x31, 0);
    state.burned = 7;
    state.activation_credit = 100;
    state.exit_credit = 200;
    state.return_credit = 300;
    state.dormancy_credit = 400;
    state.frontier = 20;
    state.previous_epoch_frontier = 15;
    state.current_epoch_frontier = 20;
    state.validators = vec![
        Validator {
            key: [1; 48],
            score: 0,
            flags: flag::CURRENT | flag::DORMANT | flag::DORMANT_PREVIOUS,
            dormant_count: 0,
            wait: 0,
        },
        Validator {
            key: [2; 48],
            score: 12,
            flags: flag::PREVIOUS | flag::BEFORE_PREVIOUS | flag::DUE_DORMANT,
            dormant_count: 3,
            wait: 2,
        },
    ]
    .into();
    let coin = keystead_common::COIN;
    state.stakes.insert(
        op(0xa1, 0),
        StakeEntry {
            key: [1; 48],
            amount: 10 * coin,
            state: stake_state::ACTIVE,
            created: 7,
            spent_at: u32::MAX,
            spend_txid: Hash256::ZERO,
            activation_epoch: 9,
            exit_epoch: UNSET,
            withdrawable_epoch: UNSET,
        },
    );
    state.stakes.insert(
        op(0xa2, 1),
        StakeEntry {
            key: [2; 48],
            amount: 25 * coin,
            state: stake_state::EXITING,
            created: 8,
            spent_at: 60,
            spend_txid: h(0xc1),
            activation_epoch: 9,
            exit_epoch: 14,
            withdrawable_epoch: 18,
        },
    );
    for (vout, st) in [(256, stake_state::WAITING), (1, stake_state::QUEUED)] {
        state.stakes.insert(
            op(0xa3, vout),
            StakeEntry {
                key: [1; 48],
                amount: 10 * coin,
                state: st,
                created: 9,
                spent_at: u32::MAX,
                spend_txid: Hash256::ZERO,
                activation_epoch: UNSET,
                exit_epoch: UNSET,
                withdrawable_epoch: UNSET,
            },
        );
    }
    state.unbonding.insert(
        op(0xc1, 0),
        UnbondingEntry {
            key: [2; 48],
            spend_txid: h(0xc1),
            amount: 25 * coin,
            withdrawable_epoch: 18,
        },
    );
    state.proven.insert([1; 48], 1);
    state.proven.insert([2; 48], 2);
    state.banned.insert([9; 48]);
    assert_eq!(state.commitment(), hash("state"));
}

/// Delegation records, transaction extension types 2 and 3, from a separate
/// implementation of delegation.md §2 and §2.1
/// (`tests/vectors/delegation_records.py`): each record decodes to the
/// fields listed and re-encodes to the same bytes, its signed message is
/// the one listed and its signature verifies under the right key, a
/// transaction carrying both has the listed txid, wtxid and stake-change
/// leaf, and every malformed record is refused.
#[test]
fn delegation_record_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::block::{stake_change_leaf, StakeChanges};
    use keystead_consensus::delegation::{
        tx_records, DelegationRecord, NodeAction, NodeRecord, Record, RecordError,
        DELEGATION_RECORD, NODE_RECORD,
    };
    use keystead_consensus::validate::check_tx;
    use keystead_consensus::{
        IndexedSig, LockHash, OutPoint, SpendCondition, Tx, TxExtension, TxIn, TxOut, Witness,
        TX_VERSION_EXTENSIONS,
    };
    use secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};

    fn arr<const N: usize>(x: &Value) -> [u8; N] {
        hex::decode(x.as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    }
    let v: Value = serde_json::from_str(include_str!(
        "../../../tests/vectors/delegation_records.json"
    ))
    .unwrap();
    let bytes = |x: &Value| hex::decode(x.as_str().unwrap()).unwrap();
    let outpoint = |x: &Value| OutPoint {
        txid: Hash256(arr(&x["txid"])),
        vout: u32::try_from(x["vout"].as_u64().unwrap()).unwrap(),
    };
    let num = |x: &Value| u32::try_from(x.as_u64().unwrap()).unwrap();
    // The signature is low-S compact ECDSA by `key` over `msg`.
    let verifies = |key: &[u8; 33], msg: &Hash256, sig: &[u8; 64]| {
        let key = PublicKey::from_slice(key).unwrap();
        let sig = Signature::from_compact(sig).unwrap();
        SECP256K1
            .verify_ecdsa(&Message::from_digest(msg.0), &sig, &key)
            .is_ok()
    };
    // A version 3 transaction carrying `extensions`; a coinbase has no
    // inputs. Its witness is well formed; signatures aren't checked here.
    let carrier = |extensions: Vec<TxExtension>, coinbase: bool| {
        let key: [u8; 33] = arr(&v["node_records"][0]["record"]["node_key"]);
        Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: if coinbase {
                Vec::new()
            } else {
                vec![TxIn {
                    prevout: outpoint(&v["node_records"][0]["anchor"]),
                    witness: Witness::direct(
                        SpendCondition::single(key),
                        vec![IndexedSig {
                            key_index: 0,
                            sig: [1; 64],
                        }],
                    ),
                }]
            },
            outputs: vec![TxOut::pay(Amount::from_units(1), LockHash([7; 32]))],
            lock_time: 0,
            extensions,
        }
    };

    // Type 2.
    let mut node_seen = 0;
    for case in v["node_records"].as_array().unwrap() {
        let data = bytes(&case["data"]);
        let r = &case["record"];
        let record = NodeRecord::from_bytes(&data).unwrap();
        assert_eq!(record.to_bytes(), data, "{case}");
        assert_eq!(data.len() as u64, case["len"].as_u64().unwrap());
        let action = match r["action"].as_str().unwrap() {
            "register" => NodeAction::Register,
            "update" => NodeAction::Update,
            "retire" => NodeAction::Retire,
            other => panic!("unknown action {other}"),
        };
        let expected = NodeRecord {
            action,
            node_key: arr(&r["node_key"]),
            seq: num(&r["seq"]),
            expires: num(&r["expires"]),
            reward_lock: LockHash(arr(&r["reward_lock"])),
            commission: u16::try_from(r["commission"].as_u64().unwrap()).unwrap(),
            services: num(&r["services"]),
            address: bytes(&r["address"]),
            sig: arr(&r["sig"]),
        };
        assert_eq!(record, expected, "{case}");
        let msg = record.digest(arr(&case["magic"]), &outpoint(&case["anchor"]));
        assert_eq!(msg, Hash256(arr(&case["msg"])), "{case}");
        assert!(verifies(&record.node_key, &msg, &record.sig), "{case}");
        let tx = carrier(
            vec![TxExtension {
                kind: NODE_RECORD,
                data,
            }],
            false,
        );
        assert_eq!(tx_records(&tx), Ok(vec![Record::Node(record)]), "{case}");
        assert_eq!(check_tx(&tx), Ok(()), "{case}");
        node_seen += 1;
    }
    assert_eq!(node_seen, 4);

    // Type 3.
    let mut deleg_seen = 0;
    for case in v["delegation_records"].as_array().unwrap() {
        let data = bytes(&case["data"]);
        let record = DelegationRecord::from_bytes(&data).unwrap();
        assert_eq!(record.to_bytes(), data, "{case}");
        let entries = case["entries"].as_array().unwrap();
        assert_eq!(record.entries.len(), entries.len(), "{case}");
        let (magic, anchor) = (arr(&case["magic"]), outpoint(&case["anchor"]));
        for (got, e) in record.entries.iter().zip(entries) {
            assert_eq!(got.stake, outpoint(&e["stake"]), "{e}");
            assert_eq!(got.target, arr::<33>(&e["target"]), "{e}");
            assert_eq!(got.seq, num(&e["seq"]), "{e}");
            assert_eq!(got.expires, num(&e["expires"]), "{e}");
            assert_eq!(got.sig, arr::<64>(&e["sig"]), "{e}");
            assert_eq!(got.is_revocation(), got.target == [0; 33], "{e}");
            let msg = got.digest(magic, &anchor);
            assert_eq!(msg, Hash256(arr(&e["msg"])), "{e}");
            assert!(verifies(&arr(&e["vote_key"]), &msg, &got.sig), "{e}");
        }
        let tx = carrier(
            vec![TxExtension {
                kind: DELEGATION_RECORD,
                data,
            }],
            false,
        );
        assert_eq!(
            tx_records(&tx),
            Ok(vec![Record::Delegation(record)]),
            "{case}"
        );
        assert_eq!(check_tx(&tx), Ok(()), "{case}");
        deleg_seen += 1;
    }
    assert_eq!(deleg_seen, 3);

    // A transaction carrying both.
    let t = &v["transaction"];
    let full = bytes(&t["full"]);
    let tx = Tx::from_bytes(&full).unwrap();
    assert_eq!(tx.to_bytes(), full);
    assert_eq!(
        tx.txid(),
        Hash256::tagged("KSTD/txid/v1", &bytes(&t["stripped"]))
    );
    assert_eq!(tx.txid(), Hash256(arr(&t["txid"])));
    assert_eq!(tx.wtxid(), Hash256(arr(&t["wtxid"])));
    assert_eq!(tx.lock_time, num(&t["lock_time"]));
    assert_eq!(check_tx(&tx), Ok(()));
    let node = NodeRecord::from_bytes(&bytes(&t["node_record"])).unwrap();
    let deleg = DelegationRecord::from_bytes(&bytes(&t["delegation_record"])).unwrap();
    assert_eq!(
        tx.extensions.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![NODE_RECORD, DELEGATION_RECORD]
    );
    // Both signatures commit to the transaction's first input.
    let anchor = tx.inputs[0].prevout;
    assert_eq!(anchor, outpoint(&t["inputs"][0]));
    assert_eq!(node.digest(*b"KSTR", &anchor), Hash256(arr(&t["node_msg"])));
    for (got, e) in deleg
        .entries
        .iter()
        .zip(t["delegation_entries"].as_array().unwrap())
    {
        assert_eq!(got.digest(*b"KSTR", &anchor), Hash256(arr(&e["msg"])));
    }
    assert_eq!(
        tx_records(&tx),
        Ok(vec![Record::Node(node), Record::Delegation(deleg)])
    );
    let changes = StakeChanges {
        records: vec![tx.txid()],
        ..StakeChanges::default()
    };
    assert_eq!(
        stake_change_leaf(&changes),
        Hash256(arr(&t["stake_change_leaf"]))
    );

    // Refused.
    let mut refused = 0;
    for case in v["refused"].as_array().unwrap() {
        let error = match case["error"].as_str().unwrap() {
            "Malformed" => RecordError::Malformed,
            "InCoinbase" => RecordError::InCoinbase,
            other => panic!("unknown error {other}"),
        };
        let tx = carrier(
            vec![TxExtension {
                kind: num(&case["type"]),
                data: bytes(&case["data"]),
            }],
            case["coinbase"].as_bool().unwrap(),
        );
        assert_eq!(tx_records(&tx), Err(error), "{case}");
        assert!(check_tx(&tx).is_err(), "{case}");
        refused += 1;
    }
    assert_eq!(refused, 26);
}

/// Hash-locked coins (spec §3.7, ADR 0088): the program, lock, witnesses
/// and signature messages match a separate Python implementation
/// (`hashlock.py`).
#[test]
fn hashlock_vectors() {
    use keystead_common::{Decode, Encode, Hash256};
    use keystead_consensus::hashlock::{self, HashLock, Spend, CLAIM, REFUND};
    use keystead_consensus::{
        IndexedSig, LockHash, OutPoint, OutputKind, SpendCondition, SpendPath, Tx, TxIn, TxOut,
        Witness, TX_VERSION_EXTENSIONS,
    };
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/hashlock.json")).unwrap();
    let hex = |field: &Value| hex::decode(field.as_str().unwrap()).unwrap();
    let arr = |field: &Value| -> [u8; 32] { hex(field).try_into().unwrap() };
    let sig = |field: &Value| -> [u8; 64] { hex(field).try_into().unwrap() };
    let secret = arr(&v["secret"]);
    assert_eq!(Hash256::sha256(&secret).0, arr(&v["hash"]));
    // Placeholder keys: decoded, not checked as curve points.
    let lock = HashLock {
        hash: arr(&v["hash"]),
        claim: SpendCondition::from_bytes(&hex(&v["claim_condition"])).unwrap(),
        refund_after: field(&v, "refund_after") as u32,
        refund: SpendCondition::from_bytes(&hex(&v["refund_condition"])).unwrap(),
    };
    assert_eq!(lock.program(), hex(&v["program"]));
    assert_eq!(lock.lock_hash().0, arr(&v["lock"]));
    // Witnesses as a version 3 transaction carries them: what follows the
    // stripped part, past a direct witness's place.
    let tx = |witness: Witness| Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: OutPoint {
                txid: Hash256::ZERO,
                vout: 0,
            },
            witness,
        }],
        outputs: Vec::new(),
        lock_time: 0,
        extensions: Vec::new(),
    };
    let empty = Witness::direct(
        SpendCondition {
            threshold: 0,
            pubkeys: Vec::new(),
        },
        Vec::new(),
    );
    // A direct witness with no keys or signatures: version, threshold and
    // two empty list lengths.
    let prefix = tx(empty).to_bytes().len() - (1 + 1 + 4 + 4);
    let claim = lock.claim_witness(
        secret,
        &[IndexedSig {
            key_index: 0,
            sig: sig(&v["claim_sig"]),
        }],
    );
    let refund_sigs: Vec<IndexedSig> = v["refund_sigs"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, s)| IndexedSig {
            key_index: i as u8,
            sig: sig(s),
        })
        .collect();
    let refund = lock.refund_witness(&refund_sigs);
    for (witness, expected) in [(claim, "claim_witness"), (refund, "refund_witness")] {
        let full = tx(witness.clone()).to_bytes();
        assert_eq!(full[prefix..].to_vec(), hex(&v[expected]), "{expected}");
        assert_eq!(Tx::from_bytes(&full), Ok(tx(witness.clone())));
        assert_eq!(witness.lock_hash(), LockHash(arr(&v["lock"])));
        // The data reads back as the spend it was made from.
        let SpendPath::Reserved { data, .. } = &witness.path else {
            unreachable!()
        };
        let spend = Spend::from_data(data).unwrap();
        match expected {
            "claim_witness" => {
                assert!(matches!(spend, Spend::Claim { secret: s, .. } if s == secret))
            }
            _ => assert_eq!(
                spend,
                Spend::Refund {
                    sigs: refund_sigs.clone()
                }
            ),
        }
    }
    let spent = TxOut {
        amount: keystead_common::Amount::from_units(field(&v, "amount")),
        lock: LockHash(arr(&v["lock"])),
        kind: OutputKind::Pay,
    };
    let txid = Hash256(arr(&v["txid"]));
    let index = field(&v, "index") as u32;
    assert_eq!(
        hashlock::sighash(*b"KSTR", &txid, index, &spent, CLAIM).0,
        arr(&v["claim_sighash"])
    );
    assert_eq!(
        hashlock::sighash(*b"KSTR", &txid, index, &spent, REFUND).0,
        arr(&v["refund_sighash"])
    );
}
