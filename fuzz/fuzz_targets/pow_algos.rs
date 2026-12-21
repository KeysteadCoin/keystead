//! The proof-of-work functions (multi-algo.md §3) on hostile input: header
//! bytes, nonces, heights and claimed mixes all chosen by the sender.
//!
//! Properties:
//! - never panics, whatever the input (heights past the reference's range
//!   are refused, not wrapped);
//! - every function is deterministic;
//! - KawPow's cheap pre-check gives exactly the full hash's final hash from
//!   its mix.
#![no_main]

use std::sync::OnceLock;

use keystead_pow_algos::{kawpow_final, scrypt_1024_1_1, KawPowContext, RandomX};
use libfuzzer_sys::fuzz_target;

fn epoch0() -> &'static KawPowContext {
    static CONTEXT: OnceLock<KawPowContext> = OnceLock::new();
    CONTEXT.get_or_init(|| KawPowContext::new(0).expect("the epoch 0 context"))
}

thread_local! {
    static RANDOMX: std::cell::RefCell<RandomX> =
        std::cell::RefCell::new(RandomX::new(b"fuzz key").expect("a RandomX VM"));
}

fn take<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = data.split_first_chunk::<N>()?;
    *data = rest;
    Some(*head)
}

fuzz_target!(|input: &[u8]| {
    let mut data = input;
    let Some([op]) = take::<1>(&mut data) else {
        return;
    };
    match op % 4 {
        0 => {
            let a = scrypt_1024_1_1(data);
            assert_eq!(a, scrypt_1024_1_1(data));
        }
        1 => {
            let (Some(height), Some(header), Some(mix), Some(nonce)) =
                (take::<8>(&mut data), take::<32>(&mut data), take::<32>(&mut data), take::<8>(&mut data))
            else {
                return;
            };
            let height = u64::from_le_bytes(height);
            let nonce = u64::from_le_bytes(nonce);
            let first = kawpow_final(height, &header, &mix, nonce);
            assert_eq!(first.is_ok(), height < 1 << 31);
            if let Ok(a) = first {
                assert_eq!(Ok(a), kawpow_final(height, &header, &mix, nonce).map_err(|_| ()));
            }
        }
        2 => {
            let (Some(height), Some(header), Some(nonce)) =
                (take::<2>(&mut data), take::<32>(&mut data), take::<8>(&mut data))
            else {
                return;
            };
            // Epoch 0's context, built once; heights past it are refused.
            let height = u64::from(u16::from_le_bytes(height));
            let nonce = u64::from_le_bytes(nonce);
            if height >= 7_500 {
                assert!(epoch0().hash(height, &header, nonce).is_err());
                return;
            }
            let result = epoch0().hash(height, &header, nonce).expect("in epoch 0");
            assert_eq!(epoch0().hash(height, &header, nonce).expect("in epoch 0"), result);
            let pre = kawpow_final(height, &header, &result.mix, nonce).expect("a valid height");
            assert_eq!(pre, result.final_hash);
        }
        _ => {
            let input = &data[..data.len().min(1_024)];
            RANDOMX.with(|vm| {
                let mut vm = vm.borrow_mut();
                let a = vm.hash(input);
                assert_eq!(a, vm.hash(input));
            });
        }
    }
});
