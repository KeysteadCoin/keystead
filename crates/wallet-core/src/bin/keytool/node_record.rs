//! `kstd-keytool node-record`: registers, updates or retires a helper node
//! (`docs/spec/delegation.md` §2, ADR 0075, ADR 0105), for test networks.
//! Offline like `stake`: it reads the coins `kstd-cli listunspent` printed
//! for the paying key's address, builds one version 3 transaction whose
//! only output is that address's change, carrying the record signed by the
//! node's key file (`ServiceKey`, the file `kstd-node --service-node`
//! reads), and prints it in hex for `kstd-cli sendrawtransaction`.
//!
//! - The record is signed over the transaction's first input, so it can't
//!   be moved to another transaction.
//! - `expires` is a voter period past the tip given: send it promptly; a
//!   late one is refused by the network, and is signed again.
//! - Registering needs the node's own stake (at least the minimum,
//!   100 KSTD) under its key first: `kstd-keytool stake --voter <node key>`.

use std::path::Path;

use anyhow::{bail, Context, Result};
use keystead_common::Decode;
use keystead_common::{address, Amount, Encode};
use keystead_consensus::delegation::{
    NodeAction, NodeRecord, MAX_ADDRESS_BYTES, MAX_COMMISSION, NODE_RECORD,
};
use keystead_consensus::{
    LockHash, Network, OutPoint, SpendCondition, Tx, TxExtension, TxIn, TxOut, Witness,
    TX_VERSION_EXTENSIONS,
};
use keystead_wallet_core::service_key::{
    password_from_env_or_terminal, ServiceKey, ServiceKeyError,
};
use keystead_wallet_core::sign_input;

use super::parse_network;
use super::stake::{coins, read_capped, read_key, Coin, MAX_COINS_FILE, MAX_FEE};

const DEFAULT_FEE_RATE: u64 = 2;

pub struct NodeRecordArgs<'a> {
    pub network: &'a str,
    pub action: &'a str,
    pub key: Option<&'a Path>,
    pub coins: Option<&'a Path>,
    pub node_key: Option<&'a Path>,
    /// Sign only the record, for a transaction whose first input will be
    /// this coin ("txid:vout"), on the machine holding the node key.
    pub anchor: Option<&'a str>,
    /// A record signed that way: the transaction is built around it on the
    /// machine holding the paying key, its anchor coin first.
    pub signed_record: Option<&'a str>,
    pub height: u64,
    pub seq: u32,
    pub commission: &'a str,
    pub reward_address: Option<&'a str>,
    pub name: &'a str,
    pub services: u32,
    pub fee_rate: Option<u64>,
}

/// "5" or "5.25" percent as basis points, at most 10%.
fn commission_bp(text: &str) -> Result<u16> {
    let bad = || anyhow::anyhow!("--commission is a percent from 0 to 10, like 5 or 2.5");
    let (whole, frac) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    if frac.len() > 2
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let whole: u16 = whole.parse().map_err(|_| bad())?;
    let frac: u16 = format!("{frac:0<2}").parse().map_err(|_| bad())?;
    let bp = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(bad)?;
    if bp > MAX_COMMISSION {
        return Err(bad());
    }
    Ok(bp)
}

