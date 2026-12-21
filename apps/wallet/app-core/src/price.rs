//! The BTC dollar price for spending safety (ADR 0090 #11, #12): the median
//! of several exchanges' public tickers, used only when enough of them
//! agree. Nothing here decides a limit: `wallet-core`'s safety rules take
//! the latest price, however old, and the app says when it is stale.
//!
//! Every answer is hostile input (engineering-rules.md, Security): responses are capped in size,
//! parsed as JSON, and the price string is read as a decimal without
//! floating point.

use std::io::Read;
use std::time::Duration;

/// Micro-US-dollars per BTC: $1 = 1,000,000.
pub type MicroUsd = u128;

/// How far from the median a quote may be and still count as agreeing:
/// 2% (ADR 0090 #11).
pub const AGREE_BPS: u128 = 200;
/// How many sources must answer for their median to be used.
pub const MIN_AGREEING: usize = 2;
/// A price older than this is no price (ADR 0090 #12).
pub const MAX_AGE_SECS: u64 = 60 * 60;
/// The sources are asked at most this often.
pub const REFRESH_SECS: u64 = 5 * 60;

const MAX_RESPONSE_BYTES: u64 = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

/// One exchange's public ticker: no account, no key, and nothing about the
/// wallet in the request.
pub struct Source {
    pub name: &'static str,
    pub url: &'static str,
    /// The last-trade price from the response, as decimal text.
    pub pick: fn(&serde_json::Value) -> Option<&serde_json::Value>,
    /// The exchange gives it as a JSON number (Bitfinex), read as its
    /// shortest decimal text. A number from any other is refused, as a
    /// changed answer is.
    pub numeric: bool,
}

// Coinbase, Kraken and Bitstamp (ADR 0090 #11); the
// median of those that answer, used only if at least 2 answer and all agree
// within 2% (ADR 0093).
pub const SOURCES: &[Source] = &[
    Source {
        name: "Coinbase",
        url: "https://api.coinbase.com/v2/prices/BTC-USD/spot",
        pick: |v| v.get("data")?.get("amount"),
        numeric: false,
    },
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=XBTUSD",
        pick: |v| v.get("result")?.get("XXBTZUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitstamp",
        url: "https://www.bitstamp.net/api/v2/ticker/btcusd/",
        pick: |v| v.get("last"),
        numeric: false,
    },
];

/// The same exchanges' Litecoin tickers (phase 8 L4), under the same rules.
pub const LTC_SOURCES: &[Source] = &[
    Source {
        name: "Coinbase",
        url: "https://api.coinbase.com/v2/prices/LTC-USD/spot",
        pick: |v| v.get("data")?.get("amount"),
        numeric: false,
    },
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=LTCUSD",
        pick: |v| v.get("result")?.get("XLTCZUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitstamp",
        url: "https://www.bitstamp.net/api/v2/ticker/ltcusd/",
        pick: |v| v.get("last"),
        numeric: false,
    },
];

/// The same exchanges' SOL tickers (phase 8 S2), under the same rules.
pub const SOL_SOURCES: &[Source] = &[
    Source {
        name: "Coinbase",
        url: "https://api.coinbase.com/v2/prices/SOL-USD/spot",
        pick: |v| v.get("data")?.get("amount"),
        numeric: false,
    },
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=SOLUSD",
        pick: |v| v.get("result")?.get("SOLUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitstamp",
        url: "https://www.bitstamp.net/api/v2/ticker/solusd/",
        pick: |v| v.get("last"),
        numeric: false,
    },
];

/// The same exchanges' ETH tickers (ADR 0098), under the same rules.
pub const ETH_SOURCES: &[Source] = &[
    Source {
        name: "Coinbase",
        url: "https://api.coinbase.com/v2/prices/ETH-USD/spot",
        pick: |v| v.get("data")?.get("amount"),
        numeric: false,
    },
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=ETHUSD",
        pick: |v| v.get("result")?.get("XETHZUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitstamp",
        url: "https://www.bitstamp.net/api/v2/ticker/ethusd/",
        pick: |v| v.get("last"),
        numeric: false,
    },
];

