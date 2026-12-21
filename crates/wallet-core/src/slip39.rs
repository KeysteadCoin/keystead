//! SLIP-39: Shamir's Secret-Sharing for Mnemonic Codes
//! (<https://github.com/satoshilabs/slips/blob/master/slip-0039.md>).
//!
//! No audited Rust implementation exists (ADR 0024), so this one follows
//! the standard and Trezor's reference implementation line for line. The
//! cryptographic primitives are not ours:
//! - PBKDF2-HMAC-SHA256 and HMAC-SHA256 come from the audited RustCrypto
//!   crates;
//! - multiplication in GF(256) that touches secret bytes is branch-free
//!   and table-free (constant time). Only public share indices use the
//!   log/exp tables.
//!
//! It must pass the official SLIP-39 test vectors
//! (`tests/vectors/slip39/trezor_vectors.json`). **An external audit is
//! required before mainnet** (ADR 0024).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const RADIX_BITS: usize = 10;
const ID_LENGTH_BITS: u32 = 15;
const ITERATION_EXP_LENGTH_BITS: u32 = 4;
/// Identifier, extendable flag and iteration exponent.
const ID_EXP_LENGTH_WORDS: usize = 2;
const CHECKSUM_LENGTH_WORDS: usize = 3;
/// ID/exponent words, two words of share parameters, and the checksum.
const METADATA_LENGTH_WORDS: usize = ID_EXP_LENGTH_WORDS + 2 + CHECKSUM_LENGTH_WORDS;
const MIN_STRENGTH_BITS: usize = 128;
const MIN_MNEMONIC_LENGTH_WORDS: usize = METADATA_LENGTH_WORDS + MIN_STRENGTH_BITS.div_ceil(10);
/// Longest secret accepted (256 bits), bounding work on hostile input.
const MAX_SECRET_BYTES: usize = 32;
const MAX_SHARE_COUNT: usize = 16;
const DIGEST_LENGTH_BYTES: usize = 4;
const SECRET_INDEX: u8 = 255;
const DIGEST_INDEX: u8 = 254;
const BASE_ITERATION_COUNT: u32 = 10_000;
const ROUND_COUNT: u8 = 4;
const CUSTOMIZATION_STRING_ORIG: &[u8] = b"shamir";
const CUSTOMIZATION_STRING_EXTENDABLE: &[u8] = b"shamir_extendable";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Slip39Error {
    /// Gives the word's position, never the word: a mistyped word is still
    /// most of a secret word.
    #[error(
        "word {0} of a recovery piece is not one of the recovery-piece words. Check the spelling."
    )]
    UnknownWord(usize),
    #[error("a recovery piece has the wrong number of words")]
    BadLength,
    #[error("one of the words in a recovery piece is wrong or out of order")]
    BadChecksum,
    #[error("a recovery piece is damaged (bad padding)")]
    BadPadding,
    #[error("a recovery piece is damaged (its settings do not make sense)")]
    BadParameters,
    #[error("these recovery pieces do not belong together")]
    Mismatch,
    #[error("not enough recovery pieces yet")]
    NotEnough,
    #[error("too many recovery pieces, or pieces from too many groups")]
    TooMany,
    #[error("two different recovery pieces have the same number")]
    DuplicateIndex,
    #[error("these recovery pieces do not combine into a valid backup")]
    BadDigest,
    #[error("no recovery pieces were given")]
    Empty,
    #[error("this recovery piece asks for far more work than any backup Keystead makes, so it was not used")]
    TooSlow,
    #[error("these pieces are not a Keystead family backup")]
    NotFamily,
    #[error("the secret must be at least 16 bytes, at most 32, and an even number of bytes")]
    BadSecret,
    #[error("a passphrase may only use printable ASCII characters")]
    BadPassphrase,
    #[error("invalid sharing settings: {0}")]
    BadSettings(&'static str),
    #[error("the operating system's random number generator failed")]
    Rng,
}

// ---------------------------------------------------------------- words

/// The public SLIP-39 word list (no secret), for checking typed pieces.
pub fn word_list() -> &'static [&'static str] {
    wordlist()
}

fn wordlist() -> &'static [&'static str] {
    static WORDS: OnceLock<Vec<&'static str>> = OnceLock::new();
    WORDS.get_or_init(|| {
        include_str!("slip39_wordlist.txt")
            .lines()
            .map(str::trim)
            .collect()
    })
}

/// Longest piece text accepted before any parsing: 33 words of at most 8
/// letters, with generous room for spacing.
const MAX_MNEMONIC_BYTES: usize = 1_000;

fn mnemonic_to_indices(mnemonic: &str) -> Result<Zeroizing<Vec<u16>>, Slip39Error> {
    if mnemonic.len() > MAX_MNEMONIC_BYTES {
        return Err(Slip39Error::BadLength);
    }
    let mut out = Zeroizing::new(Vec::new());
    for (position, word) in mnemonic.split_whitespace().enumerate() {
        let word = Zeroizing::new(word.to_lowercase());
        let index = wordlist()
            .binary_search(&word.as_str())
            .ok()
            .and_then(|i| u16::try_from(i).ok())
            .ok_or(Slip39Error::UnknownWord(position + 1))?;
        out.push(index);
    }
    Ok(out)
}

fn indices_to_mnemonic(indices: &[u16]) -> Zeroizing<String> {
    // Built in one buffer sized up front, so no partial copy is left behind.
    let mut out = Zeroizing::new(String::with_capacity(indices.len() * 9));
    for (n, &i) in indices.iter().enumerate() {
        if n > 0 {
            out.push(' ');
        }
        out.push_str(wordlist()[usize::from(i)]);
    }
    out
}

