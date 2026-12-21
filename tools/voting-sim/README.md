# Voting-fix simulations

Analysis for the voting-fix decisions (`docs/design/voting-fixes-options.md` §7). Not consensus code: the rules are re-implemented from `docs/spec/consensus.md` (§4.6, §5) with mainnet parameters. Standard library only, with fixed seeds, so the output below is reproducible.

```
python tools/voting-sim/sim.py            # every part, a few seconds
python tools/voting-sim/sim.py grind      # one part: ramp, absence, grind, adaptive
```

## Output (2026-10-20)

```
== ramp: one full-work period against the honest chain ==
The attacker forks at a period's first block, stamps a whole period
of blocks 3,600 s apart (no votes, no work; under header v4's timing
two periods), then makes the next period's 144 blocks with full work,
stamped 1 s apart (the steepest LWMA allows; greedy is optimal since
the next target only grows with each solve time and earlier target).

   honest target timed-out  P1 start/honest  blocks to match   max work in 144 / honest
      limit >> 0         1                1              102                       79.3
      limit >> 0         2                1              108                       39.6
      limit >> 2         1             0.25              113                       19.8
      limit >> 2         2             0.25              118                       9.91
      limit >> 4         1           0.0625              124                       4.95
      limit >> 4         2           0.0625              132                       2.48
      limit >> 6         1           0.0156              141                       1.24
      limit >> 6         2           0.0156                -                      0.619
      limit >> 8         1          0.00391                -                       0.31
      limit >> 8         2          0.00391                -                      0.155
     limit >> 16         1         1.53e-05                -                    0.00121
     limit >> 16         2         1.53e-05                -                   0.000605
     limit >> 32         1         1.41e-06                -                   8.43e-05
     limit >> 32         2         2.33e-10                -                   9.23e-09

Reading: if 'max work' is above 1, 144 blocks can hold the honest
chain's work, so the attack is limited only by hashrate (the attacker
hashes the full-work period while the timed-out one is published).

== absence: one timed-out period on a private branch ==
Variant A (no attacker stake): honest stakes left; < 16 switches voting off.
          distribution  approx e^-720w        today   1B cap 1/3   1B cap 1/4
            equal x100             0.1     0.1 100%    67.0   0%    75.0   0%
            equal x200             5.5     5.3 100%   134.0   0%   150.0   0%
            equal x250            14.0    14.1  62%   167.0   0%   188.0   0%
            equal x300            27.2    25.6   0%   200.0   0%   225.0   0%
           equal x1000           486.8   484.8   0%   667.0   0%   750.0   0%
       heavy tail x200               -    39.3   0%   179.6   0%   182.4   0%
      heavy tail x1000               -   666.7   0%   963.5   0%   977.9   0%
      heavy tail x5000               -  4548.2   0%  4912.6   0%  4964.3   0%
  (each cell: mean honest stakes left, then % of trials with voting switched off)

Variant B: the attacker's share of the next snapshot.
          distribution  share        today   1B cap 1/3   1B cap 1/4
            equal x200   0.05         0.68         0.07         0.07
            equal x200   0.10         0.76         0.15         0.13
            equal x200   0.20         0.82         0.30         0.27
            equal x200   0.33         0.84         0.49         0.44
           equal x1000   0.05         0.09         0.07         0.07
           equal x1000   0.10         0.18         0.15         0.13
           equal x1000   0.20         0.31         0.30         0.27
           equal x1000   0.33         0.44         0.44         0.44
      heavy tail x1000   0.05         0.16         0.07         0.07
      heavy tail x1000   0.10         0.27         0.15         0.13
      heavy tail x1000   0.20         0.43         0.30         0.27
      heavy tail x1000   0.33         0.59         0.49         0.44
      heavy tail x5000   0.05         0.10         0.07         0.07
      heavy tail x5000   0.10         0.22         0.14         0.13
      heavy tail x5000   0.20         0.33         0.30         0.26
      heavy tail x5000   0.33         0.47         0.46         0.44

== grind: on-time blocks from the attacker's own stake ==
No honest votes reach a private branch. Every on-time block must
carry 3 attacker votes from its admissible ranks, so the attacker
throws away solved blocks whose draw fails. Gaps choose the ranks
(5 + gap/30) but also move LWMA: patterns must keep the difficulty
(a falling one holds less work per block in real time).

 share   p(k=7)           best pattern efficiency  hashrate needed
  0.10    0.031                [60] x1      0.031     32.0x honest
  0.15    0.074                [60] x1      0.074     13.5x honest
  0.20    0.161                [60] x1      0.161      6.2x honest
  0.22    0.205                [60] x1      0.205      4.9x honest
  0.25    0.264                [60] x1      0.264      3.8x honest
  0.33    0.438                [60] x1      0.438      2.3x honest
  0.40    0.607                [60] x1      0.607      1.6x honest
  0.50    0.804                [60] x1      0.804      1.2x honest

Reading: 'hashrate needed' is the attacker's hashrate as a multiple
of the honest chain's, for its private branch to gain work as fast.
Under option 1B a share s of one snapshot can become up to 1.5 s of
the next after a timed-out period (read the 1.5 s row).

== grind, adaptive: the gap chosen after seeing the draw ==
 share     kept  mean gap  hashrate needed
  0.10    0.051      60.0     19.6x honest
  0.15    0.141      60.0      7.1x honest
  0.20    0.271      60.0      3.7x honest
  0.22    0.345      60.0      2.9x honest
  0.25    0.443      60.0      2.3x honest
  0.33    0.726      60.0      1.4x honest
  0.40    0.927      60.0      1.1x honest
  0.50    1.000      40.3      1.0x honest

Reading: as 'grind', but the attacker sees where its third stake
lands before stamping the next block, so a lucky deep draw costs a
longer gap instead of a thrown-away block. A mean clamped gap of
60 s holds the difficulty (below 60 s raises it). The true optimum
may be lower still (e.g. policies that let the difficulty fall and
recover); treat these as upper bounds on the cost.

```
