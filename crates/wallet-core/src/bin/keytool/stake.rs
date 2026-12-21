//! `kstd-keytool stake`: stakes without the wallet app, for test networks
//! (headless testing of staking, voting and finality). Offline like the
//! rest of the keytool: it reads the coins `kstd-cli listunspent` printed
//! for the key's address, builds and signs one transaction making `count`
//! stakes, and prints it in hex for `kstd-cli sendrawtransaction`.
//!
//! Each stake is built as the wallet's `prepare_stake` builds one: owned
//! by the paying key's address (so the same key unstakes it), rewards paid
//! there too, the finality key's deposit signature binding the key to the
//! stake (`finality.md` §2). Two things differ from the wallet:
//! - the vote key is the one given (a helper node's key, `kstd-node
//!   --service-node`, so the node signs the stake's block votes);
//! - the finality key comes from a seed file of its own (EIP-2333, as the
//!   wallet derives its key from the recovery seed), made on first use.
//!   Keep it: signing finality for these stakes later needs it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::tx::{deposit_data, TX_VERSION};
use keystead_consensus::{Network, OutPoint, OutputKind, SpendCondition, Tx, TxIn, TxOut, Witness};
use keystead_wallet_core::finality::FinalityKey;
use keystead_wallet_core::{address_for, sign_input, SecretKey};
use serde_json::Value;
use zeroize::Zeroizing;

use super::{parse_network, write_secret_hex};

/// Stakes one transaction makes at most.
pub const MAX_STAKES: u32 = 50;
/// A key or seed file larger than this isn't one.
const MAX_KEY_FILE: u64 = 256;
/// The coins file `kstd-cli listunspent` writes, at most.
pub(super) const MAX_COINS_FILE: u64 = 16 * 1024 * 1024;
/// Base units a byte, above the node's relay floor of 1.
const DEFAULT_FEE_RATE: u64 = 2;
/// The most fee one transaction pays, 1 KSTD: a stake transaction is a few
/// kilobytes, so more is a slip of --fee-rate (review L2).
pub(super) const MAX_FEE: u64 = 100_000_000;

pub struct StakeArgs<'a> {
    pub network: &'a str,
    pub key: &'a Path,
    pub coins: &'a Path,
    pub voter: &'a str,
    pub finality_seeds: &'a [PathBuf],
    pub new_finality_seed: bool,
    pub count: u32,
    pub amount: &'a str,
    pub fee_rate: Option<u64>,
}

