//! Bitcoin and swaps through the app (ADR 0090), against an in-process
//! KSTD regtest node and a fake Bitcoin chain (no network): the swap
//! watcher's happy path and refund path, a restore from the phrase, the
//! open-swap cap, the network gate, and the dollar bucket on a BTC send.

use std::sync::{Arc, Mutex};

use keystead_btc::bitcoin::hashes::Hash;
use keystead_btc::bitcoin::{
    absolute, transaction, Address, Amount as Sats, OutPoint, ScriptBuf, Sequence, Transaction,
    TxIn, TxOut, Txid,
};
use keystead_btc::{
    BtcWallet, FeeEstimate, HtlcWatchList, MempoolError, MempoolSource, MempoolWatch, SyncHealth,
};
use keystead_miner::FixedEnvironment;
use keystead_node::store::MemoryStore;

use super::btc::{BtcNet, BtcSettings};
use super::*;

const PASSWORD: &str = "correct horse battery";
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

struct Yes;
impl Approver for Yes {
    fn approve(&self, _: &Approval) -> Result<bool, UserError> {
        Ok(true)
    }
}

/// A Bitcoin chain in memory: blocks of transactions, and a mempool that
/// keeps the latest of two conflicting spends (replace-by-fee).
#[derive(Default)]
struct FakeState {
    blocks: Vec<Vec<Transaction>>,
    mempool: Vec<Transaction>,
    /// Mine empty blocks, leaving the mempool waiting.
    hold: bool,
    tag: u8,
    /// Block 1's time less 600 s, when set; else the fixed 2023 one.
    base_time: Option<u64>,
    /// Pinned transactions (HTLC pinning): held in mempools, never mined,
    /// and no spend of the same coin can replace them.
    pinned: Vec<Transaction>,
    /// The mempool services answer, but never report a spend.
    mempool_silent: bool,
    /// The mempool services can't be reached.
    mempool_down: bool,
    /// The fee estimate in sat/vB (2 when unset).
    fee_vb: Option<u32>,
    /// A broadcast reaches the network but the call reports a failure (a
    /// peer took it after the light client's timeout, BTC review B-1).
    lost_reply: bool,
    /// The next broadcasts time out, as the light client's do when no peer
    /// asks in time, while the transaction stays queued (BTC review B-1).
    time_out: u32,
    /// Timed-out transactions a peer takes later (at the next block).
    queued: Vec<Transaction>,
    /// Transactions offered again without waiting.
    offered: Vec<Transaction>,
    /// The fee estimate fails (BTC review B-3).
    fee_fails: bool,
    /// The fee estimate reads no blocks: only the peers' relay minimum.
    fee_no_blocks: bool,
    /// The next sync reports peers disagreeing (BTC review B-6).
    disagree_once: bool,
    /// The next broadcasts are refused outright by every peer.
    refuse: u32,
    /// A restore checking history from an older checkpoint, this far
    /// (LTC review, M-4): no update until it is cleared.
    restoring: Option<(u32, u32)>,
    /// The next sync fails with this (LTC review, R-3).
    sync_error: Option<String>,
    /// The client finds this computer's clock wrong (LTC review, R-2).
    clock_wrong: bool,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl Fake {
    fn tip(&self) -> u32 {
        self.0.lock().unwrap().blocks.len() as u32
    }

    fn mine(&self, blocks: u32) {
        let mut chain = self.0.lock().unwrap();
        // A peer took the queued ones meanwhile, each replacing what it
        // conflicts with (as `broadcast` does).
        for tx in std::mem::take(&mut chain.queued) {
            let spends: Vec<OutPoint> = tx.input.iter().map(|i| i.previous_output).collect();
            chain
                .mempool
                .retain(|t| !t.input.iter().any(|i| spends.contains(&i.previous_output)));
            chain.mempool.push(tx);
        }
        for _ in 0..blocks {
            let txs = if chain.hold {
                Vec::new()
            } else {
                std::mem::take(&mut chain.mempool)
            };
            chain.blocks.push(txs);
        }
    }

    fn hold(&self, hold: bool) {
        self.0.lock().unwrap().hold = hold;
    }

    /// Pins everything in the mempool: kept there, never mined, and not
    /// replaceable at any fee a wallet would pay (BIP125 rule 3 against a
    /// large low-fee child).
    fn pin(&self) {
        let mut chain = self.0.lock().unwrap();
        let waiting = std::mem::take(&mut chain.mempool);
        chain.pinned.extend(waiting);
    }

    fn mempool_services(&self, silent: bool, down: bool) {
        let mut chain = self.0.lock().unwrap();
        chain.mempool_silent = silent;
        chain.mempool_down = down;
    }

    fn mempool(&self) -> Vec<Transaction> {
        self.0.lock().unwrap().mempool.clone()
    }

    /// Pays `sats` to `address` from outside, in a new block with 5 more
    /// on top: deep enough to spend on either coin (confirmations_needed).
    /// [`Fake::pay_shallow`] leaves it 1 deep.
    fn pay(&self, address: &str, sats: u64) {
        let script = address
            .parse::<Address<_>>()
            .unwrap()
            .assume_checked()
            .script_pubkey();
        self.pay_script(script, sats);
    }

    fn pay_script(&self, script: ScriptBuf, sats: u64) {
        let mut chain = self.0.lock().unwrap();
        chain.tag = chain.tag.wrapping_add(1);
        let tx = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([chain.tag; 32]), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value: Sats::from_sat(sats),
                script_pubkey: script,
            }],
        };
        chain.blocks.push(vec![tx]);
        for _ in 0..5 {
            chain.blocks.push(Vec::new());
        }
    }

    /// As [`Fake::pay`], in one new block only.
    fn pay_shallow(&self, address: &str, sats: u64) {
        self.pay(address, sats);
        let mut chain = self.0.lock().unwrap();
        let len = chain.blocks.len();
        chain.blocks.truncate(len - 5);
    }
}

struct FakeNet(Fake, MempoolWatch);

impl FakeNet {
    fn new(fake: Fake) -> Self {
        let source = FakeMempool(fake.clone());
        FakeNet(fake, MempoolWatch::new(vec![Box::new(source)]))
    }
}

/// An Esplora service over the fake chain: what is waiting (pinned too)
/// and what is mined.
struct FakeMempool(Fake);

impl MempoolSource for FakeMempool {
    fn label(&self) -> String {
        "mempool.test".into()
    }

    fn alive(&self) -> Result<(), MempoolError> {
        if self.0 .0.lock().unwrap().mempool_down {
            return Err(MempoolError::Unreachable);
        }
        Ok(())
    }

    fn spender(&self, outpoint: OutPoint) -> Result<Option<Transaction>, MempoolError> {
        let chain = self.0 .0.lock().unwrap();
        if chain.mempool_down {
            return Err(MempoolError::Unreachable);
        }
        if chain.mempool_silent {
            return Ok(None);
        }
        Ok(chain
            .mempool
            .iter()
            .chain(&chain.pinned)
            .chain(chain.blocks.iter().flatten())
            .find(|t| t.input.iter().any(|i| i.previous_output == outpoint))
            .cloned())
    }
}

impl BtcNet for FakeNet {
    fn restoring(&self) -> Option<crate::btc::Restoring> {
        let (block, of) = self.0 .0.lock().unwrap().restoring?;
        Some(crate::btc::Restoring { block, of })
    }

    fn clock_wrong(&self) -> bool {
        self.0 .0.lock().unwrap().clock_wrong
    }

    fn rebuild(
        &mut self,
        _: &BtcWallet,
        watch: &HtlcWatchList,
        _: keystead_btc::StartFrom,
    ) -> Result<bool, UserError> {
        Ok(!watch.is_empty())
    }

    fn sync(
        &mut self,
        wallet: &mut BtcWallet,
        watch: &mut HtlcWatchList,
        _: std::time::Duration,
    ) -> Result<Option<SyncHealth>, UserError> {
        let mut chain = self.0 .0.lock().unwrap();
        if let Some(e) = chain.sync_error.take() {
            return Err(e);
        }
        if chain.restoring.is_some() {
            return Ok(None);
        }
        let tip = chain.blocks.len() as u32;
        let confirmed: Vec<(Transaction, u32)> = chain
            .blocks
            .iter()
            .enumerate()
            .flat_map(|(i, txs)| txs.iter().map(move |tx| (tx.clone(), i as u32 + 1)))
            .collect();
        // Like a compact-filter client, it learns of transactions only in
        // blocks; the app records its own broadcasts itself.
        let base = chain.base_time.unwrap_or(1_700_000_000);
        let update =
            |cp| keystead_btc::testing::chain_from(base, cp, tip, confirmed.clone(), Vec::new());
        wallet
            .apply_update(update(wallet.checkpoint_at_or_below(0)))
            .map_err(say)?;
        let ids: Vec<_> = watch.iter().map(|w| w.id()).collect();
        for id in ids {
            watch
                .apply_update(id, update(wallet.checkpoint_at_or_below(0)))
                .map_err(say)?;
        }
        drop(chain);
        let mut chain = self.0 .0.lock().unwrap();
        if std::mem::take(&mut chain.disagree_once) {
            return Ok(Some(SyncHealth::PeersDisagree));
        }
        Ok(Some(SyncHealth::Ok))
    }

    fn broadcast(&mut self, tx: &Transaction) -> Result<(), UserError> {
        let mut chain = self.0 .0.lock().unwrap();
        let spends: Vec<OutPoint> = tx.input.iter().map(|i| i.previous_output).collect();
        let mined = chain
            .blocks
            .iter()
            .flatten()
            .any(|t| t.input.iter().any(|i| spends.contains(&i.previous_output)));
        if mined {
            return Err("that coin is already spent".into());
        }
        let pinned = chain
            .pinned
            .iter()
            .any(|t| t.input.iter().any(|i| spends.contains(&i.previous_output)));
        if pinned {
            // As on the real network: a peer takes it, then no node keeps
            // it (it can't replace the pinned one). The wallet thinks it
            // sent it, and it waits as pending.
            return Ok(());
        }
        if chain.refuse > 0 {
            chain.refuse -= 1;
            return Err("every peer refused it".into());
        }
        if chain.time_out > 0 {
            chain.time_out -= 1;
            chain.queued.push(tx.clone());
            return Err(format!(
                "No Bitcoin peer {}; it is kept and offered to peers as they connect.",
                crate::btc::BROADCAST_TIMED_OUT
            ));
        }
        chain
            .mempool
            .retain(|t| !t.input.iter().any(|i| spends.contains(&i.previous_output)));
        chain.mempool.push(tx.clone());
        if chain.lost_reply {
            return Err("No Bitcoin peer took the transaction in time; try again.".into());
        }
        Ok(())
    }

    fn offer(&mut self, tx: &Transaction) {
        self.0 .0.lock().unwrap().offered.push(tx.clone());
    }

    fn fee_estimate(&mut self) -> Result<FeeEstimate, UserError> {
        let chain = self.0 .0.lock().unwrap();
        if chain.fee_fails {
            return Err("The Bitcoin fee estimate took too long.".into());
        }
        if chain.fee_no_blocks {
            return Ok(FeeEstimate {
                rate: keystead_btc::bitcoin::FeeRate::from_sat_per_vb_u32(5),
                blocks: 0,
            });
        }
        Ok(FeeEstimate {
            rate: keystead_btc::bitcoin::FeeRate::from_sat_per_vb_u32(chain.fee_vb.unwrap_or(2)),
            blocks: 6,
        })
    }

    fn mempool(&self) -> &MempoolWatch {
        &self.1
    }
}

fn new_node() -> Arc<Node> {
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    Node::new(chain).unwrap()
}

fn core_on(node: &Arc<Node>, dir: &std::path::Path, fake: &Fake) -> AppCore {
    let core = AppCore::with_environment(
        Arc::clone(node),
        dir.to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    );
    let fake = fake.clone();
    core.use_btc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    core
}

fn btc_on() -> BtcSettings {
    BtcSettings {
        enabled: true,
        keep_in_tray: false,
    }
}

/// A wallet created, its phrase confirmed, Bitcoin on. The words back.
fn ready(core: &AppCore) -> Vec<String> {
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());
    core.set_btc_settings(btc_on(), None).unwrap();
    // New words: Bitcoin gives an address only after its first sync (BTC
    // review B-2), which the app's loop runs at once.
    core.btc_sync();
    words.to_vec()
}

/// [`ready`] without Bitcoin's first sync.
fn ready_unsynced(core: &AppCore) -> Vec<String> {
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());
    core.set_btc_settings(btc_on(), None).unwrap();
    words.to_vec()
}

/// $60,000 a coin, seen now (after the wallet has synced the chain).
fn priced(core: &AppCore) {
    core.sync().unwrap();
    core.observe_btc_price(60_000_000_000, unix_now());
}

fn tick_all(cores: &[&AppCore]) -> Vec<Notice> {
    let mut notices = Vec::new();
    for core in cores {
        core.sync().unwrap();
        core.btc_sync();
        // Nothing while Litecoin is off.
        core.ltc_sync();
        notices.extend(core.swap_tick());
    }
    notices
}

fn titles(notices: &[Notice]) -> Vec<String> {
    notices.iter().map(|n| n.title.clone()).collect()
}

/// Alice (maker) gives 0.001 BTC for Bob's (taker) 1 KSTD. Each side's
/// watcher does the rest by itself: Bob locks once Alice's BTC is deep
/// enough, Alice claims Bob's KSTD (revealing the secret), Bob claims the
/// BTC with it.
#[test]
fn a_kstd_btc_swap_finishes_by_itself() {
    let node = new_node();
    let fake = Fake::default();
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let alice = core_on(&node, a_dir.path(), &fake);
    let bob = core_on(&node, b_dir.path(), &fake);
    ready(&alice);
    ready(&bob);
    bob.dev_mine(101).unwrap();
    priced(&alice);
    priced(&bob);
    let address = alice.btc_receive().unwrap().address;
    fake.pay(&address, 2_000_000);
    alice.btc_sync();
    bob.btc_sync();
    assert_eq!(alice.btc_status().spendable, "0.02");

    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = fake.tip();
    let maker = alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Btc,
                give_amount: "0.001".into(),
                get_amount: "1".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: tip + 40,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    assert_eq!(
        (maker.role, maker.give, maker.get),
        ("maker", "BTC", "KSTD")
    );
    // The terms can't be used twice.
    assert!(alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Btc,
                give_amount: "0.001".into(),
                get_amount: "1".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: tip + 40,
                their_timeout: 10,
                get: None,
            },
        )
        .is_err());
    let taker = bob
        .start_swap(
            &Yes,
            SwapTerms {
                counter: b.counter,
                maker: false,
                give: Asset::Kstd,
                give_amount: "1".into(),
                get_amount: "0.001".into(),
                their_key: a.public_key.clone(),
                hash: Some(a.hash.clone()),
                our_timeout: 10,
                their_timeout: tip + 40,
                get: None,
            },
        )
        .unwrap();
    assert_eq!(taker.state, "open");
    // Alice's lock went to the Bitcoin network with its note.
    assert_eq!(fake.mempool().len(), 1);
    let note_len = keystead_btc::data_outputs(&fake.mempool()[0])
        .iter()
        .map(|d| d.len())
        .collect::<Vec<_>>();
    assert_eq!(note_len, vec![80]);

    // Not deep enough yet: Bob waits.
    fake.mine(1);
    tick_all(&[&alice, &bob]);
    assert_eq!(
        bob.swaps().unwrap()[0].status,
        "Their BTC is locked. Waiting for it to be final before locking yours."
    );
    fake.mine(2);
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap: your lock was sent".to_string()));
    // Bob's KSTD lock goes into blocks; Alice claims it once settled.
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap: collecting your KSTD".to_string()));
    // Bob claims as soon as he knows the secret: Alice's claim is still
    // waiting in the KSTD mempool (the taker claims on the secret, not on
    // the claim's block: ADR 0117 mempool watch).
    assert!(titles(&notices).contains(&"Swap: collecting your BTC".to_string()));
    alice.dev_mine(1).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap done".to_string()),
        "{notices:?}"
    );
    // Bob's BTC claim is in the Bitcoin mempool; mined, his swap is done.
    fake.mine(1);
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap done".to_string()));
    let done = bob.swaps().unwrap();
    assert_eq!(done[0].state, "swapped");
    assert_eq!(done[0].status, "Done. You received 0.001 BTC.");
    assert!(done[0].deadline.is_none());
    assert_eq!(alice.swaps().unwrap()[0].state, "swapped");
    // Bob holds the BTC (less the claim's fee). The contract's coins
    // could be spent by another key too, so it waits its 3 blocks like a
    // payment from anyone else.
    let waiting: f64 = bob.btc_status().confirming.parse().unwrap();
    assert!(waiting > 0.0009 && waiting < 0.001);
    assert_eq!(bob.btc_status().spendable, "0");
    fake.mine(2);
    bob.btc_sync();
    let spendable: f64 = bob.btc_status().spendable.parse().unwrap();
    assert!(spendable > 0.0009 && spendable < 0.001);
    // Nothing is open.
    assert!(alice.swap_hold().is_none() && bob.swap_hold().is_none());
    // The secret and keys never reach anything the page sees.
    let shown = format!("{:?}{:?}", alice.swaps().unwrap(), bob.swaps().unwrap());
    let secret = alice
        .with_wallet(|active| Ok(hex::encode(*active.wallet.swap_secret(a.counter))))
        .unwrap();
    assert!(!shown.contains(&secret));
}

/// Alice locks BTC; nobody takes it. Once her lock's refund opens, her
/// watcher refunds it, bumps the refund when it sits unconfirmed, and the
/// swap ends refunded. A swap open meanwhile holds the app open, with its
/// deadline in plain words, in `swaps-due.json` too.
#[test]
fn an_untaken_swap_is_refunded_and_bumped_by_itself() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    priced(&alice);
    fake.pay(&alice.btc_receive().unwrap().address, 1_000_000);
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let tip = fake.tip();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Btc,
                give_amount: "0.002".into(),
                get_amount: "3".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: tip + 12,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    fake.mine(1);
    tick_all(&[&alice]);
    alice.set_utc_offset(0);
    let item = &alice.swaps().unwrap()[0];
    assert!(
        item.status
            .starts_with("Waiting for the other person to lock their KSTD. Refund opens in about"),
        "{}",
        item.status
    );
    assert!(item
        .deadline
        .as_deref()
        .unwrap()
        .starts_with("Keep Keystead open until about"));
    let hold = alice.swap_hold().unwrap();
    assert_eq!(hold.open, 1);
    // The plain file says the same, with no amounts.
    let due = alice.swaps_due().unwrap();
    assert_eq!(due.open, 1);
    assert_eq!(due.act_by.len(), 1);
    // The refund can be mined from block tip + 13; the watcher sends it
    // once the chain is there.
    fake.mine(tip + 13 - fake.tip());
    let notices = tick_all(&[&alice]);
    assert!(titles(&notices).contains(&"Swap: taking your BTC back".to_string()));
    let refund = fake.mempool()[0].clone();
    // It sits unconfirmed for 3 blocks: replaced at a higher fee.
    fake.hold(true);
    fake.mine(3);
    tick_all(&[&alice]);
    let bumped = fake.mempool()[0].clone();
    assert_ne!(
        bumped.compute_txid(),
        refund.compute_txid(),
        "{:?}",
        alice.swaps().unwrap()[0]
    );
    assert!(bumped.output[0].value < refund.output[0].value);
    fake.hold(false);
    fake.mine(1);
    let notices = tick_all(&[&alice]);
    assert!(titles(&notices).contains(&"Swap refunded".to_string()));
    assert_eq!(alice.swaps().unwrap()[0].state, "refunded");
    assert!(alice.swap_hold().is_none());
    assert!(alice.swaps_due().is_none());
}

/// ADR 0090 #4: the same phrase restored elsewhere finds an open swap from
/// the note in its Bitcoin lock, with the other side's amount.
#[test]
fn a_restore_from_the_phrase_finds_an_open_swap() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    let words = ready(&alice);
    alice.dev_mine(1).unwrap();
    priced(&alice);
    fake.pay(&alice.btc_receive().unwrap().address, 1_000_000);
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let tip = fake.tip();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Btc,
                give_amount: "0.002".into(),
                get_amount: "3".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: tip + 40,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    fake.mine(1);

    let elsewhere = tempfile::tempdir().unwrap();
    let restored = core_on(&node, elsewhere.path(), &fake);
    restored.restore_wallet(&words.join(" "), PASSWORD).unwrap();
    restored.set_btc_settings(btc_on(), None).unwrap();
    assert!(restored.swaps().unwrap().is_empty());
    tick_all(&[&restored]);
    let found = restored.swaps().unwrap();
    assert_eq!(found.len(), 1);
    let swap = &found[0];
    assert!(swap.restored);
    assert_eq!(
        (
            swap.role,
            swap.give,
            swap.give_amount.as_str(),
            swap.get_amount.as_str()
        ),
        ("maker", "BTC", "0.002", "3")
    );
    assert_eq!(swap.state, "open");
    // Its new counters start well past the one found (review H1).
    let next = restored.reserve_swap_keys().unwrap().counter;
    assert!(next > a.counter + 100, "{next}");
}

/// At most three swaps open at once (ADR 0089).
#[test]
fn a_fourth_open_swap_is_refused() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    priced(&alice);
    fake.pay(&alice.btc_receive().unwrap().address, 1_000_000);
    alice.btc_sync();
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let terms = |counter: u32, tip: u32| SwapTerms {
        counter,
        maker: true,
        give: Asset::Btc,
        give_amount: "0.0001".into(),
        get_amount: "1".into(),
        their_key: hex::encode(other),
        hash: None,
        our_timeout: tip + 40,
        their_timeout: 10,
        get: None,
    };
    for _ in 0..MAX_OPEN_SWAPS {
        let keys = alice.reserve_swap_keys().unwrap();
        alice
            .start_swap(&Yes, terms(keys.counter, fake.tip()))
            .unwrap();
        // The change comes back confirmed before the next lock.
        fake.mine(1);
        alice.btc_sync();
    }
    let keys = alice.reserve_swap_keys().unwrap();
    let refused = alice
        .start_swap(&Yes, terms(keys.counter, fake.tip()))
        .unwrap_err();
    assert!(refused.contains("At most 3 swaps"), "{refused}");
    assert_eq!(alice.swap_hold().unwrap().open, 3);
}