/// The record, unsigned, from the arguments (§2.1's context-free rules
/// checked here so the operator hears why).
fn record(args: &NodeRecordArgs, network: Network, node_key: [u8; 33]) -> Result<NodeRecord> {
    let params = network.params();
    let action = match args.action {
        "register" => NodeAction::Register,
        "update" => NodeAction::Update,
        "retire" => NodeAction::Retire,
        other => bail!("--action is register, update or retire, not `{other}`"),
    };
    if args.seq == 0 {
        bail!("--seq starts at 1 (a register is 1; each later record one more)");
    }
    let expires = u32::try_from(args.height.saturating_add(params.voter_period))
        .context("--height is past what a record can name")?;
    if action == NodeAction::Retire {
        // §2.1 rule 6: a retire carries no fields.
        return Ok(NodeRecord {
            action,
            node_key,
            seq: args.seq,
            expires,
            reward_lock: LockHash([0; 32]),
            commission: 0,
            services: 0,
            address: Vec::new(),
            sig: [0; 64],
        });
    }
    let reward = args
        .reward_address
        .context("--reward-address is needed: where the node's commission is paid")?;
    let reward_lock = LockHash(
        address::decode(params.hrp, reward.trim())
            .map_err(|e| anyhow::anyhow!("--reward-address: {e}"))?,
    );
    let name = args.name.trim();
    if name.len() > MAX_ADDRESS_BYTES {
        bail!("--name is at most {MAX_ADDRESS_BYTES} bytes");
    }
    if name.chars().any(char::is_control) {
        bail!("--name can't hold control characters");
    }
    Ok(NodeRecord {
        action,
        node_key,
        seq: args.seq,
        expires,
        reward_lock,
        commission: commission_bp(args.commission)?,
        services: args.services,
        address: name.as_bytes().to_vec(),
        sig: [0; 64],
    })
}

/// How the record gets its signature.
enum Signer<'a> {
    /// Signed here, by the node's key file, over the first input chosen.
    Key(&'a ServiceKey),
    /// Signed already, elsewhere, over this anchor coin.
    Signed(OutPoint),
}

fn parse_outpoint(text: &str) -> Result<OutPoint> {
    let bad = || anyhow::anyhow!("--anchor is a coin as txid:vout (from `kstd-cli listunspent`)");
    let (txid, vout) = text.trim().split_once(':').ok_or_else(bad)?;
    Ok(OutPoint {
        txid: txid.parse().map_err(|_| bad())?,
        vout: vout.parse().map_err(|_| bad())?,
    })
}

/// Whether `record`'s signature is its node key's over `anchor`.
fn signed_by_node(network: Network, record: &NodeRecord, anchor: &OutPoint) -> bool {
    use secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};
    let digest = record.digest(network.params().magic, anchor);
    let (Ok(key), Ok(sig)) = (
        PublicKey::from_slice(&record.node_key),
        Signature::from_compact(&record.sig),
    ) else {
        return false;
    };
    SECP256K1
        .verify_ecdsa(&Message::from_digest(digest.0), &sig, &key)
        .is_ok()
}

/// The node's key file, plain (test networks) or encrypted, its password
/// from the environment or the terminal only if it is encrypted.
fn load_node_key(path: &Path, network: Network) -> Result<ServiceKey> {
    ServiceKey::load_with_password(path, network, || {
        password_from_env_or_terminal("Password for the node key file: ")
    })
    .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

fn need<'p>(path: Option<&'p Path>, flag: &str) -> Result<&'p Path> {
    path.with_context(|| format!("{flag} is needed"))
}

