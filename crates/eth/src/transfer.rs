//! ETH and USDC payments: what each sends, its gas, its fees, and what
//! the wallet's own payments that aren't final yet take off the spendable
//! amount (ADR 0098 #4, #5 and #7).

use crate::address::EthAddress;
use crate::amount::{UsdcUnits, Wei};
use crate::network::EthChain;
use crate::rpc::Balances;
use crate::tx::Eip1559;

/// Gas for a plain ETH payment to an account with no code: fixed by the
/// protocol.
pub const ETH_GAS: u64 = 21_000;
/// Gas limit for a USDC `transfer`: Circle's contract uses about 35,000 to
/// 65,000 (more for a recipient's first USDC). Gas not used isn't paid, so
/// the limit only bounds the most the fee can be.
pub const USDC_GAS: u64 = 100_000;
/// One gwei, in wei.
pub const GWEI: u128 = 1_000_000_000;
/// The highest fee per gas a payment may offer, 2,000 gwei: even the worst
/// spikes stayed well below it, so more is almost certainly a typo.
pub const MAX_FEE_PER_GAS: u128 = 2_000 * GWEI;
/// A fee up to this is never "too high" for an ETH payment of at least
/// this size: 0.005 ETH, a USDC payment's fee in a bad spike.
pub const HIGH_FEE_FLOOR: Wei = Wei(5_000_000_000_000_000);
/// Above the floor, an ETH payment's fee may be up to this share of the
/// amount, in percent (as BTC's rule).
pub const HIGH_FEE_PERCENT: u128 = 2;

/// Which asset a payment moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Asset {
    Eth,
    Usdc,
}

impl Asset {
    /// The dollar bucket's name for it (one wallet-wide limit).
    pub fn ticker(self) -> &'static str {
        match self {
            Asset::Eth => "ETH",
            Asset::Usdc => "USDC",
        }
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PaymentError {
    #[error("the amount must be more than zero")]
    Zero,
    #[error("that is more USDC than exists")]
    TooMuchUsdc,
    #[error(
        "that is the USDC contract's own address: anything sent to it is lost. \
         Send to the person's own Ethereum address"
    )]
    ToTheContract,
    #[error("the fee per gas must be more than zero, with the tip no more than it")]
    BadFees,
    #[error("a fee of more than 2,000 gwei per gas is almost certainly a typo")]
    FeeTooHighPerGas,
}

/// What the payment offers per gas (EIP-1559): the most in all, and the
/// tip within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fees {
    max_fee_per_gas: u128,
    max_priority_fee_per_gas: u128,
}

impl Fees {
    pub fn new(
        max_fee_per_gas: u128,
        max_priority_fee_per_gas: u128,
    ) -> Result<Fees, PaymentError> {
        if max_fee_per_gas == 0 || max_priority_fee_per_gas > max_fee_per_gas {
            return Err(PaymentError::BadFees);
        }
        if max_fee_per_gas > MAX_FEE_PER_GAS {
            return Err(PaymentError::FeeTooHighPerGas);
        }
        Ok(Fees {
            max_fee_per_gas,
            max_priority_fee_per_gas,
        })
    }

    pub fn max_fee_per_gas(&self) -> u128 {
        self.max_fee_per_gas
    }

    pub fn max_priority_fee_per_gas(&self) -> u128 {
        self.max_priority_fee_per_gas
    }
}

/// How fast a payment should go: Simple mode uses `Medium`; Advanced mode
/// offers all three or its own [`Fees`] (ADR 0098 #5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Low,
    Medium,
    High,
}

/// The network's going rates: the latest block's base fee and a typical
/// tip, both in wei per gas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeQuote {
    pub base_fee: u128,
    pub tip: u128,
}

impl FeeQuote {
    /// The fees for `speed`. The base fee can rise 12.5% a block, so the
    /// most offered is a multiple of it, plus the tip: about 2 blocks of
    /// rises for `Low`, 6 for `Medium`, 9 for `High` (which also doubles
    /// the tip). Capped at [`MAX_FEE_PER_GAS`].
    pub fn fees(&self, speed: Speed) -> Result<Fees, PaymentError> {
        let (base_times_4, tip) = match speed {
            Speed::Low => (5, self.tip),
            Speed::Medium => (8, self.tip),
            Speed::High => (12, self.tip.saturating_mul(2)),
        };
        let tip = tip.clamp(1, MAX_FEE_PER_GAS);
        let max = (self.base_fee.saturating_mul(base_times_4) / 4)
            .saturating_add(tip)
            .min(MAX_FEE_PER_GAS);
        Fees::new(max, tip)
    }
}