/// Swap security review S-1 (owner, 2026-12-01): until the mempool watch
/// exists, a taker may give Bitcoin or Litecoin on regtest only; a taker
/// giving KSTD, and every maker, are unchanged.
#[test]
fn a_taker_gives_bitcoin_or_litecoin_on_regtest_only() {
    use crate::swaps::taker_may_give;
    for give in [Asset::Btc, Asset::Ltc] {
        assert!(taker_may_give(Network::Regtest, give).is_ok());
        for network in [Network::Testnet, Network::Mainnet] {
            let why = taker_may_give(network, give).unwrap_err();
            assert!(why.contains("are paused for now"), "{why}");
        }
    }
    for network in [Network::Regtest, Network::Testnet, Network::Mainnet] {
        assert!(taker_may_give(network, Asset::Kstd).is_ok());
    }

    // On a testnet wallet with Bitcoin on: starting as the taker who gives
    // BTC is refused at the gate, before anything else is looked at; as
    // the taker who gives KSTD, or as the maker, the gate lets it through
    // (whatever fails later fails for its own reason).
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Testnet.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &fake);
    ready(&core);
    let terms = |maker: bool, give: Asset| SwapTerms {
        counter: 1,
        maker,
        give,
        give_amount: "1".into(),
        get_amount: "0.001".into(),
        their_key: "02".repeat(33),
        hash: Some("11".repeat(32)),
        our_timeout: 10,
        their_timeout: 40,
        get: None,
    };
    let why = core.start_swap(&Yes, terms(false, Asset::Btc)).unwrap_err();
    assert!(why.contains("are paused for now"), "{why}");
    for (maker, give) in [
        (false, Asset::Kstd),
        (true, Asset::Btc),
        (true, Asset::Kstd),
    ] {
        let why = core.start_swap(&Yes, terms(maker, give)).unwrap_err();
        assert!(!why.contains("are paused for now"), "{why}");
    }
}

/// Review L-1 (owner, 2026-12-01): a taker swap already open, whose own
/// lock isn't sent yet, may send it only as a new swap could start; one
/// whose lock was sent, and every maker, are left alone.
#[test]
fn an_open_taker_swap_locks_bitcoin_or_litecoin_on_regtest_only() {
    use crate::swaps::{may_lock_second, SwapRecord};
    let rec = |maker: bool, give: Asset, locked: bool| SwapRecord {
        counter: 1,
        maker,
        give,
        give_amount: 100_000,
        get_amount: 100_000_000,
        their_key: "02".repeat(33),
        hash: "11".repeat(32),
        our_timeout: 10,
        their_timeout: 40,
        kstd_from: 0,
        btc_from: 0,
        coin: if give == Asset::Kstd {
            Asset::Btc
        } else {
            give
        },
        ltc_from: 0,
        taker_gives_up_at: 0,
        created: 0,
        our_lock_txid: locked.then(|| "aa".repeat(32)),
        spend: None,
        outcome: None,
        restored: false,
        problem: None,
        act_by: None,
        told: Vec::new(),
    };
    for give in [Asset::Btc, Asset::Ltc] {
        // Not locked yet: regtest only.
        assert!(may_lock_second(Network::Regtest, &rec(false, give, false)).is_ok());
        for network in [Network::Testnet, Network::Mainnet] {
            let why = may_lock_second(network, &rec(false, give, false)).unwrap_err();
            assert!(why.contains("are paused for now"), "{why}");
            // Already locked: never touched.
            assert!(may_lock_second(network, &rec(false, give, true)).is_ok());
            // A maker: unchanged.
            assert!(may_lock_second(network, &rec(true, give, false)).is_ok());
        }
    }
    // A taker giving KSTD: unchanged.
    assert!(may_lock_second(Network::Testnet, &rec(false, Asset::Kstd, false)).is_ok());
}

/// ADR 0090 #2: Bitcoin is off by default, refused on mainnet whatever the
/// setting says, and swaps need it.
#[test]
fn bitcoin_is_off_by_default_and_never_on_mainnet() {
    let on = btc_on();
    assert!(btc_allowed(Network::Mainnet, &on, true).is_err());
    assert!(btc_allowed(Network::Testnet, &BtcSettings::default(), false).is_err());
    assert!(btc_allowed(Network::Testnet, &on, false).is_ok());
    assert!(btc_allowed(Network::Regtest, &BtcSettings::default(), true).is_ok());

    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &fake);
    core.create_wallet(PASSWORD).unwrap();
    let status = core.btc_status();
    assert!(status.available && !status.running);
    if std::env::var("KEYSTEAD_BTC").is_err() {
        assert!(!status.enabled);
        assert!(core.reserve_swap_keys().is_err());
        assert!(core.btc_receive().is_err());
    }

    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Mainnet.params()).unwrap();
    let main_dir = tempfile::tempdir().unwrap();
    let mainnet = AppCore::with_environment(
        Node::new(chain).unwrap(),
        main_dir.path().to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    );
    assert!(!mainnet.btc_status().available);
    assert!(mainnet.set_btc_settings(on, None).is_err());
}

/// A payment from someone else is "Not spendable yet" until it is 3 blocks
/// deep (6 on Litecoin), and can't be sent on before: one block can be
/// undone, and the payer then spend the same coins elsewhere.
#[test]
fn a_bitcoin_payment_waits_three_blocks_before_it_can_be_sent_on() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    priced(&alice);
    fake.pay_shallow(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    let status = alice.btc_status();
    assert_eq!(status.spendable, "0");
    assert_eq!(status.confirming, "0.05");
    assert_eq!(status.not_spendable_yet, "0.05");
    assert_eq!(status.confirmations_needed, 3);
    assert_eq!(
        status.confirming_words,
        "received; it can be sent on after 2 more blocks (about 20 minutes), once it is very \
         unlikely to be reversed"
    );
    // History says "Confirming", never "Confirmed", until then.
    assert!(alice.btc_history(10).unwrap()[0].confirming);
    let to = Address::p2wsh(&ScriptBuf::new(), keystead_btc::bitcoin::Network::Regtest).to_string();
    assert!(alice.prepare_btc_send(&to, "0.0001", None).is_err());
    fake.mine(1);
    alice.btc_sync();
    assert_eq!(alice.btc_status().spendable, "0", "2 deep");
    fake.mine(1);
    alice.btc_sync();
    let status = alice.btc_status();
    assert_eq!(
        (status.spendable.as_str(), status.confirming.as_str()),
        ("0.05", "0")
    );
    assert!(alice.prepare_btc_send(&to, "0.0001", None).is_ok());
    assert!(!alice.btc_history(10).unwrap()[0].confirming);
    assert_eq!(alice.btc_status().confirming_words, "");
}

/// KeyPay: a sale in dollars gets an address of its own, priced fresh and
/// rounded up; the customer's payment marks it paid once in a block, and
/// Receive never shows a sale's address.
#[test]
fn a_keypay_sale_is_paid_at_its_own_address() {
    let node = new_node();
    let fake = Fake::default();
    // Blocks stamped around now: KeyPay counts payments from a sale's time.
    fake.0.lock().unwrap().base_time = Some(unix_now() - 3600);
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &fake);
    // Its wallet file, so the addresses handed out survive a lock.
    core.use_btc_file();
    ready(&core);
    assert_eq!(
        core.keypay_total(&["5.10".into(), "4.75".into()]).unwrap(),
        "9.85"
    );
    assert!(core.keypay_total(&["10000.01".into()]).is_err());
    // No price yet: not priced.
    let refused = core.keypay_charge("9.85", "BTC").unwrap_err();
    assert!(refused.contains("no current Bitcoin price"), "{refused}");
    assert!(core.keypay_charge("9.85", "KSTD").is_err());
    // A price over 15 minutes old: not priced either.
    core.observe_btc_price(60_000_000_000, unix_now() - 16 * 60);
    assert!(core.keypay_charge("9.85", "BTC").is_err());
    priced(&core);

    let receive = core.btc_receive().unwrap().address;
    core.btc_sync();
    let sale = core.keypay_charge("9.85", "BTC").unwrap();
    // The light client watches what was handed out when it was built: a
    // new sale address rebuilds it, so its payment is seen (review, H1).
    assert!(lock(&core.btc).as_ref().unwrap().rebuild_due());
    // $9.85 at $60,000: 0.00016416666 BTC, rounded up.
    assert_eq!(sale.amount, "0.00016417");
    assert_eq!(sale.state, "waiting");
    assert_eq!(
        sale.uri,
        format!("bitcoin:{}?amount=0.00016417", sale.address)
    );
    assert_ne!(sale.address, receive);
    let other = core.keypay_charge("1.00", "BTC").unwrap();
    assert_ne!(other.address, sale.address);

    // Someone pays Receive: it moves on, never to a sale's address.
    fake.pay(&receive, 50_000);
    core.btc_sync();
    let next = core.btc_receive().unwrap().address;
    assert!(next != sale.address && next != other.address);
    assert_eq!(
        core.keypay_sale(sale.id).unwrap().state,
        "waiting",
        "not this sale's"
    );

    // Short, then whole.
    fake.pay_shallow(&sale.address, 10_000);
    core.btc_sync();
    let short = core.keypay_sale(sale.id).unwrap();
    assert_eq!(short.state, "short");
    assert_eq!(short.received, "0.0001");
    fake.pay_shallow(&sale.address, 6_417);
    core.btc_sync();
    let paid = core.keypay_sale(sale.id).unwrap();
    assert_eq!(paid.state, "paid");
    assert_eq!(
        paid.spend_words,
        "It can be spent from this wallet after 2 more blocks, about 20 minutes."
    );
    assert_eq!(core.keypay_sale(other.id).unwrap().state, "waiting");

    // Cancelled, the price hold over: never a payment of someone else's.
    let cancelled = core.keypay_cancel(other.id).unwrap();
    assert_eq!(cancelled.state, "cancelled");
    let third = core.keypay_charge("2.00", "BTC").unwrap();
    core.keypay_age(third.id, crate::keypay::HOLD_SECS);
    assert_eq!(core.keypay_sale(third.id).unwrap().state, "expired");

    // Reopened: the sales' addresses stay out of Receive's turn (BDK keeps
    // that mark in memory only; review, M4).
    core.lock_wallet();
    core.unlock(PASSWORD).unwrap();
    core.btc_sync();
    let receive = core.btc_receive().unwrap().address;
    assert!(receive != other.address && receive != third.address);
    fake.pay(&receive, 50_000);
    core.btc_sync();
    let receive = core.btc_receive().unwrap().address;
    assert!(receive != other.address && receive != third.address);
    assert_eq!(
        core.keypay_sale(sale.id).unwrap().state,
        "paid",
        "still known"
    );

    // Three days on, and the wallet synced that many blocks past them, the
    // never-paid addresses go to new sales; the paid one never.
    core.keypay_age(other.id, crate::keypay::REUSE_AFTER_SECS);
    let not_yet = core.keypay_charge("3.00", "BTC").unwrap();
    assert_ne!(not_yet.address, other.address, "not synced past it yet");
    core.keypay_cancel(not_yet.id).unwrap();
    fake.mine(crate::keypay::PayCoin::Btc.reuse_blocks());
    core.btc_sync();
    let reused = core.keypay_charge("3.00", "BTC").unwrap();
    assert_eq!(reused.address, other.address);
    assert!(core.keypay_sale(other.id).is_err(), "the old sale gave way");
    assert_eq!(core.keypay_sale(reused.id).unwrap().state, "waiting");
    core.keypay_age(reused.id, crate::keypay::REUSE_AFTER_SECS);
    core.keypay_age(third.id, crate::keypay::REUSE_AFTER_SECS);
    let next = core.keypay_charge("4.00", "BTC").unwrap();
    assert_ne!(next.address, sale.address);
}

/// At most 15 sale addresses wait unpaid at once, so the run of unused
/// addresses stays shorter than any restore's gap (review, H2).
#[test]
fn keypay_caps_the_sales_waiting_for_payment() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &fake);
    ready_unsynced(&core);
    priced(&core);
    // Not before the wallet has synced this session (review, low 2).
    assert!(core
        .keypay_charge("1.00", "BTC")
        .unwrap_err()
        .contains("still catching up"));
    core.btc_sync();
    for _ in 0..crate::keypay::MAX_UNPAID {
        let sale = core.keypay_charge("1.00", "BTC").unwrap();
        core.keypay_cancel(sale.id).unwrap();
    }
    let refused = core.keypay_charge("1.00", "BTC").unwrap_err();
    assert!(refused.contains("still waiting for payment"), "{refused}");
    // The record lost: the wallet's own count still holds the gap (review,
    // M-a), and so does a record that can't be read just now.
    let file = dir.path().join("wallet").join(crate::keypay::KEYPAY_FILE);
    let file = if file.exists() {
        file
    } else {
        dir.path().join(crate::keypay::KEYPAY_FILE)
    };
    std::fs::remove_file(&file).unwrap();
    // 15 unused so far: one more makes the run MAX_RUN, then no more.
    core.keypay_charge("1.00", "BTC").unwrap();
    std::fs::remove_file(&file).unwrap();
    let refused = core.keypay_charge("1.00", "BTC").unwrap_err();
    assert!(
        refused.contains("addresses are waiting unused"),
        "{refused}"
    );
    std::fs::create_dir(&file).unwrap();
    let refused = core.keypay_charge("1.00", "BTC").unwrap_err();
    assert!(refused.contains("couldn't be read just now"), "{refused}");
}

/// Litecoin sales get the same: their own address, the light client
/// rebuilt to watch it, and kept out of Receive's turn.
#[test]
fn a_keypay_sale_in_litecoin_has_its_own_address() {
    use keystead_btc::{parse_ltc_address, LitecoinNetwork};
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &btc);
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    ready(&core);
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
    core.sync().unwrap();
    core.observe_ltc_price(100_000_000, unix_now());
    let receive = core.ltc_receive().unwrap().address;
    core.ltc_sync();
    let sale = core.keypay_charge("9.85", "LTC").unwrap();
    assert!(sale.uri.starts_with("litecoin:"));
    assert_eq!(sale.amount, "0.0985");
    assert_ne!(sale.address, receive);
    assert!(lock(&core.ltc).as_ref().unwrap().rebuild_due());
    let script = parse_ltc_address(&receive, LitecoinNetwork::Regtest).unwrap();
    ltc.pay_script(script, 1_000_000);
    core.ltc_sync();
    assert_ne!(core.ltc_receive().unwrap().address, sale.address);
}

/// ADR 0090 #11, #12: a BTC send counts in dollars at the wallet's own
/// latest price; without any price it isn't made, and a large one to a new
/// address can only be scheduled. A sent payment can be sped up.
#[test]
fn a_bitcoin_send_follows_the_dollar_rules() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    let to = Address::p2wsh(&ScriptBuf::new(), keystead_btc::bitcoin::Network::Regtest).to_string();
    // No price at all: not made.
    let refused = alice.prepare_btc_send(&to, "0.0001", None).unwrap_err();
    assert!(refused.contains("price"), "{refused}");
    priced(&alice);
    // $6: fine, and shown before anything is sent.
    let small = alice.prepare_btc_send(&to, "0.0001", None).unwrap();
    assert!(!small.needs_wait && small.new_recipient);
    assert_eq!(small.amount, "0.0001");
    // The price is fresh, so nothing is said about it.
    assert_eq!(small.price_note, None);
    let txid = alice.confirm_btc_send(&Yes).unwrap();
    assert_eq!(fake.mempool().len(), 1);
    assert!(alice.btc_left_today().unwrap().unwrap().starts_with("99"));
    // Speeding it up keeps the payment and raises the fee. (A second
    // later: the wallet orders its own unconfirmed payments by when it
    // sent them, in whole seconds.)
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let faster = alice.speed_up_btc_send(&Yes, &txid).unwrap();
    assert_ne!(faster, txid);
    assert_eq!(fake.mempool().len(), 1);
    let history = alice.btc_history(10).unwrap();
    assert!(history.iter().any(|h| h.txid == faster && h.can_speed_up));
    // Once it confirms, the change can be spent again.
    fake.mine(1);
    alice.btc_sync();
    // $600 to a new address: large, so it waits.
    let large = alice.prepare_btc_send(&to, "0.01", None).unwrap();
    assert!(large.needs_wait);
    let scheduled = alice.schedule_btc_send(&to, "0.01").unwrap();
    assert!(!scheduled.ready);
    assert_eq!(alice.btc_scheduled().unwrap().len(), 1);
}

/// Turns every approval down.
struct No;
impl Approver for No {
    fn approve(&self, _: &Approval) -> Result<bool, UserError> {
        Ok(false)
    }
}

/// Review of ADR 0117 #2, L-2: a speed-up's dollar count is given back
/// whenever it isn't sent, and only its own. A second speed-up started
/// while the first's dialog is open is refused (one dialog at a time) and
/// gives its count back; the first, approved, finds its slot taken and
/// sends nothing, and nothing stays counted. A dialog that can't be shown
/// gives the count back at once, and leaves a payment open on the Send
/// review as it was.
#[test]
fn a_speed_up_not_sent_keeps_no_count() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &fake);
    ready(&core);
    core.dev_mine(1).unwrap();
    // One coin for each payment: change isn't spendable until confirmed.
    for _ in 0..3 {
        fake.pay(&core.btc_receive().unwrap().address, 5_000_000);
    }
    core.btc_sync();
    priced(&core);
    core.prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    let txid = core.confirm_btc_send(&Yes).unwrap();
    let left = core.btc_left_today().unwrap();

    // Overlapping: inside the first dialog, a second speed-up of the same
    // payment is prepared (and counted), then refused its own dialog.
    struct Nested<'a>(&'a AppCore, &'a str, std::sync::Mutex<Option<String>>);
    impl Approver for Nested<'_> {
        fn approve(&self, _: &Approval) -> Result<bool, UserError> {
            let second = self.0.speed_up_btc_send(&Yes, self.1).unwrap_err();
            *self.2.lock().unwrap() = Some(second);
            Ok(true)
        }
    }
    let nested = Nested(&core, &txid, std::sync::Mutex::default());
    let first = core.speed_up_btc_send(&nested, &txid).unwrap_err();
    let second = nested.2.lock().unwrap().clone().unwrap();
    assert!(
        second.contains("Another approval is already open"),
        "{second}"
    );
    assert_eq!(first, crate::NOT_SHOWN, "the second took its place");
    assert_eq!(fake.mempool().len(), 1);
    assert_eq!(fake.mempool()[0].compute_txid().to_string(), txid);
    assert_eq!(core.btc_left_today().unwrap(), left, "nothing left counted");

    // No dialog could be shown: the count back at once; the payment open
    // on the Send review stays, and still sends.
    struct Broken;
    impl Approver for Broken {
        fn approve(&self, _: &Approval) -> Result<bool, UserError> {
            Err("the dialog could not open".into())
        }
    }
    core.prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    let with_send = core.btc_left_today().unwrap();
    let refused = core.speed_up_btc_send(&Broken, &txid).unwrap_err();
    assert_eq!(refused, "the dialog could not open");
    assert_eq!(core.btc_left_today().unwrap(), with_send);
    let second_payment = core.confirm_btc_send(&Yes).unwrap();
    assert!(fake
        .mempool()
        .iter()
        .any(|t| t.compute_txid().to_string() == second_payment));

    // Turned down (L-2 review, R-1): the same. Before, a "No" here also
    // dropped the payment open on the Send review.
    core.prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    let with_send = core.btc_left_today().unwrap();
    assert!(core.speed_up_btc_send(&No, &txid).is_err());
    assert_eq!(core.btc_left_today().unwrap(), with_send);
    let third_payment = core.confirm_btc_send(&Yes).unwrap();
    assert!(fake
        .mempool()
        .iter()
        .any(|t| t.compute_txid().to_string() == third_payment));
}

