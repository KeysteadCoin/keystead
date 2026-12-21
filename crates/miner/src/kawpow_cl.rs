//! KawPow's OpenCL kernel, generated per ProgPoW period (ADR 0073).
//!
//! Written from the public KawPow/ProgPoW specification (EIP-1057 with
//! Ravencoin's parameters) and Ravencoin's Apache-2.0 reference
//! (`progpow.cpp`), whose structure it follows: every period (3 blocks) has
//! its own random program, one fixed sequence of cache, math and dataset
//! operations applied in each of the 64 rounds. The program is replayed
//! here from the period's seed exactly as the reference replays it, and
//! emitted as OpenCL with its constants filled in.
//!
//! Each hash is computed by 16 work items, one per ProgPoW lane; the lanes
//! share each round's dataset index and their final lane hashes through
//! local memory, and the 16 KB L1 cache sits in local memory too. Results
//! are checked against the CPU reference (every winner, at run time, and
//! hash for hash in the tests).

use std::fmt::Write as _;

/// ProgPoW's constants as KawPow sets them (`progpow.hpp`).
pub const PERIOD_LENGTH: u64 = 3;
const NUM_REGS: u32 = 32;
const NUM_LANES: u32 = 16;
const NUM_CACHE_ACCESSES: u32 = 11;
const NUM_MATH_OPERATIONS: u32 = 18;
/// Words of a 2048-bit dataset item each lane merges per round.
const WORDS_PER_LANE: u32 = 4;
const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// Work items per group: 16 hashes of 16 lanes.
pub const GROUP_SIZE: usize = 256;
/// Hashes per group.
pub const GROUP_HASHES: usize = GROUP_SIZE / NUM_LANES as usize;

fn fnv1a(u: u32, v: u32) -> u32 {
    (u ^ v).wrapping_mul(FNV_PRIME)
}

/// KISS99, as the reference (`kiss99.hpp`).
struct Kiss99 {
    z: u32,
    w: u32,
    jsr: u32,
    jcong: u32,
}

impl Kiss99 {
    fn next(&mut self) -> u32 {
        self.z = 36969u32
            .wrapping_mul(self.z & 0xffff)
            .wrapping_add(self.z >> 16);
        self.w = 18000u32
            .wrapping_mul(self.w & 0xffff)
            .wrapping_add(self.w >> 16);
        self.jcong = 69069u32.wrapping_mul(self.jcong).wrapping_add(1_234_567);
        self.jsr ^= self.jsr << 17;
        self.jsr ^= self.jsr >> 13;
        self.jsr ^= self.jsr << 5;
        ((self.z << 16).wrapping_add(self.w) ^ self.jcong).wrapping_add(self.jsr)
    }
}

/// The reference's `mix_rng_state` for a period: the RNG and the shuffled
/// sequences of destination and source registers.
struct MixRng {
    rng: Kiss99,
    dst_seq: [u32; NUM_REGS as usize],
    src_seq: [u32; NUM_REGS as usize],
    dst_counter: usize,
    src_counter: usize,
}

impl MixRng {
    fn new(period: u64) -> Self {
        let seed_lo = period as u32;
        let seed_hi = (period >> 32) as u32;
        let z = fnv1a(FNV_OFFSET_BASIS, seed_lo);
        let w = fnv1a(z, seed_hi);
        let jsr = fnv1a(w, seed_lo);
        let jcong = fnv1a(jsr, seed_hi);
        let mut rng = Kiss99 { z, w, jsr, jcong };
        let mut dst_seq = [0u32; NUM_REGS as usize];
        let mut src_seq = [0u32; NUM_REGS as usize];
        for i in 0..NUM_REGS {
            dst_seq[i as usize] = i;
            src_seq[i as usize] = i;
        }
        // Fisher-Yates, a destination swap then a source swap per step.
        for i in (2..=NUM_REGS).rev() {
            let j = (rng.next() % i) as usize;
            dst_seq.swap((i - 1) as usize, j);
            let j = (rng.next() % i) as usize;
            src_seq.swap((i - 1) as usize, j);
        }
        MixRng {
            rng,
            dst_seq,
            src_seq,
            dst_counter: 0,
            src_counter: 0,
        }
    }

