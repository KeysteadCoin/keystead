//! "Full history (CSV)" on Taxes and reports (`docs/design/WIRING.md`):
//! every coin's payments in one file, built on this computer and never
//! uploaded. Values in dollars wait for price history; this is the raw
//! record.
//!
//! Bitcoin, Litecoin and SOL rows count received less sent, as Home's
//! Activity does, so change coming back is never a payment (BDK's `sent` is
//! everything the wallet put in). Every cell is plain text that can't run
//! as a spreadsheet formula.

use crate::btc::BtcHistoryItem;
use crate::sol_history::SolHistoryItem;
use crate::HistoryItem;

/// The most rows taken from any one coin. Past it, the screen says how far
/// back the file goes: never cut silently.
pub const MAX_ROWS_PER_COIN: u32 = 10_000;

pub const HEADER: &str = "date_utc,coin,direction,amount,fee,txid,status";

/// One payment as a line of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Unix seconds; `None` for a payment not in a block yet and never
    /// seen with a time.
    pub time: Option<u64>,
    pub coin: &'static str,
    pub direction: &'static str,
    pub amount: String,
    pub fee: String,
    pub txid: String,
    pub status: &'static str,
}

/// A cell as text a spreadsheet takes as text: control and bidirectional
/// characters dropped, a leading `= + - @` defused, quoted when needed.
pub fn cell(text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let defused = if clean.starts_with(['=', '+', '-', '@']) {
        format!("'{clean}")
    } else {
        clean
    };
    if defused.contains([',', '"']) {
        format!("\"{}\"", defused.replace('"', "\"\""))
    } else {
        defused
    }
}

/// Unix seconds as "2026-10-29 21:55:26" (UTC); days to a civil date by
/// Howard Hinnant's algorithm.
pub fn utc(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

/// A KSTD history entry. `None` for an heir's notice that the owner moved
/// their own coins: nothing of this wallet's moved (ADR 0051).
pub fn kstd_row(item: &HistoryItem) -> Option<Row> {
    if item.inheritance {
        return None;
    }
    let direction = match (item.mined, item.staking_reward, item.staking.as_deref()) {
        (true, true, _) => "staking reward",
        (true, false, _) => "mining reward",
        (_, _, Some("staked")) => "staked",
        (_, _, Some(_)) => "unstaked",
        _ if item.to_self => "to self",
        _ if item.outgoing => "sent",
        _ => "received",
    };
    let status = if item.confirmations == 0 {
        "waiting for a block"
    } else if item.possibly_cancelled {
        "possibly cancelled"
    } else if item.is_final {
        "final"
    } else {
        "confirmed"
    };
    Some(Row {
        time: Some(item.time),
        coin: "KSTD",
        direction,
        amount: item.amount.clone().unwrap_or_default(),
        fee: item.fee.clone().unwrap_or_default(),
        txid: item.txid.clone(),
        status,
    })
}

/// A `decimals`-place amount ("0.0015") in base units.
fn units(text: &str, decimals: usize) -> Option<u64> {
    let (whole, frac) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    if whole.is_empty()
        || frac.len() > decimals
        || !(whole.bytes().chain(frac.bytes())).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let frac: u64 = format!("{frac:0<decimals$}").parse().ok()?;
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(10u64.checked_pow(u32::try_from(decimals).ok()?)?)?
        .checked_add(frac)
}

fn from_units(units: u64, decimals: usize) -> String {
    // 8 or 9 decimals: the power always fits.
    let scale = 10u64.pow(decimals as u32);
    let frac = format!("{:0decimals$}", units % scale);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        (units / scale).to_string()
    } else {
        format!("{}.{frac}", units / scale)
    }
}

/// Received less sent: which way, and how much.
fn net(sent: &str, received: &str, decimals: usize) -> Option<(bool, String)> {
    let (sent, received) = (units(sent, decimals)?, units(received, decimals)?);
    Some(if received >= sent {
        (false, from_units(received - sent, decimals))
    } else {
        (true, from_units(sent - received, decimals))
    })
}

/// A Bitcoin or Litecoin payment: received less sent, so change never
/// counts (an outgoing amount includes its fee, as in Activity). `None`
/// for amounts that don't read as 8-decimal numbers.
pub fn coin_row(coin: &'static str, item: &BtcHistoryItem) -> Option<Row> {
    let (out, amount) = net(&item.sent, &item.received, 8)?;
    Some(Row {
        time: item.time,
        coin,
        direction: if out { "sent" } else { "received" },
        amount,
        fee: item.fee.clone().unwrap_or_default(),
        txid: item.txid.clone(),
        status: if item.confirmations == 0 {
            "waiting for a block"
        } else {
            "confirmed"
        },
    })
}

/// A SOL transaction: its own balance change (9 decimals), whatever it
/// was; the direction says when it wasn't a plain transfer. The fee is
/// there only when this wallet paid it. Finalized, as everything in the
/// SOL history is.
pub fn sol_row(item: &SolHistoryItem) -> Option<Row> {
    let (out, amount) = net(&item.sent, &item.received, 9)?;
    let direction = match (item.failed, item.other, out) {
        (true, _, _) => "failed payment (fee)",
        (false, true, true) => "sent (other Solana activity)",
        (false, true, false) => "received (other Solana activity)",
        (false, false, true) => "sent",
        (false, false, false) => "received",
    };
    Some(Row {
        time: item.time,
        coin: "SOL",
        direction,
        amount,
        fee: item.fee.clone().unwrap_or_default(),
        txid: item.txid.clone(),
        status: "finalized",
    })
}