/// ADR 0117 #2: a Litecoin payment this wallet sent can be
/// sped up from History, as Bitcoin's: the user approves the new fee
/// (named in litecoin), the replacement takes the original's place, and
/// it can be sped up again until it confirms. The sealed records of the
/// two coins are kept apart, both ways. The extra fee counts against the
/// dollar limit; a refused approval or a refused broadcast gives it back,
/// a broadcast that times out keeps it (BTC review B-1). The records outlast
/// locking the wallet.
#[test]
fn a_litecoin_payment_is_sped_up_from_history() {
    use keystead_btc::{ltc_address, parse_ltc_address, LitecoinNetwork};
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &btc);
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    // Kept on disk (after `use_ltc_net`, which sets memory), so a lock
    // and unlock keeps the unconfirmed payments.
    core.use_btc_file();
    ready(&core);
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
    core.dev_mine(1).unwrap();
    core.sync().unwrap();
    let address = core.ltc_receive().unwrap().address;
    let script = parse_ltc_address(&address, LitecoinNetwork::Regtest).unwrap();
    ltc.pay_script(script.clone(), 200_000_000);
    // A second coin, for a payment while the first's change is unconfirmed.
    ltc.pay_script(script, 200_000_000);
    core.ltc_sync();
    // $50,000 a litecoin (review of ADR 0117 #2, L-1): each extra fee is
    // many cents, so the limit shown in cents shows it.
    core.observe_ltc_price(50_000_000_000, unix_now());
    let to = ltc_address(
        &ScriptBuf::new_p2wpkh(&keystead_btc::bitcoin::WPubkeyHash::from_byte_array(
            [9; 20],
        )),
        LitecoinNetwork::Regtest,
    )
    .unwrap();
    core.prepare_ltc_send(&to, "0.001", None).unwrap();
    let txid = core.confirm_ltc_send(&Yes).unwrap();
    assert_eq!(ltc.mempool().len(), 1);
    let history = core.ltc_history(10).unwrap();
    assert!(history.iter().any(|h| h.txid == txid && h.can_speed_up));
    let cents = |s: Option<String>| -> u64 { s.unwrap().replace(['.', ','], "").parse().unwrap() };

    // The records are apart, both ways: Bitcoin's speed-up doesn't know a
    // Litecoin payment, nor Litecoin's a Bitcoin one.
    let refused = core.speed_up_btc_send(&Yes, &txid).unwrap_err();
    assert!(refused.contains("no record"), "{refused}");
    btc.pay(&core.btc_receive().unwrap().address, 1_000_000);
    core.btc_sync();
    priced(&core);
    core.prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    let bitcoin_txid = core.confirm_btc_send(&Yes).unwrap();
    let refused = core.speed_up_ltc_send(&Yes, &bitcoin_txid).unwrap_err();
    assert!(refused.contains("no record"), "{refused}");
    assert_eq!(btc.mempool().len(), 1);

    // Turned down at the approval: nothing sent, the count given back.
    struct Check(std::sync::Mutex<String>);
    impl Approver for Check {
        fn approve(&self, a: &Approval) -> Result<bool, UserError> {
            *self.0.lock().unwrap() = format!("{}\n{}", a.title, a.message);
            Ok(false)
        }
    }
    let left = cents(core.btc_left_today().unwrap());
    let check = Check(std::sync::Mutex::default());
    assert!(core.speed_up_ltc_send(&check, &txid).is_err());
    let asked = check.0.lock().unwrap().clone();
    assert!(
        asked.contains("Speed up this Litecoin payment")
            && asked.contains("0.001 LTC")
            && asked.contains(&to),
        "{asked}"
    );
    assert!(!asked.contains("BTC"), "{asked}");
    assert_eq!(ltc.mempool().len(), 1);
    assert_eq!(ltc.mempool()[0].compute_txid().to_string(), txid);
    assert_eq!(cents(core.btc_left_today().unwrap()), left);

    // Refused by every peer: nothing sent, the count given back.
    ltc.0.lock().unwrap().refuse = 1;
    assert!(core.speed_up_ltc_send(&Yes, &txid).is_err());
    assert_eq!(ltc.mempool()[0].compute_txid().to_string(), txid);
    assert_eq!(cents(core.btc_left_today().unwrap()), left);

    // Overlapping (L-2): a second speed-up inside the first's dialog is
    // refused its own; the first finds its slot taken. Nothing sent, and
    // nothing left counted.
    struct Nested<'a>(&'a AppCore, &'a str);
    impl Approver for Nested<'_> {
        fn approve(&self, _: &Approval) -> Result<bool, UserError> {
            let second = self.0.speed_up_ltc_send(&Yes, self.1).unwrap_err();
            assert!(
                second.contains("Another approval is already open"),
                "{second}"
            );
            Ok(true)
        }
    }
    let first = core
        .speed_up_ltc_send(&Nested(&core, &txid), &txid)
        .unwrap_err();
    assert_eq!(first, crate::NOT_SHOWN);
    assert_eq!(ltc.mempool()[0].compute_txid().to_string(), txid);
    assert_eq!(cents(core.btc_left_today().unwrap()), left);

    // Approved (a second later: unconfirmed payments are ordered by when
    // they were sent, in whole seconds): replaced, to the same address,
    // the extra fee counted.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let faster = core.speed_up_ltc_send(&Yes, &txid).unwrap();
    assert_ne!(faster, txid);
    assert_eq!(ltc.mempool().len(), 1);
    assert_eq!(ltc.mempool()[0].compute_txid().to_string(), faster);
    assert_eq!(btc.mempool().len(), 1, "Bitcoin's payment is untouched");
    let after_one = cents(core.btc_left_today().unwrap());
    assert!(
        after_one < left,
        "the extra fee counts: {after_one} vs {left}"
    );
    let history = core.ltc_history(10).unwrap();
    assert!(history.iter().any(|h| h.txid == faster && h.can_speed_up));

    // Again, from the replacement's own record, and no peer asks in time:
    // sent all the same, its count kept (BTC review B-1).
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    ltc.0.lock().unwrap().time_out = 1;
    let fastest = core
        .speed_up_ltc_send(&Yes, &faster)
        .expect("a timeout is not a failure");
    assert!(cents(core.btc_left_today().unwrap()) < after_one);

    // Locked and opened again: the sealed record is still there.
    core.lock_wallet();
    core.unlock(PASSWORD).unwrap();
    core.ltc_sync();
    let history = core.ltc_history(10).unwrap();
    assert!(
        history.iter().any(|h| h.txid == fastest && h.can_speed_up),
        "{history:?}"
    );

    // Turned down with a payment open on the Send review: that payment
    // stays, counted, and still sends (L-2 review, R-1, R-2).
    core.prepare_ltc_send(&to, "0.001", None).unwrap();
    let with_send = cents(core.btc_left_today().unwrap());
    assert!(core.speed_up_ltc_send(&No, &fastest).is_err());
    assert_eq!(cents(core.btc_left_today().unwrap()), with_send);
    let second_payment = core.confirm_ltc_send(&Yes).unwrap();
    assert!(ltc
        .mempool()
        .iter()
        .any(|t| t.compute_txid().to_string() == second_payment));

    // A peer takes it, and it confirms: no more speeding up.
    ltc.mine(1);
    core.ltc_sync();
    let history = core.ltc_history(10).unwrap();
    assert!(history
        .iter()
        .any(|h| h.txid == fastest && h.confirmations > 0));
    assert!(history.iter().all(|h| !h.can_speed_up));
    assert!(core.speed_up_ltc_send(&Yes, &fastest).is_err());
}

/// LTC review M-4: while a Litecoin restore checks history from the
/// SegWit checkpoint, its status says how far it has got, in words and as
/// numbers the screens put in the user's language; Bitcoin's never does.
#[test]
fn ltc_restore_shows_its_progress() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &btc);
    ltc.0.lock().unwrap().restoring = Some((1_500_000, 3_201_407));
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    ready(&core);
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.sync, "starting");
    assert_eq!(
        status.restoring,
        Some(crate::btc::Restoring {
            block: 1_500_000,
            of: 3_201_407
        })
    );
    assert!(
        status
            .sync_words
            .starts_with("Restoring Litecoin history: block 1,500,000 of 3,201,407."),
        "{}",
        status.sync_words
    );
    assert_eq!(core.btc_status().restoring, None);
    // Done: the usual words, and no progress.
    ltc.0.lock().unwrap().restoring = None;
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.sync, "ok");
    assert_eq!(status.restoring, None);
}

/// LTC review R-3: after a restore stops as stuck, the problem shows;
/// once the next client's restore gets further than where it was first
/// seen, its progress shows again instead of the old problem.
#[test]
fn ltc_restore_progress_replaces_an_old_problem() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = ltc_core(&node, dir.path(), &btc, &ltc);
    ready(&core);
    ltc_on(&core);
    ltc.0.lock().unwrap().sync_error = Some("Litecoin peers kept sending history".into());
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.sync, "problem");
    assert!(status.sync_words.contains("kept sending history"));
    // The next client starts its crossing: first seen, the problem stays.
    ltc.0.lock().unwrap().restoring = Some((1_300_000, 3_201_407));
    core.ltc_sync();
    assert_eq!(core.ltc_status().sync, "problem");
    // It gets further: its progress shows.
    ltc.0.lock().unwrap().restoring = Some((1_302_000, 3_201_407));
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.sync, "starting");
    assert!(
        status
            .sync_words
            .starts_with("Restoring Litecoin history: block 1,302,000 of 3,201,407."),
        "{}",
        status.sync_words
    );
}

/// LTC review R-2: while the light client finds this computer's clock
/// wrong, Litecoin says so in plain words, whatever else it would show.
#[test]
fn ltc_says_when_the_clock_looks_wrong() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = ltc_core(&node, dir.path(), &btc, &ltc);
    ready(&core);
    ltc_on(&core);
    ltc.0.lock().unwrap().restoring = Some((1_300_000, 3_201_407));
    ltc.0.lock().unwrap().clock_wrong = true;
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.sync, "problem");
    assert_eq!(status.sync_words, crate::ltc::LTC_CLOCK_WRONG);
    assert!(status.sync_words.contains("clock looks wrong"));
    // Put right: the progress again.
    ltc.0.lock().unwrap().clock_wrong = false;
    core.ltc_sync();
    assert_eq!(core.ltc_status().sync, "starting");
}

/// Phase 8 L4: Litecoin beside Bitcoin, off until turned on, receiving at
/// its own addresses, and paying under the dollar limit at litecoin's own
/// price (refused before there is one). A Bitcoin address is refused.
#[test]
fn litecoin_receives_and_sends_at_its_own_price() {
    use keystead_btc::{ltc_address, parse_ltc_address, LitecoinNetwork};
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &btc);
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    ready(&core);
    assert!(!core.ltc_status().enabled);
    assert!(core.ltc_receive().is_err());
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
    // The safety clock runs on the KSTD chain's time.
    core.dev_mine(1).unwrap();
    core.sync().unwrap();

    let address = core.ltc_receive().unwrap().address;
    assert!(address.starts_with("rltc1"), "{address}");
    let script = parse_ltc_address(&address, LitecoinNetwork::Regtest).unwrap();
    ltc.pay_script(script, 200_000_000);
    core.ltc_sync();
    let status = core.ltc_status();
    assert_eq!(status.confirmations_needed, 6);
    assert_eq!(status.spendable, "2");
    assert_eq!(status.sync, "ok");
    assert_eq!(
        core.btc_status().spendable,
        "0",
        "Bitcoin's wallet is apart"
    );

    let to = ltc_address(
        &ScriptBuf::new_p2wpkh(&keystead_btc::bitcoin::WPubkeyHash::from_byte_array(
            [9; 20],
        )),
        LitecoinNetwork::Regtest,
    )
    .unwrap();
    // A bitcoin price alone doesn't value litecoin.
    core.observe_btc_price(60_000_000_000, unix_now());
    assert!(core.prepare_ltc_send(&to, "0.1", None).is_err());
    core.observe_ltc_price(100_000_000, unix_now());
    let preview = core.prepare_ltc_send(&to, "0.1", None).unwrap();
    assert_eq!(preview.amount, "0.1");
    assert!(preview.new_recipient && !preview.needs_wait);
    core.confirm_ltc_send(&Yes).unwrap();
    assert_eq!(ltc.mempool().len(), 1);
    assert!(btc.mempool().is_empty());
    // Mined: the change can be spent again.
    ltc.mine(1);
    core.ltc_sync();
    // $100 a litecoin: 1 LTC is small enough to go without the wait.
    let big = core.prepare_ltc_send(&to, "1", None).unwrap();
    assert!(!big.needs_wait);
    core.cancel_ltc_send();

    // A Bitcoin address is refused, in plain words.
    let btc_address = core.btc_receive().unwrap().address;
    let refused = core
        .prepare_ltc_send(&btc_address, "0.1", None)
        .unwrap_err();
    assert!(refused.contains("Bitcoin address"), "{refused}");

    let history = core.ltc_history(10).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|h| !h.can_speed_up));

    // The app passes Bitcoin's wallet to Litecoin's sign-off (review of
    // L4, M1): bitcoin spent today from another computer with the same
    // phrase stops a litecoin payment that was fine a moment ago.
    assert!(core.prepare_ltc_send(&to, "0.1", None).is_ok());
    core.cancel_ltc_send();
    let btc_address = core.btc_receive().unwrap().address;
    btc.pay(&btc_address, 10_000_000);
    core.btc_sync();
    {
        let mut side = lock(&core.btc);
        let wallet = &mut side.as_mut().unwrap().wallet;
        let coin = wallet.transactions()[0].txid;
        let elsewhere = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(coin, 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value: Sats::from_sat(9_990_000),
                script_pubkey: ScriptBuf::new_op_return([1u8; 4]),
            }],
        };
        wallet.record_broadcast(elsewhere, unix_now()).unwrap();
    }
    let refused = core.prepare_ltc_send(&to, "0.1", None).unwrap_err();
    assert!(refused.contains("limit"), "{refused}");
}

/// Phase 8 S2: SOL is off until turned on; then Receive gives this
/// wallet's own standard address, and before any server has answered the
/// status says so and claims no balance.
#[test]
fn sol_receives_at_the_wallets_own_address() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    ready(&core);
    let off = core.sol_status();
    assert!(off.available && !off.enabled && !off.running);
    assert!(core.sol_receive().is_err());
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    let status = core.sol_status();
    assert!(status.enabled && status.running);
    assert_eq!((status.sync, status.spendable.as_str()), ("starting", "0"));
    assert_eq!(status.network, "localnet");
    let address = core.sol_receive().unwrap().address;
    let want = core
        .with_wallet(|active| active.wallet.sol_address().map_err(say))
        .unwrap();
    assert_eq!(address, want.to_string());
    assert!(keystead_sol::parse_address(&address).unwrap().is_on_curve());
}

/// A Solana node for tests: on its own (local) network, every account
/// empty unless told, and it takes any payment whose signature verifies,
/// answering with its id. What it was sent is kept.
#[derive(Clone, Default)]
struct FakeSol(Arc<Mutex<Vec<Vec<u8>>>>, Arc<Mutex<bool>>);

fn unbase64(text: &str) -> Vec<u8> {
    let value = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            _ => 63,
        }
    };
    let mut out = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let pad = chunk.iter().filter(|c| **c == b'=').count();
        let n = chunk.iter().fold(0u32, |n, c| {
            (n << 6) | if *c == b'=' { 0 } else { value(*c) }
        });
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    out
}

impl keystead_sol::Transport for FakeSol {
    fn post(&self, _url: &str, body: &[u8]) -> Result<Vec<u8>, keystead_sol::RpcError> {
        let v: serde_json::Value = serde_json::from_slice(body).unwrap();
        let result = match v["method"].as_str().unwrap() {
            "getGenesisHash" => serde_json::json!("4kzF1oqnTNTA6qFpRsYuzNNfTjMKSsEUFaaRphUSV3m5"),
            "getBalance" => serde_json::json!({ "context": { "slot": 1 }, "value": 0 }),
            "getMinimumBalanceForRentExemption" => serde_json::json!(650_240),
            "getLatestBlockhash" => serde_json::json!({
                "context": { "slot": 1 },
                "value": { "blockhash": "11111111111111111111111111111112", "lastValidBlockHeight": 9 }
            }),
            "sendTransaction" if *self.1.lock().unwrap() => {
                // Refuses, as a busy or hostile server might, after
                // receiving it.
                return Ok(
                    br#"{"jsonrpc":"2.0","error":{"code":-32005,"message":"busy"},"id":1}"#
                        .to_vec(),
                );
            }
            "sendTransaction" => {
                let tx = unbase64(v["params"][0].as_str().unwrap());
                // One signature, then the message; the sender is the first key.
                let (sig, message) = (&tx[1..65], &tx[65..]);
                let sender: [u8; 32] = message[4..36].try_into().unwrap();
                ed25519_dalek::VerifyingKey::from_bytes(&sender)
                    .unwrap()
                    .verify_strict(
                        message,
                        &ed25519_dalek::Signature::from_bytes(sig.try_into().unwrap()),
                    )
                    .unwrap();
                self.0.lock().unwrap().push(tx.clone());
                serde_json::json!(keystead_sol::rpc::base58_id(sig))
            }
            other => panic!("unexpected {other}"),
        };
        Ok(
            serde_json::to_vec(&serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                .unwrap(),
        )
    }
}

/// Phase 8 S3: a SOL payment, end to end on a fake node. Refused before a
/// SOL price (a bitcoin price doesn't value SOL); then counted, approved,
/// signed with a fresh blockhash and taken by the node; less than the rent
/// minimum to an empty account refused; a large one waits.
#[test]
fn sol_pays_under_the_dollar_limit_after_approval() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSol::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    core.dev_mine(1).unwrap();
    core.sync().unwrap();
    core.set_sol_reading(keystead_sol::BalanceReading {
        lamports: 10_000_000_000,
        rent_min: 650_240,
        agreeing: 2,
        disagreement: false,
    });
    let to = keystead_sol::SolKeypair::from_seed(&[5; 64])
        .address()
        .to_string();

    core.observe_btc_price(60_000_000_000, unix_now());
    assert!(
        core.prepare_sol_send(&to, "0.1").is_err(),
        "no SOL price yet"
    );
    core.observe_sol_price(100_000_000, unix_now());
    let preview = core.prepare_sol_send(&to, "0.1").unwrap();
    assert_eq!(
        (
            preview.amount.as_str(),
            preview.fee.as_str(),
            preview.total.as_str()
        ),
        ("0.1", "0.000005", "0.100005")
    );
    assert!(preview.new_recipient && !preview.needs_wait && preview.warning.is_none());
    let id = core.confirm_sol_send(&Yes).unwrap();
    let sent = sol.0.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        1,
        "sent once (one operator: the user's own node)"
    );
    assert_eq!(keystead_sol::rpc::base58_id(&sent[0][1..65]), id);
    // Paid the amount shown to the address shown.
    let message = &sent[0][65..];
    assert_eq!(
        &message[36..68],
        keystead_sol::parse_address(&to).unwrap().as_bytes()
    );
    assert_eq!(&message[message.len() - 8..], 100_000_000u64.to_le_bytes());

    // The balance seen before the payment can't be spent again until the
    // servers are asked anew (review of S3, M1).
    let stale = core.prepare_sol_send(&to, "0.1").unwrap_err();
    assert!(stale.contains("hasn't been checked"), "{stale}");
    core.set_sol_reading(keystead_sol::BalanceReading {
        lamports: 9_899_995_000,
        rent_min: 650_240,
        agreeing: 2,
        disagreement: false,
    });

    // Less than the rent minimum to an empty account: refused, plainly.
    let refused = core.prepare_sol_send(&to, "0.0001").unwrap_err();
    assert!(refused.contains("empty"), "{refused}");
    // $700 to a new address: it waits.
    let big = core.prepare_sol_send(&to, "7").unwrap();
    assert!(big.needs_wait);
    let scheduled = core.schedule_sol_send(&to, "7").unwrap();
    assert_eq!(scheduled.amount, "7");
    assert_eq!(core.sol_scheduled().unwrap().len(), 1);
    // A bitcoin address isn't a SOL one.
    let btc = core.btc_receive().unwrap().address;
    assert!(core.prepare_sol_send(&btc, "0.1").is_err());

    // A send the servers don't confirm may still be out (review of S3,
    // H1): it stays counted, and the user is told to check.
    *sol.1.lock().unwrap() = true;
    core.prepare_sol_send(&to, "0.2").unwrap();
    let counted = core.btc_left_today().unwrap();
    let unsure = core.confirm_sol_send(&Yes).unwrap_err();
    assert!(unsure.contains("may still go through"), "{unsure}");
    assert_eq!(core.btc_left_today().unwrap(), counted, "not given back");
}

/// A Solana node with a history (the user's own node: trusted alone): the
/// transactions it lists, what each did, and one it can't describe.
#[derive(Clone, Default)]
struct FakeSolHistory(Arc<Mutex<FakeSolHistoryState>>);

#[derive(Default)]
struct FakeSolHistoryState {
    ours: String,
    /// Newest first: (signature byte, slot).
    listed: Vec<(u8, u64)>,
    /// Signature bytes whose transaction comes back unreadable.
    broken: Vec<u8>,
    asked_for: Vec<String>,
    /// The balance, in lamports (1 SOL when 0).
    lamports: u64,
    /// How many times the newest page was asked for.
    pages: usize,
    /// How many times a page further back was asked for.
    older: usize,
    /// The list can't be had (the server is down for it).
    down: bool,
}

impl FakeSolHistory {
    fn transaction(&self, sig: u8, ours: &str) -> serde_json::Value {
        let key = |b: u8| keystead_sol::rpc::base58_id(&[b; 32]);
        let mut data = 2u32.to_le_bytes().to_vec();
        data.extend_from_slice(&500_000_000u64.to_le_bytes());
        let transfer = serde_json::json!({ "programIdIndex": 2, "accounts": [0, 1], "data": keystead_sol::rpc::base58_id(&data) });
        // Byte 3: an exchange's withdrawal with a memo. Byte 4: a program
        // call that moves money too ("Other Solana activity").
        let (keys, instructions) = match sig {
            3 => (
                vec![
                    key(9),
                    ours.to_string(),
                    "11111111111111111111111111111111".into(),
                    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".into(),
                ],
                vec![
                    transfer,
                    serde_json::json!({ "programIdIndex": 3, "accounts": [], "data": "3vQB7B6MrGQZaxCuFg4oh" }),
                ],
            ),
            4 => (
                vec![
                    key(9),
                    ours.to_string(),
                    "11111111111111111111111111111111".into(),
                    key(42),
                ],
                vec![
                    transfer,
                    serde_json::json!({ "programIdIndex": 3, "accounts": [0, 1], "data": "" }),
                ],
            ),
            _ => (
                vec![
                    key(9),
                    ours.to_string(),
                    "11111111111111111111111111111111".into(),
                ],
                vec![transfer],
            ),
        };
        let n = keys.len();
        let mut pre = vec![9_000_000_000u64, 0];
        let mut post = vec![8_499_995_000u64, 500_000_000];
        pre.resize(n, 1);
        post.resize(n, 1);
        serde_json::json!({
            "slot": 10, "blockTime": 1_793_319_657u64,
            "meta": { "err": null, "fee": 5_000, "preBalances": pre, "postBalances": post },
            "transaction": { "message": { "accountKeys": keys, "instructions": instructions } }
        })
    }
}