/// A file read whole, refusing one past `limit` bytes.
pub(super) fn read_capped(path: &Path, limit: u64) -> Result<Zeroizing<String>> {
    use std::io::Read;
    let mut text = Zeroizing::new(String::new());
    fs::File::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .take(limit + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    if text.len() as u64 > limit {
        bail!("{} is too large", path.display());
    }
    Ok(text)
}

pub(super) fn read_key(path: &Path) -> Result<SecretKey> {
    let text = read_capped(path, MAX_KEY_FILE)?;
    SecretKey::from_hex(text.trim()).map_err(|_| {
        anyhow::anyhow!(
            "{} doesn't hold a key (64 hex digits, as `kstd-keytool new-key` writes)",
            path.display()
        )
    })
}

/// The finality key from the seed in `path`. With `new`, the seed is made
/// first (32 random bytes, in a new owner-only file; an existing file is
/// never replaced). Without it a missing file is an error, so a mistyped
/// path can't quietly give the stakes a key nobody keeps (review L1).
fn finality_key(path: &Path, network: Network, new: bool) -> Result<FinalityKey> {
    if !new && !path.exists() {
        bail!(
            "{} doesn't exist: give the seed file these stakes' finality key comes from, or add \
             --new-finality-seed to make one there",
            path.display()
        );
    }
    if new {
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(seed.as_mut())
            .map_err(|_| anyhow::anyhow!("the system's random number generator failed"))?;
        write_secret_hex(path, &Zeroizing::new(hex::encode(seed.as_slice())))?;
        eprintln!(
            "new finality seed written to {}: keep it with the key file",
            path.display()
        );
    }
    // The same reading and derivation as `kstd-node --finality-seed`, so
    // the node signs with the key these stakes name.
    Ok(keystead_wallet_core::ffg_signer::read_seed(path, network)?)
}

/// `new-finality-seed`: a seed file made now, and its key printed.
pub fn new_finality_seed(network: &str, out: &Path) -> Result<()> {
    let network = parse_network(network)?;
    if network == Network::Mainnet {
        bail!("finality seed files are for test networks: on mainnet, the wallet holds the key");
    }
    let key = finality_key(out, network, true)?;
    println!("finality key: {}", hex::encode(key.public_key()));
    println!("seed written to {}", out.display());
    Ok(())
}

/// A coin from `listunspent`'s answer: spendable ordinary coins only.
pub(super) struct Coin {
    pub(super) outpoint: OutPoint,
    pub(super) amount: Amount,
}

pub(super) fn coins(text: &str) -> Result<Vec<Coin>> {
    let list: Value = serde_json::from_str(text).context("the coins file isn't JSON")?;
    let list = list
        .as_array()
        .context("the coins file isn't a list (save `kstd-cli listunspent <address>`)")?;
    let mut out = Vec::new();
    for c in list {
        // Stakes, unlocking stakes and immature rewards can't pay.
        if c["kind"] != "pay" || c["spendable"] != true {
            continue;
        }
        let txid: Hash256 = c["txid"]
            .as_str()
            .and_then(|t| t.parse().ok())
            .context("a coin without a txid")?;
        let vout = c["vout"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .context("a coin without a vout")?;
        let units = c["amount_units"]
            .as_u64()
            .context("a coin without amount_units")?;
        out.push(Coin {
            outpoint: OutPoint { txid, vout },
            amount: Amount::from_units(units),
        });
    }
    Ok(out)
}

/// What one `stake` run makes: everything already read and checked.
struct Plan<'a> {
    network: Network,
    key: &'a SecretKey,
    coins: Vec<Coin>,
    voter: [u8; 33],
    /// One key for every stake, or one per stake.
    finality: Vec<&'a FinalityKey>,
    count: u32,
    amount: Amount,
    rate: u64,
}

/// The signed transaction making the plan's stakes, and its fee: the
/// largest coins first until they cover the stakes and the fee, the rest
/// back to the key's address.
fn build(plan: Plan) -> Result<(Tx, u64)> {
    let params = plan.network.params();
    if plan.network == Network::Mainnet {
        bail!("`stake` is for test networks: on mainnet, stake from the wallet");
    }
    if plan.count == 0 || plan.count > MAX_STAKES {
        bail!("--count must be 1 to {MAX_STAKES}");
    }
    if plan.amount < params.min_stake {
        bail!(
            "each stake needs at least {} KSTD on {}",
            params.min_stake.to_kstd_string(),
            plan.network.name()
        );
    }
    if plan.finality.len() != 1 && plan.finality.len() != plan.count as usize {
        bail!(
            "give one --finality-seed for every stake, or one for all ({} given for {} stakes)",
            plan.finality.len(),
            plan.count
        );
    }
    let condition = SpendCondition::single(plan.key.public_key());
    let lock = condition.lock_hash();
    // Each stake's output: its finality key (one per stake, or the same
    // for all; each key is one validator) and that key's deposit signature
    // binding it to the stake.
    let stake_outs: Vec<TxOut> = (0..plan.count as usize)
        .map(|i| {
            let finality = plan.finality[i % plan.finality.len()];
            let ffg_key = finality.public_key();
            let deposit_sig = finality.sign(&params.ffg_root(
                "deposit",
                &deposit_data(&ffg_key, &lock, &lock, plan.amount),
            ));
            TxOut {
                amount: plan.amount,
                lock,
                kind: OutputKind::Stake {
                    vote_key: plan.voter,
                    reward_lock: lock,
                    ffg_key,
                    deposit_sig,
                },
            }
        })
        .collect();
    let staked = plan
        .amount
        .units()
        .checked_mul(u64::from(plan.count))
        .context("the stakes add up past the supply")?;

    let mut available: Vec<&Coin> = plan.coins.iter().collect();
    available.sort_by_key(|c| std::cmp::Reverse(c.amount));
    let draft = |spent: &[&Coin], fee: u64| -> Result<Option<Tx>> {
        let total = spent
            .iter()
            .try_fold(0u64, |sum, c| sum.checked_add(c.amount.units()))
            .context("the coins add up past the supply")?;
        let Some(change) = total
            .checked_sub(staked)
            .and_then(|rest| rest.checked_sub(fee))
        else {
            return Ok(None);
        };
        let mut outputs = stake_outs.clone();
        if change > 0 {
            outputs.push(TxOut::pay(Amount::from_units(change), lock));
        }
        let mut tx = Tx {
            version: TX_VERSION,
            inputs: spent
                .iter()
                .map(|c| TxIn {
                    prevout: c.outpoint,
                    witness: Witness::direct(condition.clone(), Vec::new()),
                })
                .collect(),
            outputs,
            lock_time: 0,
            extensions: Vec::new(),
        };
        for (i, c) in spent.iter().enumerate() {
            sign_input(
                &mut tx,
                i,
                &TxOut::pay(c.amount, lock),
                &condition,
                &[plan.key],
                params,
            )
            .map_err(|e| anyhow::anyhow!("signing input {i}: {e}"))?;
        }
        Ok(Some(tx))
    };
    let mut spent: Vec<&Coin> = Vec::new();
    let mut fee = 0u64;
    loop {
        // A signature's size doesn't depend on what it signs, so the fee
        // worked out from one signed draft fits the next one built with it.
        if let Some(tx) = draft(&spent, fee)? {
            let needed = (tx.to_bytes().len() as u64)
                .checked_mul(plan.rate)
                .context("--fee-rate is too high")?;
            if needed <= fee {
                if fee > MAX_FEE {
                    bail!(
                        "the fee would be {} KSTD, above the {} KSTD this tool pays: lower --fee-rate",
                        Amount::from_units(fee).to_kstd_string(),
                        Amount::from_units(MAX_FEE).to_kstd_string()
                    );
                }
                return Ok((tx, fee));
            }
            fee = needed;
            continue;
        }
        match available.get(spent.len()) {
            Some(next) => spent.push(next),
            None => {
                let have: u64 = plan.coins.iter().map(|c| c.amount.units()).sum();
                bail!(
                    "the address's spendable coins ({} KSTD) don't cover {} stake(s) of {} KSTD and the fee",
                    Amount::from_units(have).to_kstd_string(),
                    plan.count,
                    plan.amount.to_kstd_string()
                );
            }
        }
    }
}

pub fn stake(args: StakeArgs) -> Result<()> {
    let network = parse_network(args.network)?;
    if network == Network::Mainnet {
        bail!("`stake` is for test networks: on mainnet, stake from the wallet");
    }
    let params = network.params();
    let amount = Amount::parse_kstd(args.amount)
        .with_context(|| format!("--amount {} isn't a KSTD amount", args.amount))?;
    let voter: [u8; 33] = hex::decode(args.voter.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .filter(|b: &[u8; 33]| b[0] == 2 || b[0] == 3)
        .context(
            "--voter must be a compressed public key, 66 hex digits (as `kstd-keytool new-key` prints)",
        )?;
    let key = read_key(args.key)?;
    let coins = coins(&read_capped(args.coins, MAX_COINS_FILE)?)?;
    if args.finality_seeds.is_empty() {
        bail!("give at least one --finality-seed");
    }
    let finality = args
        .finality_seeds
        .iter()
        .map(|seed| finality_key(seed, network, args.new_finality_seed))
        .collect::<Result<Vec<_>>>()?;
    let (tx, fee) = build(Plan {
        network,
        key: &key,
        coins,
        voter,
        finality: finality.iter().collect(),
        count: args.count,
        amount,
        rate: args.fee_rate.unwrap_or(DEFAULT_FEE_RATE).max(1),
    })?;
    let lock = SpendCondition::single(key.public_key()).lock_hash();
    eprintln!("network:   {}", network.name());
    eprintln!("from:      {}", address_for(&lock, params)?);
    eprintln!(
        "stakes:    {} × {} KSTD (owned by and rewarding that address)",
        args.count,
        amount.to_kstd_string()
    );
    eprintln!("voter:     {}", hex::encode(voter));
    for f in &finality {
        eprintln!("finality:  {}", hex::encode(f.public_key()));
    }
    eprintln!(
        "fee:       {} KSTD",
        Amount::from_units(fee).to_kstd_string()
    );
    eprintln!("txid:      {}", tx.txid());
    println!("{}", hex::encode(tx.to_bytes()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use keystead_consensus::bls;
    use keystead_consensus::validate::{check_tx, check_tx_inputs, MemoryUtxos, UtxoEntry};

    use super::*;

    const VOTER: [u8; 33] = [2; 33];

    fn coin(n: u8, kstd: u64) -> Coin {
        Coin {
            outpoint: OutPoint {
                txid: Hash256([n; 32]),
                vout: u32::from(n),
            },
            amount: Amount::from_units(kstd * 100_000_000),
        }
    }

    fn finality() -> FinalityKey {
        keystead_wallet_core::ffg_signer::key_from_seed(&[7; 32], Network::Regtest).unwrap()
    }

    fn plan<'a>(key: &'a SecretKey, f: &'a FinalityKey, coins: Vec<Coin>, count: u32) -> Plan<'a> {
        Plan {
            network: Network::Regtest,
            key,
            coins,
            voter: VOTER,
            finality: vec![f],
            count,
            amount: Amount::from_units(10 * 100_000_000),
            rate: 2,
        }
    }

    #[test]
    fn the_stakes_pass_consensus_with_change_and_a_fee_at_the_rate() {
        let key = SecretKey::generate().unwrap();
        let f = finality();
        let lock = SpendCondition::single(key.public_key()).lock_hash();
        let coins = vec![coin(1, 5), coin(2, 50), coin(3, 20)];
        let utxos = MemoryUtxos(
            coins
                .iter()
                .map(|c| {
                    (
                        c.outpoint,
                        UtxoEntry {
                            output: TxOut::pay(c.amount, lock),
                            height: 1,
                            coinbase: false,
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        );
        let (tx, fee) = build(plan(&key, &f, coins, 3)).unwrap();
        // The largest coin alone covers 30 KSTD and the fee.
        assert_eq!(tx.inputs.len(), 1);
        assert_eq!(tx.inputs[0].prevout, coin(2, 50).outpoint);
        assert_eq!(fee, tx.to_bytes().len() as u64 * 2);
        // Exactly what consensus and the mempool check.
        let params = Network::Regtest.params();
        check_tx(&tx).unwrap();
        assert_eq!(
            check_tx_inputs(&tx, &utxos, 200, params).unwrap().units(),
            fee
        );
        assert_eq!(tx.outputs.len(), 4);
        for out in &tx.outputs[..3] {
            assert_eq!(out.amount.units(), 10 * 100_000_000);
            assert_eq!(out.lock, lock);
            let OutputKind::Stake {
                vote_key,
                reward_lock,
                ffg_key,
                deposit_sig,
            } = out.kind
            else {
                panic!("not a stake: {:?}", out.kind);
            };
            assert_eq!(
                (vote_key, reward_lock, ffg_key),
                (VOTER, lock, f.public_key())
            );
            let root =
                params.ffg_root("deposit", &deposit_data(&ffg_key, &lock, &lock, out.amount));
            assert!(bls::verify(&ffg_key, &root, &deposit_sig));
        }
        assert_eq!(
            tx.outputs[3],
            TxOut::pay(Amount::from_units(20 * 100_000_000 - fee), lock)
        );
    }

    #[test]
    fn more_coins_are_spent_when_one_is_not_enough() {
        let key = SecretKey::generate().unwrap();
        let f = finality();
        let (tx, _) = build(plan(
            &key,
            &f,
            vec![coin(1, 12), coin(2, 11), coin(3, 10)],
            3,
        ))
        .unwrap();
        assert_eq!(tx.inputs.len(), 3);
        // 33 in, 30 staked: change less the fee.
        assert_eq!(tx.outputs.len(), 4);
    }

    #[test]
    fn one_seed_per_stake_gives_each_its_own_finality_key() {
        let key = SecretKey::generate().unwrap();
        let keys: Vec<FinalityKey> = (1..=3u8)
            .map(|n| {
                keystead_wallet_core::ffg_signer::key_from_seed(&[n; 32], Network::Regtest).unwrap()
            })
            .collect();
        let mut p = plan(&key, &keys[0], vec![coin(1, 50)], 3);
        p.finality = keys.iter().collect();
        let (tx, _) = build(p).unwrap();
        let ffg: Vec<[u8; 48]> = tx.outputs[..3]
            .iter()
            .map(|o| match o.kind {
                OutputKind::Stake { ffg_key, .. } => ffg_key,
                _ => panic!("not a stake"),
            })
            .collect();
        assert_eq!(ffg, keys.iter().map(|k| k.public_key()).collect::<Vec<_>>());
        // Two seeds for three stakes: neither one nor one each.
        let mut odd = plan(&key, &keys[0], vec![coin(1, 50)], 3);
        odd.finality = vec![&keys[0], &keys[1]];
        assert!(build(odd)
            .unwrap_err()
            .to_string()
            .contains("one --finality-seed"));
    }

    #[test]
    fn refusals() {
        let key = SecretKey::generate().unwrap();
        let f = finality();
        let short = build(plan(&key, &f, vec![coin(1, 30)], 3)).unwrap_err();
        assert!(short.to_string().contains("don't cover"), "{short}");
        assert!(build(plan(&key, &f, vec![coin(1, 30)], 0)).is_err());
        assert!(build(plan(&key, &f, vec![coin(1, 30)], MAX_STAKES + 1)).is_err());
        let mut small = plan(&key, &f, vec![coin(1, 30)], 1);
        small.amount = Amount::from_units(9 * 100_000_000);
        assert!(build(small)
            .unwrap_err()
            .to_string()
            .contains("at least 10"));
        let mut costly = plan(&key, &f, vec![coin(1, 30)], 1);
        costly.rate = 1_000_000;
        assert!(build(costly)
            .unwrap_err()
            .to_string()
            .contains("--fee-rate"));
        let mut main = plan(&key, &f, vec![coin(1, 30)], 1);
        main.network = Network::Mainnet;
        assert!(build(main)
            .unwrap_err()
            .to_string()
            .contains("test networks"));
    }

    #[test]
    fn only_spendable_ordinary_coins_are_read() {
        let t = "11".repeat(32);
        let list = format!(
            r#"[
            {{"txid": "{t}", "vout": 0, "amount_units": 5, "kind": "pay", "spendable": true}},
            {{"txid": "{t}", "vout": 1, "amount_units": 6, "kind": "pay", "spendable": false}},
            {{"txid": "{t}", "vout": 2, "amount_units": 7, "kind": "stake", "spendable": true}},
            {{"txid": "{t}", "vout": 3, "amount_units": 8, "kind": "unbonding", "spendable": true}}
        ]"#
        );
        let got = coins(&list).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].outpoint.vout, got[0].amount.units()), (0, 5));
        assert!(coins("{}").is_err());
        assert!(coins("not json").is_err());
    }
}