pub fn node_record(args: NodeRecordArgs) -> Result<()> {
    let network = parse_network(args.network)?;
    if network == Network::Mainnet {
        bail!("`node-record` is for test networks only");
    }

    // Step 1 of 2, where the node key is: the record alone.
    if let Some(anchor) = args.anchor {
        let anchor = parse_outpoint(anchor)?;
        let path = need(args.node_key, "--node-key")?;
        let service = load_node_key(path, network)?;
        let mut record = record(&args, network, service.public_key())?;
        service
            .sign_record(&mut record, &anchor)
            .map_err(|e| anyhow::anyhow!("signing the record: {e}"))?;
        eprintln!(
            "{} record for node {} (seq {}, valid to block {}), signed for a transaction \
             spending {}:{} first: give it as --signed-record where that coin's key is",
            args.action,
            hex::encode(service.public_key()),
            record.seq,
            record.expires,
            anchor.txid,
            anchor.vout
        );
        println!("{}", hex::encode(record.to_bytes()));
        return Ok(());
    }
    let key = read_key(need(args.key, "--key")?)?;
    let coins = coins(&read_capped(need(args.coins, "--coins")?, MAX_COINS_FILE)?)?;
    let rate = args.fee_rate.unwrap_or(DEFAULT_FEE_RATE);
    let loaded;
    let (record, signer) = match args.signed_record {
        // Step 2 of 2, where the paying key is: around a record signed there.
        Some(hex_text) => {
            let bytes = hex::decode(hex_text.trim()).context("--signed-record isn't hex")?;
            let record = NodeRecord::from_bytes(&bytes)
                .map_err(|e| anyhow::anyhow!("--signed-record isn't a node record: {e}"))?;
            // As `ServiceKey::sign_record` refuses (ADR 0109 #75), for a
            // record signed by an older keytool.
            if record.reward_lock == SpendCondition::single(record.node_key).lock_hash() {
                bail!("--signed-record: {}", ServiceKeyError::RewardLockIsNodeKey);
            }
            // Which coin it was signed for: the one its signature checks
            // against, among these coins.
            let anchor = coins
                .iter()
                .map(|c| c.outpoint)
                .find(|o| signed_by_node(network, &record, o))
                .context(
                    "--signed-record isn't signed by its node key for any of these coins: sign it \
                     again with --anchor naming one of them",
                )?;
            (record, Signer::Signed(anchor))
        }
        None => {
            let path = need(args.node_key, "--node-key")?;
            loaded = load_node_key(path, network)?;
            (
                record(&args, network, loaded.public_key())?,
                Signer::Key(&loaded),
            )
        }
    };
    let (tx, fee) = build(network, signer, &record, &key, &coins, rate)?;
    eprintln!(
        "record for node {} (seq {}, valid to block {}), fee {} KSTD",
        hex::encode(record.node_key),
        record.seq,
        record.expires,
        Amount::from_units(fee).to_kstd_string()
    );
    println!("{}", hex::encode(tx.to_bytes()));
    Ok(())
}