impl keystead_sol::Transport for FakeSolHistory {
    fn post(&self, _url: &str, body: &[u8]) -> Result<Vec<u8>, keystead_sol::RpcError> {
        let v: serde_json::Value = serde_json::from_slice(body).unwrap();
        let mut state = self.0.lock().unwrap();
        if state.down && v["method"] == "getSignaturesForAddress" {
            return Err(keystead_sol::RpcError::Unreachable);
        }
        let result = match v["method"].as_str().unwrap() {
            "getGenesisHash" => serde_json::json!("4kzF1oqnTNTA6qFpRsYuzNNfTjMKSsEUFaaRphUSV3m5"),
            "getBalance" => {
                let lamports = if state.lamports == 0 {
                    1_000_000_000
                } else {
                    state.lamports
                };
                serde_json::json!({ "context": { "slot": 1 }, "value": lamports })
            }
            "getMinimumBalanceForRentExemption" => serde_json::json!(650_240),
            "getSignaturesForAddress" => {
                // Newest first, from below `before` if given, at most `limit`.
                let id = |b: u8| keystead_sol::rpc::base58_id(&[b; 64]);
                let from = match v["params"][1]["before"].as_str() {
                    Some(before) => {
                        state.older += 1;
                        state
                            .listed
                            .iter()
                            .position(|(b, _)| id(*b) == before)
                            .map_or(state.listed.len(), |i| i + 1)
                    }
                    None => {
                        state.pages += 1;
                        0
                    }
                };
                let limit = v["params"][1]["limit"].as_u64().unwrap_or(1000) as usize;
                serde_json::Value::Array(
                    state
                        .listed
                        .iter()
                        .skip(from)
                        .take(limit)
                        .map(|(b, slot)| {
                            serde_json::json!({
                                "signature": keystead_sol::rpc::base58_id(&[*b; 64]),
                                "slot": slot, "blockTime": 1_793_319_657u64, "err": null
                            })
                        })
                        .collect(),
                )
            }
            "getTransaction" => {
                let id = v["params"][0].as_str().unwrap().to_string();
                state.asked_for.push(id.clone());
                let sig = (0..=u8::MAX)
                    .find(|b| keystead_sol::rpc::base58_id(&[*b; 64]) == id)
                    .unwrap();
                if state.broken.contains(&sig) {
                    serde_json::json!({ "meta": null })
                } else {
                    let ours = state.ours.clone();
                    self.transaction(sig, &ours)
                }
            }
            other => panic!("unexpected {other}"),
        };
        Ok(
            serde_json::to_vec(&serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                .unwrap(),
        )
    }
}

/// Phase 8: the SOL history. Every transaction keeps its amount (a memo
/// keeps it a plain transfer; a program call is "Other Solana activity");
/// each is asked for once and kept; a server that can't describe one gets
/// the balance's own words, and what was agreed stays shown.
#[test]
fn sol_history_shows_every_amount_and_says_when_it_couldnt_check() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSolHistory::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    {
        let mut state = sol.0.lock().unwrap();
        state.ours = core.sol_receive().unwrap().address;
        state.listed = vec![(4, 12), (3, 11), (2, 10)];
    }
    let before = core.sol_history(50);
    assert_eq!((before.sync, before.items.len()), ("starting", 0));

    core.sol_tick();
    let history = core.sol_history(50);
    assert_eq!(history.sync, "ok");
    assert_eq!(history.sync_words, "Checked by your own Solana node.");
    assert!(!history.incomplete);
    let rows: Vec<(&str, &str, bool)> = history
        .items
        .iter()
        .map(|i| (i.received.as_str(), i.sent.as_str(), i.other))
        .collect();
    assert_eq!(
        rows,
        [("0.5", "0", true), ("0.5", "0", false), ("0.5", "0", false)]
    );
    // Received: the sender paid the fee, so none is shown as ours.
    assert_eq!(history.items[0].fee, None);
    assert!(history.notes.is_empty());

    // The full history (CSV) carries them, each with its amount.
    let csv = dir.path().join("history.csv");
    let saved = core.export_history_csv(&csv).unwrap();
    assert!(
        !saved.left_out.iter().any(|w| w.starts_with("Solana:")),
        "{:?}",
        saved.left_out
    );
    let file = std::fs::read_to_string(&csv).unwrap();
    assert_eq!(file.matches(",SOL,").count(), 3);
    assert!(file.contains(",SOL,received (other Solana activity),0.5,,"));
    assert_eq!(file.matches(",SOL,received,0.5,,").count(), 2);

    // Kept: the next refresh asks only for what is new.
    {
        let mut state = sol.0.lock().unwrap();
        state.listed.insert(0, (5, 13));
        state.broken.push(5);
        state.asked_for.clear();
    }
    core.sol_history_due();
    core.sol_tick();
    assert_eq!(
        sol.0.lock().unwrap().asked_for,
        [keystead_sol::rpc::base58_id(&[5u8; 64])]
    );
    let history = core.sol_history(50);
    assert_eq!(history.sync, "problem");
    assert_eq!(
        history.sync_words,
        "Your SOL history couldn't be checked: not enough Solana servers answered (0 of 1 needed). It will be tried again."
    );
    assert_eq!(history.items.len(), 3, "what was agreed stays shown");
    assert!(history.incomplete);
    // The CSV still has them, and says what it couldn't check.
    let saved = core.export_history_csv(&csv).unwrap();
    assert!(saved
        .left_out
        .iter()
        .any(|w| w.starts_with("Solana: Your SOL history couldn't be checked")));
    assert_eq!(
        std::fs::read_to_string(&csv)
            .unwrap()
            .matches(",SOL,")
            .count(),
        3
    );

    // The kept history survives a restart of SOL (a lock and unlock).
    core.set_sol_settings(SolSettings { enabled: false })
        .unwrap();
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    assert_eq!(core.sol_history(50).items.len(), 3);
    assert_eq!(core.sol_history(2).items.len(), 2);
}

/// A payment moves the balance, and its history row follows within about
/// a minute rather than at the next 5-minute refresh. A balance that keeps
/// moving costs at most one history refresh a minute.
#[test]
fn a_moved_sol_balance_brings_the_history_forward_at_most_once_a_minute() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSolHistory::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    {
        let mut state = sol.0.lock().unwrap();
        state.ours = core.sol_receive().unwrap().address;
        state.listed = vec![(1, 9)];
    }
    core.sol_tick();
    assert_eq!(core.sol_history(50).items.len(), 1);
    let pages = || sol.0.lock().unwrap().pages;
    assert_eq!(pages(), 1);

    // Nothing moved: the next balance check doesn't bring it forward.
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(pages(), 1);

    // A payment arrives: the balance sees it first.
    {
        let mut state = sol.0.lock().unwrap();
        state.listed.insert(0, (2, 10));
        state.lamports = 1_500_000_000;
    }
    core.sol_age(30);
    core.sol_tick();
    // Its row follows at the next tick a minute after the last refresh
    // (here already past).
    assert_eq!(pages(), 2);
    assert_eq!(core.sol_history(50).items.len(), 2);

    // A balance that keeps moving: one refresh a minute, no more.
    sol.0.lock().unwrap().lamports = 2_000_000_000;
    core.sol_age(30);
    core.sol_tick();
    assert_eq!(pages(), 2, "half a minute since the last");
    sol.0.lock().unwrap().lamports = 1_500_000_000;
    core.sol_age(30);
    core.sol_tick();
    assert_eq!(pages(), 3, "a minute since the last");
    core.sol_age(30);
    core.sol_tick();
    assert_eq!(pages(), 3, "settled");
    core.sol_age(30);
    core.sol_tick();
    assert_eq!(pages(), 3, "settled: back to every 5 minutes");

    // Moved yet again: two early refreshes between full ones, no more.
    sol.0.lock().unwrap().lamports = 1_000_000_000;
    core.sol_age(30);
    core.sol_tick();
    assert_eq!(pages(), 3, "a third early one waits for the full refresh");
    core.sol_age(crate::sol_history::HISTORY_SECS);
    core.sol_tick();
    assert_eq!(pages(), 4);
    // The full one starts the count again.
    sol.0.lock().unwrap().lamports = 1_500_000_000;
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(pages(), 5);
}

/// An early refresh asks for the newest page and reads what's new, and
/// nothing further back: a payment of a lamport can't make the wallet page
/// through the history every minute (review, M1).
#[test]
fn an_early_sol_refresh_reads_nothing_further_back() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSolHistory::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    {
        let mut state = sol.0.lock().unwrap();
        state.ours = core.sol_receive().unwrap().address;
        // More than a page: the rest is further back.
        state.listed = (1..=120u8).rev().map(|b| (b, u64::from(b) + 100)).collect();
    }
    // Full refreshes read the newest page and start further back.
    for _ in 0..3 {
        core.sol_history_due();
        core.sol_tick();
    }
    let older = || sol.0.lock().unwrap().older;
    let before = older();
    assert!(before > 0);

    sol.0.lock().unwrap().lamports = 2_000_000_000;
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(sol.0.lock().unwrap().pages, 4, "the early refresh ran");
    assert_eq!(older(), before, "and read nothing further back");
    // A full one does.
    core.sol_age(crate::sol_history::HISTORY_SECS);
    core.sol_tick();
    assert!(older() > before);
}

/// The early refresh stays due when the list couldn't be had (review, L3),
/// and our own payment brings it too, though the reading after a payment
/// starts afresh (review, L2).
#[test]
fn a_sol_payment_shows_early_even_after_a_failed_refresh_or_our_own_send() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSolHistory::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    {
        let mut state = sol.0.lock().unwrap();
        state.ours = core.sol_receive().unwrap().address;
        state.listed = vec![(1, 9)];
    }
    core.sol_tick();
    let rows = || core.sol_history(50).items.len();
    assert_eq!(rows(), 1);

    // A payment arrives, but the list can't be had just then.
    {
        let mut state = sol.0.lock().unwrap();
        state.listed.insert(0, (2, 10));
        state.lamports = 1_500_000_000;
        state.down = true;
    }
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(rows(), 1);
    assert_eq!(core.sol_history(50).sync, "problem");
    // A minute on, it is asked for again rather than in 5 minutes.
    sol.0.lock().unwrap().down = false;
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(rows(), 2);

    // Our own payment: the reading after it starts afresh, and still tells
    // that the balance moved.
    core.sol_age(crate::sol_history::HISTORY_SECS);
    core.sol_tick();
    core.sol_payment_out();
    {
        let mut state = sol.0.lock().unwrap();
        state.listed.insert(0, (3, 11));
        state.lamports = 1_000_000_000;
    }
    core.sol_age(60);
    core.sol_tick();
    assert_eq!(rows(), 3);
}

/// `sol_history.json` is plain, as `wallet.db` and `btc.db` are, so anyone
/// with the folder can change it. It is display-only: a planted payment in
/// it changes what's listed and nothing else (not the balance, the daily
/// limit, or what a send would do).
#[test]
fn a_tampered_sol_history_changes_only_what_is_listed() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let sol = FakeSolHistory::default();
    let fake = sol.clone();
    core.use_sol_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_sol::Transport>
    }));
    ready(&core);
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    {
        let mut state = sol.0.lock().unwrap();
        state.ours = core.sol_receive().unwrap().address;
        state.listed = vec![(2, 10), (1, 9)];
    }
    core.dev_mine(1).unwrap();
    core.sync().unwrap();
    core.sol_tick();
    core.observe_btc_price(60_000_000_000, unix_now());
    core.observe_sol_price(100_000_000, unix_now());
    let to = keystead_sol::SolKeypair::from_seed(&[5; 64])
        .address()
        .to_string();
    let everything_but_the_list = || {
        let status = core.sol_status();
        let safety = core.safety_info().unwrap();
        let preview = core.prepare_sol_send(&to, "0.2");
        core.cancel_sol_send();
        (status, safety, preview)
    };
    let before = everything_but_the_list();
    assert_eq!(before.0.spendable, "0.99934976");
    assert!(before.2.is_ok(), "{:?}", before.2);
    assert_eq!(core.sol_history(50).items[0].received, "0.5");

    // The file is sealed at rest (ADR 0122): a plain one put in its
    // place is set aside, never shown.
    let name = crate::sol_history::HISTORY_FILE;
    let path = dir.path().join(name);
    let sealed = std::fs::read(&path).unwrap();
    assert_ne!(sealed.first(), Some(&b'{'), "kept sealed");
    std::fs::write(&path, br#"{"address":"planted","seen":[]}"#).unwrap();
    core.set_sol_settings(SolSettings { enabled: false })
        .unwrap();
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    assert!(std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with("sol_history.json.plain-")));
    core.sol_tick();
    assert_eq!(core.sol_history(50).items[0].received, "0.5", "refetched");
    assert_eq!(everything_but_the_list(), before, "nothing else moved");

    // Tampered by someone who has the seed (the only way past the seal):
    // one payment made huge, another turned into a large payment out, both
    // consistent enough to be taken. Still only the list changes.
    let file = core
        .with_wallet(|a| {
            Ok(crate::history_file::HistoryFile::new(
                dir.path(),
                a.wallet.at_rest(),
                a.wallet.history_sealed(),
            ))
        })
        .unwrap();
    let crate::history_file::Read::Contents(bytes) =
        file.read(name, keystead_wallet_core::at_rest::MAX_HISTORY_LEN)
    else {
        panic!("the kept history reads back");
    };
    let mut kept: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    kept["seen"][0]["received"] = serde_json::json!(9_000_000_000_000u64);
    kept["seen"][1]["received"] = serde_json::json!(0);
    kept["seen"][1]["sent"] = serde_json::json!(5_000_000_000_000u64);
    file.write(name, &serde_json::to_vec(&kept).unwrap())
        .unwrap();
    // Read again as SOL restarts, then refreshed from the servers.
    core.set_sol_settings(SolSettings { enabled: false })
        .unwrap();
    core.set_sol_settings(SolSettings { enabled: true })
        .unwrap();
    core.sol_tick();

    let shown = core.sol_history(50);
    assert_eq!(shown.items[0].received, "9000", "the list shows the file");
    assert_eq!(shown.items[1].sent, "5000");
    assert_eq!(everything_but_the_list(), before, "nothing else moved");
}

/// An Ethereum node for tests, behind all three default providers: on
/// Sepolia, 10 ETH and 50 USDC in every account at every block, no code
/// anywhere, and it takes any payment (answering with its Keccak-256 id)
/// unless told to refuse. What it was sent is kept.
#[derive(Clone, Default)]
struct FakeEth {
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    refuse: Arc<Mutex<bool>>,
}

impl keystead_eth::Transport for FakeEth {
    fn post(&self, _url: &str, body: &[u8]) -> Result<Vec<u8>, keystead_eth::RpcError> {
        use sha3::Digest;
        let v: serde_json::Value = serde_json::from_slice(body).unwrap();
        let p = &v["params"];
        let block = |n: u8, base: bool| {
            let mut b = serde_json::json!({
                "number": format!("{n:#x}"),
                "hash": format!("0x{}", format!("{n:02x}").repeat(32)),
            });
            if base {
                b["baseFeePerGas"] = serde_json::json!("0x11");
            }
            b
        };
        let result = match v["method"].as_str().unwrap() {
            "eth_chainId" => serde_json::json!("0xaa36a7"),
            "eth_getBlockByNumber" => match p[0].as_str().unwrap() {
                "finalized" | "0x9" => block(9, false),
                _ => block(11, true),
            },
            "eth_blockNumber" => serde_json::json!("0xb"),
            // 10 ETH.
            "eth_getBalance" => serde_json::json!("0x8ac7230489e80000"),
            // Nothing sent here is ever mined in this test.
            "eth_getTransactionCount" => serde_json::json!("0x0"),
            // 50 USDC.
            "eth_call" => serde_json::json!(format!("0x{:064x}", 50_000_000u64)),
            "eth_maxPriorityFeePerGas" => serde_json::json!("0x33"),
            "eth_getCode" => serde_json::json!("0x"),
            // No USDC payments, and nothing mined (the history).
            "eth_getLogs" => serde_json::json!([]),
            "eth_getTransactionReceipt" => serde_json::Value::Null,
            "eth_getTransactionByHash" => {
                let want = p[0].as_str().unwrap().to_string();
                let known = self.sent.lock().unwrap().iter().any(|raw| {
                    let id = sha3::Keccak256::digest(raw);
                    want == format!(
                        "0x{}",
                        id.iter().map(|b| format!("{b:02x}")).collect::<String>()
                    )
                });
                if known {
                    serde_json::json!({ "hash": want })
                } else {
                    serde_json::Value::Null
                }
            }
            "eth_sendRawTransaction" if *self.refuse.lock().unwrap() => {
                return Ok(br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"insufficient funds"}}"#.to_vec());
            }
            "eth_sendRawTransaction" => {
                let text = p[0].as_str().unwrap();
                let raw: Vec<u8> = (2..text.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
                    .collect();
                let id = sha3::Keccak256::digest(&raw);
                let mut sent = self.sent.lock().unwrap();
                if !sent.contains(&raw) {
                    sent.push(raw);
                }
                serde_json::json!(format!(
                    "0x{}",
                    id.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ))
            }
            other => panic!("unexpected {other}"),
        };
        Ok(
            serde_json::to_vec(&serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                .unwrap(),
        )
    }
}

/// Phase 8, ETH stage 4: ETH and USDC end to end on a fake node. Balances
/// from the servers; refused before a price; counted, approved, signed and
/// taken, each at the next nonce; a payment every server refuses frees its
/// nonce; a large one waits; payments not final are handed out again.
#[test]
fn eth_and_usdc_pay_under_the_dollar_limit_after_approval() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    let eth = FakeEth::default();
    let fake = eth.clone();
    core.use_eth_transport(Box::new(move || {
        Box::new(fake.clone()) as Box<dyn keystead_eth::Transport>
    }));
    ready(&core);
    assert_eq!(core.eth_status().sync, "off");
    core.set_eth_settings(EthSettings { enabled: true })
        .unwrap();
    core.dev_mine(1).unwrap();
    core.sync().unwrap();
    assert_eq!(core.eth_status().sync, "starting");
    core.eth_tick();
    let status = core.eth_status();
    assert_eq!(
        (
            status.sync,
            status.eth_spendable.as_str(),
            status.usdc_spendable.as_str(),
            status.network.as_str()
        ),
        ("ok", "10", "50", "sepolia")
    );
    assert!(status.delegation_warning.is_none());
    let address = core.eth_receive().unwrap().address;
    let want = core
        .with_wallet(|active| active.wallet.eth_address().map_err(say))
        .unwrap();
    assert_eq!(address, want.to_string());

    let to = keystead_eth::EthKey::from_seed(&[5; 64])
        .unwrap()
        .address()
        .to_string();
    core.observe_btc_price(60_000_000_000, unix_now());
    assert!(
        core.prepare_eth_send("ETH", &to, "0.01", "medium").is_err(),
        "no ETH price yet"
    );
    core.observe_eth_price(2_000_000_000, unix_now());
    let preview = core.prepare_eth_send("ETH", &to, "0.01", "").unwrap();
    // 21,000 gas at 2 × 17 + 51 wei.
    assert_eq!(
        (
            preview.asset.as_str(),
            preview.amount.as_str(),
            preview.fee.as_str()
        ),
        ("ETH", "0.01", "0.000000000001785")
    );
    assert!(preview.new_recipient && !preview.needs_wait && preview.warning.is_none());
    let id = core.confirm_eth_send(&Yes).unwrap();
    {
        use sha3::Digest;
        let sent = eth.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let hash = sha3::Keccak256::digest(&sent[0]);
        assert_eq!(
            id,
            format!(
                "0x{}",
                hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
            )
        );
        // An EIP-1559 payment to the address shown.
        assert_eq!(sent[0][0], 2);
        let to_bytes = keystead_eth::parse_address(&to).unwrap().address;
        assert!(sent[0]
            .windows(20)
            .any(|w| w == to_bytes.as_bytes().as_slice()));
    }

    // USDC needs its own price; then it goes at the next nonce, though the
    // servers haven't seen the first payment yet.
    core.eth_age(60);
    core.eth_tick();
    let status = core.eth_status();
    assert_eq!(status.waiting, 1);
    assert_eq!(status.eth_spendable, "9.989999999998215");
    assert!(core.prepare_eth_send("USDC", &to, "2.5", "").is_err());
    core.observe_usdc_price(999_600);
    let preview = core.prepare_eth_send("USDC", &to, "2.5", "").unwrap();
    assert_eq!(
        (preview.asset.as_str(), preview.total.as_str()),
        ("USDC", "")
    );
    core.confirm_eth_send(&Yes).unwrap();
    let own = core
        .with_wallet(|active| active.wallet.eth_own_sends().map_err(say))
        .unwrap();
    assert_eq!(own.iter().map(|s| s.nonce).collect::<Vec<_>>(), vec![0, 1]);

