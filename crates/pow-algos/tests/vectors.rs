//! Known answers and real-chain checks for each proof-of-work function
//! (multi-algo.md §13, "Hashes"). Sources are named in
//! tests/vectors/pow_algos.json; Ravencoin's own KawPow vectors are read
//! from the vendored copy.

use keystead_pow_algos::{
    kawpow_epoch, kawpow_final, scrypt_1024_1_1, KawPowContext, PowError, RandomX,
};
use primitive_types::U256;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/vectors/pow_algos.json")).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}

fn reversed(mut b: Vec<u8>) -> Vec<u8> {
    b.reverse();
    b
}

/// Bitcoin's compact target.
fn target_from_bits(bits: u32) -> U256 {
    let exp = bits >> 24;
    let mant = U256::from(bits & 0x007f_ffff);
    if exp <= 3 {
        mant >> (8 * (3 - exp))
    } else {
        mant << (8 * (exp - 3))
    }
}

fn u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes(b.try_into().unwrap())
}

fn sha256d(b: &[u8]) -> [u8; 32] {
    Sha256::digest(Sha256::digest(b)).into()
}

#[test]
fn scrypt_matches_litecoins_own_vectors() {
    for case in vectors()["scrypt_unit"].as_array().unwrap() {
        let input = bytes(&case["input"]);
        let got = scrypt_1024_1_1(&input);
        assert_eq!(reversed(got.to_vec()), bytes(&case["expected_reversed"]));
    }
}

#[test]
fn real_litecoin_headers_meet_their_targets_read_little_endian() {
    for block in vectors()["scrypt_blocks"].as_array().unwrap() {
        let header = bytes(&block["header"]);
        assert_eq!(header.len(), 80);
        // The block's own identity: SHA-256d, shown reversed.
        assert_eq!(reversed(sha256d(&header).to_vec()), bytes(&block["hash"]));
        let target = target_from_bits(u32_le(&header[72..76]));
        let pow = U256::from_little_endian(&scrypt_1024_1_1(&header));
        assert!(pow <= target, "height {}", block["height"]);
        // Another nonce doesn't (by a wide margin at these targets).
        let mut other = header.clone();
        other[76] ^= 1;
        assert!(U256::from_little_endian(&scrypt_1024_1_1(&other)) > target);
    }
}

fn randomx_side(case: &Value, utf8: &str, hex_key: &str) -> Vec<u8> {
    match (case.get(utf8), case.get(hex_key)) {
        (Some(s), _) => s.as_str().unwrap().as_bytes().to_vec(),
        (None, Some(h)) => bytes(h),
        _ => panic!("no {utf8} or {hex_key}"),
    }
}

#[test]
fn randomx_matches_the_reference_tests() {
    for case in vectors()["randomx"].as_array().unwrap() {
        let key = randomx_side(case, "key_utf8", "key_hex");
        let input = randomx_side(case, "input_utf8", "input_hex");
        let mut vm = RandomX::new(&key).unwrap();
        assert_eq!(vm.hash(&input).to_vec(), bytes(&case["hash"]));
    }
}

/// One of Ravencoin's progpow_test_vectors.hpp entries: block, header
/// hash, nonce, mix, final.
type RavencoinVector = (u64, Vec<u8>, u64, Vec<u8>, Vec<u8>);

fn ravencoin_vectors() -> Vec<RavencoinVector> {
    let src = include_str!("../vendor/ravencoin/src/crypto/ethash/progpow_test_vectors.hpp");
    let mut out = Vec::new();
    for line in src.split('{').skip(1) {
        let fields: Vec<&str> = line
            .split([',', '}'])
            .map(|f| f.trim().trim_matches('"'))
            .filter(|f| !f.is_empty())
            .collect();
        let Some(Ok(block)) = fields.first().map(|f| f.parse::<u64>()) else {
            continue;
        };
        if fields.len() < 5 {
            continue;
        }
        out.push((
            block,
            hex::decode(fields[1]).unwrap(),
            u64::from_str_radix(fields[2], 16).unwrap(),
            hex::decode(fields[3]).unwrap(),
            hex::decode(fields[4]).unwrap(),
        ));
    }
    out
}

