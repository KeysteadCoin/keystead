//! SOL history from servers' answers (phase 8): which transactions touch
//! an address (`getSignaturesForAddress`) and what each did to its balance
//! (`getTransaction`). Every answer is hostile input (engineering-rules.md): bounded,
//! read as exact integers, every index checked before use. Two operators
//! must agree on each result (`rpc.rs`); this module only reads one.
//!
//! The amount of every transaction is the address's own balance change,
//! `post − pre` from the transaction's metadata: received less sent, fee
//! included when the address paid it, the rule Bitcoin and Litecoin follow
//! too. It is shown for every transaction; only the label depends on what
//! the transaction was. A plain transfer (System Program transfers, with
//! optional ComputeBudget and Memo instructions, as exchanges add a memo
//! to withdrawals) reads "Received" or "Sent"; anything else is "Other
//! Solana activity", still with its amount.

use serde_json::Value;

use crate::address::SolAddress;

/// The most signatures asked for, and accepted, in one page.
pub const MAX_PAGE: usize = 25;
/// The most accounts a transaction may name, lookup tables included
/// (indexes are one byte).
pub const MAX_ACCOUNTS: usize = 256;
/// The most instructions read from a transaction.
pub const MAX_INSTRUCTIONS: usize = 64;
/// The longest instruction data read, in base58 characters.
const MAX_DATA_CHARS: usize = 2_048;

const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";
const COMPUTE_BUDGET: &str = "ComputeBudget111111111111111111111111111111";
const MEMO_V1: &str = "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo";
const MEMO_V2: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
/// The System Program's `Transfer` instruction (a little-endian u32 tag).
const SYSTEM_TRANSFER: u32 = 2;

/// Why an answer can't be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the server's answer could not be read")]
pub struct Unreadable;

/// One transaction touching the address, from `getSignaturesForAddress`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// Base58, 64 bytes decoded.
    pub id: String,
    pub slot: u64,
    /// Unix seconds, when the server knows them.
    pub time: Option<u64>,
    pub failed: bool,
}

/// What one transaction did to the address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    /// Lamports that left the address (fee included when it paid), and
    /// lamports that reached it: at most one is non-zero.
    pub sent: u64,
    pub received: u64,
    /// The transaction's fee, in lamports, whoever paid it.
    pub fee: u64,
    /// The address paid the fee (it signed first).
    pub paid_fee: bool,
    /// A plain transfer the address took part in; otherwise "Other Solana
    /// activity".
    pub plain_transfer: bool,
    /// The network refused it; only the fee moved.
    pub failed: bool,
    pub time: Option<u64>,
}

fn u64_field(value: &Value, key: &str) -> Result<u64, Unreadable> {
    value.get(key).and_then(Value::as_u64).ok_or(Unreadable)
}

/// A unix time no earlier than Solana's genesis and not absurd.
pub fn is_block_time(t: u64) -> bool {
    (1_500_000_000..=4_102_444_800).contains(&t)
}

/// A block time: `None` for null, unreadable for anything else odd.
fn time_field(value: &Value) -> Result<Option<u64>, Unreadable> {
    match value.get("blockTime") {
        None | Some(Value::Null) => Ok(None),
        Some(t) => t
            .as_u64()
            .filter(|t| is_block_time(*t))
            .map(Some)
            .ok_or(Unreadable),
    }
}

/// A base58 Solana id of exactly `len` bytes.
fn base58_of_len(text: &str, len: usize) -> bool {
    // Base58 of `len` bytes is never longer than 1.37 × len characters.
    text.len() <= len * 2
        && bs58::decode(text)
            .into_vec()
            .is_ok_and(|bytes| bytes.len() == len)
}

/// A transaction id: base58 of exactly 64 bytes.
pub fn is_signature(text: &str) -> bool {
    base58_of_len(text, 64)
}