    // The same payment prepared again at a higher fee while the dialog is
    // open: what was approved is gone, and nothing is signed (review of
    // stage 4, M2).
    struct Meddle<'a>(&'a AppCore, String);
    impl Approver for Meddle<'_> {
        fn approve(&self, _: &Approval) -> Result<bool, UserError> {
            self.0
                .prepare_eth_send("ETH", &self.1, "0.002", "high")
                .unwrap();
            Ok(true)
        }
    }
    core.eth_age(60);
    core.eth_tick();
    core.prepare_eth_send("ETH", &to, "0.002", "low").unwrap();
    let err = core
        .confirm_eth_send(&Meddle(&core, to.clone()))
        .unwrap_err();
    assert_eq!(err, crate::NOT_SHOWN);
    assert_eq!(eth.sent.lock().unwrap().len(), 2);

    // The servers refuse the next (a rate limit, say): it may still be out,
    // so it stays kept and counted; and no payment goes on top of it while
    // no server has it (review of stage 4, H1).
    *eth.refuse.lock().unwrap() = true;
    core.eth_age(60);
    core.eth_tick();
    core.prepare_eth_send("ETH", &to, "0.001", "").unwrap();
    let err = core.confirm_eth_send(&Yes).unwrap_err();
    assert!(err.contains("may still go through"), "{err}");
    let own = core
        .with_wallet(|active| active.wallet.eth_own_sends().map_err(say))
        .unwrap();
    assert_eq!(
        own.iter().map(|s| s.nonce).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    core.eth_age(60);
    core.eth_tick();
    core.prepare_eth_send("ETH", &to, "0.001", "").unwrap();
    let err = core.confirm_eth_send(&Yes).unwrap_err();
    assert!(err.contains("hasn't reached"), "{err}");
    assert_eq!(eth.sent.lock().unwrap().len(), 2);
    core.cancel_eth_send();
    *eth.refuse.lock().unwrap() = false;
    // Handed out again: now taken.
    core.eth_age(600);
    core.eth_tick();
    assert_eq!(eth.sent.lock().unwrap().len(), 3);

    // $300 of ETH to a new address: it waits; scheduled, listed.
    core.eth_age(60);
    core.eth_tick();
    let preview = core.prepare_eth_send("ETH", &to, "0.15", "").unwrap();
    assert!(preview.needs_wait);
    let item = core.schedule_eth_send("ETH", &to, "0.15").unwrap();
    assert_eq!(item.amount, "0.15 ETH");
    assert_eq!(core.eth_scheduled().unwrap().len(), 1);

    // Payments not final are handed out again (the node keeps one copy
    // of each, so the count doesn't change).
    core.eth_age(600);
    core.eth_tick();
    assert_eq!(eth.sent.lock().unwrap().len(), 3);

    // A payment on its way is sped up at its nonce (stage 4b): the new
    // one takes its place in the list and is handed to the servers; a
    // cancel shown and backed out of is given back, never signed.
    let waiting = core.eth_waiting().unwrap();
    assert_eq!(waiting.len(), 3);
    let first = waiting[0].clone();
    assert_eq!(
        (first.nonce, first.asset.as_str(), first.amount.as_str()),
        (0, "ETH", "0.01")
    );
    core.eth_age(60);
    core.eth_tick();
    let preview = core
        .prepare_eth_replace(&first.id, "speed_up", false)
        .unwrap();
    assert_eq!(
        (preview.kind.as_str(), preview.amount.as_str()),
        ("speed_up", "0.01")
    );
    let id = core.confirm_eth_replace(&Yes).unwrap();
    assert_ne!(id, first.id);
    assert_eq!(eth.sent.lock().unwrap().len(), 4);
    let waiting = core.eth_waiting().unwrap();
    assert_eq!((waiting.len(), waiting[0].id.as_str()), (3, id.as_str()));
    // The history lists each payment once, the sped-up one by its newest
    // version, none mined yet: waiting, the fee at most what was offered.
    core.eth_age(60);
    core.eth_tick();
    let history = core.eth_history(50);
    assert_eq!(history.sync, "ok", "{}", history.sync_words);
    assert_eq!(history.items.len(), 3);
    assert!(history
        .items
        .iter()
        .all(|i| i.direction == "sent" && i.status == "waiting" && i.fee_is_max));
    assert_eq!(
        history.items.iter().filter(|i| i.id == id).count(),
        1,
        "one row for the payment and its speed-up"
    );
    assert!(history
        .items
        .iter()
        .any(|i| i.asset == "USDC" && i.amount == "2.5"));
    assert!(
        core.prepare_eth_replace(&first.id, "cancel", false)
            .is_err(),
        "replaced"
    );
    core.eth_age(60);
    core.eth_tick();
    let preview = core.prepare_eth_replace(&id, "cancel", false).unwrap();
    assert_eq!(preview.kind, "cancel");
    core.cancel_eth_replace();
    assert!(core.confirm_eth_replace(&Yes).is_err());
    assert_eq!(eth.sent.lock().unwrap().len(), 4);

    // Locked: closed.
    core.lock_wallet();
    assert!(!core.eth_status().running);
}

/// A Monero node that only says how far its chain goes: blocks never come.
struct TipOnly(&'static str, u64);

impl keystead_xmr::ChainSource for TipOnly {
    fn operator(&self) -> &str {
        self.0
    }
    fn tip(&self) -> Result<u64, keystead_xmr::NodeError> {
        Ok(self.1)
    }
    fn block_hash(&self, _: u64) -> Result<[u8; 32], keystead_xmr::NodeError> {
        Err(keystead_xmr::NodeError::Node("no blocks here".into()))
    }
    fn blocks(
        &self,
        _: std::ops::RangeInclusive<u64>,
    ) -> Result<Vec<keystead_xmr::ScannableBlock>, keystead_xmr::NodeError> {
        Err(keystead_xmr::NodeError::Node("no blocks here".into()))
    }
}

fn tip_only_nodes() -> crate::xmr::XmrSourcesFactory {
    Box::new(|_| {
        vec![
            Arc::new(TipOnly("A", 2_300_010)) as crate::xmr::XmrSource,
            Arc::new(TipOnly("B", 2_300_000)),
        ]
    })
}

/// Phase 8, XMR stage 4: XMR off until chosen; once on, a new wallet's
/// scanning starts from today's estimate, never past the nodes' agreed tip
/// less a week, and is saved; a node problem is said plainly; nothing can
/// be sent before money is found; it closes with the wallet and opens
/// again where it was. A restored wallet waits to be told when it was made.
#[test]
fn xmr_starts_scanning_from_its_birthday_and_closes_with_the_wallet() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    core.use_xmr_sources(tip_only_nodes());
    let words = ready(&core);
    assert_eq!(core.xmr_status().sync, "off");
    assert!(core.xmr_receive().is_err());
    core.set_xmr_enabled(true).unwrap();
    let status = core.xmr_status();
    assert_eq!((status.running, status.sync), (true, "starting"));
    // Before scanning knows where to start, nothing is handed out.
    assert!(core.xmr_receive().is_err());
    let address = core.xmr_primary_address().unwrap();
    assert!(address.starts_with('5'), "{address}");
    core.xmr_tick();
    // A fresh subaddress at each receive, kept as handed out.
    let first = core.xmr_receive().unwrap().address;
    let second = core.xmr_receive().unwrap().address;
    assert!(first.starts_with('7') && second.starts_with('7'), "{first}");
    assert_ne!(first, second);
    assert!(core
        .prepare_xmr_send(&first, "0.1", keystead_xmr::Priority::Normal)
        .is_err());
    let status = core.xmr_status();
    // The second-highest tip (two operators), less a week.
    let start = status.scan_from.unwrap();
    assert!(start <= 2_300_000 - keystead_xmr::start::MARGIN, "{start}");
    assert_eq!(status.sync, "problem", "{}", status.sync_words);
    // The newest block two operators have is known from the first tick, so
    // progress can be shown before the scan gets there.
    assert_eq!(status.tip, Some(2_300_000));
    assert!(core.wallet_dir.join(crate::xmr::XMR_SCAN_FILE).exists());
    assert!(core
        .prepare_xmr_send(&address, "0.1", keystead_xmr::Priority::Low)
        .is_err());
    // Closed with the wallet; opened again where it was.
    core.lock_wallet();
    assert!(!core.xmr_status().running);
    core.unlock(PASSWORD).unwrap();
    let status = core.xmr_status();
    assert!(status.running);
    core.xmr_tick();
    assert_eq!(core.xmr_status().scan_from, Some(start));
    // Kept across the lock: the next is past both.
    let third = core.xmr_receive().unwrap().address;
    assert!(third != first && third != second);

    // A restore of the same words: it waits until told where to start.
    let dir2 = tempfile::tempdir().unwrap();
    let restored = core_on(&node, dir2.path(), &Fake::default());
    restored.use_xmr_sources(tip_only_nodes());
    restored.restore_wallet(&words.join(" "), PASSWORD).unwrap();
    restored.set_xmr_enabled(true).unwrap();
    restored.xmr_tick();
    let status = restored.xmr_status();
    assert_eq!(status.sync, "needs_start", "{}", status.sync_words);
    assert_eq!(restored.xmr_primary_address().ok(), Some(address));
    restored.set_xmr_scan_from(2_200_000).unwrap();
    assert_eq!(restored.xmr_status().scan_from, Some(2_200_000));
    // Until its scan has caught up, it can't know which subaddresses the
    // other device handed out: none is given.
    restored.xmr_tick();
    let refused = restored.xmr_receive().unwrap_err();
    assert!(
        refused.contains("still looking through the Monero chain"),
        "{refused}"
    );
}

/// ADR 0059's export: the password every time; view-only leaves out the
/// spend key and the 25 words; "Save encrypted" writes a sealed file that
/// opens with its own password only, never into a cloud-synced folder
/// unless asked, never over a file already there.
#[test]
fn the_xmr_export_needs_the_password_and_saves_only_sealed() {
    let node = new_node();
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &Fake::default());
    core.use_xmr_sources(tip_only_nodes());
    ready(&core);
    core.set_xmr_enabled(true).unwrap();
    core.xmr_tick();
    assert_eq!(
        core.xmr_export("not the password", false).unwrap_err(),
        "That password is not right."
    );
    let view = core.xmr_export(PASSWORD, false).unwrap();
    assert!(view.address.starts_with('5'));
    assert_eq!(view.network, "stagenet");
    assert_eq!(view.view_key.len(), 64);
    assert!(view.words.is_none() && view.spend_key.is_none());
    assert!(view.restore_height.is_some());
    let full = core.xmr_export(PASSWORD, true).unwrap();
    assert_eq!(full.words.as_ref().unwrap().split(' ').count(), 25);
    assert_eq!(full.spend_key.as_ref().unwrap().len(), 64);
    // Never the secret in Debug.
    assert!(!format!("{full:?}").contains(&full.spend_key.as_ref().unwrap()[..16]));

    let out = tempfile::tempdir().unwrap();
    let path = out.path().join("keystead-xmr.json");
    let saved = core
        .save_xmr_export(PASSWORD, true, "a file password", &path, false)
        .unwrap();
    assert!(saved.full);
    let bytes = std::fs::read(&path).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(
        !text.contains(&*full.view_key) && !text.contains(&full.spend_key.as_ref().unwrap()[..])
    );
    let opened = keystead_xmr::export::open(&bytes, "a file password").unwrap();
    assert_eq!(opened.spend_key.as_deref(), full.spend_key.as_deref());
    assert!(keystead_xmr::export::open(&bytes, "another password").is_err());
    // Never over a file already there; a short file password refused.
    assert!(core
        .save_xmr_export(PASSWORD, false, "a file password", &path, false)
        .unwrap_err()
        .contains("already there"));
    assert!(core
        .save_xmr_export(PASSWORD, false, "short", &out.path().join("b.json"), false)
        .is_err());
    // A cloud-synced folder: said first, saved only when asked.
    let cloud = out.path().join("OneDrive");
    std::fs::create_dir(&cloud).unwrap();
    let in_cloud = cloud.join("keys.json");
    assert_eq!(
        core.save_xmr_export(PASSWORD, false, "a file password", &in_cloud, false)
            .unwrap_err(),
        crate::xmr::CLOUD_FOLDER
    );
    assert!(!in_cloud.exists());
    core.save_xmr_export(PASSWORD, false, "a file password", &in_cloud, true)
        .unwrap();
    assert!(core
        .save_xmr_export(
            "wrong password",
            false,
            "a file password",
            &out.path().join("c.json"),
            false
        )
        .is_err());
    assert!(!out.path().join("c.json").exists());
    // Locked: nothing is shown or saved, even with the right password.
    core.lock_wallet();
    assert!(core.xmr_export(PASSWORD, true).is_err());
    assert!(core
        .save_xmr_export(
            PASSWORD,
            true,
            "a file password",
            &out.path().join("d.json"),
            false
        )
        .is_err());
    assert!(!out.path().join("d.json").exists());
}

/// The node relays chat and the swap board too; every wallet reads it.
fn board_on(node: &Arc<Node>, dir: &std::path::Path) -> String {
    let relay = keystead_relay::Relay::open(
        &dir.join("relay.db"),
        keystead_relay::RelayConfig {
            stamp_bits: 8,
            rooms: Some(Network::Regtest),
            posts_per_minute: 10_000,
            room_posts_per_minute: 10_000,
            ..keystead_relay::RelayConfig::default()
        },
        unix_now(),
    )
    .unwrap();
    assert!(node.enable_relay(relay));
    node.listen("127.0.0.1:0".parse().unwrap())
        .unwrap()
        .to_string()
}

fn board_ticks(cores: &[&AppCore]) -> Vec<Notice> {
    let notices = tick_all(cores);
    for core in cores {
        core.offer_tick();
    }
    notices
}

/// The swap board end to end (0.1.8): Alice posts an offer to sell 1 KSTD
/// for 0.001 BTC and pays its fee; once in a block it is on the board,
/// fee checked. Bob and Carol both accept; Alice confirms Bob's and locks
/// first. The swap runs by itself to the end, and Carol's ends with
/// nothing of hers locked.
#[test]
fn a_board_offer_is_posted_accepted_confirmed_and_swapped() {
    let node = new_node();
    let fake = Fake::default();
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let relay = board_on(&node, dirs[3].path());
    let alice = core_on(&node, dirs[0].path(), &fake);
    let bob = core_on(&node, dirs[1].path(), &fake);
    let carol = core_on(&node, dirs[2].path(), &fake);
    for core in [&alice, &bob, &carol] {
        ready(core);
        core.chat_set_relays(vec![relay.clone()]).unwrap();
    }
    alice.dev_mine(101).unwrap();
    for core in [&alice, &bob, &carol] {
        priced(core);
    }
    for core in [&bob, &carol] {
        let address = core.btc_receive().unwrap().address;
        fake.pay(&address, 2_000_000);
        core.btc_sync();
    }

    // Posting: the fee is paid; the offer waits for its block.
    let board = alice.swap_board().unwrap();
    assert!(board.available, "{:?}", board.note);
    assert_eq!(board.fee, "0.01");
    let draft = OfferDraft {
        sell_kstd: true,
        coin: "btc".into(),
        kstd_amount: "1".into(),
        coin_amount: "0.001".into(),
        hours: 24,
    };
    let posted = alice.post_swap_offer(&Yes, draft.clone()).unwrap();
    assert_eq!(posted.state, "paying");
    // One live offer per wallet.
    assert!(alice
        .post_swap_offer(&Yes, draft)
        .unwrap_err()
        .contains("one offer at a time"));
    alice.dev_mine(1).unwrap();
    board_ticks(&[&alice, &bob, &carol]);
    let mine = alice.swap_board().unwrap().mine.unwrap();
    assert_eq!(mine.state, "posted", "{mine:?}");

    // Bob and Carol see it, fee checked, from the taker's side.
    let seen = bob.swap_board().unwrap();
    assert_eq!(seen.offers.len(), 1, "{seen:?}");
    let offer = &seen.offers[0];
    assert_eq!(
        (offer.you_get, offer.you_get_amount.as_str()),
        ("KSTD", "1")
    );
    assert_eq!(
        (offer.you_pay, offer.you_pay_amount.as_str()),
        ("BTC", "0.001")
    );
    assert!(offer.online && offer.can_accept, "{offer:?}");
    // Alice sees it as her own, not to be accepted.
    let own = &alice.swap_board().unwrap().offers[0];
    assert!(own.mine && !own.can_accept);
    assert!(alice.accept_swap_offer(&Yes, &own.id).is_err());

    let bobs = bob.accept_swap_offer(&Yes, &offer.id).unwrap();
    assert_eq!((bobs.role, bobs.give, bobs.get), ("taker", "BTC", "KSTD"));
    let carols = carol.accept_swap_offer(&Yes, &offer.id).unwrap();
    assert_eq!(carols.state, "open");

    // Alice sees both accepts (her board reads every READ_SECS; forced
    // here); she confirms Bob's (the first).
    alice.with_board(true, |_, _, _| ());
    let accepts = alice.swap_board().unwrap().mine.unwrap().accepts;
    assert_eq!(accepts.len(), 2, "{accepts:?}");
    assert!(accepts.iter().all(|a| a.ok), "{accepts:?}");
    let bobs_accept = accepts.last().unwrap().id.clone();
    let maker = alice.confirm_swap_accept(&Yes, &bobs_accept).unwrap();
    assert_eq!((maker.role, maker.give), ("maker", "KSTD"));
    assert_eq!(alice.swap_board().unwrap().mine.unwrap().state, "started");

    // The swap runs by itself; Carol's ends with nothing of hers locked.
    for _ in 0..12 {
        alice.dev_mine(1).unwrap();
        fake.mine(1);
        for core in [&alice, &bob, &carol] {
            core.with_board(true, |_, _, _| ());
        }
        board_ticks(&[&alice, &bob, &carol]);
        let done = |c: &AppCore| c.swaps().unwrap()[0].state == "swapped";
        if done(&alice) && done(&bob) {
            break;
        }
    }
    assert_eq!(alice.swaps().unwrap()[0].state, "swapped");
    assert_eq!(bob.swaps().unwrap()[0].state, "swapped");
    let carol_swap = &carol.swaps().unwrap()[0];
    assert_eq!(carol_swap.state, "nothing_locked", "{carol_swap:?}");
    assert_eq!(
        carol_swap.problem.as_deref(),
        Some("The other person went with someone else's accept.")
    );
    // Taken, it has left the board.
    assert!(carol.swap_board().unwrap().offers.is_empty());
}

/// An offer can be withdrawn; it leaves everyone's board.
#[test]
fn a_withdrawn_offer_leaves_the_board() {
    let node = new_node();
    let fake = Fake::default();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let relay = board_on(&node, dirs[2].path());
    let alice = core_on(&node, dirs[0].path(), &fake);
    let bob = core_on(&node, dirs[1].path(), &fake);
    for core in [&alice, &bob] {
        ready(core);
        core.chat_set_relays(vec![relay.clone()]).unwrap();
    }
    alice.dev_mine(101).unwrap();
    priced(&alice);
    priced(&bob);
    alice
        .post_swap_offer(
            &Yes,
            OfferDraft {
                sell_kstd: true,
                coin: "btc".into(),
                kstd_amount: "2".into(),
                coin_amount: "0.002".into(),
                hours: 1,
            },
        )
        .unwrap();
    alice.dev_mine(1).unwrap();
    board_ticks(&[&alice, &bob]);
    assert_eq!(bob.swap_board().unwrap().offers.len(), 1);
    alice.withdraw_swap_offer().unwrap();
    assert_eq!(alice.swap_board().unwrap().mine.unwrap().state, "withdrawn");
    // Bob's board reads again after READ_SECS; force it.
    bob.with_board(true, |_, _, _| ());
    assert!(bob.swap_board().unwrap().offers.is_empty());
    // A new offer can be posted once the old one is down.
    assert!(alice
        .post_swap_offer(
            &Yes,
            OfferDraft {
                sell_kstd: false,
                coin: "ltc".into(),
                kstd_amount: "2".into(),
                coin_amount: "0.002".into(),
                hours: 1,
            },
        )
        .unwrap_err()
        .contains("Litecoin is off"));
}

// ---- KSTD<->LTC swaps ----------------------------------------------------

/// A core on `btc` and `ltc` fake chains, with a wallet ready (Bitcoin on,
/// as `ready` leaves it) and Litecoin on, priced at $100 a litecoin.
fn ltc_core(node: &Arc<Node>, dir: &std::path::Path, btc: &Fake, ltc: &Fake) -> AppCore {
    let core = core_on(node, dir, btc);
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    core
}

fn ltc_on(core: &AppCore) {
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
}

/// Turning Litecoin off needs the password, as Bitcoin does (owner,
/// 2026-11-26): none and a wrong one are refused, the right one works.
#[test]
fn turning_litecoin_off_needs_the_password() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = ltc_core(&node, dir.path(), &btc, &ltc);
    ready(&core);
    ltc_on(&core);
    let off = LtcSettings { enabled: false };
    let refused = core.set_ltc_settings(off, None).unwrap_err();
    assert_eq!(refused, "Turning Litecoin off needs your password.");
    let wrong = core.set_ltc_settings(off, Some("guess")).unwrap_err();
    assert!(wrong.contains("not right"), "{wrong}");
    assert!(core.ltc_settings().enabled);
    core.set_ltc_settings(off, Some(PASSWORD)).unwrap();
    assert!(!core.ltc_settings().enabled);
    // Turning it back on asks nothing.
    ltc_on(&core);
    assert!(core.ltc_settings().enabled);
}

fn ltc_priced(core: &AppCore) {
    core.sync().unwrap();
    core.observe_ltc_price(100_000_000, unix_now());
}

/// Pays `lits` to `core`'s own Litecoin address, 6 deep.
fn pay_ltc(core: &AppCore, ltc: &Fake, lits: u64) {
    use keystead_btc::{parse_ltc_address, LitecoinNetwork};
    let address = core.ltc_receive().unwrap().address;
    ltc.pay_script(
        parse_ltc_address(&address, LitecoinNetwork::Regtest).unwrap(),
        lits,
    );
    core.ltc_sync();
}