#[test]
fn kawpow_matches_ravencoins_own_vectors() {
    let cases = ravencoin_vectors();
    // Exactly the file's 13 entries (epochs 0 to 22): none dropped silently.
    assert_eq!(cases.len(), 13);
    let mut context: Option<KawPowContext> = None;
    for (block, header, nonce, mix, final_hash) in cases {
        let epoch = kawpow_epoch(block);
        if context.as_ref().map(KawPowContext::epoch) != Some(epoch) {
            context = Some(KawPowContext::new(epoch).unwrap());
        }
        let header: [u8; 32] = header.try_into().unwrap();
        let got = context
            .as_ref()
            .unwrap()
            .hash(block, &header, nonce)
            .unwrap();
        assert_eq!(got.mix.to_vec(), mix, "block {block}");
        assert_eq!(got.final_hash.to_vec(), final_hash, "block {block}");
        // The cheap pre-check gives the same final hash from the mix.
        let mix: [u8; 32] = mix.try_into().unwrap();
        assert_eq!(
            kawpow_final(block, &header, &mix, nonce).unwrap(),
            got.final_hash
        );
    }
}

#[test]
fn real_ravencoin_blocks_check_out() {
    // Ravencoin's KawPow header (120 bytes): version, prev, merkle, time,
    // bits (76), height (80), nonce64 (88), mix (120). Its header hash is
    // SHA-256d of the first 80, passed to ProgPoW byte-reversed (Ravencoin
    // goes through uint256::GetHex; Keystead's §3 doesn't reverse), and its
    // final hash is read big-endian.
    let mut context: Option<KawPowContext> = None;
    for block in vectors()["kawpow_blocks"].as_array().unwrap() {
        let raw = bytes(&block["header"]);
        assert_eq!(raw.len(), 120);
        let height = u64::from(u32_le(&raw[76..80]));
        assert_eq!(height, block["height"].as_u64().unwrap());
        let nonce = u64::from_le_bytes(raw[80..88].try_into().unwrap());
        let mix_in_header: Vec<u8> = raw[88..120].to_vec();
        let header_hash: [u8; 32] = reversed(sha256d(&raw[..80]).to_vec()).try_into().unwrap();
        let epoch = kawpow_epoch(height);
        if context.as_ref().map(KawPowContext::epoch) != Some(epoch) {
            context = Some(KawPowContext::new(epoch).unwrap());
        }
        let got = context
            .as_ref()
            .unwrap()
            .hash(height, &header_hash, nonce)
            .unwrap();
        // The header stores the mix as a uint256: the result's bytes reversed.
        assert_eq!(reversed(got.mix.to_vec()), mix_in_header, "height {height}");
        let target = target_from_bits(u32_le(&raw[72..76]));
        assert!(
            U256::from_big_endian(&got.final_hash) <= target,
            "height {height}"
        );
        // Ravencoin's block hash after KawPow is the final hash itself
        // (KAWPOWHash_OnlyMix, uint256S(to_hex(final))): its displayed hex
        // is the final hash's bytes as produced. An exact real-chain answer.
        assert_eq!(
            got.final_hash.to_vec(),
            bytes(&block["hash"]),
            "height {height}"
        );
    }
}

/// RandomX promises the same hashes with or without its JIT and hardware
/// AES; checked here with the portable interpreter and software AES.
#[test]
fn randomx_portable_mode_gives_the_same_hashes() {
    for case in vectors()["randomx"].as_array().unwrap() {
        let key = randomx_side(case, "key_utf8", "key_hex");
        let input = randomx_side(case, "input_utf8", "input_hex");
        let mut vm = RandomX::new_portable(&key).unwrap();
        assert_eq!(vm.hash(&input).to_vec(), bytes(&case["hash"]));
    }
    // An empty input hashes too (the C API accepts it), the same either way.
    let a = RandomX::new(b"k").unwrap().hash(&[]);
    assert_eq!(RandomX::new_portable(b"k").unwrap().hash(&[]), a);
}

#[test]
fn kawpow_refuses_a_height_outside_its_epoch_and_heights_past_the_reference() {
    assert!(matches!(
        KawPowContext::new(keystead_pow_algos::KAWPOW_MAX_EPOCH + 1),
        Err(PowError::EpochTooLarge(_))
    ));
    let context = KawPowContext::new(0).unwrap();
    assert!(matches!(
        context.hash(7_500, &[0; 32], 0),
        Err(PowError::WrongEpoch {
            height: 7_500,
            epoch: 0
        })
    ));
    assert!(matches!(
        kawpow_final(1 << 31, &[0; 32], &[0; 32], 0),
        Err(PowError::HeightTooLarge(_))
    ));
}