/// `getSignaturesForAddress`'s result: newest first, at most [`MAX_PAGE`].
/// A page naming an id twice, or out of order (a slot newer than the one
/// before it), is refused: the wallet's reading of the list stops at a
/// known id and resumes below the last one (second review, L5).
pub fn read_signatures(result: &Value) -> Result<Vec<Signature>, Unreadable> {
    let list = result.as_array().ok_or(Unreadable)?;
    if list.len() > MAX_PAGE {
        return Err(Unreadable);
    }
    let page: Vec<Signature> = list
        .iter()
        .map(|entry| {
            let id = entry
                .get("signature")
                .and_then(Value::as_str)
                .ok_or(Unreadable)?;
            if !is_signature(id) {
                return Err(Unreadable);
            }
            Ok(Signature {
                id: id.to_string(),
                slot: u64_field(entry, "slot")?,
                time: time_field(entry)?,
                failed: !matches!(entry.get("err"), None | Some(Value::Null)),
            })
        })
        .collect::<Result<_, _>>()?;
    for (i, sig) in page.iter().enumerate() {
        let out_of_order = i > 0 && sig.slot > page[i - 1].slot;
        if out_of_order || page[..i].iter().any(|s| s.id == sig.id) {
            return Err(Unreadable);
        }
    }
    Ok(page)
}

/// The account list a transaction's balances follow: the message's keys,
/// then for a v0 message the lookup tables' writable and read-only ones;
/// and how many are the message's own. An account named twice is refused,
/// as Solana refuses it (review of the SOL history, L7).
fn accounts<'a>(message: &'a Value, meta: &'a Value) -> Result<(Vec<&'a str>, usize), Unreadable> {
    fn take<'a>(keys: &mut Vec<&'a str>, list: Option<&'a Value>) -> Result<(), Unreadable> {
        let Some(list) = list else {
            return Ok(());
        };
        for key in list.as_array().ok_or(Unreadable)? {
            if keys.len() >= MAX_ACCOUNTS {
                return Err(Unreadable);
            }
            let key = key.as_str().ok_or(Unreadable)?;
            if !base58_of_len(key, 32) || keys.contains(&key) {
                return Err(Unreadable);
            }
            keys.push(key);
        }
        Ok(())
    }
    let mut keys: Vec<&str> = Vec::new();
    take(
        &mut keys,
        Some(message.get("accountKeys").ok_or(Unreadable)?),
    )?;
    let own = keys.len();
    if let Some(loaded) = meta.get("loadedAddresses").filter(|v| !v.is_null()) {
        take(&mut keys, loaded.get("writable"))?;
        take(&mut keys, loaded.get("readonly"))?;
    }
    if own == 0 {
        return Err(Unreadable);
    }
    Ok((keys, own))
}

fn balances(meta: &Value, key: &str, count: usize) -> Result<Vec<u64>, Unreadable> {
    let list = meta.get(key).and_then(Value::as_array).ok_or(Unreadable)?;
    if list.len() != count {
        return Err(Unreadable);
    }
    list.iter().map(|b| b.as_u64().ok_or(Unreadable)).collect()
}