/// The same exchanges' USDC tickers (ADR 0098 #7): sends count at this
/// price or $1, whichever is higher (`wallet-core`).
pub const USDC_SOURCES: &[Source] = &[
    Source {
        name: "Coinbase",
        url: "https://api.coinbase.com/v2/prices/USDC-USD/spot",
        pick: |v| v.get("data")?.get("amount"),
        numeric: false,
    },
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=USDCUSD",
        pick: |v| v.get("result")?.get("USDCUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitstamp",
        url: "https://www.bitstamp.net/api/v2/ticker/usdcusd/",
        pick: |v| v.get("last"),
        numeric: false,
    },
];

/// XMR (ADR 0098 #14): Kraken's and Bitfinex's XMR/USD and KuCoin's
/// XMR/USDT, as Coinbase and Bitstamp don't list it; the same rules.
pub const XMR_SOURCES: &[Source] = &[
    Source {
        name: "Kraken",
        url: "https://api.kraken.com/0/public/Ticker?pair=XMRUSD",
        pick: |v| v.get("result")?.get("XXMRZUSD")?.get("c")?.get(0),
        numeric: false,
    },
    Source {
        name: "Bitfinex",
        url: "https://api-pub.bitfinex.com/v2/ticker/tXMRUSD",
        // [bid, bid size, ask, ask size, change, change %, last, ...]
        pick: |v| v.get(6),
        numeric: true,
    },
    Source {
        name: "KuCoin",
        url: "https://api.kucoin.com/api/v1/market/orderbook/level1?symbol=XMR-USDT",
        pick: |v| v.get("data")?.get("price"),
        numeric: false,
    },
];

/// Reads a decimal price such as "67123.45" as micro-dollars, rounding
/// down past the sixth decimal. Refuses signs, exponents, empty parts and
/// anything above $10^12, so a hostile answer can't overflow or pass as a
/// price.
pub fn parse_micro_usd(text: &str) -> Option<MicroUsd> {
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, f),
        None => (text, ""),
    };
    if whole.is_empty() || whole.len() > 12 || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > 18 {
        return None;
    }
    let mut micro: u128 = whole.parse::<u128>().ok()?.checked_mul(1_000_000)?;
    let mut scale: u128 = 100_000;
    for b in frac.bytes().take(6) {
        micro = micro.checked_add(u128::from(b - b'0') * scale)?;
        scale /= 10;
    }
    (micro > 0).then_some(micro)
}

/// What the sources' answers say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Every answer within [`AGREE_BPS`] of their median, which is this.
    Agreed(MicroUsd),
    /// Enough answered but they don't all agree: no new price, and sends
    /// count at twice the highest recent one until they do (owner, ADR
    /// 0093). Two can no longer out-vote the third (pentest P-1).
    Disagree,
    /// Fewer than [`MIN_AGREEING`] answered: no new price, and the last
    /// one ages as usual.
    TooFew,
}

/// Reads `quotes`: at least [`MIN_AGREEING`] of them, **all** within
/// [`AGREE_BPS`] of their median. With an even count the median is the
/// floor of the two middle quotes' mean.
pub fn read_quotes(quotes: &[MicroUsd]) -> Reading {
    if quotes.len() < MIN_AGREEING {
        return Reading::TooFew;
    }
    let mut q = quotes.to_vec();
    q.sort_unstable();
    let mid = q.len() / 2;
    let median = if q.len() % 2 == 1 {
        q[mid]
    } else {
        // Each half fits, so the sum of halves never overflows.
        q[mid - 1] / 2 + q[mid] / 2 + (q[mid - 1] % 2 + q[mid] % 2) / 2
    };
    let Some(band) = median.checked_mul(AGREE_BPS) else {
        return Reading::Disagree;
    };
    let band = band / 10_000;
    if q.iter().all(|p| p.abs_diff(median) <= band) {
        Reading::Agreed(median)
    } else {
        Reading::Disagree
    }
}