// ------------------------------------------------------------- checksum

fn rs1024_polymod(values: impl IntoIterator<Item = u32>) -> u32 {
    const GEN: [u32; 10] = [
        0xE0_E040,
        0x1C1_C080,
        0x383_8100,
        0x707_0200,
        0xE0E_0009,
        0x1C0C_2412,
        0x3808_6C24,
        0x3090_FC48,
        0x21B1_F890,
        0x3F3_F120,
    ];
    let mut chk: u32 = 1;
    for v in values {
        let b = chk >> 20;
        chk = ((chk & 0xF_FFFF) << 10) ^ v;
        for (i, g) in GEN.iter().enumerate() {
            // Masked, not branched: the state is derived from secret words.
            chk ^= g & 0u32.wrapping_sub((b >> i) & 1);
        }
    }
    chk
}

fn customization(extendable: bool) -> &'static [u8] {
    if extendable {
        CUSTOMIZATION_STRING_EXTENDABLE
    } else {
        CUSTOMIZATION_STRING_ORIG
    }
}

fn checksum_values<'a>(extendable: bool, data: &'a [u16]) -> impl Iterator<Item = u32> + 'a {
    customization(extendable)
        .iter()
        .map(|&b| u32::from(b))
        .chain(data.iter().map(|&v| u32::from(v)))
}

fn rs1024_verify(extendable: bool, data: &[u16]) -> bool {
    rs1024_polymod(checksum_values(extendable, data)) == 1
}

fn rs1024_create(extendable: bool, data: &[u16]) -> [u16; 3] {
    let polymod = rs1024_polymod(checksum_values(extendable, data).chain([0, 0, 0])) ^ 1;
    // Each value is masked to 10 bits, so it fits in u16.
    [
        ((polymod >> 20) & 1023) as u16,
        ((polymod >> 10) & 1023) as u16,
        (polymod & 1023) as u16,
    ]
}

// ------------------------------------------------------- bits <-> words

/// `bytes` as `word_count` 10-bit words, zero padding at the front.
fn bytes_to_words(bytes: &[u8], word_count: usize) -> Zeroizing<Vec<u16>> {
    let total_bits = word_count * RADIX_BITS;
    let padding = total_bits - bytes.len() * 8;
    let bit = |i: usize| -> u16 {
        if i < padding {
            0
        } else {
            let j = i - padding;
            u16::from((bytes[j / 8] >> (7 - j % 8)) & 1)
        }
    };
    Zeroizing::new(
        (0..word_count)
            .map(|w| (0..RADIX_BITS).fold(0u16, |acc, k| (acc << 1) | bit(w * RADIX_BITS + k)))
            .collect(),
    )
}

