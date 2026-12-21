# Outside review brief: Keystead's cross-algorithm work rule

**For:** an outside expert in proof-of-work consensus (multi-algorithm chains, merged mining, difficulty adjustment). **Status:** ready to send (2026-10-22). `docs/spec/multi-algo.md` revision 3 is a draft, not adopted until this review; the owner has answered its open questions (§12) and requires this review before any code for the rule.

## What Keystead is (one paragraph)

A new Layer-1 with no premine. Blocks every 60 s, each mined with one of four algorithms (SHA-256d, Scrypt, RandomX, KawPow), each targeting a quarter of blocks with its own LWMA difficulty. SHA-256d and Scrypt can be merge-mined (Namecoin-style AuxPoW), RandomX through Monero's merge-mining tag. Proof-of-stake voting runs on top: from block 20,160, 5 stakes drawn per block vote, a block needs 3 votes on time, and a branch without stake gets no work at all. Finality checkpoints (Casper FFG over proof of work) are designed and paused for their own outside review. **This review covers only the proof-of-work layer: how fork choice weighs blocks of different algorithms.**

## What to review

1. **The rule:** `docs/spec/multi-algo.md` §6.1. Each block counts its difficulty relative to the lower median of its own algorithm's last 101 blocks, times the geometric mean of all four algorithms' references; references fade to the algorithm's limit over 100 blocks once that algorithm stops; a block counts at most the common scale `G`.
2. **The evidence:** §6.3 and `tools/multialgo-sim/` (Python, standard library only, fixed seeds; `python tools/multialgo-sim/sim.py` reproduces every table).
3. **The stated limits:** §6.4 (an algorithm nobody mines is a free lane; three cheap algorithms at about 2× win under any rule that treats algorithms equally) and §6.5 (counting hashes instead would anchor security on merged SHA-256, and let one large merge-mining pool act alone).

## Questions

1. Is the rule sound as specified: integer arithmetic, determinism, reorganisations, the fade's edges? Is there an attack the simulation doesn't model that beats it more cheaply than `subset3`?
2. Is the simulation's model faithful enough to choose a rule on? Its known limits: fixed hashrates, honest miners don't react, no stake, one finder per algorithm, the success criterion (overtaking after 60 honest blocks, in at least half of 3 runs).
3. **The family choice (§6.5):** the owner chose to treat algorithms equally rather than count hashes, subject to your review. Given that a large merge-mining pool is the named threat, is that right? Is there a hybrid that keeps merged SHA-256's cost without letting it act alone?
4. **The proof-of-work-only start (§6.4, ADR 0066):** the owner has decided the founder runs publicly labelled miners on all four algorithms until at least block 20,160, with redundancy, plus frequent release checkpoints. Is that an adequate cover? What would you add?
5. **Shallow reorganisations:** at 6 blocks every rule loses to about 2× of one or two algorithms. What confirmation depth should a wallet show as safe before stake voting starts?
6. **Difficulty:** per-algorithm LWMA-1 (T = 240 s, N = 60, solve times capped at 6T, samples at any depth), the 40% cap with its activation rule and the 600 s escape, kept in its literal wording after measuring the honest cost (§7, ADR 0056, `escape_loss.py`), and an algorithm that stays hard after its miners leave (§12 question 11, deferred to testnet data).

## Already decided (not in scope unless you see a flaw)

AuxPoW format and chain ID (ADR 0055), merged RandomX seeds (ADR 0061), the cap and escape (ADR 0056), the voting fixes (ADR 0054), the stake root and light-client derivation (`docs/spec/header-v4.md`), founder lanes at launch (ADR 0066), light clients checking every RandomX header (§8.4).

## Files

- `docs/spec/multi-algo.md` (revision 3), especially §6, §7, §12, §14
- `tools/multialgo-sim/sim.py`, `tools/multialgo-sim/README.md`
- `docs/spec/consensus.md` §5 (LWMA-1), `docs/spec/header-v4.md` §4.2 (the no-work rules)
- ADRs 0054, 0055, 0056, 0061, 0066 in `docs/decisions/`