/// Whether every instruction is a System transfer, a ComputeBudget or a
/// Memo instruction, with at least one transfer naming `ours`. A program
/// must be one of the message's own `own` keys: Solana never runs one
/// from a lookup table.
fn plain_transfer(
    message: &Value,
    keys: &[&str],
    own: usize,
    ours: usize,
) -> Result<bool, Unreadable> {
    let list = message
        .get("instructions")
        .and_then(Value::as_array)
        .ok_or(Unreadable)?;
    if list.len() > MAX_INSTRUCTIONS {
        return Err(Unreadable);
    }
    let key_at = |index: &Value| -> Result<usize, Unreadable> {
        index
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < keys.len())
            .ok_or(Unreadable)
    };
    let mut plain = true;
    let mut ours_moved = false;
    for instruction in list {
        let program = key_at(instruction.get("programIdIndex").ok_or(Unreadable)?)?;
        if program >= own {
            return Err(Unreadable);
        }
        let program = keys[program];
        let named: Vec<usize> = instruction
            .get("accounts")
            .and_then(Value::as_array)
            .ok_or(Unreadable)?
            .iter()
            .map(key_at)
            .collect::<Result<_, _>>()?;
        let data = instruction
            .get("data")
            .and_then(Value::as_str)
            .ok_or(Unreadable)?;
        if data.len() > MAX_DATA_CHARS {
            return Err(Unreadable);
        }
        match program {
            SYSTEM_PROGRAM => {
                let bytes = bs58::decode(data).into_vec().map_err(|_| Unreadable)?;
                let tag = bytes
                    .get(..4)
                    .and_then(|b| <[u8; 4]>::try_from(b).ok())
                    .map(u32::from_le_bytes);
                if tag == Some(SYSTEM_TRANSFER) && bytes.len() == 12 && named.len() == 2 {
                    ours_moved |= named.contains(&ours);
                } else {
                    plain = false;
                }
            }
            COMPUTE_BUDGET | MEMO_V1 | MEMO_V2 => {}
            _ => plain = false,
        }
    }
    Ok(plain && ours_moved)
}