/// KSTD<->LTC as KSTD<->BTC: Alice (maker) gives 0.1 LTC for Bob's
/// (taker) 1 KSTD. Bob locks once Alice's LTC is 12 deep (Litecoin's
/// settling depth), Alice claims his KSTD, and Bob claims the LTC with the
/// secret. Bitcoin's chain is never touched.
#[test]
fn a_kstd_ltc_swap_finishes_by_itself() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let alice = ltc_core(&node, a_dir.path(), &btc, &ltc);
    let bob = ltc_core(&node, b_dir.path(), &btc, &ltc);
    for core in [&alice, &bob] {
        ready(core);
        ltc_on(core);
    }
    bob.dev_mine(101).unwrap();
    ltc_priced(&alice);
    ltc_priced(&bob);
    pay_ltc(&alice, &ltc, 100_000_000);
    assert_eq!(alice.ltc_status().spendable, "1");

    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = ltc.tip();
    let maker = alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Ltc,
                give_amount: "0.1".into(),
                get_amount: "1".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: tip + 100,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    assert_eq!(
        (maker.role, maker.give, maker.get),
        ("maker", "LTC", "KSTD")
    );
    let taker = bob
        .start_swap(
            &Yes,
            SwapTerms {
                counter: b.counter,
                maker: false,
                give: Asset::Kstd,
                give_amount: "1".into(),
                get_amount: "0.1".into(),
                their_key: a.public_key.clone(),
                hash: Some(a.hash.clone()),
                our_timeout: 10,
                their_timeout: tip + 100,
                get: Some(Asset::Ltc),
            },
        )
        .unwrap();
    assert_eq!((taker.give, taker.get), ("KSTD", "LTC"));
    // Alice's lock went to the Litecoin network with its note, to a
    // Litecoin contract; nothing to Bitcoin's.
    assert_eq!(ltc.mempool().len(), 1);
    assert!(btc.mempool().is_empty());
    let note_len = keystead_btc::data_outputs(&ltc.mempool()[0])
        .iter()
        .map(|d| d.len())
        .collect::<Vec<_>>();
    assert_eq!(note_len, vec![80]);

    // 3 deep is enough on Bitcoin, not on Litecoin: Bob waits for 12.
    ltc.mine(3);
    tick_all(&[&alice, &bob]);
    assert_eq!(
        bob.swaps().unwrap()[0].status,
        "Their LTC is locked. Waiting for it to be final before locking yours."
    );
    ltc.mine(9);
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap: your lock was sent".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap: collecting your KSTD".to_string()));
    // Bob claims as soon as he knows the secret: Alice's claim is still
    // waiting in the KSTD mempool (the taker claims on the secret, not on
    // the claim's block: ADR 0117 mempool watch).
    assert!(titles(&notices).contains(&"Swap: collecting your LTC".to_string()));
    alice.dev_mine(1).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap done".to_string()),
        "{notices:?}"
    );
    // Bob's claim is on the Litecoin network; mined, his swap is done.
    assert_eq!(ltc.mempool().len(), 1);
    assert!(btc.mempool().is_empty());
    ltc.mine(1);
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap done".to_string()));
    let done = bob.swaps().unwrap();
    assert_eq!(done[0].state, "swapped");
    assert_eq!(done[0].status, "Done. You received 0.1 LTC.");
    assert_eq!(alice.swaps().unwrap()[0].state, "swapped");
    // Bob holds the LTC (less the claim's fee), in his Litecoin wallet.
    let waiting: f64 = bob.ltc_status().not_spendable_yet.parse().unwrap();
    assert!(waiting > 0.099 && waiting < 0.1, "{waiting}");
    assert_eq!(bob.btc_status().spendable, "0");
    assert!(alice.swap_hold().is_none() && bob.swap_hold().is_none());
}

/// The other direction, as the swap board's standard KSTD offer: Alice
/// (maker) gives 1 KSTD for Bob's (taker) 0.2 LTC. Her KSTD lock's note
/// names Litecoin as the other side; she claims Bob's LTC once 12 deep,
/// revealing the secret on Litecoin, and Bob claims her KSTD with it.
#[test]
fn a_kstd_for_ltc_swap_finishes_by_itself() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let alice = ltc_core(&node, a_dir.path(), &btc, &ltc);
    let bob = ltc_core(&node, b_dir.path(), &btc, &ltc);
    for core in [&alice, &bob] {
        ready(core);
        ltc_on(core);
    }
    alice.dev_mine(101).unwrap();
    ltc_priced(&alice);
    ltc_priced(&bob);
    pay_ltc(&bob, &ltc, 100_000_000);

    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = ltc.tip();
    // KSTD first: 200 blocks (200 minutes); LTC second: 30 blocks (75
    // minutes), at most half.
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Kstd,
                give_amount: "1".into(),
                get_amount: "0.2".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: 200,
                their_timeout: tip + 30,
                get: Some(Asset::Ltc),
            },
        )
        .unwrap();
    bob.start_swap(
        &Yes,
        SwapTerms {
            counter: b.counter,
            maker: false,
            give: Asset::Ltc,
            give_amount: "0.2".into(),
            get_amount: "1".into(),
            their_key: a.public_key.clone(),
            hash: Some(a.hash.clone()),
            our_timeout: tip + 30,
            their_timeout: 200,
            get: None,
        },
    )
    .unwrap();
    let item = &alice.swaps().unwrap()[0];
    assert_eq!((item.give, item.get), ("KSTD", "LTC"));
    // Alice's KSTD lock settles (regtest: 2 deep); Bob locks his LTC.
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap: your lock was sent".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    assert_eq!(ltc.mempool().len(), 1);
    // Bob's LTC 11 deep: Alice waits; 12 deep: she claims it.
    ltc.mine(11);
    tick_all(&[&alice, &bob]);
    assert!(ltc.mempool().is_empty());
    ltc.mine(1);
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap: collecting your LTC".to_string()),
        "{notices:?} {:?}",
        alice.swaps().unwrap()
    );
    // Her claim, still waiting on the Litecoin network, already tells Bob
    // the secret through his mempool watch (ADR 0117): he claims at once.
    assert!(titles(&notices).contains(&"Swap: collecting your KSTD".to_string()));
    ltc.mine(1);
    tick_all(&[&alice, &bob]);
    alice.dev_mine(1).unwrap();
    tick_all(&[&alice, &bob]);
    alice.dev_mine(1).unwrap();
    tick_all(&[&alice, &bob]);
    assert_eq!(alice.swaps().unwrap()[0].state, "swapped");
    assert_eq!(bob.swaps().unwrap()[0].state, "swapped");
    assert_eq!(
        alice.swaps().unwrap()[0].status,
        "Done. You received 0.2 LTC."
    );
}

/// Alice locks LTC; nobody takes it. Once the refund opens her watcher
/// refunds it on Litecoin, bumps it when it sits unconfirmed, and the swap
/// ends refunded. Bitcoin can be off throughout: only Litecoin is needed.
#[test]
fn an_untaken_ltc_swap_is_refunded_and_bumped_by_itself() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let alice = ltc_core(&node, dir.path(), &btc, &ltc);
    ready(&alice);
    ltc_on(&alice);
    alice.dev_mine(1).unwrap();
    ltc_priced(&alice);
    pay_ltc(&alice, &ltc, 100_000_000);
    if std::env::var("KEYSTEAD_BTC").is_err() {
        // Bitcoin off: a Litecoin swap doesn't need it.
        alice
            .set_btc_settings(BtcSettings::default(), Some(PASSWORD))
            .unwrap();
        assert!(!alice.btc_status().enabled);
    }
    let a = alice.reserve_swap_keys().unwrap();
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let tip = ltc.tip();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Ltc,
                give_amount: "0.2".into(),
                get_amount: "3".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: tip + 48,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    // Litecoin can't be switched off mid-swap, and stays on regardless.
    if std::env::var("KEYSTEAD_LTC").is_err() {
        assert!(alice
            .set_ltc_settings(LtcSettings { enabled: false }, Some(PASSWORD))
            .unwrap_err()
            .contains("Litecoin swap is open"));
    }
    ltc.mine(1);
    tick_all(&[&alice]);
    let item = &alice.swaps().unwrap()[0];
    assert!(
        item.status
            .starts_with("Waiting for the other person to lock their KSTD. Refund opens in about"),
        "{}",
        item.status
    );
    // The refund can be mined from block tip + 49.
    ltc.mine(tip + 49 - ltc.tip());
    let notices = tick_all(&[&alice]);
    assert!(
        titles(&notices).contains(&"Swap: taking your LTC back".to_string()),
        "{notices:?} {:?}",
        alice.swaps().unwrap()
    );
    let refund = ltc.mempool()[0].clone();
    ltc.hold(true);
    ltc.mine(3);
    tick_all(&[&alice]);
    let bumped = ltc.mempool()[0].clone();
    assert_ne!(bumped.compute_txid(), refund.compute_txid());
    assert!(bumped.output[0].value < refund.output[0].value);
    ltc.hold(false);
    ltc.mine(1);
    let notices = tick_all(&[&alice]);
    assert!(titles(&notices).contains(&"Swap refunded".to_string()));
    assert_eq!(alice.swaps().unwrap()[0].state, "refunded");
    assert!(btc.mempool().is_empty() && btc.tip() == 0);
}

/// The same phrase restored elsewhere finds both kinds of open Litecoin
/// swap: one from the note in its Litecoin lock, and one from the note in
/// its KSTD lock, whose coin bits say the other side is Litecoin.
#[test]
fn a_restore_from_the_phrase_finds_open_ltc_swaps() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let alice = ltc_core(&node, dir.path(), &btc, &ltc);
    let words = ready(&alice);
    ltc_on(&alice);
    alice.dev_mine(101).unwrap();
    ltc_priced(&alice);
    pay_ltc(&alice, &ltc, 100_000_000);
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let tip = ltc.tip();
    let first = alice.reserve_swap_keys().unwrap();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: first.counter,
                maker: true,
                give: Asset::Ltc,
                give_amount: "0.2".into(),
                get_amount: "3".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: tip + 100,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    let second = alice.reserve_swap_keys().unwrap();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: second.counter,
                maker: true,
                give: Asset::Kstd,
                give_amount: "2".into(),
                get_amount: "0.05".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: 200,
                their_timeout: tip + 30,
                get: Some(Asset::Ltc),
            },
        )
        .unwrap();
    ltc.mine(1);
    alice.dev_mine(1).unwrap();

    let elsewhere = tempfile::tempdir().unwrap();
    let restored = ltc_core(&node, elsewhere.path(), &btc, &ltc);
    restored.restore_wallet(&words.join(" "), PASSWORD).unwrap();
    ltc_on(&restored);
    assert!(restored.swaps().unwrap().is_empty());
    tick_all(&[&restored]);
    tick_all(&[&restored]);
    let mut found = restored.swaps().unwrap();
    found.sort_by_key(|s| s.counter);
    assert_eq!(found.len(), 2, "{found:?}");
    let shown = |s: &SwapItem| {
        (
            s.role,
            s.give,
            s.give_amount.clone(),
            s.get,
            s.get_amount.clone(),
            s.state.clone(),
            s.restored,
        )
    };
    assert_eq!(
        shown(&found[0]),
        (
            "maker",
            "LTC",
            "0.2".to_string(),
            "KSTD",
            "3".to_string(),
            "open".to_string(),
            true
        )
    );
    assert_eq!(
        shown(&found[1]),
        (
            "maker",
            "KSTD",
            "2".to_string(),
            "LTC",
            "0.05".to_string(),
            "open".to_string(),
            true
        )
    );
    // Both are followed: neither waits on a coin that is off.
    for s in &found {
        assert!(s.problem.is_none(), "{s:?}");
    }
}

/// The swap board with a Litecoin offer: Alice sells 1 KSTD for 0.02 LTC,
/// Bob and Carol accept, Alice confirms Bob's. The standard windows (24
/// hours of KSTD, 12 of LTC) and Litecoin's 12-block depth run it to the
/// end; Carol's ends with nothing of hers locked.
#[test]
fn a_board_ltc_offer_is_posted_accepted_confirmed_and_swapped() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let relay = board_on(&node, dirs[3].path());
    let alice = ltc_core(&node, dirs[0].path(), &btc, &ltc);
    let bob = ltc_core(&node, dirs[1].path(), &btc, &ltc);
    let carol = ltc_core(&node, dirs[2].path(), &btc, &ltc);
    for core in [&alice, &bob, &carol] {
        ready(core);
        ltc_on(core);
        core.chat_set_relays(vec![relay.clone()]).unwrap();
    }
    alice.dev_mine(101).unwrap();
    for core in [&alice, &bob, &carol] {
        ltc_priced(core);
    }
    for core in [&bob, &carol] {
        pay_ltc(core, &ltc, 100_000_000);
    }

    let posted = alice
        .post_swap_offer(
            &Yes,
            OfferDraft {
                sell_kstd: true,
                coin: "ltc".into(),
                kstd_amount: "1".into(),
                coin_amount: "0.02".into(),
                hours: 24,
            },
        )
        .unwrap();
    assert_eq!(posted.state, "paying");
    alice.dev_mine(1).unwrap();
    board_ticks(&[&alice, &bob, &carol]);
    assert_eq!(alice.swap_board().unwrap().mine.unwrap().state, "posted");

    let seen = bob.swap_board().unwrap();
    assert_eq!(seen.offers.len(), 1, "{seen:?}");
    let offer = &seen.offers[0];
    assert_eq!(offer.coin, "LTC");
    assert_eq!(
        (offer.you_pay, offer.you_pay_amount.as_str()),
        ("LTC", "0.02")
    );
    assert!(offer.online && offer.can_accept, "{offer:?}");

    let bobs = bob.accept_swap_offer(&Yes, &offer.id).unwrap();
    assert_eq!((bobs.role, bobs.give, bobs.get), ("taker", "LTC", "KSTD"));
    carol.accept_swap_offer(&Yes, &offer.id).unwrap();
    alice.with_board(true, |_, _, _| ());
    let accepts = alice.swap_board().unwrap().mine.unwrap().accepts;
    assert_eq!(accepts.len(), 2, "{accepts:?}");
    assert!(accepts.iter().all(|a| a.ok), "{accepts:?}");
    let maker = alice
        .confirm_swap_accept(&Yes, &accepts.last().unwrap().id)
        .unwrap();
    assert_eq!(
        (maker.role, maker.give, maker.get),
        ("maker", "KSTD", "LTC")
    );

    for _ in 0..40 {
        alice.dev_mine(1).unwrap();
        ltc.mine(1);
        for core in [&alice, &bob, &carol] {
            core.with_board(true, |_, _, _| ());
        }
        board_ticks(&[&alice, &bob, &carol]);
        let done = |c: &AppCore| c.swaps().unwrap()[0].state == "swapped";
        if done(&alice) && done(&bob) {
            break;
        }
    }
    assert_eq!(
        alice.swaps().unwrap()[0].state,
        "swapped",
        "{:?}",
        alice.swaps()
    );
    assert_eq!(bob.swaps().unwrap()[0].state, "swapped");
    let carol_swap = &carol.swaps().unwrap()[0];
    assert_eq!(carol_swap.state, "nothing_locked", "{carol_swap:?}");
    assert!(btc.mempool().is_empty() && btc.tip() == 0);
}

/// A swap is KSTD for BTC or KSTD for LTC: BTC for LTC, or KSTD for KSTD,
/// is refused before anything is recorded or locked. A Litecoin swap needs
/// Litecoin on.
#[test]
fn only_kstd_against_a_coin_can_be_swapped() {
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = ltc_core(&node, dir.path(), &btc, &ltc);
    ready(&core);
    core.dev_mine(1).unwrap();
    priced(&core);
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let terms = |counter, give, get| SwapTerms {
        counter,
        maker: true,
        give,
        give_amount: "0.1".into(),
        get_amount: "0.1".into(),
        their_key: hex::encode(other),
        hash: None,
        our_timeout: 100,
        their_timeout: 10,
        get,
    };
    let keys = core.reserve_swap_keys().unwrap();
    for (give, get) in [
        (Asset::Btc, Some(Asset::Ltc)),
        (Asset::Ltc, Some(Asset::Btc)),
        (Asset::Kstd, Some(Asset::Kstd)),
        (Asset::Btc, Some(Asset::Btc)),
    ] {
        let refused = core
            .start_swap(&Yes, terms(keys.counter, give, get))
            .unwrap_err();
        assert!(
            refused.contains("KSTD for Bitcoin or for Litecoin"),
            "{refused}"
        );
    }
    if std::env::var("KEYSTEAD_LTC").is_err() {
        let refused = core
            .start_swap(&Yes, terms(keys.counter, Asset::Kstd, Some(Asset::Ltc)))
            .unwrap_err();
        assert!(refused.contains("Litecoin is off"), "{refused}");
    }
    assert!(core.swaps().unwrap().is_empty());
}

// ---- HTLC pinning, the deadline gap, and the swap review follow-ups ------

/// Alice (maker) gives 1 KSTD for Bob's (taker) 0.001 BTC, with windows
/// that clear the deadline-gap check: KSTD 500 blocks, BTC 20. Both
/// wallets funded and the terms set; nothing locked yet.
fn kstd_for_btc(node: &Arc<Node>, fake: &Fake) -> (AppCore, AppCore, [tempfile::TempDir; 2]) {
    kstd_for_btc_kept(node, fake, false)
}

/// [`kstd_for_btc`], with Bob's BTC wallet on disk when `bob_on_disk`, so
/// his unconfirmed payments outlast a lock and unlock (a restart).
fn kstd_for_btc_kept(
    node: &Arc<Node>,
    fake: &Fake,
    bob_on_disk: bool,
) -> (AppCore, AppCore, [tempfile::TempDir; 2]) {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let alice = core_on(node, dirs[0].path(), fake);
    let bob = core_on(node, dirs[1].path(), fake);
    if bob_on_disk {
        bob.use_btc_file();
    }
    ready(&alice);
    ready(&bob);
    alice.dev_mine(101).unwrap();
    priced(&alice);
    priced(&bob);
    fake.pay(&bob.btc_receive().unwrap().address, 2_000_000);
    bob.btc_sync();
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = fake.tip();
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Kstd,
                give_amount: "1".into(),
                get_amount: "0.001".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: 500,
                their_timeout: tip + 20,
                get: Some(Asset::Btc),
            },
        )
        .unwrap();
    bob.start_swap(
        &Yes,
        SwapTerms {
            counter: b.counter,
            maker: false,
            give: Asset::Btc,
            give_amount: "0.001".into(),
            get_amount: "1".into(),
            their_key: a.public_key.clone(),
            hash: Some(a.hash.clone()),
            our_timeout: tip + 20,
            their_timeout: 500,
            get: None,
        },
    )
    .unwrap();
    (alice, bob, dirs)
}

/// HTLC pinning (swap review S-1, ADR 0117 mempool watch, `htlc-pinning.md` item 5): Alice
/// claims Bob's BTC and pins the claim, so it is never mined and Bob's
/// refund can't replace it. Bob's light client never sees it; his mempool
/// watch does, and he claims Alice's KSTD long before her refund opens.
#[test]
fn a_pinned_claim_of_our_btc_lock_is_seen_in_the_mempool() {
    let node = new_node();
    let fake = Fake::default();
    let (alice, bob, _dirs) = kstd_for_btc(&node, &fake);
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap: your lock was sent".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    fake.mine(3);
    let notices = tick_all(&[&alice]);
    assert!(titles(&notices).contains(&"Swap: collecting your BTC".to_string()));
    // Alice's claim, with the secret, is pinned before Bob looks: never
    // mined, and nothing spending Bob's lock can replace it.
    fake.pin();
    fake.mine(30);
    let notices = tick_all(&[&bob]);
    assert!(
        titles(&notices).contains(&"Swap: collecting your KSTD".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    alice.dev_mine(1).unwrap();
    tick_all(&[&alice, &bob]);
    let done = &bob.swaps().unwrap()[0];
    assert_eq!(done.state, "swapped", "{done:?}");
    // Its claim's block never came: the light client alone never saw it.
    assert!(fake.mempool().is_empty());
    // Long before Alice's KSTD refund (500 blocks): only a few were made.
    assert!(
        alice
            .with_wallet(|a| a.wallet.synced_height().map_err(say))
            .unwrap()
            < 120
    );
}

/// The same attack against a watch whose services answer but never report
/// the claim: Bob can't learn the secret, and his refund can't get past
/// the pinned claim. This is what the watch is for (and why a lying source
/// can only make it fail this way, never act wrongly).
#[test]
fn a_silent_mempool_watch_can_not_see_a_pinned_claim() {
    let node = new_node();
    let fake = Fake::default();
    let (alice, bob, _dirs) = kstd_for_btc(&node, &fake);
    alice.dev_mine(2).unwrap();
    tick_all(&[&alice, &bob]);
    fake.mine(3);
    tick_all(&[&alice]);
    fake.pin();
    fake.mempool_services(true, false);
    fake.mine(30);
    tick_all(&[&bob]);
    alice.dev_mine(1).unwrap();
    tick_all(&[&bob]);
    let open = &bob.swaps().unwrap()[0];
    assert_eq!(open.state, "open", "{open:?}");
    // His refund was tried and refused by the network.
    assert!(fake.mempool().is_empty());
}

/// `htlc-pinning.md` item 4: with the mempool services unreachable, a taker
/// who would give BTC doesn't lock (nothing of his is at stake) and says
/// why; once they answer again, he locks.
#[test]
fn a_taker_waits_to_lock_bitcoin_while_the_mempool_watch_is_down() {
    let node = new_node();
    let fake = Fake::default();
    let (alice, bob, _dirs) = kstd_for_btc(&node, &fake);
    fake.mempool_services(false, true);
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(!titles(&notices).contains(&"Swap: your lock was sent".to_string()));
    assert!(fake.mempool().is_empty());
    let item = &bob.swaps().unwrap()[0];
    assert!(
        item.problem
            .as_deref()
            .is_some_and(|p| p.contains("can't check the Bitcoin network")),
        "{item:?}"
    );
    fake.mempool_services(false, false);
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap: your lock was sent".to_string()));
}

/// Swap review S-4: the gap between the refunds is measured. With KSTD blocks
/// coming far slower than nominal, Alice's (maker, BTC) refund may open
/// before Bob's KSTD one; Bob refuses to lock, and the swap ends with
/// nothing of his locked.
#[test]
fn a_taker_refuses_to_lock_when_the_refunds_are_too_close() {
    let node = new_node();
    let fake = Fake::default();
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let alice = core_on(&node, a_dir.path(), &fake);
    let bob = core_on(&node, b_dir.path(), &fake);
    ready(&alice);
    ready(&bob);
    bob.dev_mine(101).unwrap();
    priced(&alice);
    priced(&bob);
    fake.pay(&alice.btc_receive().unwrap().address, 2_000_000);
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = fake.tip();
    let terms = |maker: bool| SwapTerms {
        counter: if maker { a.counter } else { b.counter },
        maker,
        give: if maker { Asset::Btc } else { Asset::Kstd },
        give_amount: if maker { "0.001" } else { "1" }.into(),
        get_amount: if maker { "1" } else { "0.001" }.into(),
        their_key: if maker { &b.public_key } else { &a.public_key }.clone(),
        hash: (!maker).then(|| a.hash.clone()),
        our_timeout: if maker { tip + 40 } else { 10 },
        their_timeout: if maker { 10 } else { tip + 40 },
        get: None,
    };
    alice.start_swap(&Yes, terms(true)).unwrap();
    bob.start_swap(&Yes, terms(false)).unwrap();
    // KSTD at an hour a block: 10 of them outlast Alice's 37 BTC blocks.
    *lock(&bob.kstd_secs_for_tests) = Some(3_600);
    fake.mine(3);
    let notices = tick_all(&[&alice, &bob]);
    assert!(!titles(&notices).contains(&"Swap: your lock was sent".to_string()));
    assert!(
        titles(&notices).contains(&"Swap ended".to_string()),
        "{notices:?}"
    );
    assert_eq!(bob.swaps().unwrap()[0].state, "nothing_locked");
    assert!(fake.mempool().is_empty());
}

/// Swap review S-2: Alice's BTC lock goes out but the broadcast reports a
/// failure (a peer took it after the timeout, BTC review B-1). The swap stays open on
/// it, never "nothing locked"; nobody takes it, so her watcher refunds it
/// at the deadline.
#[test]
fn a_lock_that_may_have_gone_out_keeps_its_swap_open() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    priced(&alice);
    fake.pay(&alice.btc_receive().unwrap().address, 1_000_000);
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
        .unwrap()
        .public_key();
    let tip = fake.tip();
    fake.0.lock().unwrap().lost_reply = true;
    let item = alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Btc,
                give_amount: "0.002".into(),
                get_amount: "3".into(),
                their_key: hex::encode(other),
                hash: None,
                our_timeout: tip + 12,
                their_timeout: 10,
                get: None,
            },
        )
        .unwrap();
    fake.0.lock().unwrap().lost_reply = false;
    assert_eq!(item.state, "open", "{item:?}");
    assert_eq!(fake.mempool().len(), 1, "the lock did go out");
    fake.mine(1);
    tick_all(&[&alice]);
    assert_eq!(alice.swaps().unwrap()[0].state, "open");
    fake.mine(tip + 13 - fake.tip());
    let notices = tick_all(&[&alice]);
    assert!(titles(&notices).contains(&"Swap: taking your BTC back".to_string()));
    fake.mine(1);
    tick_all(&[&alice]);
    assert_eq!(alice.swaps().unwrap()[0].state, "refunded");
}