/// The reverse: drops `padding` leading bits, which must be zero.
fn words_to_bytes(words: &[u16], padding: usize) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    let total_bits = words.len() * RADIX_BITS;
    let bit = |i: usize| (words[i / RADIX_BITS] >> (RADIX_BITS - 1 - i % RADIX_BITS)) & 1;
    if (0..padding).any(|i| bit(i) != 0) {
        return Err(Slip39Error::BadPadding);
    }
    let byte_count = (total_bits - padding) / 8;
    let mut out = Zeroizing::new(vec![0u8; byte_count]);
    for (n, byte) in out.iter_mut().enumerate() {
        for k in 0..8 {
            // Bits are 0 or 1, so the cast is exact.
            *byte = (*byte << 1) | bit(padding + n * 8 + k) as u8;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- shares

/// One decoded recovery piece. Fields are private so a piece can only come
/// from decoding or from [`split`], never be built inconsistent.
#[derive(Clone)]
pub struct Share {
    identifier: u16,
    extendable: bool,
    iteration_exponent: u8,
    group_index: u8,
    group_threshold: u8,
    group_count: u8,
    member_index: u8,
    member_threshold: u8,
    value: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Share {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Share(group {}/{} of {}, member {} of threshold {}, <redacted>)",
            self.group_index,
            self.group_threshold,
            self.group_count,
            self.member_index,
            self.member_threshold
        )
    }
}

impl Share {
    /// Decodes and checks one recovery piece (SLIP-39 "Format of the share
    /// mnemonic"). Hostile input: bounded by word count.
    pub fn from_mnemonic(mnemonic: &str) -> Result<Share, Slip39Error> {
        let data = mnemonic_to_indices(mnemonic)?;
        let max_words = METADATA_LENGTH_WORDS + (MAX_SECRET_BYTES * 8).div_ceil(RADIX_BITS);
        if data.len() < MIN_MNEMONIC_LENGTH_WORDS || data.len() > max_words {
            return Err(Slip39Error::BadLength);
        }
        let padding = (RADIX_BITS * (data.len() - METADATA_LENGTH_WORDS)) % 16;
        if padding > 8 {
            return Err(Slip39Error::BadLength);
        }
        let id_exp = (u32::from(data[0]) << 10) | u32::from(data[1]);
        // Masked to 15 and 4 bits, so the casts are exact.
        let identifier = (id_exp >> (ITERATION_EXP_LENGTH_BITS + 1)) as u16;
        let extendable = (id_exp >> ITERATION_EXP_LENGTH_BITS) & 1 == 1;
        let iteration_exponent = (id_exp & 0xF) as u8;
        if !rs1024_verify(extendable, &data) {
            return Err(Slip39Error::BadChecksum);
        }
        let params = (u32::from(data[2]) << 10) | u32::from(data[3]);
        let nibble = |shift: u32| ((params >> shift) & 0xF) as u8;
        let (group_index, group_threshold, group_count, member_index, member_threshold) = (
            nibble(16),
            nibble(12) + 1,
            nibble(8) + 1,
            nibble(4),
            nibble(0) + 1,
        );
        if group_count < group_threshold {
            return Err(Slip39Error::BadParameters);
        }
        let value = words_to_bytes(&data[4..data.len() - CHECKSUM_LENGTH_WORDS], padding)?;
        Ok(Share {
            identifier,
            extendable,
            iteration_exponent,
            group_index,
            group_threshold,
            group_count,
            member_index,
            member_threshold,
            value,
        })
    }

    /// Encodes this piece as words.
    pub fn to_mnemonic(&self) -> Zeroizing<String> {
        let id_exp = (u32::from(self.identifier) << (ITERATION_EXP_LENGTH_BITS + 1))
            | (u32::from(self.extendable) << ITERATION_EXP_LENGTH_BITS)
            | u32::from(self.iteration_exponent);
        let params = (u32::from(self.group_index) << 16)
            | (u32::from(self.group_threshold - 1) << 12)
            | (u32::from(self.group_count - 1) << 8)
            | (u32::from(self.member_index) << 4)
            | u32::from(self.member_threshold - 1);
        // Both are 20-bit values: two 10-bit words each.
        let value_words = (self.value.len() * 8).div_ceil(RADIX_BITS);
        let mut data = Zeroizing::new(Vec::with_capacity(4 + value_words + CHECKSUM_LENGTH_WORDS));
        data.extend([
            (id_exp >> 10) as u16,
            (id_exp & 1023) as u16,
            (params >> 10) as u16,
            (params & 1023) as u16,
        ]);
        data.extend_from_slice(&bytes_to_words(&self.value, value_words));
        let checksum = rs1024_create(self.extendable, &data);
        data.extend(checksum);
        indices_to_mnemonic(&data)
    }

    pub fn extendable(&self) -> bool {
        self.extendable
    }

    pub fn iteration_exponent(&self) -> u8 {
        self.iteration_exponent
    }

    pub fn group_threshold(&self) -> u8 {
        self.group_threshold
    }

    pub fn group_count(&self) -> u8 {
        self.group_count
    }

    pub fn member_threshold(&self) -> u8 {
        self.member_threshold
    }

    /// Whether two decoded pieces are the same piece: public fields first,
    /// then the secret value in constant time.
    fn same_as(&self, other: &Share) -> bool {
        self.common() == other.common()
            && self.group_index == other.group_index
            && self.member_index == other.member_index
            && self.member_threshold == other.member_threshold
            && bool::from(self.value.as_slice().ct_eq(other.value.as_slice()))
    }

    fn common(&self) -> (u16, bool, u8, u8, u8) {
        (
            self.identifier,
            self.extendable,
            self.iteration_exponent,
            self.group_threshold,
            self.group_count,
        )
    }
}

// --------------------------------------------------------------- GF(256)

/// Log and exp tables for GF(256) mod x^8 + x^4 + x^3 + x + 1, generator
/// x + 1. Used **only on public share indices**, never on secret bytes.
fn tables() -> &'static ([u8; 255], [u8; 256]) {
    static TABLES: OnceLock<([u8; 255], [u8; 256])> = OnceLock::new();
    TABLES.get_or_init(|| {
        let (mut exp, mut log) = ([0u8; 255], [0u8; 256]);
        let mut poly: u16 = 1;
        for (i, e) in exp.iter_mut().enumerate() {
            // poly < 256 and i < 255, so both casts are exact.
            *e = poly as u8;
            log[usize::from(poly)] = i as u8;
            poly = (poly << 1) ^ poly;
            if poly & 0x100 != 0 {
                poly ^= 0x11B;
            }
        }
        (exp, log)
    })
}

/// Multiplication in GF(256) without branches or table lookups, so its
/// timing does not depend on the (secret) operands.
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    for _ in 0..8 {
        r ^= a & 0u8.wrapping_sub(b & 1);
        let high = 0u8.wrapping_sub(a >> 7);
        a = (a << 1) ^ (0x1B & high);
        b >>= 1;
    }
    r
}

/// The value at `x` of the polynomial through `shares` (Lagrange). The
/// basis coefficients depend only on the public indices; each secret byte
/// is touched only by the constant-time [`gf_mul`].
fn interpolate(shares: &[(u8, &[u8])], x: u8) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    let mut seen = [false; 256];
    for (index, _) in shares {
        if std::mem::replace(&mut seen[usize::from(*index)], true) {
            return Err(Slip39Error::DuplicateIndex);
        }
    }
    let len = shares
        .first()
        .map(|(_, v)| v.len())
        .ok_or(Slip39Error::Empty)?;
    if shares.iter().any(|(_, v)| v.len() != len) {
        return Err(Slip39Error::Mismatch);
    }
    if let Some((_, value)) = shares.iter().find(|(index, _)| *index == x) {
        return Ok(Zeroizing::new(value.to_vec()));
    }
    let (exp, log) = tables();
    let log_of = |v: u8| u32::from(log[usize::from(v)]);
    let log_prod: u32 = shares.iter().map(|(xi, _)| log_of(xi ^ x)).sum();
    let mut result = Zeroizing::new(vec![0u8; len]);
    for (xi, value) in shares {
        let others: u32 = shares.iter().map(|(xj, _)| log_of(xi ^ xj)).sum();
        // log_prod and others are sums of at most 16 values below 255.
        let log_basis = (log_prod + 255 * 32 - log_of(xi ^ x) - others) % 255;
        let basis = exp[log_basis as usize];
        for (r, &v) in result.iter_mut().zip(value.iter()) {
            *r ^= gf_mul(basis, v);
        }
    }
    Ok(result)
}

