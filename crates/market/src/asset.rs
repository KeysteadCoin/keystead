//! The assets the market trades, amounts in their base units, and pairs.

use std::fmt;

use crate::error::MarketError;

/// A supported asset. The order of the variants is the canonical order of a
/// pair's two sides, so it must never change once pools hold balances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Asset {
    Kstd,
    Btc,
    Eth,
    Xmr,
    Ltc,
    Doge,
    Usdc,
}

impl Asset {
    pub const ALL: [Asset; 7] = [
        Asset::Kstd,
        Asset::Btc,
        Asset::Eth,
        Asset::Xmr,
        Asset::Ltc,
        Asset::Doge,
        Asset::Usdc,
    ];

    /// Decimals of each chain's own base unit: satoshi-style 8 for the
    /// Bitcoin family and KSTD, piconero (12) for XMR, wei (18) for ETH, and
    /// USDC's ERC-20 6. The ledger counts in these units so a deposit is
    /// credited exactly as it arrived on its chain.
    pub const fn decimals(self) -> u32 {
        match self {
            Asset::Kstd | Asset::Btc | Asset::Ltc | Asset::Doge => 8,
            Asset::Xmr => 12,
            Asset::Eth => 18,
            Asset::Usdc => 6,
        }
    }

    /// Base units in one whole coin: `10^decimals`.
    pub const fn one(self) -> u128 {
        10u128.pow(self.decimals())
    }

    pub const fn ticker(self) -> &'static str {
        match self {
            Asset::Kstd => "KSTD",
            Asset::Btc => "BTC",
            Asset::Eth => "ETH",
            Asset::Xmr => "XMR",
            Asset::Ltc => "LTC",
            Asset::Doge => "DOGE",
            Asset::Usdc => "USDC",
        }
    }
}

impl fmt::Display for Asset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.ticker())
    }
}

/// A quantity of one asset in that asset's base units. 128 bits because 18
/// decimals (ETH) overflow a `u64` at about 18 ETH. Which asset it counts is
/// always clear from context (a pair side, a balance key), as with
/// `keystead_common::Amount` for KSTD. All arithmetic is checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Units(u128);

impl Units {
    pub const ZERO: Units = Units(0);

    pub const fn new(units: u128) -> Self {
        Units(units)
    }

    pub const fn get(self) -> u128 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub fn checked_add(self, rhs: Units) -> Result<Units, MarketError> {
        self.0
            .checked_add(rhs.0)
            .map(Units)
            .ok_or(MarketError::Overflow)
    }

    pub fn checked_sub(self, rhs: Units) -> Result<Units, MarketError> {
        self.0
            .checked_sub(rhs.0)
            .map(Units)
            .ok_or(MarketError::Overflow)
    }
}

impl fmt::Display for Units {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which side of a pair an asset sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    A,
    B,
}

impl Side {
    pub const fn other(self) -> Side {
        match self {
            Side::A => Side::B,
            Side::B => Side::A,
        }
    }

    pub(crate) const fn index(self) -> usize {
        match self {
            Side::A => 0,
            Side::B => 1,
        }
    }
}

/// Two distinct assets in canonical order (`a < b`), so KSTD/BTC and
/// BTC/KSTD name the same pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pair {
    a: Asset,
    b: Asset,
}

impl Pair {
    pub fn new(x: Asset, y: Asset) -> Result<Pair, MarketError> {
        match x.cmp(&y) {
            std::cmp::Ordering::Less => Ok(Pair { a: x, b: y }),
            std::cmp::Ordering::Greater => Ok(Pair { a: y, b: x }),
            std::cmp::Ordering::Equal => Err(MarketError::SameAsset(x)),
        }
    }

    pub const fn a(self) -> Asset {
        self.a
    }

    pub const fn b(self) -> Asset {
        self.b
    }

    pub fn asset(self, side: Side) -> Asset {
        match side {
            Side::A => self.a,
            Side::B => self.b,
        }
    }

    pub fn side_of(self, asset: Asset) -> Option<Side> {
        if asset == self.a {
            Some(Side::A)
        } else if asset == self.b {
            Some(Side::B)
        } else {
            None
        }
    }

    pub fn has_kstd(self) -> bool {
        self.a == Asset::Kstd || self.b == Asset::Kstd
    }

    /// Every pair of supported assets: 21 pools (one per pair, ADR 0010).
    pub fn all() -> Vec<Pair> {
        let mut out = Vec::new();
        for (i, &x) in Asset::ALL.iter().enumerate() {
            for &y in &Asset::ALL[i + 1..] {
                out.push(Pair { a: x, b: y });
            }
        }
        out
    }
}

impl fmt::Display for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.a, self.b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_match_each_chain() {
        assert_eq!(Asset::Kstd.one(), 100_000_000);
        assert_eq!(Asset::Btc.one(), 100_000_000);
        assert_eq!(Asset::Ltc.one(), 100_000_000);
        assert_eq!(Asset::Doge.one(), 100_000_000);
        assert_eq!(Asset::Xmr.one(), 1_000_000_000_000);
        assert_eq!(Asset::Eth.one(), 1_000_000_000_000_000_000);
        assert_eq!(Asset::Usdc.one(), 1_000_000);
    }

    #[test]
    fn pairs_are_canonical() {
        let p = Pair::new(Asset::Usdc, Asset::Kstd).unwrap();
        assert_eq!(p, Pair::new(Asset::Kstd, Asset::Usdc).unwrap());
        assert_eq!(p.a(), Asset::Kstd);
        assert_eq!(p.side_of(Asset::Usdc), Some(Side::B));
        assert_eq!(p.side_of(Asset::Btc), None);
        assert!(p.has_kstd());
        assert_eq!(
            Pair::new(Asset::Btc, Asset::Btc),
            Err(MarketError::SameAsset(Asset::Btc))
        );
        assert_eq!(Pair::all().len(), 21);
    }

    #[test]
    fn units_arithmetic_is_checked() {
        assert_eq!(
            Units::new(u128::MAX).checked_add(Units::new(1)),
            Err(MarketError::Overflow)
        );
        assert_eq!(
            Units::ZERO.checked_sub(Units::new(1)),
            Err(MarketError::Overflow)
        );
    }
}