/// Swap review S-3: a refund (or claim) whose fee at the estimate is over the fee
/// guard is sent capped at the guard, not refused; and with no estimate
/// ever had, it is never sent at the 1 sat/vB floor.
#[test]
fn a_deadline_spend_is_capped_at_the_fee_guard_not_refused() {
    for (fee_vb, fails) in [(5_000, false), (2, true)] {
        let node = new_node();
        let fake = Fake::default();
        let dir = tempfile::tempdir().unwrap();
        let alice = core_on(&node, dir.path(), &fake);
        ready(&alice);
        alice.dev_mine(1).unwrap();
        // $1,000 a coin, but BTC counts at its $20,000 floor (Block 2
        // A2-b): 0.009 BTC is $180, under the daily limit and the $200 at
        // which a send to a new address waits a day.
        alice.sync().unwrap();
        alice.observe_btc_price(1_000_000_000, unix_now());
        fake.pay(&alice.btc_receive().unwrap().address, 20_000_000);
        alice.btc_sync();
        let a = alice.reserve_swap_keys().unwrap();
        let other = keystead_wallet_core::keys::SecretKey::from_bytes(&[7; 32])
            .unwrap()
            .public_key();
        let tip = fake.tip();
        alice
            .start_swap(
                &Yes,
                SwapTerms {
                    counter: a.counter,
                    maker: true,
                    give: Asset::Btc,
                    give_amount: "0.009".into(),
                    get_amount: "3".into(),
                    their_key: hex::encode(other),
                    hash: None,
                    our_timeout: tip + 12,
                    their_timeout: 10,
                    get: None,
                },
            )
            .unwrap();
        fake.mine(tip + 13 - fake.tip());
        {
            let mut chain = fake.0.lock().unwrap();
            chain.fee_vb = Some(fee_vb);
            chain.fee_fails = fails;
        }
        // A fresh BTC side: no estimate cached from the lock.
        alice.lock_wallet();
        alice.unlock(PASSWORD).unwrap();
        alice.btc_sync();
        let notices = tick_all(&[&alice]);
        assert!(
            titles(&notices).contains(&"Swap: taking your BTC back".to_string()),
            "{fee_vb}: {notices:?} {:?}",
            alice.swaps().unwrap()
        );
        let refund = fake.mempool()[0].clone();
        let fee = 900_000 - refund.output[0].value.to_sat();
        let vb = refund.vsize() as u64;
        if fails {
            assert!(fee / vb >= 9, "{fee} sat over {vb} vB");
        } else {
            // The guard on a 0.009 BTC lock: max(100,000 sat, 2%) = 100,000,
            // at most; capped there, not refused.
            assert!(fee <= 100_000 && fee > 50_000, "{fee}");
        }
    }
}

/// Swap review S-6: a wallet that is behind (here on a node that has none of the
/// chain yet) sees an offer whose fee block it doesn't have. It must not
/// strike the offer off for the session: once it catches up, the offer is
/// on its board, fee checked.
#[test]
fn a_wallet_behind_still_shows_a_paid_offer_once_it_catches_up() {
    let node = new_node();
    let behind = new_node();
    let fake = Fake::default();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let relay = board_on(&node, dirs[2].path());
    let alice = core_on(&node, dirs[0].path(), &fake);
    let bob = core_on(&behind, dirs[1].path(), &fake);
    for core in [&alice, &bob] {
        ready(core);
        core.chat_set_relays(vec![relay.clone()]).unwrap();
    }
    alice.dev_mine(101).unwrap();
    priced(&alice);
    alice
        .post_swap_offer(
            &Yes,
            OfferDraft {
                sell_kstd: true,
                coin: "btc".into(),
                kstd_amount: "1".into(),
                coin_amount: "0.001".into(),
                hours: 24,
            },
        )
        .unwrap();
    alice.dev_mine(1).unwrap();
    board_ticks(&[&alice]);
    assert_eq!(alice.swap_board().unwrap().mine.unwrap().state, "posted");
    // Bob's node has no blocks: the fee block is far past his tip.
    bob.offer_tick();
    bob.with_board(true, |_, _, _| ());
    assert!(bob.swap_board().unwrap().offers.is_empty());
    // He catches up.
    let height = lock(&node.chain).height();
    for h in 1..=height {
        let block = {
            let chain = lock(&node.chain);
            let hash = chain.hash_at(h).unwrap();
            chain.block(&hash).unwrap().unwrap()
        };
        behind.submit_block(&block, None).unwrap();
    }
    bob.sync().unwrap();
    bob.with_board(true, |_, _, _| ());
    let seen = bob.swap_board().unwrap();
    assert_eq!(seen.offers.len(), 1, "{seen:?}");
}

/// Swap review S-5: Carol copies Bob's accept under an author key of her own and
/// dates it later, so it lists first. Alice (maker) can't tell the copy
/// from the real one, so she can confirm neither: both show why, and a
/// confirm of either is refused.
#[test]
fn a_copied_accept_can_not_be_confirmed() {
    use keystead_wire::offer::{Body, Draft};
    let node = new_node();
    let fake = Fake::default();
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let relay = board_on(&node, dirs[3].path());
    let alice = core_on(&node, dirs[0].path(), &fake);
    let bob = core_on(&node, dirs[1].path(), &fake);
    let carol = core_on(&node, dirs[2].path(), &fake);
    for core in [&alice, &bob, &carol] {
        ready(core);
        core.chat_set_relays(vec![relay.clone()]).unwrap();
    }
    alice.dev_mine(101).unwrap();
    for core in [&alice, &bob, &carol] {
        priced(core);
    }
    fake.pay(&bob.btc_receive().unwrap().address, 2_000_000);
    bob.btc_sync();
    alice
        .post_swap_offer(
            &Yes,
            OfferDraft {
                sell_kstd: true,
                coin: "btc".into(),
                kstd_amount: "1".into(),
                coin_amount: "0.001".into(),
                hours: 24,
            },
        )
        .unwrap();
    alice.dev_mine(1).unwrap();
    board_ticks(&[&alice, &bob, &carol]);
    let offer = bob.swap_board().unwrap().offers[0].clone();
    bob.accept_swap_offer(&Yes, &offer.id).unwrap();
    // Carol's copy: the same accept, her author key, a minute later.
    let original = carol.first_offer_accepts()[0].accept.clone();
    let copy = Draft {
        network: Network::Regtest,
        time: unix_now() + 60,
        body: Body::Accept(original),
    }
    .sign(&ed25519_dalek::SigningKey::from_bytes(&[9; 32]));
    carol.publish_swap_message(&copy).unwrap();
    alice.with_board(true, |_, _, _| ());
    let accepts = alice.swap_board().unwrap().mine.unwrap().accepts;
    assert_eq!(accepts.len(), 2, "{accepts:?}");
    assert!(accepts.iter().all(|a| !a.ok), "{accepts:?}");
    for a in &accepts {
        let refused = alice.confirm_swap_accept(&Yes, &a.id).unwrap_err();
        assert!(refused.contains("copied"), "{refused}");
    }
    // Nothing of Alice's was locked.
    assert!(alice.swaps().unwrap().is_empty());
}

/// Swap review S-1 gate review, L-1's test gap: a taker swap opened before the
/// gate (here: on regtest, then held back as on a public network), waiting
/// to give BTC, driven through whole ticks. Bob never locks; his swap ends
/// as "nothing locked" once its time to lock has passed, saying his lock
/// was held back; Alice's KSTD comes back to her at her own deadline.
#[test]
fn a_held_back_taker_swap_ends_unlocked_and_the_maker_refunds() {
    let node = new_node();
    let fake = Fake::default();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let alice = core_on(&node, dirs[0].path(), &fake);
    let bob = core_on(&node, dirs[1].path(), &fake);
    ready(&alice);
    ready(&bob);
    alice.dev_mine(101).unwrap();
    priced(&alice);
    priced(&bob);
    fake.pay(&bob.btc_receive().unwrap().address, 2_000_000);
    bob.btc_sync();
    alice.btc_sync();
    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = fake.tip();
    let terms = |maker: bool| SwapTerms {
        counter: if maker { a.counter } else { b.counter },
        maker,
        give: if maker { Asset::Kstd } else { Asset::Btc },
        give_amount: if maker { "1" } else { "0.001" }.into(),
        get_amount: if maker { "0.001" } else { "1" }.into(),
        their_key: if maker { &b.public_key } else { &a.public_key }.clone(),
        hash: (!maker).then(|| a.hash.clone()),
        our_timeout: if maker { 400 } else { tip + 20 },
        their_timeout: if maker { tip + 20 } else { 400 },
        get: if maker { Some(Asset::Btc) } else { None },
    };
    alice.start_swap(&Yes, terms(true)).unwrap();
    bob.start_swap(&Yes, terms(false)).unwrap();
    let balance = |c: &AppCore| c.with_wallet(|w| Ok(w.wallet.balance().map_err(say)?.spendable));
    let alice_after_lock = balance(&alice).unwrap();
    // From here Bob's wallet is held back as on a public network.
    *lock(&bob.gate_network_for_tests) = Some(Network::Testnet);
    alice.dev_mine(2).unwrap();
    let notices = tick_all(&[&alice, &bob]);
    assert!(titles(&notices).contains(&"Swap: your lock won't be sent".to_string()));
    assert!(fake.mempool().is_empty(), "no BTC lock went out");
    assert!(bob.swaps().unwrap()[0].status.starts_with("Paused"));
    // Past the point where Bob may still lock (3/4 of Alice's 400 blocks
    // left): his swap ends by itself, nothing of his locked.
    let mut ended = None;
    for _ in 0..120 {
        alice.dev_mine(1).unwrap();
        let notices = tick_all(&[&alice, &bob]);
        if let Some(n) = notices.iter().find(|n| n.title == "Swap ended") {
            ended = Some(n.body.clone());
            break;
        }
    }
    let ended = ended.expect("Bob's swap ended");
    assert!(ended.contains("held back"), "{ended}");
    assert_eq!(bob.swaps().unwrap()[0].state, "nothing_locked");
    assert!(fake.mempool().is_empty());
    // Alice's refund opens 400 blocks after her lock: her KSTD comes back.
    let mut refunded = false;
    for _ in 0..320 {
        alice.dev_mine(1).unwrap();
        tick_all(&[&alice]);
        if alice.swaps().unwrap()[0].state == "refunded" {
            refunded = true;
            break;
        }
    }
    assert!(refunded, "{:?}", alice.swaps().unwrap());
    assert!(balance(&alice).unwrap() > alice_after_lock);
}

// ---- Against real Bitcoin Core and Litecoin Core (regtest) ---------------
//
// Ignored by default: they need regtest nodes with compact filters, and
// their RPC as the mempool watch's "own node" source. Run one at a time:
//
//   KEYSTEAD_BTC_PEER=127.0.0.1:18444 KEYSTEAD_BTC_RPC=http://kstd:regtest@127.0.0.1:18443
//   KEYSTEAD_LTC_PEER=127.0.0.1:19444 KEYSTEAD_LTC_RPC=http://kstd:regtest@127.0.0.1:19443
//   cargo test -p keystead-wallet-app-core --lib real_ -- --ignored --test-threads=1
//
// bitcoind/litecoind: -regtest -blockfilterindex=1 -peerblockfilters=1
// -txindex=1, RPC user `kstd`, password `regtest`, a funded wallet (110
// BTC / 600 LTC blocks), and Litecoin with MWEB off (-vbparams=mweb:0:0).

/// A node's JSON-RPC (`port`), its `result`.
fn real_rpc(port: u16, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "1.0", "id": "t", "method": method, "params": params});
    let response = ureq::post(&format!("http://127.0.0.1:{port}/"))
        // kstd:regtest
        .set("Authorization", "Basic a3N0ZDpyZWd0ZXN0")
        .send_string(&body.to_string());
    let text = match response {
        Ok(r) => r.into_string().unwrap(),
        Err(ureq::Error::Status(_, r)) => r.into_string().unwrap(),
        Err(e) => panic!("{method}: {e}"),
    };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["error"].is_null(), "{method}: {v}");
    v["result"].clone()
}

struct RealChain {
    port: u16,
    ltc: bool,
}