/// One payment: `amount` of `asset` (wei or USDC units) to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Payment {
    asset: Asset,
    to: EthAddress,
    amount: u128,
}

impl Payment {
    pub fn new(
        chain: EthChain,
        asset: Asset,
        to: EthAddress,
        amount: u128,
    ) -> Result<Payment, PaymentError> {
        if amount == 0 {
            return Err(PaymentError::Zero);
        }
        if asset == Asset::Usdc && amount > u128::from(u64::MAX) {
            return Err(PaymentError::TooMuchUsdc);
        }
        // Tokens sent to a token's own contract are the classic way to lose
        // them; ETH sent there is refused by the contract check too.
        if to == chain.usdc_contract() {
            return Err(PaymentError::ToTheContract);
        }
        Ok(Payment { asset, to, amount })
    }

    pub fn asset(&self) -> Asset {
        self.asset
    }

    /// The recipient (for USDC, the person, not the contract).
    pub fn to(&self) -> EthAddress {
        self.to
    }

    /// Wei for ETH, USDC units for USDC.
    pub fn amount(&self) -> u128 {
        self.amount
    }

    pub fn gas_limit(&self) -> u64 {
        match self.asset {
            Asset::Eth => ETH_GAS,
            Asset::Usdc => USDC_GAS,
        }
    }

    /// The most the fee can be: every unit of gas at the most offered.
    pub fn max_fee(&self, fees: &Fees) -> Wei {
        Wei(u128::from(self.gas_limit()).saturating_mul(fees.max_fee_per_gas))
    }

    /// The most ETH that can leave the account: the fee, plus the amount
    /// for an ETH payment.
    pub fn eth_out(&self, fees: &Fees) -> Wei {
        let fee = self.max_fee(fees).0;
        Wei(match self.asset {
            Asset::Eth => fee.saturating_add(self.amount),
            Asset::Usdc => fee,
        })
    }

    pub fn usdc_out(&self) -> UsdcUnits {
        match self.asset {
            Asset::Eth => UsdcUnits(0),
            // At most u64::MAX, checked in `new`.
            Asset::Usdc => UsdcUnits(u64::try_from(self.amount).unwrap_or(u64::MAX)),
        }
    }

    /// The transaction for this payment.
    pub fn transaction(&self, chain: EthChain, nonce: u64, fees: &Fees) -> Eip1559 {
        let (to, value, data) = match self.asset {
            Asset::Eth => (self.to, Wei(self.amount), Vec::new()),
            Asset::Usdc => (
                chain.usdc_contract(),
                Wei(0),
                usdc_transfer_data(&self.to, self.amount),
            ),
        };
        Eip1559 {
            chain_id: chain.chain_id(),
            nonce,
            max_priority_fee_per_gas: fees.max_priority_fee_per_gas,
            max_fee_per_gas: fees.max_fee_per_gas,
            gas_limit: self.gas_limit(),
            to,
            value,
            data,
        }
    }
}

/// `transfer(address,uint256)`: its selector (the first 4 bytes of
/// keccak256 of that text), then the recipient and the amount as 32-byte
/// words.
fn usdc_transfer_data(to: &EthAddress, amount: u128) -> Vec<u8> {
    let mut data = vec![0xa9, 0x05, 0x9c, 0xbb];
    data.extend_from_slice(&[0u8; 12]);
    data.extend_from_slice(to.as_bytes());
    data.extend_from_slice(&[0u8; 16]);
    data.extend_from_slice(&amount.to_be_bytes());
    data
}

/// The largest fee an ETH payment of `amount` may have without the user's
/// deliberate override: never more than the amount, and otherwise the
/// larger of [`HIGH_FEE_FLOOR`] and [`HIGH_FEE_PERCENT`]% of it.
pub fn fee_limit(amount: Wei) -> Wei {
    let share = amount.0.saturating_mul(HIGH_FEE_PERCENT) / 100;
    Wei(amount.0.min(HIGH_FEE_FLOOR.0.max(share)))
}

/// A payment this wallet signed and handed out, until it is final: what it
/// takes off the spendable amounts in the meantime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnSend {
    pub nonce: u64,
    /// Its amount (for ETH) plus its most possible fee.
    pub eth_out: Wei,
    pub usdc_out: UsdcUnits,
}

impl OwnSend {
    /// Final once the finalized block counts its nonce: then the finalized
    /// balance has it, and it can be forgotten.
    pub fn is_final(&self, balances: &Balances) -> bool {
        self.nonce < balances.nonce
    }
}