    fn next_dst(&mut self) -> u32 {
        let d = self.dst_seq[self.dst_counter % NUM_REGS as usize];
        self.dst_counter += 1;
        d
    }

    fn next_src(&mut self) -> u32 {
        let s = self.src_seq[self.src_counter % NUM_REGS as usize];
        self.src_counter += 1;
        s
    }
}

/// `random_merge(a, b, sel)` as OpenCL, the selector fixed.
fn merge(a: &str, b: &str, sel: u32) -> String {
    let x = (sel >> 16) % 31 + 1;
    match sel % 4 {
        0 => format!("{a} = ({a} * 33u) + {b};"),
        1 => format!("{a} = ({a} ^ {b}) * 33u;"),
        2 => format!("{a} = rotate({a}, {x}u) ^ {b};"),
        _ => format!("{a} = rotate({a}, {}u) ^ {b};", 32 - x),
    }
}

/// `random_math(a, b, sel)` as OpenCL, the selector fixed.
fn math(a: &str, b: &str, sel: u32) -> String {
    match sel % 11 {
        0 => format!("{a} + {b}"),
        1 => format!("{a} * {b}"),
        2 => format!("mul_hi({a}, {b})"),
        3 => format!("min({a}, {b})"),
        // Rotations by the other operand, modulo 32 (OpenCL's rotate is).
        4 => format!("rotate({a}, {b})"),
        5 => format!("rotate({a}, 0u - {b})"),
        6 => format!("{a} & {b}"),
        7 => format!("{a} | {b}"),
        8 => format!("{a} ^ {b}"),
        9 => format!("clz({a}) + clz({b})"),
        _ => format!("popcount({a}) + popcount({b})"),
    }
}

/// The period's program: the body of one round, after the dataset item's
/// words for this lane are in `data0..data3` (the reference's `round`).
pub fn period_program(period: u64) -> String {
    let mut state = MixRng::new(period);
    let mut out = String::new();
    let max_ops = NUM_CACHE_ACCESSES.max(NUM_MATH_OPERATIONS);
    for i in 0..max_ops {
        if i < NUM_CACHE_ACCESSES {
            let src = state.next_src();
            let dst = state.next_dst();
            let sel = state.rng.next();
            let _ = writeln!(
                out,
                "        {{ uint c = c_dag[mix[{src}] % 4096u]; {} }}",
                merge(&format!("mix[{dst}]"), "c", sel)
            );
        }
        if i < NUM_MATH_OPERATIONS {
            let src_rnd = state.rng.next() % (NUM_REGS * (NUM_REGS - 1));
            let src1 = src_rnd % NUM_REGS;
            let mut src2 = src_rnd / NUM_REGS;
            if src2 >= src1 {
                src2 += 1;
            }
            let sel1 = state.rng.next();
            let dst = state.next_dst();
            let sel2 = state.rng.next();
            let data = math(&format!("mix[{src1}]"), &format!("mix[{src2}]"), sel1);
            let _ = writeln!(
                out,
                "        {{ uint d = {data}; {} }}",
                merge(&format!("mix[{dst}]"), "d", sel2)
            );
        }
    }
    // The dataset words: the first always into register 0.
    for i in 0..WORDS_PER_LANE {
        let dst = if i == 0 { 0 } else { state.next_dst() };
        let sel = state.rng.next();
        let _ = writeln!(
            out,
            "        {}",
            merge(&format!("mix[{dst}]"), &format!("data{i}"), sel)
        );
    }
    out
}

/// The kernel for one period.
pub fn kernel_source(period: u64) -> String {
    KERNEL_TEMPLATE.replace("/*PROGRAM*/", &period_program(period))
}

const KERNEL_TEMPLATE: &str = r#"
#define FNV_PRIME 0x01000193u
#define FNV_OFFSET_BASIS 0x811c9dc5u