/// The price `quotes` agree on, if they do ([`read_quotes`]).
pub fn agreed_median(quotes: &[MicroUsd]) -> Option<MicroUsd> {
    match read_quotes(quotes) {
        Reading::Agreed(median) => Some(median),
        Reading::Disagree | Reading::TooFew => None,
    }
}

/// Asks every source once and reads the answers, with the sources that
/// failed (for the log). Blocking: call it from a background thread.
pub fn fetch_btc_usd() -> (Reading, Vec<&'static str>) {
    fetch_usd(SOURCES)
}

/// Asks every one of `sources` once (one coin's tickers).
pub fn fetch_usd(sources: &[Source]) -> (Reading, Vec<&'static str>) {
    let agent = ureq::AgentBuilder::new()
        .timeout(TIMEOUT)
        .redirects(0)
        .build();
    let mut quotes = Vec::new();
    let mut failed = Vec::new();
    for source in sources {
        match ask(&agent, source) {
            Some(p) => quotes.push(p),
            None => failed.push(source.name),
        }
    }
    (read_quotes(&quotes), failed)
}

fn ask(agent: &ureq::Agent, source: &Source) -> Option<MicroUsd> {
    let response = agent.get(source.url).call().ok()?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES)
        .read_to_end(&mut body)
        .ok()?;
    pick_price(source, &body)
}

pub(crate) fn pick_price(source: &Source, body: &[u8]) -> Option<MicroUsd> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    match (source.pick)(&value)? {
        serde_json::Value::String(text) => parse_micro_usd(text),
        // An exponent ("5e-7") is refused by the strict parse, as any odd
        // text is.
        serde_json::Value::Number(n) if source.numeric => parse_micro_usd(&n.to_string()),
        _ => None,
    }
}