/// The signed transaction carrying `unsigned`, paid from `coins` (largest
/// first; an already signed record's anchor coin first) and its change
/// back to `key`'s address.
fn build(
    network: Network,
    signer: Signer,
    unsigned: &NodeRecord,
    key: &keystead_wallet_core::SecretKey,
    coins: &[Coin],
    rate: u64,
) -> Result<(Tx, u64)> {
    let params = network.params();
    let condition = SpendCondition::single(key.public_key());
    let lock = condition.lock_hash();

    let mut available: Vec<&Coin> = coins.iter().collect();
    let unsigned = unsigned.clone();
    available.sort_by_key(|c| std::cmp::Reverse(c.amount));
    if let Signer::Signed(anchor) = &signer {
        // The anchor goes first: the signature covers it.
        let at = available
            .iter()
            .position(|c| c.outpoint == *anchor)
            .context("the signed record's coin isn't among --coins")?;
        let coin = available.remove(at);
        available.insert(0, coin);
    }
    let draft = |spent: &[&Coin], fee: u64| -> Result<Option<Tx>> {
        let Some(first) = spent.first() else {
            return Ok(None);
        };
        let total = spent
            .iter()
            .try_fold(0u64, |sum, c| sum.checked_add(c.amount.units()))
            .context("the coins add up past the supply")?;
        let Some(change) = total.checked_sub(fee).filter(|c| *c > 0) else {
            return Ok(None);
        };
        let mut record = unsigned.clone();
        match &signer {
            Signer::Key(service) => service
                .sign_record(&mut record, &first.outpoint)
                .map_err(|e| anyhow::anyhow!("signing the record: {e}"))?,
            Signer::Signed(anchor) if *anchor == first.outpoint => {}
            Signer::Signed(_) => bail!("the signed record's coin must be the first input"),
        }
        let mut tx = Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: spent
                .iter()
                .map(|c| TxIn {
                    prevout: c.outpoint,
                    witness: Witness::direct(condition.clone(), Vec::new()),
                })
                .collect(),
            outputs: vec![TxOut::pay(Amount::from_units(change), lock)],
            lock_time: 0,
            extensions: vec![TxExtension {
                kind: NODE_RECORD,
                data: record.to_bytes(),
            }],
        };
        for (i, c) in spent.iter().enumerate() {
            sign_input(
                &mut tx,
                i,
                &TxOut::pay(c.amount, lock),
                &condition,
                &[key],
                params,
            )
            .map_err(|e| anyhow::anyhow!("signing input {i}: {e}"))?;
        }
        Ok(Some(tx))
    };
    let mut spent: Vec<&Coin> = Vec::new();
    let mut fee = 0u64;
    let tx = loop {
        if let Some(tx) = draft(&spent, fee)? {
            let needed = (tx.to_bytes().len() as u64)
                .checked_mul(rate)
                .context("--fee-rate is too high")?;
            if needed <= fee {
                if fee > MAX_FEE {
                    bail!("the fee would be over 1 KSTD: lower --fee-rate");
                }
                break tx;
            }
            fee = needed;
            continue;
        }
        match available.get(spent.len()) {
            Some(next) => spent.push(next),
            None => bail!("the address's spendable coins don't cover the fee"),
        }
    };
    Ok((tx, fee))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Hash256;
    use keystead_consensus::delegation::{tx_records, Record};
    use keystead_consensus::OutPoint;
    use secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};

    /// The transaction carries exactly the record, signed by the node key
    /// over its first input, and pays only change back to the payer.
    #[test]
    fn a_register_is_signed_over_the_first_input_and_pays_only_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.secret");
        std::fs::write(
            &path,
            format!(
                "{}
",
                hex::encode([7u8; 32])
            ),
        )
        .unwrap();
        let network = Network::Regtest;
        let service = ServiceKey::load(&path, network).unwrap();
        let payer = keystead_wallet_core::SecretKey::from_bytes(&[5; 32]).unwrap();
        let reward =
            keystead_wallet_core::address_for(&LockHash([9; 32]), network.params()).unwrap();
        let args = NodeRecordArgs {
            network: "regtest",
            action: "register",
            key: None,
            coins: None,
            node_key: Some(&path),
            anchor: None,
            signed_record: None,
            height: 100,
            seq: 1,
            commission: "5",
            reward_address: Some(&reward),
            name: "Keystead seed 1",
            services: 0,
            fee_rate: None,
        };
        let unsigned = record(&args, network, service.public_key()).unwrap();
        let coins = vec![
            Coin {
                outpoint: OutPoint {
                    txid: Hash256([1; 32]),
                    vout: 0,
                },
                amount: Amount::from_units(100),
            },
            Coin {
                outpoint: OutPoint {
                    txid: Hash256([2; 32]),
                    vout: 3,
                },
                amount: Amount::from_units(500_000_000),
            },
        ];
        let (tx, fee) =
            build(network, Signer::Key(&service), &unsigned, &payer, &coins, 2).unwrap();
        // The largest coin alone pays; its change is the only output.
        assert_eq!(tx.inputs.len(), 1);
        assert_eq!(tx.inputs[0].prevout, coins[1].outpoint);
        assert_eq!(tx.outputs.len(), 1);
        assert_eq!(tx.outputs[0].amount.units() + fee, 500_000_000);
        assert_eq!(
            tx.outputs[0].lock,
            SpendCondition::single(payer.public_key()).lock_hash()
        );
        let records = tx_records(&tx).unwrap();
        let [Record::Node(got)] = records.as_slice() else {
            panic!("one node record: {records:?}");
        };
        assert_eq!(got.commission, 500);
        assert_eq!(
            got.expires,
            100 + u32::try_from(network.params().voter_period).unwrap()
        );
        assert_eq!(got.address, b"Keystead seed 1");
        let digest = got.digest(network.params().magic, &tx.inputs[0].prevout);
        let key = PublicKey::from_slice(&got.node_key).unwrap();
        let sig = Signature::from_compact(&got.sig).unwrap();
        SECP256K1
            .verify_ecdsa(&Message::from_digest(digest.0), &sig, &key)
            .unwrap();
        // In two steps: the record signed for the small coin elsewhere,
        // then the transaction built around it, that coin first.
        let mut signed = unsigned.clone();
        service
            .sign_record(&mut signed, &coins[0].outpoint)
            .unwrap();
        assert!(signed_by_node(network, &signed, &coins[0].outpoint));
        assert!(!signed_by_node(network, &signed, &coins[1].outpoint));
        let (tx, _) = build(
            network,
            Signer::Signed(coins[0].outpoint),
            &signed,
            &payer,
            &coins,
            2,
        )
        .unwrap();
        assert_eq!(tx.inputs[0].prevout, coins[0].outpoint);
        assert_eq!(tx.inputs.len(), 2, "the small coin can't pay alone");
        let records = tx_records(&tx).unwrap();
        let [Record::Node(got)] = records.as_slice() else {
            panic!("one node record: {records:?}");
        };
        assert_eq!(*got, signed);
        // Retire: no fields (§2.1 rule 6).
        let retire = record(
            &NodeRecordArgs {
                action: "retire",
                seq: 2,
                ..args
            },
            network,
            service.public_key(),
        )
        .unwrap();
        assert_eq!(
            (retire.commission, retire.address.len(), retire.reward_lock),
            (0, 0, LockHash([0; 32]))
        );
        assert!(record(
            &NodeRecordArgs {
                action: "bogus",
                ..NodeRecordArgs {
                    ..args_clone(&path, &reward)
                }
            },
            network,
            service.public_key()
        )
        .is_err());
    }

    /// ADR 0109 #75: a record paying commission to the node key's own
    /// address is never signed, here or around a record signed elsewhere.
    #[test]
    fn a_reward_address_of_the_node_key_itself_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.secret");
        std::fs::write(
            &path,
            format!(
                "{}
",
                hex::encode([7u8; 32])
            ),
        )
        .unwrap();
        let network = Network::Regtest;
        let service = ServiceKey::load(&path, network).unwrap();
        let own = SpendCondition::single(service.public_key()).lock_hash();
        let own_address = keystead_wallet_core::address_for(&own, network.params()).unwrap();
        let unsigned = record(
            &args_clone(&path, &own_address),
            network,
            service.public_key(),
        )
        .unwrap();
        assert_eq!(unsigned.reward_lock, own);
        let payer = keystead_wallet_core::SecretKey::from_bytes(&[5; 32]).unwrap();
        let coins = vec![Coin {
            outpoint: OutPoint {
                txid: Hash256([2; 32]),
                vout: 0,
            },
            amount: Amount::from_units(500_000_000),
        }];
        let err = build(network, Signer::Key(&service), &unsigned, &payer, &coins, 2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("node key's own address"), "{err}");
        // Step 1 of 2 (--anchor) refuses it too.
        let mut signed = unsigned.clone();
        assert!(service
            .sign_record(&mut signed, &coins[0].outpoint)
            .is_err());
    }

    fn args_clone<'a>(path: &'a Path, reward: &'a str) -> NodeRecordArgs<'a> {
        NodeRecordArgs {
            network: "regtest",
            action: "register",
            key: None,
            coins: None,
            node_key: Some(path),
            anchor: None,
            signed_record: None,
            height: 100,
            seq: 1,
            commission: "5",
            reward_address: Some(reward),
            name: "",
            services: 0,
            fee_rate: None,
        }
    }

    #[test]
    fn commissions_read_as_percent_up_to_ten() {
        assert_eq!(commission_bp("5").unwrap(), 500);
        assert_eq!(commission_bp("2.5").unwrap(), 250);
        assert_eq!(commission_bp("0.05").unwrap(), 5);
        assert_eq!(commission_bp("10").unwrap(), 1_000);
        for bad in ["10.01", "11", "-1", "5.123", "", "five", ".5"] {
            assert!(commission_bp(bad).is_err(), "{bad}");
        }
    }
}