fn random_bytes(len: usize) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    let mut out = Zeroizing::new(vec![0u8; len]);
    getrandom::getrandom(&mut out).map_err(|_| Slip39Error::Rng)?;
    Ok(out)
}

fn create_digest(random_part: &[u8], secret: &[u8]) -> [u8; DIGEST_LENGTH_BYTES] {
    // HMAC accepts keys of any length.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(random_part)
        .unwrap_or_else(|_| unreachable!("HMAC takes keys of any length"));
    mac.update(secret);
    let full = mac.finalize().into_bytes();
    let mut digest = [0u8; DIGEST_LENGTH_BYTES];
    digest.copy_from_slice(&full[..DIGEST_LENGTH_BYTES]);
    digest
}

/// A share before encoding: its index and its (secret) value.
type RawShare = (u8, Zeroizing<Vec<u8>>);

fn split_secret(threshold: u8, count: u8, secret: &[u8]) -> Result<Vec<RawShare>, Slip39Error> {
    if threshold < 1 || threshold > count || usize::from(count) > MAX_SHARE_COUNT {
        return Err(Slip39Error::BadSettings(
            "threshold must be between 1 and the count, and the count at most 16",
        ));
    }
    if threshold == 1 {
        return Ok((0..count)
            .map(|i| (i, Zeroizing::new(secret.to_vec())))
            .collect());
    }
    let random_count = threshold - 2;
    let mut shares: Vec<RawShare> = Vec::new();
    for i in 0..random_count {
        shares.push((i, random_bytes(secret.len())?));
    }
    let random_part = random_bytes(secret.len() - DIGEST_LENGTH_BYTES)?;
    let mut digest_share = Zeroizing::new(Vec::with_capacity(secret.len()));
    digest_share.extend_from_slice(&create_digest(&random_part, secret));
    digest_share.extend_from_slice(&random_part);
    let mut base: Vec<(u8, &[u8])> = shares.iter().map(|(i, v)| (*i, v.as_slice())).collect();
    base.push((DIGEST_INDEX, &digest_share));
    base.push((SECRET_INDEX, secret));
    let mut extra = Vec::new();
    for i in random_count..count {
        extra.push((i, interpolate(&base, i)?));
    }
    shares.extend(extra);
    Ok(shares)
}

fn recover_secret(
    threshold: u8,
    shares: &[(u8, &[u8])],
) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    if threshold == 1 {
        let (_, value) = shares.first().ok_or(Slip39Error::Empty)?;
        return Ok(Zeroizing::new(value.to_vec()));
    }
    let secret = interpolate(shares, SECRET_INDEX)?;
    let digest_share = interpolate(shares, DIGEST_INDEX)?;
    if digest_share.len() < DIGEST_LENGTH_BYTES {
        return Err(Slip39Error::BadDigest);
    }
    let (digest, random_part) = digest_share.split_at(DIGEST_LENGTH_BYTES);
    if !bool::from(digest.ct_eq(&create_digest(random_part, &secret))) {
        return Err(Slip39Error::BadDigest);
    }
    Ok(secret)
}

// ------------------------------------------------------------ encryption

fn salt(identifier: u16, extendable: bool) -> Vec<u8> {
    if extendable {
        Vec::new()
    } else {
        let mut s = CUSTOMIZATION_STRING_ORIG.to_vec();
        s.extend_from_slice(&identifier.to_be_bytes());
        s
    }
}

/// The 4-round Feistel network of SLIP-39, with PBKDF2-HMAC-SHA256 as the
/// round function. `decrypt` runs the rounds in reverse.
fn feistel(
    input: &[u8],
    passphrase: &[u8],
    iteration_exponent: u8,
    identifier: u16,
    extendable: bool,
    decrypt: bool,
) -> Zeroizing<Vec<u8>> {
    let half = input.len() / 2;
    let mut l = Zeroizing::new(input[..half].to_vec());
    let mut r = Zeroizing::new(input[half..].to_vec());
    let salt = salt(identifier, extendable);
    let iterations = (BASE_ITERATION_COUNT << iteration_exponent) / u32::from(ROUND_COUNT);
    let rounds: Vec<u8> = if decrypt {
        (0..ROUND_COUNT).rev().collect()
    } else {
        (0..ROUND_COUNT).collect()
    };
    for i in rounds {
        let mut password = Zeroizing::new(vec![i]);
        password.extend_from_slice(passphrase);
        let mut round_salt = Zeroizing::new(Vec::with_capacity(salt.len() + r.len()));
        round_salt.extend_from_slice(&salt);
        round_salt.extend_from_slice(&r);
        let mut f = Zeroizing::new(vec![0u8; r.len()]);
        pbkdf2::pbkdf2_hmac::<Sha256>(&password, &round_salt, iterations, &mut f);
        let new_r: Zeroizing<Vec<u8>> =
            Zeroizing::new(l.iter().zip(f.iter()).map(|(a, b)| a ^ b).collect());
        l = std::mem::replace(&mut r, new_r);
    }
    // Sized up front: growing would free a copy of half the secret unwiped.
    let mut out = Zeroizing::new(Vec::with_capacity(input.len()));
    out.extend_from_slice(&r);
    out.extend_from_slice(&l);
    out
}

fn check_passphrase(passphrase: &[u8]) -> Result<(), Slip39Error> {
    if passphrase.iter().all(|b| (32..=126).contains(b)) {
        Ok(())
    } else {
        Err(Slip39Error::BadPassphrase)
    }
}