impl RealChain {
    fn mine(&self, blocks: u32) {
        let to = real_rpc(self.port, "getnewaddress", serde_json::json!([]));
        real_rpc(
            self.port,
            "generatetoaddress",
            serde_json::json!([blocks, to]),
        );
    }
    fn tip(&self) -> u32 {
        real_rpc(self.port, "getblockcount", serde_json::json!([]))
            .as_u64()
            .unwrap() as u32
    }
    fn mempool(&self) -> Vec<String> {
        real_rpc(self.port, "getrawmempool", serde_json::json!([]))
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }
    fn pay(&self, address: &str, coins: &str) {
        real_rpc(
            self.port,
            "sendtoaddress",
            serde_json::json!([address, coins]),
        );
    }
    /// The core's light client at this chain's tip (waits up to a minute).
    fn synced(&self, core: &AppCore) {
        let tip = self.tip();
        for _ in 0..300 {
            let seen = if self.ltc {
                core.ltc_sync();
                core.ltc_status().tip_height
            } else {
                core.btc_sync();
                core.btc_status().tip_height
            };
            if seen >= tip {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("the light client didn't reach {tip}");
    }
    /// Mines one block with no transactions in it: the mempool waits.
    fn mine_empty(&self) {
        let to = real_rpc(self.port, "getnewaddress", serde_json::json!([]));
        real_rpc(self.port, "generateblock", serde_json::json!([to, []]));
    }
    fn tick(&self, cores: &[&AppCore]) -> Vec<Notice> {
        let mut notices = Vec::new();
        for core in cores {
            core.sync().unwrap();
            self.synced(core);
            notices.extend(core.swap_tick());
        }
        notices
    }
}

fn real_core(node: &Arc<Node>, dir: &std::path::Path) -> AppCore {
    AppCore::with_environment(
        Arc::clone(node),
        dir.to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    )
}

/// HTLC pinning's detection against a real node: Bob gives BTC or LTC
/// for Alice's KSTD. Alice's claim of his lock is left unmined in the
/// node's mempool (where a pinned claim would sit), and Bob's watch reads
/// the secret from it through the node's RPC and claims the KSTD while the
/// claim is still unmined. Then the claim is mined and both are done.
fn real_kstd_for_coin(chain: RealChain, pin: bool) {
    let node = new_node();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let alice = real_core(&node, dirs[0].path());
    let bob = real_core(&node, dirs[1].path());
    let alice_words = ready(&alice);
    ready(&bob);
    let coin = if chain.ltc { Asset::Ltc } else { Asset::Btc };
    if chain.ltc {
        ltc_on(&alice);
        ltc_on(&bob);
    }
    alice.dev_mine(101).unwrap();
    for core in [&alice, &bob] {
        if chain.ltc {
            ltc_priced(core);
        } else {
            priced(core);
        }
    }
    let address = if chain.ltc {
        bob.ltc_receive().unwrap().address
    } else {
        bob.btc_receive().unwrap().address
    };
    chain.pay(&address, "0.02");
    chain.mine(12);
    chain.synced(&alice);
    chain.synced(&bob);
    let a = alice.reserve_swap_keys().unwrap();
    let b = bob.reserve_swap_keys().unwrap();
    let tip = chain.tip();
    let (kstd_wait, coin_height) = if chain.ltc {
        (200, tip + 30)
    } else {
        (500, tip + 20)
    };
    alice
        .start_swap(
            &Yes,
            SwapTerms {
                counter: a.counter,
                maker: true,
                give: Asset::Kstd,
                give_amount: "1".into(),
                get_amount: "0.001".into(),
                their_key: b.public_key.clone(),
                hash: None,
                our_timeout: kstd_wait,
                their_timeout: coin_height,
                get: Some(coin),
            },
        )
        .unwrap();
    bob.start_swap(
        &Yes,
        SwapTerms {
            counter: b.counter,
            maker: false,
            give: coin,
            give_amount: "0.001".into(),
            get_amount: "1".into(),
            their_key: a.public_key.clone(),
            hash: Some(a.hash.clone()),
            our_timeout: coin_height,
            their_timeout: kstd_wait,
            get: None,
        },
    )
    .unwrap();
    alice.dev_mine(2).unwrap();
    let notices = chain.tick(&[&alice, &bob]);
    assert!(
        titles(&notices).contains(&"Swap: your lock was sent".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    assert_eq!(chain.mempool().len(), 1, "Bob's lock");
    chain.mine(if chain.ltc { 12 } else { 3 });
    let notices = chain.tick(&[&alice]);
    let collecting = format!(
        "Swap: collecting your {}",
        if chain.ltc { "LTC" } else { "BTC" }
    );
    assert!(
        titles(&notices).contains(&collecting),
        "{notices:?} {:?}",
        alice.swaps().unwrap()
    );
    let mut claim = chain.mempool();
    assert_eq!(claim.len(), 1, "Alice's claim, unmined");
    if pin {
        // A real BIP125 pin: a large child of Alice's claim, paying more in
        // fees than Bob's refund may (the guard's cap), so no refund of his
        // lock can replace the two. Then his refund height passes with no
        // block taking them.
        let child = real_pin(&chain, &claim[0], &alice_words);
        claim.push(child);
        claim.sort();
        while chain.tip() <= coin_height {
            chain.mine_empty();
        }
        // Bob's watch can't see the node for one tick (as F-1's fake test
        // does): his refund really goes out, and the node must refuse it
        // under the pin (BIP125 rule 3 against the fee guard's cap).
        bob.mempool_blind_for_tests
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let notices = chain.tick(&[&bob]);
        let back = format!(
            "Swap: taking your {} back",
            if chain.ltc { "LTC" } else { "BTC" }
        );
        assert!(
            titles(&notices).contains(&back),
            "{notices:?} {:?}",
            bob.swaps().unwrap()
        );
        let mut held = chain.mempool();
        held.sort();
        assert_eq!(held, claim, "the node refused Bob's refund");
        bob.mempool_blind_for_tests
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
    // No more coin blocks with transactions: the claim stays in the mempool.
    let notices = chain.tick(&[&bob]);
    assert!(
        titles(&notices).contains(&"Swap: collecting your KSTD".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    alice.dev_mine(1).unwrap();
    chain.tick(&[&bob]);
    assert_eq!(bob.swaps().unwrap()[0].state, "swapped");
    let mut left = chain.mempool();
    left.sort();
    // Pinned: whatever refund Bob tried, the node kept the claim (and its
    // child) and nothing of his.
    assert_eq!(left, claim, "still unmined when Bob was done");
    chain.mine(1);
    chain.tick(&[&alice]);
    assert_eq!(alice.swaps().unwrap()[0].state, "swapped");
}

#[test]
#[ignore = "needs a regtest bitcoind (see above)"]
fn real_btc_claim_seen_in_the_mempool_before_it_is_mined() {
    real_kstd_for_coin(
        RealChain {
            port: 18443,
            ltc: false,
        },
        false,
    );
}

#[test]
#[ignore = "needs a regtest litecoind (see above)"]
fn real_ltc_claim_seen_in_the_mempool_before_it_is_mined() {
    real_kstd_for_coin(
        RealChain {
            port: 19443,
            ltc: true,
        },
        false,
    );
}

/// Block 8 (owner, 2026-12-07): the same swap with Alice's claim pinned on
/// a real node (a large, low-rate child under BIP125 rule 3), and Bob's
/// refund height passed before he looks. His refund can't get in; his
/// watch reads the secret and he collects the KSTD all the same.
#[test]
#[ignore = "needs a regtest bitcoind (see above)"]
fn real_btc_pinned_claim_past_the_refund_height() {
    real_kstd_for_coin(
        RealChain {
            port: 18443,
            ltc: false,
        },
        true,
    );
}

#[test]
#[ignore = "needs a regtest litecoind (see above)"]
fn real_ltc_pinned_claim_past_the_refund_height() {
    real_kstd_for_coin(
        RealChain {
            port: 19443,
            ltc: true,
        },
        true,
    );
}

/// Outputs of the pinning child, and what it pays in fees: 1,200 outputs
/// (about 37,000 vB) for 0.002 coins, about 5 sat/vB, so well above the
/// 100,000 sat a refund of a 0.001 lock may pay (the fee guard's cap).
const PIN_OUTPUTS: usize = 1_200;
const PIN_FEE_SAT: u64 = 200_000;

/// Pins `claim` (Alice's claim, in the node's mempool) with a child that
/// spends its output, signed with her key from `words`, and a coin of the
/// node's own wallet. Returns the child's txid.
fn real_pin(chain: &RealChain, claim: &str, words: &[String]) -> String {
    use keystead_btc::bitcoin::bip32::{ChildNumber, Xpriv};
    use keystead_btc::bitcoin::secp256k1::Secp256k1;
    use keystead_btc::bitcoin::{CompressedPublicKey, NetworkKind, PrivateKey};
    let port = chain.port;
    let tx = real_rpc(port, "getrawtransaction", serde_json::json!([claim, true]));
    assert_eq!(
        tx["vout"].as_array().unwrap().len(),
        1,
        "a claim pays one output"
    );
    let out = &tx["vout"][0];
    let spk = out["scriptPubKey"]["hex"].as_str().unwrap().to_string();
    let value_sat = (out["value"].as_f64().unwrap() * 1e8).round() as u64;

    // Alice's BIP84 key for that output: her words, the coin's account.
    let seed = bip39::Mnemonic::parse(words.join(" ")).unwrap().to_seed("");
    let secp = Secp256k1::new();
    let coin = if chain.ltc {
        keystead_btc::Coin::Litecoin
    } else {
        keystead_btc::Coin::Bitcoin
    };
    let seed64: [u8; 64] = seed;
    let path = keystead_btc::Bip84Account::from_seed_for(&seed64, Network::Regtest, coin)
        .unwrap()
        .path();
    let account = Xpriv::new_master(NetworkKind::Test, &seed)
        .unwrap()
        .derive_priv(&secp, &path)
        .unwrap();
    let wif = (0..2u32)
        .flat_map(|chain| (0..50u32).map(move |i| (chain, i)))
        .find_map(|(branch, i)| {
            let key = account
                .derive_priv(
                    &secp,
                    &[
                        ChildNumber::from_normal_idx(branch).unwrap(),
                        ChildNumber::from_normal_idx(i).unwrap(),
                    ],
                )
                .unwrap();
            let private = PrivateKey::new(key.private_key, NetworkKind::Test);
            let public = CompressedPublicKey::from_private_key(&secp, &private).unwrap();
            let script = keystead_btc::bitcoin::ScriptBuf::new_p2wpkh(&public.wpubkey_hash());
            (hex::encode(script.as_bytes()) == spk).then(|| private.to_wif())
        })
        .expect("the claim pays one of Alice's first addresses");

    // A coin of the node's wallet pays for the child's size and fee.
    let utxos = real_rpc(port, "listunspent", serde_json::json!([1]));
    let coin_in = utxos
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["amount"].as_f64().unwrap() >= 1.0)
        .expect("a funded node wallet")
        .clone();
    let coin_sat = (coin_in["amount"].as_f64().unwrap() * 1e8).round() as u64;
    let mut outputs: Vec<serde_json::Value> = Vec::new();
    // Litecoin's dust limit is higher than Bitcoin's.
    let each_sat: u64 = if chain.ltc { 10_000 } else { 1_000 };
    for _ in 0..PIN_OUTPUTS {
        let a = real_rpc(port, "getnewaddress", serde_json::json!([]));
        outputs.push(serde_json::json!({ a.as_str().unwrap(): each_sat as f64 / 1e8 }));
    }
    let change = real_rpc(port, "getrawchangeaddress", serde_json::json!([]));
    let change_sat = value_sat + coin_sat - PIN_OUTPUTS as u64 * each_sat - PIN_FEE_SAT;
    outputs.push(serde_json::json!({ change.as_str().unwrap(): change_sat as f64 / 1e8 }));
    let inputs = serde_json::json!([
        {"txid": claim, "vout": 0},
        {"txid": coin_in["txid"], "vout": coin_in["vout"]},
    ]);
    let raw = real_rpc(
        port,
        "createrawtransaction",
        serde_json::json!([inputs, outputs]),
    );
    let half = real_rpc(
        port,
        "signrawtransactionwithwallet",
        serde_json::json!([raw]),
    );
    let prev = serde_json::json!([{
        "txid": claim,
        "vout": 0,
        "scriptPubKey": spk,
        "amount": value_sat as f64 / 1e8,
    }]);
    let signed = real_rpc(
        port,
        "signrawtransactionwithkey",
        serde_json::json!([half["hex"], [wif], prev]),
    );
    assert_eq!(signed["complete"], true, "{signed}");
    let child = real_rpc(
        port,
        "sendrawtransaction",
        serde_json::json!([signed["hex"], 0]),
    );
    child.as_str().unwrap().to_string()
}

/// Merge review H-1 (main's BTC review B-1 with this branch's F-2): Bob's lock of
/// his BTC times out, a restart drops the light client's queue, and by
/// then the swap no longer leaves him a safe gap. The light client's own
/// "offer pending payments again" must not send his lock late; only the
/// swap tick re-sends a taker's lock, and only while it is still safe. An
/// ordinary payment that timed out too is still offered (so the offer pass
/// did run). With `forget_txid`, the swap record never learned the lock's
/// txid (sent, then the record wasn't saved; review of the fix, M2): the
/// lock is held back all the same, as a payment into a swap contract.
fn late_taker_lock_after_a_restart(forget_txid: bool) {
    let node = new_node();
    let fake = Fake::default();
    let (alice, bob, _dirs) = kstd_for_btc_kept(&node, &fake, true);
    // A second coin, for an ordinary payment besides the lock.
    fake.pay(&bob.btc_receive().unwrap().address, 500_000);
    bob.btc_sync();
    fake.0.lock().unwrap().time_out = 1;
    alice.dev_mine(2).unwrap();
    tick_all(&[&alice, &bob]);
    let lock_txid = fake.0.lock().unwrap().queued[0].compute_txid();
    bob.prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    fake.0.lock().unwrap().time_out = 1;
    let paid = bob
        .confirm_btc_send(&Yes)
        .expect("a timeout is not a failure");
    {
        let mut chain = fake.0.lock().unwrap();
        assert_eq!(chain.queued.len(), 2, "the lock and the payment, queued");
        // The restart below: the light client's queue doesn't outlive it.
        chain.queued.clear();
        chain.offered.clear();
    }
    assert!(fake.mempool().is_empty());
    // KSTD now a block a second: Alice's 500-block KSTD refund would open
    // long before Bob's BTC one, so his lock may no longer be sent.
    *lock(&bob.kstd_secs_for_tests) = Some(1);
    bob.lock_wallet();
    bob.unlock(PASSWORD).unwrap();
    if forget_txid {
        let mut swaps = lock(&bob.swaps);
        let rec = &mut swaps.as_mut().unwrap().records[0];
        assert_eq!(
            rec.our_lock_txid.as_deref(),
            Some(lock_txid.to_string().as_str())
        );
        rec.our_lock_txid = None;
    }
    for _ in 0..3 {
        bob.btc_sync();
        bob.swap_tick();
    }
    bob.btc_sync();
    let offered: Vec<String> = fake
        .0
        .lock()
        .unwrap()
        .offered
        .iter()
        .map(|t| t.compute_txid().to_string())
        .collect();
    assert!(
        offered.contains(&paid),
        "the ordinary payment is offered again"
    );
    assert!(
        !offered.contains(&lock_txid.to_string()),
        "the late lock was offered again"
    );
    assert!(
        !fake.mempool().iter().any(|t| t.compute_txid() == lock_txid),
        "nor sent"
    );
}

#[test]
fn a_late_taker_lock_is_not_offered_again_after_a_restart() {
    late_taker_lock_after_a_restart(false);
}

#[test]
fn a_late_taker_lock_its_record_never_named_is_not_offered_again() {
    late_taker_lock_after_a_restart(true);
}

/// Review F-1: Alice pins her claim of Bob's BTC just as his refund opens.
/// Bob's refund goes out and sticks, pending, behind it (no node keeps
/// it). When his mempool watch then shows the secret, he must claim
/// Alice's KSTD all the same, not wait on his own refund.
#[test]
fn a_pending_refund_does_not_stop_a_claim_on_a_mempool_secret() {
    let node = new_node();
    let fake = Fake::default();
    let (alice, bob, _dirs) = kstd_for_btc(&node, &fake);
    alice.dev_mine(2).unwrap();
    tick_all(&[&alice, &bob]);
    fake.mine(3);
    tick_all(&[&alice]);
    // Hidden from Bob's watch until his refund is out.
    fake.mempool_services(true, false);
    fake.pin();
    fake.mine(30);
    let notices = tick_all(&[&bob]);
    assert!(
        titles(&notices).contains(&"Swap: taking your BTC back".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    assert!(fake.mempool().is_empty(), "the refund got nowhere");
    fake.mempool_services(false, false);
    let notices = tick_all(&[&bob]);
    assert!(
        titles(&notices).contains(&"Swap: collecting your KSTD".to_string()),
        "{notices:?} {:?}",
        bob.swaps().unwrap()
    );
    alice.dev_mine(1).unwrap();
    tick_all(&[&bob]);
    assert_eq!(bob.swaps().unwrap()[0].state, "swapped");
}

/// Review F-2: only the light client's timeout means "maybe sent"; any
/// other broadcast error means nothing left the wallet.
#[test]
fn only_a_broadcast_timeout_counts_as_maybe_sent() {
    use crate::btc::broadcast_timed_out;
    assert!(broadcast_timed_out(
        "No Bitcoin peer took the transaction in time; try again."
    ));
    assert!(broadcast_timed_out(
        "No Litecoin peer took the transaction in time; try again."
    ));
    assert!(!broadcast_timed_out(
        "The Bitcoin light client isn't running."
    ));
    assert!(!broadcast_timed_out(
        "the transaction could not be handed to any Bitcoin peer"
    ));
}

/// An address no wallet here owns.
fn pay_elsewhere() -> String {
    Address::p2wsh(&ScriptBuf::new(), keystead_btc::bitcoin::Network::Regtest).to_string()
}

/// The open wallet's event log, as text.
fn log_texts(core: &AppCore) -> Vec<String> {
    core.logs().unwrap().into_iter().map(|l| l.text).collect()
}

/// BTC review B-1: a broadcast that times out is kept by the light client and
/// goes out when a peer asks. It must count as sent: its coins spent, its
/// limit count kept, no error for the user (an error invited "try again",
/// and a retry picked other coins and paid twice). After a restart the
/// wallet offers it to peers again.
#[test]
fn a_timed_out_bitcoin_payment_counts_as_sent() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    alice.use_btc_file();
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    priced(&alice);
    let before = alice.btc_left_today().unwrap().unwrap();
    alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    fake.0.lock().unwrap().time_out = 1;
    let txid = alice
        .confirm_btc_send(&Yes)
        .expect("a timeout is not a failure");
    assert!(fake.mempool().is_empty(), "no peer has it yet");
    assert_ne!(
        alice.btc_left_today().unwrap().unwrap(),
        before,
        "its count is kept"
    );
    assert!(
        alice
            .btc_history(10)
            .unwrap()
            .iter()
            .any(|h| h.txid == txid),
        "it shows as a payment not yet in a block"
    );
    assert!(log_texts(&alice)
        .iter()
        .any(|l| l.contains("kept and offered to peers")));

    // A restart: the new client is offered it again, once the swap tick
    // has said which swap locks to hold back (merge review H-1).
    alice.lock_wallet();
    alice.unlock(PASSWORD).unwrap();
    alice.btc_sync();
    alice.swap_tick();
    alice.btc_sync();
    let offered = fake.0.lock().unwrap().offered.clone();
    assert!(
        offered.iter().any(|t| t.compute_txid().to_string() == txid),
        "offered again after the restart"
    );
    // A peer takes it; it confirms like any other.
    fake.mine(1);
    alice.btc_sync();
    assert!(fake
        .0
        .lock()
        .unwrap()
        .blocks
        .last()
        .unwrap()
        .iter()
        .any(|t| t.compute_txid().to_string() == txid));
}

/// BTC review B-5: once a payment is out, a failure to save its record is a
/// warning, never an error: the user would send again, and it would pay
/// twice.
#[test]
fn a_record_that_fails_to_save_after_sending_is_not_an_error() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    priced(&alice);
    alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    alice
        .fail_send_record_for_tests
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let txid = alice.confirm_btc_send(&Yes).expect("sent: not an error");
    assert_eq!(fake.mempool()[0].compute_txid().to_string(), txid);
    assert!(log_texts(&alice)
        .iter()
        .any(|l| l.contains("couldn't save its record") && l.contains("Don't send it again")));
    // Simple mode sees it too, as a notice.
    assert!(alice
        .notices()
        .iter()
        .any(|n| n.title == "Bitcoin payment sent, record not saved"));
    // Saved again: it shows as this wallet's payment.
    alice.btc_sync();
    assert!(alice
        .btc_history(10)
        .unwrap()
        .iter()
        .any(|h| h.txid == txid));
}

/// BTC review B-8: the activity line says what happened: a peer took it.
#[test]
fn a_sent_payment_is_said_to_be_handed_to_a_peer() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    priced(&alice);
    alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    alice.confirm_btc_send(&Yes).unwrap();
    let lines = log_texts(&alice);
    assert!(lines
        .iter()
        .any(|l| l == "A Bitcoin payment was handed to a Bitcoin peer"));
    assert!(!lines.iter().any(|l| l.contains("sent to the network")));
}

/// BTC review B-1 for Litecoin, a day-one coin too: its own client now sends
/// a payment the caller stopped waiting for, so a timeout counts as sent.
#[test]
fn a_timed_out_litecoin_payment_counts_as_sent() {
    use keystead_btc::{ltc_address, parse_ltc_address, LitecoinNetwork};
    let node = new_node();
    let (btc, ltc) = (Fake::default(), Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let core = core_on(&node, dir.path(), &btc);
    let fake = ltc.clone();
    core.use_ltc_net(Box::new(move || {
        Ok(Box::new(FakeNet::new(fake.clone())) as Box<dyn BtcNet>)
    }));
    ready(&core);
    core.set_ltc_settings(LtcSettings { enabled: true }, None)
        .unwrap();
    core.dev_mine(1).unwrap();
    core.sync().unwrap();
    let address = core.ltc_receive().unwrap().address;
    ltc.pay_script(
        parse_ltc_address(&address, LitecoinNetwork::Regtest).unwrap(),
        200_000_000,
    );
    core.ltc_sync();
    core.observe_ltc_price(100_000_000, unix_now());
    let to = ltc_address(
        &ScriptBuf::new_p2wpkh(&keystead_btc::bitcoin::WPubkeyHash::from_byte_array(
            [9; 20],
        )),
        LitecoinNetwork::Regtest,
    )
    .unwrap();
    core.prepare_ltc_send(&to, "0.1", None).unwrap();
    ltc.0.lock().unwrap().time_out = 1;
    core.confirm_ltc_send(&Yes)
        .expect("a timeout is not a failure");
    assert!(log_texts(&core)
        .iter()
        .any(|l| l.contains("No Litecoin peer has taken a payment yet")));
    // Recorded as sent: in History, its coins no longer spendable.
    let txid = ltc.0.lock().unwrap().queued[0].compute_txid().to_string();
    assert!(core.ltc_history(10).unwrap().iter().any(|h| h.txid == txid));
    assert_eq!(core.ltc_status().spendable, "0");
}

/// BTC review B-3: a failed fee estimate never becomes a silent 1 sat/vB. With
/// no estimate ever made, the payment isn't made (the user can set a fee);
/// after one, the last good rate is used and said to be a guess, in the
/// review and in the approval.
#[test]
fn a_failed_fee_estimate_is_said_never_silent() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    priced(&alice);
    // Every payment asks for a new estimate here.
    alice
        .with_btc(|side| {
            side.fee_kept_secs = 0;
            Ok(())
        })
        .unwrap();
    // An estimate from no blocks is only the relay minimum: not good enough.
    fake.0.lock().unwrap().fee_no_blocks = true;
    let refused = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap_err();
    assert!(refused.contains("can't be estimated yet"), "{refused}");
    fake.0.lock().unwrap().fee_no_blocks = false;
    fake.0.lock().unwrap().fee_fails = true;
    let refused = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap_err();
    assert!(refused.contains("can't be estimated yet"), "{refused}");
    // A fee the user sets still works.
    let own = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", Some(3))
        .unwrap();
    assert_eq!(own.fee_note, None);
    alice.cancel_btc_send();
    // One good estimate, then a failure: the earlier rate, said to be a guess.
    fake.0.lock().unwrap().fee_fails = false;
    let good = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    assert_eq!(good.fee_note, None);
    // The fake's estimate, as built: rounding down said 1 for nearly every
    // payment, and 2 when a signature came out a byte shorter, so the check
    // below failed now and then.
    assert_eq!(good.fee_per_vbyte, 2);
    alice.cancel_btc_send();
    fake.0.lock().unwrap().fee_fails = true;
    let guessed = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    assert_eq!(guessed.fee_per_vbyte, good.fee_per_vbyte);
    // The guess is never below what peers relay now (relay minimum 5).
    fake.0.lock().unwrap().fee_fails = false;
    fake.0.lock().unwrap().fee_no_blocks = true;
    alice.cancel_btc_send();
    let floored = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    assert_eq!(floored.fee_per_vbyte, 5, "{floored:?}");
    assert!(floored.fee_note.is_some());
    fake.0.lock().unwrap().fee_no_blocks = false;
    fake.0.lock().unwrap().fee_fails = true;
    alice.cancel_btc_send();
    let guessed = alice
        .prepare_btc_send(&pay_elsewhere(), "0.0001", None)
        .unwrap();
    let note = guessed.fee_note.expect("said to be a guess");
    assert!(
        note.contains("is a guess") && note.contains("speed it up"),
        "{note}"
    );
    struct Check(std::sync::Mutex<String>);
    impl Approver for Check {
        fn approve(&self, a: &Approval) -> Result<bool, UserError> {
            *self.0.lock().unwrap() = a.message.clone();
            Ok(false)
        }
    }
    let check = Check(std::sync::Mutex::default());
    assert!(alice.confirm_btc_send(&check).is_err());
    assert!(check.0.lock().unwrap().contains("is a guess"));
}

/// BTC review B-4: a BTC payee that starts and ends like an address this
/// wallet has paid, but isn't it, gets the look-alike warning in the review
/// and the approval (KSTD's rule).
#[test]
fn a_bitcoin_look_alike_of_a_paid_address_is_warned_of() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    alice.dev_mine(1).unwrap();
    fake.pay(&alice.btc_receive().unwrap().address, 5_000_000);
    alice.btc_sync();
    priced(&alice);
    let to = pay_elsewhere();
    // An address paid before with the same ends and a different middle.
    let mid = to.len() / 2;
    let swap = if &to[mid..=mid] == "q" { "p" } else { "q" };
    let paid = format!("{}{swap}{}", &to[..mid], &to[mid + 1..]);
    alice
        .with_wallet(|active| {
            alice.record_btc_send(
                keystead_btc::Coin::Bitcoin,
                &active.wallet,
                keystead_btc::bitcoin::Txid::all_zeros(),
                paid.clone(),
                1,
            );
            Ok(())
        })
        .unwrap();
    let preview = alice.prepare_btc_send(&to, "0.0001", None).unwrap();
    assert_eq!(preview.lookalike_of.as_deref(), Some(paid.as_str()));
    struct Check(std::sync::Mutex<String>);
    impl Approver for Check {
        fn approve(&self, a: &Approval) -> Result<bool, UserError> {
            *self.0.lock().unwrap() = a.message.clone();
            Ok(false)
        }
    }
    let check = Check(std::sync::Mutex::default());
    assert!(alice.confirm_btc_send(&check).is_err());
    let message = check.0.lock().unwrap().clone();
    assert!(
        message.contains("looks like") && message.contains(&paid),
        "{message}"
    );
}

/// BTC review B-6: peers disagreeing stays shown after the next client
/// reports nothing wrong (a rebuild used to clear it).
#[test]
fn a_peer_disagreement_stays_shown_for_a_day() {
    let node = new_node();
    let fake = Fake::default();
    let dir = tempfile::tempdir().unwrap();
    let alice = core_on(&node, dir.path(), &fake);
    ready(&alice);
    fake.0.lock().unwrap().disagree_once = true;
    alice.btc_sync();
    assert_eq!(alice.btc_status().sync, "peers_disagree");
    alice.btc_sync();
    assert_eq!(alice.btc_status().sync, "peers_disagree", "still shown");
}