/// The file: newest first (payments not in a block yet on top), one line
/// per row after the header, with Windows-friendly line ends.
pub fn build(mut rows: Vec<Row>) -> String {
    rows.sort_by_key(|r| std::cmp::Reverse(r.time.unwrap_or(u64::MAX)));
    let mut out = String::from(HEADER);
    out.push_str("\r\n");
    for r in &rows {
        let line = [
            r.time.map(utc).unwrap_or_default(),
            r.coin.to_string(),
            r.direction.to_string(),
            r.amount.clone(),
            r.fee.clone(),
            r.txid.clone(),
            r.status.to_string(),
        ]
        .iter()
        .map(|c| cell(c))
        .collect::<Vec<_>>()
        .join(",");
        out.push_str(&line);
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn btc(sent: &str, received: &str) -> BtcHistoryItem {
        BtcHistoryItem {
            txid: "cc".repeat(32),
            sent: sent.into(),
            received: received.into(),
            fee: Some("0.00000282".into()),
            confirmations: 3,
            time: Some(1_793_319_657),
            can_speed_up: false,
            confirming: false,
        }
    }

    #[test]
    fn change_coming_back_is_never_a_payment() {
        let row = coin_row("BTC", &btc("0.0015", "0.0005")).unwrap();
        assert_eq!((row.direction, row.amount.as_str()), ("sent", "0.001"));
        let row = coin_row("LTC", &btc("0", "0.01")).unwrap();
        assert_eq!((row.direction, row.amount.as_str()), ("received", "0.01"));
        let row = coin_row("BTC", &btc("1.5", "0")).unwrap();
        assert_eq!(row.amount, "1.5");
        assert!(coin_row("BTC", &btc("1.5x", "0")).is_none());
        assert!(coin_row("BTC", &btc("0.000000001", "0")).is_none());
    }

    #[test]
    fn cells_cant_run_as_formulas_or_hide_text() {
        assert_eq!(cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(cell("+1"), "'+1");
        assert_eq!(cell("-2"), "'-2");
        assert_eq!(cell("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(cell("a,b"), "\"a,b\"");
        assert_eq!(cell("line\r\nbreak\t"), "linebreak");
        assert_eq!(cell("abc\u{202e}def"), "abcdef");
        assert_eq!(cell("0.001"), "0.001");
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00:00");
        assert_eq!(utc(1_793_319_657), "2026-10-30 00:20:57");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00:00");
    }

    #[test]
    fn the_file_is_newest_first_with_waiting_payments_on_top() {
        let mut waiting = coin_row("BTC", &btc("0", "0.2")).unwrap();
        waiting.time = None;
        let old = Row {
            time: Some(100),
            coin: "KSTD",
            direction: "mining reward",
            amount: "3.46104452".into(),
            fee: String::new(),
            txid: "aa".repeat(32),
            status: "final",
        };
        let new = coin_row("LTC", &btc("0", "1")).unwrap();
        let file = build(vec![old, waiting, new]);
        let lines: Vec<&str> = file.split("\r\n").collect();
        assert_eq!(lines[0], HEADER);
        assert!(lines[1].starts_with(",BTC,received,0.2,"));
        assert!(lines[2].starts_with("2026-10-30 00:20:57,LTC,received,1,"));
        assert!(lines[3].starts_with("1970-01-01 00:01:40,KSTD,mining reward,3.46104452,,"));
        assert_eq!(lines[4], "");
    }

    fn sol(sent: &str, received: &str, failed: bool, other: bool) -> SolHistoryItem {
        SolHistoryItem {
            txid: "5VERv8NMvzbJMEkV8xnrLkEaWRtSz9CosKDYjCJjBRnb".into(),
            sent: sent.into(),
            received: received.into(),
            fee: None,
            confirmations: 1,
            time: Some(1_793_319_657),
            can_speed_up: false,
            confirming: false,
            failed,
            other,
        }
    }

    #[test]
    fn sol_rows_keep_every_amount_to_nine_decimals_and_say_what_they_were() {
        let row = sol_row(&sol("0", "0.500000001", false, false)).unwrap();
        assert_eq!(
            (row.direction, row.amount.as_str(), row.fee.as_str()),
            ("received", "0.500000001", "")
        );
        assert_eq!((row.coin, row.status), ("SOL", "finalized"));
        let mut paid = sol("1.500005", "0", false, false);
        paid.fee = Some("0.000005".into());
        let row = sol_row(&paid).unwrap();
        assert_eq!(
            (row.direction, row.amount.as_str(), row.fee.as_str()),
            ("sent", "1.500005", "0.000005")
        );
        let row = sol_row(&sol("0", "2", false, true)).unwrap();
        assert_eq!(
            (row.direction, row.amount.as_str()),
            ("received (other Solana activity)", "2")
        );
        let row = sol_row(&sol("0.000005", "0", true, false)).unwrap();
        assert_eq!(
            (row.direction, row.amount.as_str()),
            ("failed payment (fee)", "0.000005")
        );
        // Ten decimals isn't a SOL amount.
        assert_eq!(sol_row(&sol("0", "0.0000000001", false, false)), None);
        assert!(build(vec![sol_row(&sol("0", "1", false, true)).unwrap()])
            .contains(",SOL,received (other Solana activity),1,,"));
    }
}