// ------------------------------------------------------------------- API

/// How one group is shared: `threshold` of `count` members.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub threshold: u8,
    pub count: u8,
}

/// Splits `master_secret` into recovery pieces: one list of words per
/// member, grouped. Any `group_threshold` groups, each with its own member
/// threshold of pieces, rebuild the secret.
pub fn split(
    master_secret: &[u8],
    passphrase: &[u8],
    group_threshold: u8,
    groups: &[Group],
    iteration_exponent: u8,
    extendable: bool,
) -> Result<Vec<Vec<Zeroizing<String>>>, Slip39Error> {
    let identifier = {
        let random = random_bytes(2)?;
        u16::from_be_bytes([random[0], random[1]]) & ((1 << ID_LENGTH_BITS) - 1)
    };
    split_with_identifier(
        master_secret,
        passphrase,
        group_threshold,
        groups,
        iteration_exponent,
        extendable,
        identifier,
    )
}

fn split_with_identifier(
    master_secret: &[u8],
    passphrase: &[u8],
    group_threshold: u8,
    groups: &[Group],
    iteration_exponent: u8,
    extendable: bool,
    identifier: u16,
) -> Result<Vec<Vec<Zeroizing<String>>>, Slip39Error> {
    let len = master_secret.len();
    if !(MIN_STRENGTH_BITS / 8..=MAX_SECRET_BYTES).contains(&len) || !len.is_multiple_of(2) {
        return Err(Slip39Error::BadSecret);
    }
    check_passphrase(passphrase)?;
    if iteration_exponent > 15 {
        return Err(Slip39Error::BadSettings(
            "the iteration exponent must be at most 15",
        ));
    }
    if groups.is_empty() || groups.len() > MAX_SHARE_COUNT {
        return Err(Slip39Error::BadSettings(
            "there must be between 1 and 16 groups",
        ));
    }
    if group_threshold < 1 || usize::from(group_threshold) > groups.len() {
        return Err(Slip39Error::BadSettings(
            "the group threshold must be between 1 and the number of groups",
        ));
    }
    if groups.iter().any(|g| g.threshold == 1 && g.count > 1) {
        return Err(Slip39Error::BadSettings(
            "a group with threshold 1 must have exactly 1 member",
        ));
    }
    let ems = feistel(
        master_secret,
        passphrase,
        iteration_exponent,
        identifier,
        extendable,
        false,
    );
    // groups.len() <= 16, so it fits in u8.
    let group_shares = split_secret(group_threshold, groups.len() as u8, &ems)?;
    let mut out = Vec::new();
    for (group, (group_index, group_secret)) in groups.iter().zip(group_shares.iter()) {
        let members = split_secret(group.threshold, group.count, group_secret)?;
        out.push(
            members
                .into_iter()
                .map(|(member_index, value)| {
                    Share {
                        identifier,
                        extendable,
                        iteration_exponent,
                        group_index: *group_index,
                        group_threshold,
                        group_count: groups.len() as u8,
                        member_index,
                        member_threshold: group.threshold,
                        value,
                    }
                    .to_mnemonic()
                })
                .collect(),
        );
    }
    Ok(out)
}

/// Highest iteration exponent [`combine`] accepts. Each step doubles the
/// work; at 15 a single hostile piece would mean minutes of CPU. Every
/// official vector uses 3 or less; Keystead's own pieces use 1.
pub const MAX_ITERATION_EXPONENT: u8 = 5;

/// Decodes recovery pieces without combining them, so a caller can check
/// their settings first.
pub fn decode(mnemonics: &[&str]) -> Result<Vec<Share>, Slip39Error> {
    if mnemonics.is_empty() {
        return Err(Slip39Error::Empty);
    }
    if mnemonics.len() > MAX_SHARE_COUNT * MAX_SHARE_COUNT {
        return Err(Slip39Error::TooMany);
    }
    mnemonics.iter().map(|m| Share::from_mnemonic(m)).collect()
}

/// Rebuilds the master secret from recovery pieces (SLIP-39
/// `combine_mnemonics`), refusing pieces that ask for more than
/// [`MAX_ITERATION_EXPONENT`]. Exactly the group threshold of groups is
/// needed, each with exactly its member threshold of pieces; a piece given
/// twice counts once.
pub fn combine(mnemonics: &[&str], passphrase: &[u8]) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    combine_shares(&decode(mnemonics)?, passphrase, MAX_ITERATION_EXPONENT)
}