__constant uint KECCAK_RC800[22] = {
    0x00000001u, 0x00008082u, 0x0000808Au, 0x80008000u, 0x0000808Bu, 0x80000001u,
    0x80008081u, 0x00008009u, 0x0000008Au, 0x00000088u, 0x80008009u, 0x8000000Au,
    0x8000808Bu, 0x0000008Bu, 0x00008089u, 0x00008003u, 0x00008002u, 0x00000080u,
    0x0000800Au, 0x8000000Au, 0x80008081u, 0x00008080u};
/* Keccak's rotation offsets, modulo 32 for 32-bit lanes. */
__constant uint KECCAK_ROTC800[24] = {1, 3, 6, 10, 15, 21, 28, 4, 13, 23, 2, 14,
                                      27, 9, 24, 8, 25, 11, 30, 18, 7, 29, 20, 12};
__constant uint KECCAK_PILN[24] = {10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4,
                                   15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1};
/* "RAVENCOINKAWPOW", Ravencoin's input constraints. */
__constant uint RAVENCOIN_KAWPOW[15] = {0x72, 0x41, 0x56, 0x45, 0x4E, 0x43, 0x4F, 0x49,
                                        0x4E, 0x4B, 0x41, 0x57, 0x50, 0x4F, 0x57};

void keccak_f800(uint st[25]) {
    uint bc[5], t;
    for (uint r = 0; r < 22; r++) {
        for (uint i = 0; i < 5; i++)
            bc[i] = st[i] ^ st[i + 5] ^ st[i + 10] ^ st[i + 15] ^ st[i + 20];
        for (uint i = 0; i < 5; i++) {
            t = bc[(i + 4) % 5] ^ rotate(bc[(i + 1) % 5], 1u);
            for (uint j = 0; j < 25; j += 5) st[j + i] ^= t;
        }
        t = st[1];
        for (uint i = 0; i < 24; i++) {
            uint j = KECCAK_PILN[i];
            bc[0] = st[j];
            st[j] = rotate(t, KECCAK_ROTC800[i]);
            t = bc[0];
        }
        for (uint j = 0; j < 25; j += 5) {
            for (uint i = 0; i < 5; i++) bc[i] = st[j + i];
            for (uint i = 0; i < 5; i++) st[j + i] ^= (~bc[(i + 1) % 5]) & bc[(i + 2) % 5];
        }
        st[0] ^= KECCAK_RC800[r];
    }
}

uint fnv1a(uint u, uint v) { return (u ^ v) * FNV_PRIME; }

typedef struct { uint z, w, jsr, jcong; } kiss99_t;

uint kiss99(kiss99_t* s) {
    s->z = 36969u * (s->z & 0xffffu) + (s->z >> 16);
    s->w = 18000u * (s->w & 0xffffu) + (s->w >> 16);
    s->jcong = 69069u * s->jcong + 1234567u;
    s->jsr ^= (s->jsr << 17);
    s->jsr ^= (s->jsr >> 13);
    s->jsr ^= (s->jsr << 5);
    return (((s->z << 16) + s->w) ^ s->jcong) + s->jsr;
}

/* One hash per 16 work items (lanes), 16 hashes per group of 256.
   `dag` is the dataset in 32-bit words; `dag_items` its 2048-bit items.
   `target` is 8 words, most significant first. Winners go to `results`:
   [0] their count, then their nonces' low and high words. With `record`,
   every hash's final and mix words go to `recorded` (16 words a nonce). */