impl Balances {
    /// ETH that can be sent now with the wallet's own payments taken off:
    /// from the finalized balance, every one it doesn't count yet; from the
    /// newest, every one newer than its nonce.
    pub fn spendable_eth_after(&self, own: &[OwnSend]) -> Wei {
        let since = |nonce: u64| -> u128 {
            own.iter()
                .filter(|s| s.nonce >= nonce)
                .fold(0u128, |sum, s| sum.saturating_add(s.eth_out.0))
        };
        let finalized = self.eth.0.saturating_sub(since(self.nonce));
        let newest = match (self.eth_now, self.nonce_now) {
            (Some(now), Some(nonce)) => now.0.saturating_sub(since(nonce)),
            (Some(now), None) => now.0.saturating_sub(since(self.nonce)),
            (None, _) => finalized,
        };
        Wei(finalized.min(newest))
    }

    /// USDC that can be sent now, the same way; none if USDC couldn't be
    /// read.
    pub fn spendable_usdc_after(&self, own: &[OwnSend]) -> Option<UsdcUnits> {
        let usdc = self.usdc.clone().ok()?;
        let since = |nonce: u64| -> u64 {
            own.iter()
                .filter(|s| s.nonce >= nonce)
                .fold(0u64, |sum, s| sum.saturating_add(s.usdc_out.0))
        };
        let finalized = usdc.0.saturating_sub(since(self.nonce));
        let newest = match (self.usdc_now, self.nonce_now) {
            (Some(now), Some(nonce)) => now.0.saturating_sub(since(nonce)),
            (Some(now), None) => now.0.saturating_sub(since(self.nonce)),
            (None, _) => finalized,
        };
        Some(UsdcUnits(finalized.min(newest)))
    }

