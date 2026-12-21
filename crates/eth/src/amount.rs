//! Amounts in each asset's base units: never floats, never bare integers
//! passed around as money (engineering-rules.md, Code style).

/// Wei per ETH.
pub const WEI_PER_ETH: u128 = 1_000_000_000_000_000_000;
/// USDC's decimals: one USDC is 1,000,000 units (Circle's contracts).
pub const USDC_DECIMALS: u32 = 6;

/// An amount of ETH in wei. `u128`, not `u64`: 18.45 ETH is already more
/// than `u64::MAX` wei, while all ETH there is (about 1.2 × 10^26 wei) fits
/// in a `u128` with room to spare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Wei(pub u128);

/// An amount of USDC in its smallest units (10^-6 USDC). Every USDC in
/// existence (under 10^11) fits in a `u64` many times over; a server
/// claiming more is refused as malformed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsdcUnits(pub u64);
