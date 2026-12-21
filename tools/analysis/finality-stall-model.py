"""Used by docs/launch/finality-risk-acceptance.md (liveness section). Run: python tools/analysis/finality-stall-model.py

Stall length after a share f of non-dormant finality weight goes silent at
once. Mirrors ffg_state.rs: leak (score +4/epoch once finalized lags >4
epochs, weight x 4096/(4096+score)), dormancy after 8 silent epochs plus a
4-epoch wait, credit of one epoch's churn per epoch (exit queue empty),
longest-waiting first, stopping at the first key that doesn't fit.
Rate (b): dormancy credit per epoch = max(churn, RATE_B x silent weight).
share=0.5: an unstake waits in the exit queue the whole stall, so ADR 0078's
guard gives dormancy half the churn (testnet, 2026-12-11 to 12-16)."""
import math

def churn(total, bp=2, cmin=10.0):
    return max(total * bp / 10_000, cmin)

def stall(total, f, keys, rate_b=None, bp=2, cmin=10.0, cap=20_000, share=1.0):
    silent_each = total * f / keys
    signing = total * (1 - f)
    silent = [silent_each] * keys  # non-dormant silent keys
    credit = churn(total, bp, cmin)
    score = 0
    for n in range(1, cap):
        # leak: justification stops at once, so finalized lags from n=1
        if n - 2 > 4:
            score += 4
        eff = sum(silent) * 4096 / (4096 + score)
        if signing * 3 >= 2 * (signing + eff):
            return n
        if n >= 12:  # dormant_epochs 8 + move_wait_epochs 4
            c = churn(total, bp, cmin) * share
            if rate_b is not None:
                c = max(c, rate_b * sum(silent))
            credit += c
            while silent and silent[0] <= credit:
                credit -= silent.pop(0)
    return None

def days(n):
    return "never" if n is None else f"{n * 20 / 1440:.1f} d"

print("(a) fixed rate, mainnet: churn = max(10, 0.02% of total) per 20-min epoch")
print(f"{'total KSTD':>10} {'silent':>6} | {'one key':>8} {'100 keys':>9} {'10k keys':>9}")
for total in (100_000, 500_000, 2_000_000):
    for f in (0.35, 0.40, 0.50, 0.60):
        r = [stall(total, f, k) for k in (1, 100, 10_000)]
        print(f"{total:>10,} {f:>6.0%} | {days(r[0]):>8} {days(r[1]):>9} {days(r[2]):>9}")
print()
print("(a) with the exit queue busy the whole stall: dormancy gets half the churn")
for f in (0.35, 0.40, 0.50, 0.60):
    r = [stall(500_000, f, k, share=0.5) for k in (1, 100, 10_000)]
    print(f"{500_000:>10,} {f:>6.0%} | {days(r[0]):>8} {days(r[1]):>9} {days(r[2]):>9}")
print()
for rb in (0.01, 0.05):
    print(f"(b) weight-proportional: credit >= {rb:.0%} of silent weight per epoch")
    for total in (500_000,):
        for f in (0.35, 0.40, 0.50, 0.60):
            r = [stall(total, f, k, rate_b=rb) for k in (1, 100, 10_000)]
            print(f"{total:>10,} {f:>6.0%} | {days(r[0]):>8} {days(r[1]):>9} {days(r[2]):>9}")
print()
print("testnet check (empty queue, as estimated 2026-12-11): total 15,148 non-dormant, b721 10,000 silent (66%), churn floor 50, 27-min epochs")
n = stall(15_148, 10_000 / 15_148, 1, cmin=50.0)
print("epochs", n, f"~{n * 27 / 1440:.1f} d")


def testnet_as_it_ran(signing=5_148.0, key=10_000.0, floor=50.0,
                      queue_from=105, exit_at=252, exit_amt=3_500.0, cap=2_000):
    """The testnet stall with the exit queue as it was: finality stood at
    epoch 1229; 3,500 of the silent key's stake was unstaked at epoch 1334
    (stall epoch 105) and left at epoch 1481 (stall epoch 252). While it
    waited, dormancy got half the floor (ADR 0078's guard)."""
    credit = floor
    score = 0
    for n in range(1, cap):
        if n - 2 > 4:
            score += 4
        if n >= exit_at and exit_amt:
            key -= exit_amt
            exit_amt = 0
        eff = key * 4096 / (4096 + score)
        if signing * 3 >= 2 * (signing + eff):
            return n
        if n >= 12:
            credit += floor * (0.5 if queue_from <= n < exit_at else 1.0)
            if key and key <= credit:
                credit -= key
                key = 0
    return None


print("testnet as it ran (queue busy from stall epoch 105, exit at 252):",
      testnet_as_it_ran(), "epochs; without the exit:",
      testnet_as_it_ran(exit_at=10**6), "epochs")
print("actual: finality moved from epoch 1229 to 1481 final (1482 justified), "
      "2026-12-09 to 2026-12-16, about 252 epochs")