    /// The nonce for the next payment: after every payment the servers
    /// show, and after every one of the wallet's own not yet final.
    pub fn next_nonce(&self, own: &[OwnSend]) -> u64 {
        let seen = self.nonce_now.unwrap_or(self.nonce).max(self.nonce);
        own.iter()
            .filter(|s| s.nonce >= self.nonce)
            .map(|s| s.nonce.saturating_add(1))
            .fold(seen, u64::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::Block;

    fn chain() -> EthChain {
        EthChain::Sepolia
    }

    fn friend() -> EthAddress {
        crate::parse_address("0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0")
            .unwrap()
            .address
    }

    fn balances(eth: u128, eth_now: Option<u128>, nonce: u64, nonce_now: Option<u64>) -> Balances {
        Balances {
            block: Block {
                number: 1,
                hash: [1; 32],
            },
            eth: Wei(eth),
            usdc: Ok(UsdcUnits(1_000)),
            eth_now: eth_now.map(Wei),
            usdc_now: Some(UsdcUnits(1_000)),
            nonce,
            nonce_now,
            nonce_high: nonce_now,
            sent_since_final: nonce_now.is_some_and(|n| n > nonce),
            agreeing: 2,
            disagreement: false,
        }
    }

    #[test]
    fn a_usdc_payment_is_a_transfer_call_on_the_pinned_contract() {
        let pay = Payment::new(chain(), Asset::Usdc, friend(), 2_500_000).unwrap();
        let fees = Fees::new(85, 51).unwrap();
        let tx = pay.transaction(chain(), 7, &fees);
        assert_eq!(tx.to, chain().usdc_contract());
        assert_eq!(tx.value, Wei(0));
        assert_eq!(tx.gas_limit, USDC_GAS);
        // The same bytes as the separate implementation's USDC vector.
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/eth_tx.json")).unwrap();
        assert_eq!(
            hex::encode(&tx.data),
            v["cases"][1]["data"].as_str().unwrap()
        );
        use sha3::{Digest, Keccak256};
        assert_eq!(
            Keccak256::digest(b"transfer(address,uint256)")[..4],
            [0xa9, 0x05, 0x9c, 0xbb]
        );
        assert_eq!(pay.eth_out(&fees), Wei(8_500_000));
        assert_eq!(pay.usdc_out(), UsdcUnits(2_500_000));
    }

    #[test]
    fn an_eth_payment_sends_its_value_with_fixed_gas() {
        let pay = Payment::new(chain(), Asset::Eth, friend(), 10).unwrap();
        let fees = Fees::new(3, 1).unwrap();
        let tx = pay.transaction(chain(), 0, &fees);
        assert_eq!(
            (tx.to, tx.value, tx.gas_limit),
            (friend(), Wei(10), ETH_GAS)
        );
        assert!(tx.data.is_empty());
        assert_eq!(tx.chain_id, 11_155_111);
        assert_eq!(pay.eth_out(&fees), Wei(10 + 63_000));
        assert_eq!(pay.usdc_out(), UsdcUnits(0));
    }

    #[test]
    fn bad_payments_and_fees_are_refused() {
        assert_eq!(
            Payment::new(chain(), Asset::Eth, friend(), 0),
            Err(PaymentError::Zero)
        );
        assert_eq!(
            Payment::new(chain(), Asset::Usdc, friend(), u128::from(u64::MAX) + 1),
            Err(PaymentError::TooMuchUsdc)
        );
        for asset in [Asset::Eth, Asset::Usdc] {
            assert_eq!(
                Payment::new(chain(), asset, chain().usdc_contract(), 1),
                Err(PaymentError::ToTheContract)
            );
        }
        assert_eq!(Fees::new(0, 0), Err(PaymentError::BadFees));
        assert_eq!(Fees::new(5, 6), Err(PaymentError::BadFees));
        assert_eq!(
            Fees::new(MAX_FEE_PER_GAS + 1, 1),
            Err(PaymentError::FeeTooHighPerGas)
        );
        assert!(Fees::new(MAX_FEE_PER_GAS, MAX_FEE_PER_GAS).is_ok());
    }

    #[test]
    fn speeds_offer_more_for_faster() {
        let q = FeeQuote {
            base_fee: 40 * GWEI,
            tip: 2 * GWEI,
        };
        let low = q.fees(Speed::Low).unwrap();
        let mid = q.fees(Speed::Medium).unwrap();
        let high = q.fees(Speed::High).unwrap();
        assert_eq!(
            (low.max_fee_per_gas(), low.max_priority_fee_per_gas()),
            (52 * GWEI, 2 * GWEI)
        );
        assert_eq!(
            (mid.max_fee_per_gas(), mid.max_priority_fee_per_gas()),
            (82 * GWEI, 2 * GWEI)
        );
        assert_eq!(
            (high.max_fee_per_gas(), high.max_priority_fee_per_gas()),
            (124 * GWEI, 4 * GWEI)
        );
        // Sepolia's going rates (2026-10-30): 17 wei base, 51 wei tip.
        let sepolia = FeeQuote {
            base_fee: 17,
            tip: 51,
        }
        .fees(Speed::Medium)
        .unwrap();
        assert_eq!(sepolia.max_fee_per_gas(), 85);
        // A server's absurd quote is capped, never offered.
        let wild = FeeQuote {
            base_fee: u128::MAX,
            tip: u128::MAX,
        }
        .fees(Speed::High)
        .unwrap();
        assert_eq!(wild.max_fee_per_gas(), MAX_FEE_PER_GAS);
        // A zero tip still offers one wei.
        let zero = FeeQuote {
            base_fee: 0,
            tip: 0,
        }
        .fees(Speed::Low)
        .unwrap();
        assert_eq!(zero.max_priority_fee_per_gas(), 1);
    }

    #[test]
    fn the_fee_limit_follows_the_amount() {
        let eth = 1_000_000_000_000_000_000;
        assert_eq!(fee_limit(Wei(1_000)), Wei(1_000));
        assert_eq!(fee_limit(Wei(eth / 100)), HIGH_FEE_FLOOR);
        assert_eq!(fee_limit(Wei(eth)), Wei(eth / 50));
        assert_eq!(fee_limit(Wei(u128::MAX)), Wei(u128::MAX / 100));
    }

    #[test]
    fn own_payments_come_off_until_final() {
        let sent = |nonce, eth| OwnSend {
            nonce,
            eth_out: Wei(eth),
            usdc_out: UsdcUnits(100),
        };
        // Finalized: 1,000 at nonce 5. Payment 5 (300) is in the newest
        // block (700 there, nonce 6); payment 6 (200) is still waiting.
        let b = balances(1_000, Some(700), 5, Some(6));
        let own = [sent(5, 300), sent(6, 200)];
        assert_eq!(b.spendable_eth_after(&own), Wei(500));
        // USDC: 1,000 finalized less both payments' 100s.
        assert_eq!(b.spendable_usdc_after(&own), Some(UsdcUnits(800)));
        assert_eq!(b.next_nonce(&own), 7);
        assert!(!own[0].is_final(&b));
        // Payment 4 is final: it no longer counts against anything.
        let older = [sent(4, 999)];
        assert!(older[0].is_final(&b));
        assert_eq!(b.spendable_eth_after(&older), Wei(700));
        assert_eq!(b.next_nonce(&older), 6);
        // No newest reading: the finalized balance less every payment not
        // in it.
        let b = balances(1_000, None, 5, None);
        assert_eq!(b.spendable_eth_after(&own), Wei(500));
        assert_eq!(b.next_nonce(&[]), 5);
        // More out than there is: zero, never a wrap.
        assert_eq!(b.spendable_eth_after(&[sent(5, u128::MAX)]), Wei(0));
    }
}