__kernel __attribute__((reqd_work_group_size(256, 1, 1)))
void search(__global const uint* dag, uint dag_items, __constant uint* header,
            ulong start_nonce, __constant uint* target, __global volatile uint* results,
            uint max_results, __global uint* recorded, uint record) {
    __local uint c_dag[4096];
    __local uint share[16];
    __local uint lane_hashes[16][16];

    uint lid = get_local_id(0);
    for (uint i = lid; i < 4096; i += 256) c_dag[i] = dag[i];
    barrier(CLK_LOCAL_MEM_FENCE);

    uint h = lid / 16;
    uint l = lid % 16;
    ulong hash_index = (ulong)get_group_id(0) * 16 + h;
    ulong nonce = start_nonce + hash_index;

    /* The initial Keccak: header, nonce, Ravencoin's constants. */
    uint st[25];
    for (uint i = 0; i < 8; i++) st[i] = header[i];
    st[8] = (uint)nonce;
    st[9] = (uint)(nonce >> 32);
    for (uint i = 10; i < 25; i++) st[i] = RAVENCOIN_KAWPOW[i - 10];
    keccak_f800(st);
    uint state2[8];
    for (uint i = 0; i < 8; i++) state2[i] = st[i];

    /* This lane's registers. */
    uint mix[32];
    {
        uint z = fnv1a(FNV_OFFSET_BASIS, st[0]);
        uint w = fnv1a(z, st[1]);
        uint jsr = fnv1a(w, l);
        uint jcong = fnv1a(jsr, l);
        kiss99_t rng = {z, w, jsr, jcong};
        for (uint i = 0; i < 32; i++) mix[i] = kiss99(&rng);
    }

    for (uint r = 0; r < 64; r++) {
        /* The round's item, from lane (r % 16)'s first register. */
        if (l == r % 16) share[h] = mix[0];
        barrier(CLK_LOCAL_MEM_FENCE);
        uint item = share[h] % dag_items;
        barrier(CLK_LOCAL_MEM_FENCE);
        ulong base = (ulong)item * 64 + ((l ^ r) % 16) * 4;
        uint data0 = dag[base];
        uint data1 = dag[base + 1];
        uint data2 = dag[base + 2];
        uint data3 = dag[base + 3];
/*PROGRAM*/
    }

    /* Each lane's hash, then all lanes' to one 256-bit mix hash. */
    uint lane_hash = FNV_OFFSET_BASIS;
    for (uint i = 0; i < 32; i++) lane_hash = fnv1a(lane_hash, mix[i]);
    lane_hashes[h][l] = lane_hash;
    barrier(CLK_LOCAL_MEM_FENCE);
    if (l != 0) return;

    uint mix_hash[8];
    for (uint i = 0; i < 8; i++) mix_hash[i] = FNV_OFFSET_BASIS;
    for (uint k = 0; k < 16; k++) mix_hash[k % 8] = fnv1a(mix_hash[k % 8], lane_hashes[h][k]);

    /* The final Keccak: the initial state's first 8 words, the mix hash,
       Ravencoin's constants. */
    for (uint i = 0; i < 8; i++) st[i] = state2[i];
    for (uint i = 8; i < 16; i++) st[i] = mix_hash[i - 8];
    for (uint i = 16; i < 25; i++) st[i] = RAVENCOIN_KAWPOW[i - 16];
    keccak_f800(st);

    if (record) {
        for (uint i = 0; i < 8; i++) recorded[hash_index * 16 + i] = st[i];
        for (uint i = 0; i < 8; i++) recorded[hash_index * 16 + 8 + i] = mix_hash[i];
    }

    /* The final hash's bytes are the words little-endian, read as one
       big-endian number: compare word by word, byte-swapped. */
    int verdict = 0;
    for (uint i = 0; i < 8 && verdict == 0; i++) {
        uint a = st[i];
        uint be = (a >> 24) | ((a >> 8) & 0xff00u) | ((a << 8) & 0xff0000u) | (a << 24);
        if (be < target[i]) verdict = -1;
        else if (be > target[i]) verdict = 1;
    }
    if (verdict <= 0) {
        uint slot = atomic_inc(&results[0]);
        if (slot < max_results) {
            results[1 + slot * 2] = (uint)nonce;
            results[2 + slot * 2] = (uint)(nonce >> 32);
        }
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_differ_by_period_and_are_deterministic() {
        assert_eq!(period_program(0), period_program(0));
        assert_ne!(period_program(0), period_program(1));
        // 11 cache operations, 18 math operations, 4 dataset merges.
        let p = period_program(12_345);
        assert_eq!(p.matches("c_dag[").count(), 11);
        assert_eq!(p.matches("uint d = ").count(), 18);
        assert_eq!(p.matches("data").count(), 4);
        // The first dataset word always goes to register 0.
        assert!(p.contains("mix[0] = ") && p.contains("data0"));
    }
}