/// `getTransaction`'s result (`json` encoding) for `ours`: its own balance
/// change, whatever the transaction was. An address the transaction
/// doesn't name moved nothing.
pub fn read_transaction(result: &Value, ours: &SolAddress) -> Result<Effect, Unreadable> {
    let meta = result
        .get("meta")
        .filter(|m| !m.is_null())
        .ok_or(Unreadable)?;
    let message = result
        .get("transaction")
        .and_then(|t| t.get("message"))
        .ok_or(Unreadable)?;
    let (keys, own) = accounts(message, meta)?;
    let pre = balances(meta, "preBalances", keys.len())?;
    let post = balances(meta, "postBalances", keys.len())?;
    let fee = u64_field(meta, "fee")?;
    let failed = !matches!(meta.get("err"), None | Some(Value::Null));
    let time = time_field(result)?;
    let ours_text = ours.to_string();
    let Some(index) = keys.iter().position(|k| *k == ours_text) else {
        return Ok(Effect {
            sent: 0,
            received: 0,
            fee,
            paid_fee: false,
            plain_transfer: false,
            failed,
            time,
        });
    };
    let (before, after) = (pre[index], post[index]);
    Ok(Effect {
        sent: before.saturating_sub(after),
        received: after.saturating_sub(before),
        fee,
        paid_fee: index == 0,
        plain_transfer: !failed && plain_transfer(message, &keys, own, index)?,
        failed,
        time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(byte: u8) -> String {
        bs58::encode([byte; 32]).into_string()
    }

    fn ours() -> SolAddress {
        SolAddress::from_bytes([1; 32])
    }

    /// System transfer of `lamports`: tag 2, then the amount, both LE.
    fn transfer_data(lamports: u64) -> String {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&lamports.to_le_bytes());
        bs58::encode(bytes).into_string()
    }

    /// We (account 1) receive 0.5 SOL from account 0, who pays the fee.
    fn received(extra: Vec<Value>, extra_keys: Vec<String>) -> Value {
        let mut keys = vec![key(9), key(1), SYSTEM_PROGRAM.to_string()];
        keys.extend(extra_keys);
        let mut instructions = vec![json!({
            "programIdIndex": 2, "accounts": [0, 1], "data": transfer_data(500_000_000)
        })];
        instructions.extend(extra);
        let n = keys.len();
        let mut pre = vec![2_000_000_000u64, 100, 1];
        let mut post = vec![1_499_995_000u64, 500_000_100, 1];
        pre.resize(n, 1);
        post.resize(n, 1);
        json!({
            "slot": 7, "blockTime": 1_793_319_657u64,
            "meta": { "err": null, "fee": 5_000, "preBalances": pre, "postBalances": post },
            "transaction": { "signatures": [], "message": { "accountKeys": keys, "instructions": instructions } }
        })
    }

    #[test]
    fn a_plain_transfer_reads_as_received_with_its_amount() {
        let effect = read_transaction(&received(vec![], vec![]), &ours()).unwrap();
        assert_eq!((effect.received, effect.sent), (500_000_000, 0));
        assert!(effect.plain_transfer && !effect.paid_fee && !effect.failed);
        assert_eq!((effect.fee, effect.time), (5_000, Some(1_793_319_657)));
    }

    #[test]
    fn a_memo_or_compute_budget_keeps_it_a_plain_transfer() {
        for program in [MEMO_V1, MEMO_V2, COMPUTE_BUDGET] {
            let memo =
                json!({ "programIdIndex": 3, "accounts": [], "data": "3vQB7B6MrGQZaxCuFg4oh" });
            let effect =
                read_transaction(&received(vec![memo], vec![program.into()]), &ours()).unwrap();
            assert!(effect.plain_transfer, "{program}");
            assert_eq!(effect.received, 500_000_000);
        }
    }

    #[test]
    fn anything_else_is_other_activity_still_with_its_amount() {
        let swap = json!({ "programIdIndex": 3, "accounts": [0, 1], "data": "" });
        let effect = read_transaction(&received(vec![swap], vec![key(42)]), &ours()).unwrap();
        assert!(!effect.plain_transfer);
        assert_eq!(effect.received, 500_000_000);
        // A system instruction that isn't a transfer (CreateAccount: tag 0).
        let create = json!({ "programIdIndex": 2, "accounts": [0, 1], "data": bs58::encode([0u8; 52]).into_string() });
        let effect = read_transaction(&received(vec![create], vec![]), &ours()).unwrap();
        assert!(!effect.plain_transfer);
        assert_eq!(effect.received, 500_000_000);
    }

    #[test]
    fn a_v0_message_counts_its_lookup_table_accounts() {
        // Our address arrives through a lookup table (index 3).
        let tx = json!({
            "slot": 1, "blockTime": null, "version": 0,
            "meta": {
                "err": null, "fee": 5_000,
                "preBalances": [10_000_000, 1, 0, 7],
                "postBalances": [8_995_000, 1, 0, 1_000_007],
                "loadedAddresses": { "writable": [key(1)], "readonly": [] }
            },
            "transaction": { "message": {
                "accountKeys": [key(9), SYSTEM_PROGRAM, key(5)],
                "instructions": [{ "programIdIndex": 1, "accounts": [0, 3], "data": transfer_data(1_000_000) }]
            } }
        });
        let effect = read_transaction(&tx, &ours()).unwrap();
        assert_eq!((effect.received, effect.time), (1_000_000, None));
        assert!(effect.plain_transfer);
    }

    #[test]
    fn our_own_payment_counts_its_fee_and_a_failed_one_only_the_fee() {
        // We are account 0: we pay 0.5 SOL and the fee.
        let mut tx = received(vec![], vec![]);
        tx["transaction"]["message"]["accountKeys"] = json!([key(1), key(9), SYSTEM_PROGRAM]);
        let effect = read_transaction(&tx, &ours()).unwrap();
        assert_eq!((effect.sent, effect.received), (500_005_000, 0));
        assert!(effect.paid_fee && effect.plain_transfer);

        tx["meta"]["err"] = json!({ "InstructionError": [0, "Custom"] });
        tx["meta"]["postBalances"] = json!([1_999_995_000u64, 100, 1]);
        let effect = read_transaction(&tx, &ours()).unwrap();
        assert_eq!(effect.sent, 5_000);
        assert!(effect.failed && !effect.plain_transfer);
    }

    #[test]
    fn hostile_answers_are_refused() {
        let good = received(vec![], vec![]);
        let mut bad = Vec::new();
        // Balances not lined up with the accounts.
        let mut t = good.clone();
        t["meta"]["preBalances"] = json!([1, 2]);
        bad.push(t);
        // A negative, a float, a string balance.
        for v in [json!(-1), json!(1.5), json!("1")] {
            let mut t = good.clone();
            t["meta"]["postBalances"][1] = v;
            bad.push(t);
        }
        // An instruction naming an account that isn't there.
        let mut t = good.clone();
        t["transaction"]["message"]["instructions"][0]["accounts"] = json!([0, 99]);
        bad.push(t);
        let mut t = good.clone();
        t["transaction"]["message"]["instructions"][0]["programIdIndex"] = json!(300);
        bad.push(t);
        // A key that isn't 32 bytes of base58.
        let mut t = good.clone();
        t["transaction"]["message"]["accountKeys"][0] = json!("0OIl");
        bad.push(t);
        // Too many accounts, too many instructions.
        let mut t = good.clone();
        t["transaction"]["message"]["accountKeys"] = json!(vec![key(3); MAX_ACCOUNTS + 1]);
        bad.push(t);
        let mut t = good.clone();
        t["transaction"]["message"]["instructions"] = json!(vec![
            good["transaction"]["message"]
                ["instructions"][0]
                .clone();
            MAX_INSTRUCTIONS + 1
        ]);
        bad.push(t);
        // An account named twice; a program from a lookup table.
        let mut t = good.clone();
        t["transaction"]["message"]["accountKeys"][1] = json!(key(9));
        bad.push(t);
        let mut t = good.clone();
        t["meta"]["loadedAddresses"] = json!({ "writable": [], "readonly": [key(4)] });
        t["meta"]["preBalances"] = json!([2_000_000_000u64, 100, 1, 1]);
        t["meta"]["postBalances"] = json!([1_499_995_000u64, 500_000_100, 1, 1]);
        t["transaction"]["message"]["instructions"][0]["programIdIndex"] = json!(3);
        bad.push(t);
        // No metadata; an absurd time.
        let mut t = good.clone();
        t["meta"] = Value::Null;
        bad.push(t);
        let mut t = good.clone();
        t["blockTime"] = json!(5);
        bad.push(t);
        for (i, t) in bad.iter().enumerate() {
            assert_eq!(read_transaction(t, &ours()), Err(Unreadable), "case {i}");
        }
    }

    #[test]
    fn signature_pages_are_bounded_and_checked() {
        let sig = bs58::encode([7u8; 64]).into_string();
        let other = bs58::encode([8u8; 64]).into_string();
        let page = json!([
            { "signature": sig, "slot": 9, "blockTime": 1_793_319_657u64, "err": null },
            { "signature": other, "slot": 8, "blockTime": null, "err": { "InstructionError": [0, "x"] } }
        ]);
        let read = read_signatures(&page).unwrap();
        assert_eq!(read.len(), 2);
        assert!(!read[0].failed && read[1].failed);
        assert_eq!(read[1].time, None);

        // An id twice; a slot newer than the one before it.
        let twice = json!([page[0].clone(), page[0].clone()]);
        assert_eq!(read_signatures(&twice), Err(Unreadable));
        let backwards = json!([page[1].clone(), page[0].clone()]);
        assert_eq!(read_signatures(&backwards), Err(Unreadable));
        let mut same_slot = page.clone();
        same_slot[1]["slot"] = json!(9);
        assert_eq!(read_signatures(&same_slot).map(|p| p.len()), Ok(2));

        let too_many = Value::Array(vec![page[0].clone(); MAX_PAGE + 1]);
        assert_eq!(read_signatures(&too_many), Err(Unreadable));
        let short = json!([{ "signature": bs58::encode([7u8; 32]).into_string(), "slot": 1 }]);
        assert_eq!(read_signatures(&short), Err(Unreadable));
        assert_eq!(read_signatures(&json!({ "a": 1 })), Err(Unreadable));
        assert_eq!(
            read_signatures(&json!([{ "signature": sig, "slot": -1 }])),
            Err(Unreadable)
        );
    }
}