/// [`combine`] for already decoded pieces, with the caller's work limit.
pub fn combine_shares(
    shares: &[Share],
    passphrase: &[u8],
    max_iteration_exponent: u8,
) -> Result<Zeroizing<Vec<u8>>, Slip39Error> {
    let first = shares.first().ok_or(Slip39Error::Empty)?;
    check_passphrase(passphrase)?;
    if shares.iter().any(|s| s.common() != first.common()) {
        return Err(Slip39Error::Mismatch);
    }
    // Checked before any key stretching is run.
    if first.iteration_exponent > max_iteration_exponent {
        return Err(Slip39Error::TooSlow);
    }
    // Group the pieces; identical pieces collapse, as in the reference.
    let mut groups: BTreeMap<u8, Vec<&Share>> = BTreeMap::new();
    for share in shares {
        let group = groups.entry(share.group_index).or_default();
        if group
            .iter()
            .any(|s| s.member_threshold != share.member_threshold)
        {
            return Err(Slip39Error::Mismatch);
        }
        if !group.iter().any(|s| s.same_as(share)) {
            group.push(share);
        }
    }
    if groups.len() < usize::from(first.group_threshold) {
        return Err(Slip39Error::NotEnough);
    }
    if groups.len() != usize::from(first.group_threshold) {
        return Err(Slip39Error::TooMany);
    }
    let mut group_secrets = Vec::new();
    for (group_index, members) in &groups {
        let threshold = members[0].member_threshold;
        if members.len() < usize::from(threshold) {
            return Err(Slip39Error::NotEnough);
        }
        if members.len() != usize::from(threshold) {
            return Err(Slip39Error::TooMany);
        }
        let raw: Vec<(u8, &[u8])> = members
            .iter()
            .map(|s| (s.member_index, s.value.as_slice()))
            .collect();
        group_secrets.push((*group_index, recover_secret(threshold, &raw)?));
    }
    let raw: Vec<(u8, &[u8])> = group_secrets
        .iter()
        .map(|(i, v)| (*i, v.as_slice()))
        .collect();
    let ems = recover_secret(first.group_threshold, &raw)?;
    Ok(feistel(
        &ems,
        passphrase,
        first.iteration_exponent,
        first.identifier,
        first.extendable,
        true,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordlist_is_the_standard_one() {
        let words = wordlist();
        assert_eq!(words.len(), 1024);
        assert!(words.windows(2).all(|w| w[0] < w[1]), "sorted and unique");
        // The standard's property: the first 4 letters identify a word.
        let mut prefixes: Vec<&str> = words.iter().map(|w| &w[..w.len().min(4)]).collect();
        prefixes.dedup();
        assert_eq!(prefixes.len(), 1024);
        assert_eq!(
            include_str!("slip39_wordlist.txt"),
            include_str!("../../../tests/vectors/slip39/wordlist.txt")
        );
    }

    #[test]
    fn constant_time_multiply_matches_the_field() {
        let (exp, log) = tables();
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let expected = if a == 0 || b == 0 {
                    0
                } else {
                    exp[(usize::from(log[usize::from(a)]) + usize::from(log[usize::from(b)])) % 255]
                };
                assert_eq!(gf_mul(a, b), expected, "{a} * {b}");
            }
        }
    }

    #[test]
    fn bit_packing_round_trips() {
        for len in [16usize, 20, 32] {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let words = bytes_to_words(&bytes, (len * 8).div_ceil(10));
            let padding = words.len() * 10 - len * 8;
            assert_eq!(*words_to_bytes(&words, padding).unwrap(), bytes);
        }
    }

    /// The official SLIP-39 test vectors (Trezor, MIT): every valid set
    /// gives the expected master secret and BIP-32 root key; every invalid
    /// set is refused. Passphrase "TREZOR".
    #[test]
    fn official_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/vectors/slip39/trezor_vectors.json"
        ))
        .unwrap();
        let vectors = vectors.as_array().unwrap();
        assert_eq!(vectors.len(), 45);
        let (mut valid, mut invalid) = (0, 0);
        for v in vectors {
            let name = v[0].as_str().unwrap();
            let mnemonics: Vec<&str> = v[1]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m.as_str().unwrap())
                .collect();
            let expected = v[2].as_str().unwrap();
            let result = combine(&mnemonics, b"TREZOR");
            if expected.is_empty() {
                // Refused for the reason the vector is about, not another.
                let number: u32 = name.split('.').next().unwrap().parse().unwrap();
                let want = match number {
                    2 | 21 => Slip39Error::BadChecksum,
                    3 | 22 => Slip39Error::BadPadding,
                    5 | 14 | 15 | 16 | 24 | 33 | 34 | 35 => Slip39Error::NotEnough,
                    6..=9 | 12 | 25..=28 | 31 => Slip39Error::Mismatch,
                    10 | 29 => Slip39Error::BadParameters,
                    11 | 30 => Slip39Error::DuplicateIndex,
                    13 | 32 => Slip39Error::BadDigest,
                    39 | 40 => Slip39Error::BadLength,
                    _ => panic!("{name}: no expected error recorded"),
                };
                assert_eq!(result.unwrap_err(), want, "{name}");
                invalid += 1;
            } else {
                let secret = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(hex::encode(&*secret), expected, "{name}");
                let xprv = bip32::XPrv::new(&*secret)
                    .unwrap()
                    .to_string(bip32::Prefix::XPRV);
                assert_eq!(&*xprv, v[3].as_str().unwrap(), "{name}: root key");
                valid += 1;
                // Each valid share also re-encodes to exactly the same words.
                for m in &mnemonics {
                    let share = Share::from_mnemonic(m).unwrap();
                    assert_eq!(
                        &*share.to_mnemonic(),
                        &m.split_whitespace().collect::<Vec<_>>().join(" ")
                    );
                }
            }
        }
        assert_eq!((valid, invalid), (15, 30));
    }

    #[test]
    fn work_limit_and_odd_sets() {
        let secret = [1u8; 16];
        let g = Group {
            threshold: 2,
            count: 3,
        };
        // Above the limit: refused before any key stretching.
        let slow = split(&secret, b"", 1, &[g], MAX_ITERATION_EXPONENT + 1, true).unwrap();
        let slow: Vec<&str> = slow[0].iter().take(2).map(|p| p.as_str()).collect();
        assert_eq!(combine(&slow, b"").unwrap_err(), Slip39Error::TooSlow);
        // A 1-of-1 hostile piece is checked too (it has no digest).
        // Built directly: making it with `split` would run the very work
        // being refused.
        let forged = Share {
            identifier: 1,
            extendable: true,
            iteration_exponent: 15,
            group_index: 0,
            group_threshold: 1,
            group_count: 1,
            member_index: 0,
            member_threshold: 1,
            value: Zeroizing::new(vec![9u8; 16]),
        }
        .to_mnemonic();
        assert_eq!(
            combine(&[forged.as_str()], b"").unwrap_err(),
            Slip39Error::TooSlow
        );
        // Enough pieces plus a duplicate of one of them: the duplicate
        // collapses, then there is one piece too many.
        let pieces = split(&secret, b"", 1, &[g], 0, true).unwrap();
        let p: Vec<&str> = pieces[0].iter().map(|p| p.as_str()).collect();
        assert_eq!(*combine(&[p[0], p[1], p[0]], b"").unwrap(), secret);
        assert_eq!(
            combine(&[p[0], p[1], p[2], p[1]], b"").unwrap_err(),
            Slip39Error::TooMany
        );
        // Pieces of different lengths (a 128- and a 256-bit split that
        // happen to share settings) never combine.
        let long = split_with_identifier(&[2u8; 32], b"", 1, &[g], 0, true, 77).unwrap();
        let short = split_with_identifier(&secret, b"", 1, &[g], 0, true, 77).unwrap();
        assert_eq!(
            combine(&[long[0][0].as_str(), short[0][1].as_str()], b"").unwrap_err(),
            Slip39Error::Mismatch
        );
        // Unknown words are reported by position, never echoed.
        let mut words: Vec<&str> = p[0].split_whitespace().collect();
        words[4] = "bitcoin";
        assert_eq!(
            Share::from_mnemonic(&words.join(" ")).unwrap_err(),
            Slip39Error::UnknownWord(5)
        );
        assert_eq!(
            Share::from_mnemonic(&"a".repeat(1_001)).unwrap_err(),
            Slip39Error::BadLength
        );
    }

    /// Pieces made by Trezor's reference with Keystead's production settings
    /// (2 of 3 and 3 of 5, exponent 1, extendable) combine here: the
    /// cross-check, pinned so it runs in every test run.
    #[test]
    fn reference_made_family_pieces() {
        let file: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/vectors/slip39/reference_family.json"
        ))
        .unwrap();
        let cases = file.as_array().unwrap();
        assert!(cases.len() >= 4);
        for case in cases {
            let all: Vec<&str> = case["pieces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m.as_str().unwrap())
                .collect();
            let threshold = case["threshold"].as_u64().unwrap() as usize;
            let secret = case["secret"].as_str().unwrap();
            // Every run of `threshold` consecutive pieces rebuilds it.
            for start in 0..=all.len() - threshold {
                let chosen = &all[start..start + threshold];
                assert_eq!(hex::encode(&*combine(chosen, b"").unwrap()), secret);
            }
            assert_eq!(
                combine(&all[..threshold - 1], b"").unwrap_err(),
                Slip39Error::NotEnough
            );
        }
    }

    #[test]
    fn split_then_combine_round_trips() {
        let secret: Vec<u8> = (0..16).collect();
        // 2 of 3, single group, as the family-recovery default.
        let pieces = split(
            &secret,
            b"",
            1,
            &[Group {
                threshold: 2,
                count: 3,
            }],
            1,
            true,
        )
        .unwrap();
        let pieces: Vec<&str> = pieces[0].iter().map(|p| p.as_str()).collect();
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|p| p.split_whitespace().count() == 20));
        for pair in [[0, 1], [0, 2], [1, 2]] {
            let chosen: Vec<&str> = pair.iter().map(|&i| pieces[i]).collect();
            assert_eq!(*combine(&chosen, b"").unwrap(), secret);
        }
        assert_eq!(
            combine(&pieces[..1], b"").unwrap_err(),
            Slip39Error::NotEnough
        );
        assert_eq!(combine(&pieces, b"").unwrap_err(), Slip39Error::TooMany);
        // The same piece twice is still one piece.
        assert_eq!(
            combine(&[pieces[0], pieces[0]], b"").unwrap_err(),
            Slip39Error::NotEnough
        );
        // A wrong passphrase gives a different secret, not an error (SLIP-39).
        assert_ne!(*combine(&pieces[..2], b"other").unwrap(), secret);
        // Pieces from a new split never combine with the old ones.
        let again = split(
            &secret,
            b"",
            1,
            &[Group {
                threshold: 2,
                count: 3,
            }],
            1,
            true,
        )
        .unwrap();
        let mixed = [pieces[0], again[0][1].as_str()];
        assert!(combine(&mixed, b"").is_err());
    }

    #[test]
    fn two_level_groups() {
        let secret: Vec<u8> = (100..132).collect();
        let groups = [
            Group {
                threshold: 1,
                count: 1,
            },
            Group {
                threshold: 2,
                count: 3,
            },
            Group {
                threshold: 3,
                count: 5,
            },
        ];
        let pieces = split(&secret, b"TREZOR", 2, &groups, 0, false).unwrap();
        let chosen = [
            pieces[0][0].as_str(),
            pieces[2][4].as_str(),
            pieces[2][0].as_str(),
            pieces[2][2].as_str(),
        ];
        assert_eq!(*combine(&chosen, b"TREZOR").unwrap(), secret);
        assert_eq!(
            split(
                &secret,
                b"",
                1,
                &[Group {
                    threshold: 1,
                    count: 2
                }],
                0,
                true
            )
            .unwrap_err(),
            Slip39Error::BadSettings("a group with threshold 1 must have exactly 1 member")
        );
        assert_eq!(
            split(&secret[..15], b"", 1, &groups[..1], 0, true).unwrap_err(),
            Slip39Error::BadSecret
        );
        assert_eq!(
            split(&secret, "é".as_bytes(), 1, &groups[..1], 0, true).unwrap_err(),
            Slip39Error::BadPassphrase
        );
    }

    #[test]
    fn hostile_input_is_refused_not_trusted() {
        assert!(matches!(
            Share::from_mnemonic("hello world"),
            Err(Slip39Error::UnknownWord(_))
        ));
        assert_eq!(
            Share::from_mnemonic("academic").unwrap_err(),
            Slip39Error::BadLength
        );
        let long = vec!["academic"; 200].join(" ");
        assert_eq!(
            Share::from_mnemonic(&long).unwrap_err(),
            Slip39Error::BadLength
        );
        assert_eq!(combine(&[], b"").unwrap_err(), Slip39Error::Empty);
        let many = vec!["academic"; 300];
        assert_eq!(combine(&many, b"").unwrap_err(), Slip39Error::TooMany);
        // A piece's Debug output never shows its secret value.
        let pieces = split(
            &[7u8; 16],
            b"",
            1,
            &[Group {
                threshold: 1,
                count: 1,
            }],
            0,
            true,
        )
        .unwrap();
        let share = Share::from_mnemonic(&pieces[0][0]).unwrap();
        assert!(format!("{share:?}").contains("redacted"));
    }
    proptest::proptest! {
        /// Fuzzing the parser (design Part 3): random sequences of real
        /// words, and random text, never panic; random words almost never
        /// pass the checksum.
        #[test]
        fn piece_parsing_never_panics(indices in proptest::collection::vec(0usize..1024, 0..40)) {
            let text: Vec<&str> = indices.iter().map(|&i| wordlist()[i]).collect();
            let _ = Share::from_mnemonic(&text.join(" "));
            let _ = combine(&[&text.join(" ")], b"");
        }

        #[test]
        fn any_text_never_panics(text in "\\PC{0,400}") {
            let _ = Share::from_mnemonic(&text);
        }

        /// A valid piece with any one word changed is refused (the RS1024
        /// checksum detects every single-word error).
        #[test]
        fn one_changed_word_is_caught(position in 0usize..20, replacement in 0usize..1024) {
            let pieces = split(&[3u8; 16], b"", 1, &[Group { threshold: 1, count: 1 }], 0, true).unwrap();
            let mut words: Vec<&str> = pieces[0][0].split_whitespace().collect();
            proptest::prop_assume!(words[position] != wordlist()[replacement]);
            words[position] = wordlist()[replacement];
            proptest::prop_assert!(Share::from_mnemonic(&words.join(" ")).is_err());
        }
    }
    /// Cases for the cross-check against Trezor's Python reference:
    /// secret, passphrase, group threshold, groups, iteration exponent,
    /// extendable.
    type CrossCase = (Vec<u8>, &'static [u8], u8, Vec<Group>, u8, bool);

    fn cross_cases() -> Vec<CrossCase> {
        let g = |threshold, count| Group { threshold, count };
        vec![
            ((0..16).collect(), b"", 1, vec![g(2, 3)], 1, true),
            ((16..48).collect(), b"TREZOR", 1, vec![g(3, 5)], 0, false),
            (
                (48..80).collect(),
                b"pass phrase",
                2,
                vec![g(1, 1), g(2, 3), g(3, 5)],
                2,
                true,
            ),
            ((80..100).collect(), b"", 1, vec![g(1, 1)], 0, false),
        ]
    }

    /// Opt-in: writes pieces made here for the reference to combine
    /// (`KSTD_SLIP39_XCHECK` names the folder). See ADR 0024.
    #[test]
    #[ignore]
    fn cross_check_write() {
        let dir = std::env::var("KSTD_SLIP39_XCHECK").unwrap();
        let cases: Vec<serde_json::Value> = cross_cases()
            .into_iter()
            .map(|(secret, pass, gt, groups, e, ext)| {
                let pieces = split(&secret, pass, gt, &groups, e, ext).unwrap();
                serde_json::json!({
                    "secret": hex::encode(&secret),
                    "passphrase": String::from_utf8(pass.to_vec()).unwrap(),
                    "group_threshold": gt,
                    "groups": groups.iter().map(|g| [g.threshold, g.count]).collect::<Vec<_>>(),
                    "iteration_exponent": e,
                    "extendable": ext,
                    "mnemonics": pieces.iter().map(|g| g.iter().map(|m| m.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>(),
                })
            })
            .collect();
        std::fs::write(
            format!("{dir}/ours.json"),
            serde_json::to_string_pretty(&cases).unwrap(),
        )
        .unwrap();
    }

    /// Opt-in: combines pieces the reference made (`theirs.json`).
    #[test]
    #[ignore]
    fn cross_check_read() {
        let dir = std::env::var("KSTD_SLIP39_XCHECK").unwrap();
        let theirs: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(format!("{dir}/theirs.json")).unwrap())
                .unwrap();
        let cases = theirs.as_array().unwrap();
        assert_eq!(cases.len(), cross_cases().len());
        for case in cases {
            let chosen: Vec<&str> = case["chosen"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m.as_str().unwrap())
                .collect();
            let pass = case["passphrase"].as_str().unwrap().as_bytes();
            let secret = combine(&chosen, pass).unwrap();
            assert_eq!(hex::encode(&*secret), case["secret"].as_str().unwrap());
            // And each of their pieces re-encodes to the same words here.
            for m in &chosen {
                assert_eq!(&*Share::from_mnemonic(m).unwrap().to_mnemonic(), m);
            }
        }
    }
}