/// A coin's price as its status shows it: dollars per coin ("67123.45")
/// and whether it is fresh. On a test network nothing: test coins have no
/// value, and a dollar figure beside them would say otherwise (owner,
/// 2026-12-20; mainnet and testnet share one app from 1.0.0). The price
/// itself is still kept and used for spending safety, so a test network
/// runs mainnet's limits; only what is shown changes.
pub(crate) fn shown_price(
    network: keystead_consensus::Network,
    price: Option<(MicroUsd, u64)>,
    now: u64,
) -> (Option<String>, bool) {
    if network != keystead_consensus::Network::Mainnet {
        return (None, false);
    }
    let fresh = price.is_some_and(|(_, at)| now.saturating_sub(at) <= MAX_AGE_SECS);
    let text = price
        .map(|(micro, _)| format!("{}.{:02}", micro / 1_000_000, (micro % 1_000_000) / 10_000));
    (text, fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_networks_show_no_price_mainnet_does() {
        use keystead_consensus::Network;
        let price = Some((43_567_891_234, 1_000));
        for net in [Network::Testnet, Network::Regtest] {
            assert_eq!(shown_price(net, price, 1_000), (None, false), "{net:?}");
        }
        assert_eq!(
            shown_price(Network::Mainnet, price, 1_000),
            (Some("43567.89".into()), true)
        );
        // Stale after an hour; none without a price.
        assert_eq!(
            shown_price(Network::Mainnet, price, 1_000 + MAX_AGE_SECS + 1),
            (Some("43567.89".into()), false)
        );
        assert_eq!(shown_price(Network::Mainnet, None, 1_000), (None, false));
    }

    #[test]
    fn decimal_prices_parse_without_floats() {
        assert_eq!(parse_micro_usd("67123.45"), Some(67_123_450_000));
        assert_eq!(parse_micro_usd("67123"), Some(67_123_000_000));
        assert_eq!(parse_micro_usd("0.1234569"), Some(123_456));
        assert_eq!(
            parse_micro_usd("67123.450000000000000000"),
            Some(67_123_450_000)
        );
        assert_eq!(parse_micro_usd("67123.4500000000000000000"), None);
        for bad in [
            "",
            ".5",
            "-1",
            "+1",
            "1e5",
            "1,000",
            "0",
            "0.0000001",
            "1.2.3",
            "1234567890123",
        ] {
            assert_eq!(parse_micro_usd(bad), None, "{bad}");
        }
    }

    /// ADR 0093 (owner): the median counts only when every source that
    /// answered agrees with it; a far-off one is a disagreement, not
    /// out-voted.
    #[test]
    fn the_median_is_used_only_when_every_answer_agrees() {
        let k = 1_000_000;
        assert_eq!(read_quotes(&[]), Reading::TooFew);
        assert_eq!(read_quotes(&[60_000 * k]), Reading::TooFew);
        assert_eq!(
            read_quotes(&[60_000 * k, 60_500 * k]),
            Reading::Agreed(60_250 * k)
        );
        assert_eq!(
            read_quotes(&[60_000 * k, 60_100 * k, 61_000 * k]),
            Reading::Agreed(60_100 * k)
        );
        // One far-off source: disagreement, whichever side it is on.
        assert_eq!(
            read_quotes(&[60_000 * k, 60_100 * k, 90_000 * k]),
            Reading::Disagree
        );
        assert_eq!(read_quotes(&[1, 1, 60_000 * k]), Reading::Disagree);
        assert_eq!(
            read_quotes(&[50_000 * k, 60_000 * k, 70_000 * k]),
            Reading::Disagree
        );
        assert_eq!(read_quotes(&[60_000 * k, 66_000 * k]), Reading::Disagree);
        // Odd middle values average without overflow.
        assert_eq!(read_quotes(&[u128::MAX, u128::MAX]), Reading::Disagree);
        assert_eq!(agreed_median(&[3, 3]), Some(3));
    }

    /// Asks the real exchanges: run by hand (`--ignored`) to check that
    /// their ticker shapes haven't changed.
    #[test]
    #[ignore = "needs the internet"]
    fn live_sources_agree() {
        let (price, failed) = fetch_btc_usd();
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert!(matches!(price, Reading::Agreed(_)), "{price:?}");
        let (price, failed) = fetch_usd(LTC_SOURCES);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert!(matches!(price, Reading::Agreed(_)), "{price:?}");
        let (price, failed) = fetch_usd(SOL_SOURCES);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert!(matches!(price, Reading::Agreed(_)), "{price:?}");
        for sources in [ETH_SOURCES, USDC_SOURCES] {
            let (price, failed) = fetch_usd(sources);
            assert!(failed.is_empty(), "failed: {failed:?}");
            assert!(matches!(price, Reading::Agreed(_)), "{price:?}");
        }
    }

    /// Each exchange's ETH and USDC tickers, as they answered on
    /// 2026-10-30.
    #[test]
    fn each_eth_and_usdc_source_reads_its_own_ticker_shape() {
        let eth = [
            r#"{"data":{"amount":"2237.185","base":"ETH","currency":"USD"}}"#,
            r#"{"error":[],"result":{"XETHZUSD":{"a":["2237.94000","3","3.000"],"c":["2237.93000","0.0246"]}}}"#,
            r#"{"timestamp":"1793392147","last":"2237.11","bid":"2237.65"}"#,
        ];
        let want = [2_237_185_000, 2_237_930_000, 2_237_110_000];
        for ((source, body), want) in ETH_SOURCES.iter().zip(eth).zip(want) {
            assert_eq!(
                pick_price(source, body.as_bytes()),
                Some(want),
                "{}",
                source.name
            );
        }
        let usdc = [
            r#"{"data":{"amount":"1","base":"USDC","currency":"USD"}}"#,
            r#"{"error":[],"result":{"USDCUSD":{"a":["0.99970000","7076777","7076777.000"],"c":["0.99960000","196.99"]}}}"#,
            r#"{"timestamp":"1793392148","last":"0.99977","bid":"0.99968"}"#,
        ];
        let want = [1_000_000, 999_600, 999_770];
        for ((source, body), want) in USDC_SOURCES.iter().zip(usdc).zip(want) {
            assert_eq!(
                pick_price(source, body.as_bytes()),
                Some(want),
                "{}",
                source.name
            );
        }
    }

    /// Each exchange's XMR ticker, as it answered on 2026-10-30; Bitfinex's
    /// price is a JSON number.
    #[test]
    fn each_xmr_source_reads_its_own_ticker_shape() {
        let xmr = [
            r#"{"error":[],"result":{"XXMRZUSD":{"a":["587.01000000","16","16.000"],"c":["587.01000000","0.01362838"]}}}"#,
            r#"[587.95,65.87267161,588.09,54.04589308,-19.77,-0.03252447,588.08,3755.99575666,640.37,574.45]"#,
            r#"{"code":"200000","data":{"time":1793403688774,"price":"586.85","bestBid":"586.84"}}"#,
        ];
        let want = [587_010_000, 588_080_000, 586_850_000];
        for ((source, body), want) in XMR_SOURCES.iter().zip(xmr).zip(want) {
            assert_eq!(
                pick_price(source, body.as_bytes()),
                Some(want),
                "{}",
                source.name
            );
        }
        // A number in exponent form, a negative one, or another type: none.
        let bitfinex = &XMR_SOURCES[1];
        for body in [
            "[0,0,0,0,0,0,5e-7]",
            "[0,0,0,0,0,0,-588.1]",
            "[0,0,0,0,0,0,true]",
            "[1]",
        ] {
            assert_eq!(pick_price(bitfinex, body.as_bytes()), None, "{body}");
        }
    }

    /// Each exchange's SOL ticker, as it answered on 2026-10-28.
    #[test]
    fn each_sol_source_reads_its_own_ticker_shape() {
        let bodies = [
            r#"{"data":{"amount":"101.535","base":"SOL","currency":"USD"}}"#,
            r#"{"error":[],"result":{"SOLUSD":{"a":["101.58","34","34.0"],"c":["101.54000","1.7"]}}}"#,
            r#"{"timestamp":"1793210325","last":"101.540","bid":"101.574"}"#,
        ];
        let want = [101_535_000, 101_540_000, 101_540_000];
        for ((source, body), want) in SOL_SOURCES.iter().zip(bodies).zip(want) {
            assert_eq!(
                pick_price(source, body.as_bytes()),
                Some(want),
                "{}",
                source.name
            );
        }
    }

    /// Each exchange's Litecoin ticker, as it answered on 2026-10-28.
    #[test]
    fn each_litecoin_source_reads_its_own_ticker_shape() {
        let bodies = [
            r#"{"data":{"amount":"58.303","base":"LTC","currency":"USD"}}"#,
            r#"{"error":[],"result":{"XLTCZUSD":{"a":["58.35","18","18.0"],"c":["58.35000","0.04"]}}}"#,
            r#"{"timestamp":"1793203730","last":"58.302","bid":"58.330"}"#,
        ];
        let want = [58_303_000, 58_350_000, 58_302_000];
        for ((source, body), want) in LTC_SOURCES.iter().zip(bodies).zip(want) {
            assert_eq!(
                pick_price(source, body.as_bytes()),
                Some(want),
                "{}",
                source.name
            );
        }
    }

    #[test]
    fn each_source_reads_its_own_ticker_shape() {
        let bodies = [
            r#"{"data":{"amount":"67123.45","base":"BTC","currency":"USD"}}"#,
            r#"{"error":[],"result":{"XXBTZUSD":{"c":["67120.10000","0.001"]}}}"#,
            r#"{"last":"67130","high":"68000"}"#,
        ];
        let got: Vec<_> = SOURCES
            .iter()
            .zip(bodies)
            .map(|(s, b)| pick_price(s, b.as_bytes()))
            .collect();
        assert_eq!(
            got,
            vec![
                Some(67_123_450_000),
                Some(67_120_100_000),
                Some(67_130_000_000)
            ]
        );
        // A hostile or changed answer gives no price, never a wrong one.
        for s in SOURCES {
            assert_eq!(pick_price(s, b"{\"last\": 67130}"), None);
            assert_eq!(pick_price(s, b"not json"), None);
        }
    }

    // Exchange answers are hostile input (engineering-rules.md, Security):
    // random ones, many times per run (pentest 2026-10, wallets; app-core
    // can't be fuzzed).
    proptest::proptest! {
        /// Any text: no panic, and a price only for plain decimals, above
        /// zero and below $10^12.
        #[test]
        fn any_text_gives_a_sane_price_or_none(text in "\\PC{0,40}") {
            if let Some(micro) = parse_micro_usd(&text) {
                proptest::prop_assert!(micro > 0);
                proptest::prop_assert!(micro < 1_000_000_000_000 * 1_000_000);
                let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
                proptest::prop_assert!(!whole.is_empty() && whole.bytes().all(|b| b.is_ascii_digit()));
                proptest::prop_assert!(frac.bytes().all(|b| b.is_ascii_digit()));
            }
        }

        /// A plain price reads back exactly, without floats.
        #[test]
        fn plain_prices_read_back(whole in 1u128..1_000_000_000_000, frac in 0u128..1_000_000) {
            let text = format!("{whole}.{frac:06}");
            proptest::prop_assert_eq!(parse_micro_usd(&text), Some(whole * 1_000_000 + frac));
        }

        /// Any quotes: no panic, and an agreed median lies within them,
        /// with every quote (at least two) inside its 2% band.
        #[test]
        fn the_median_lies_within_the_quotes(
            quotes in proptest::collection::vec(proptest::num::u128::ANY, 0..7)
        ) {
            if let Some(median) = agreed_median(&quotes) {
                let lo = quotes.iter().copied().min().unwrap_or(0);
                let hi = quotes.iter().copied().max().unwrap_or(0);
                proptest::prop_assert!(lo <= median && median <= hi);
                let band = median.saturating_mul(AGREE_BPS) / 10_000;
                proptest::prop_assert!(quotes.len() >= MIN_AGREEING);
                proptest::prop_assert!(quotes.iter().all(|q| q.abs_diff(median) <= band));
            } else if quotes.len() >= MIN_AGREEING {
                proptest::prop_assert_eq!(read_quotes(&quotes), Reading::Disagree);
            }
        }

        /// Any answer body, of any source: no panic, and a price only one
        /// the decimal parser would give.
        #[test]
        fn any_answer_body_is_safe(body in proptest::collection::vec(proptest::num::u8::ANY, 0..300)) {
            for source in SOURCES {
                if let Some(price) = pick_price(source, &body) {
                    proptest::prop_assert!(price > 0);
                }
            }
        }

        /// JSON-shaped answers with a hostile price string in the right
        /// place: the price is exactly what the decimal parser says.
        #[test]
        fn a_hostile_price_string_is_parsed_strictly(price in "\\PC{0,30}") {
            let quoted = serde_json::to_string(&price).unwrap();
            let bodies = [
                format!(r#"{{"data":{{"amount":{quoted}}}}}"#),
                format!(r#"{{"result":{{"XXBTZUSD":{{"c":[{quoted}]}}}}}}"#),
                format!(r#"{{"last":{quoted}}}"#),
            ];
            for (source, body) in SOURCES.iter().zip(bodies) {
                proptest::prop_assert_eq!(pick_price(source, body.as_bytes()), parse_micro_usd(&price));
            }
        }
    }
}
