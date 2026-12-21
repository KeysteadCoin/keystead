# Multi-algorithm work-rule simulations

Analysis for `docs/spec/multi-algo.md` revision 3 (P5-4a): which rule turns each block's proof of work into fork-choice work across the four algorithms. Not consensus code: the rules are re-implemented from `multi-algo.md` (§6, §7) and `consensus.md` (§5 LWMA-1, median-time-past, the future-time limit). Standard library only, with fixed seeds, so the output is reproducible.

```
python tools/multialgo-sim/sim.py             # every attack and rule (60 blocks deep), about half an hour
python tools/multialgo-sim/sim.py all 6 raw,recommended   # another depth, some rules
python tools/multialgo-sim/sim.py dormant     # one attack (prefix match)
python tools/multialgo-sim/sim.py ref         # REF0 sensitivity, fixed4 and relative
python tools/multialgo-sim/launch.py          # launch: each lane's starting bits (§7, 2026-12-18), first 2,000 blocks
```

## Output (2026-10-22)

Honest miners never take the cap's escape (a find the cap refuses isn't valid yet; the miner keeps mining). An earlier version had them take it, which understated every three-algorithm (`nokawpow`) result.

`python tools/multialgo-sim/sim.py all 60` (overtaking once the honest chain is 60 blocks past the fork; every rule):

```
== inactive ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      8                      2                      2                      -
      rev2                      8                    0.5                    0.5                      -
    fixed4                   1024                   1024                    256                      -
  relative                     64                     64                     64                      -
 relative2                     64                     64                     64                      -
    rel-c1                   1024                   1024                    512                      -
  rel-fade                      -                      -                      -                      -
recommended                      -                      -                      -                      -

== inactive+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      8                      2                      2                      -
      rev2                      8                    0.5                    0.5                      -
    fixed4                   1024                   1024                    256                      -
  relative                     64                     64                     64                      -
 relative2                     64                     64                     64                      -
    rel-c1                   1024                   1024                    512                      -
  rel-fade                      -                      -                      -                      -
recommended                      -                      -                      -                      -

== dormant ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      1                    n/a
      rev2                    n/a                    n/a                    0.5                    n/a
    fixed4                    n/a                    n/a                    0.5                    n/a
  relative                    n/a                    n/a                      1                    n/a
 relative2                    n/a                    n/a                      1                    n/a
    rel-c1                    n/a                    n/a                      1                    n/a
  rel-fade                    n/a                    n/a                      2                    n/a
recommended                    n/a                    n/a                      2                    n/a

== dormant+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      1                    n/a
      rev2                    n/a                    n/a                    0.5                    n/a
    fixed4                    n/a                    n/a                      1                    n/a
  relative                    n/a                    n/a                      2                    n/a
 relative2                    n/a                    n/a                      2                    n/a
    rel-c1                    n/a                    n/a                      2                    n/a
  rel-fade                    n/a                    n/a                      2                    n/a
recommended                    n/a                    n/a                      8                    n/a

== weakest ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      8                      -                  32768                      1
      rev2                      8                   8192                   1024                      1
    fixed4                   1024                   1024                    512                      1
  relative                     64                     64                     64                      1
 relative2                     64                     64                     64                      1
    rel-c1                   1024                   1024                   1024                      1
  rel-fade                      -                      -                      -                      1
recommended                      -                      -                      -                      1

== weakest+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      8                      -                  32768                      1
      rev2                      8                   8192                   1024                      1
    fixed4                   1024                   1024                    512                      1
  relative                     64                     64                     64                      1
 relative2                     64                     64                     64                      1
    rel-c1                   1024                   1024                   1024                      1
  rel-fade                      -                      -                      -                      1
recommended                      -                      -                      -                      1

== subset2 ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                  16384                    128                      -
      rev2                      4                      4                     32                      -
    fixed4                      4                      4                      4                      -
  relative                      2                      4                      4                      -
 relative2                      2                      4                      4                      -
    rel-c1                      8                      4                      4                      -
  rel-fade                      4                      4                   8192                      -
recommended                     16                     16                  16384                      -

== subset2+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      4                  16384                    128                      -
      rev2                      4                      8                     32                      -
    fixed4                      8                      8                      8                      -
  relative                      4                      4                      4                      -
 relative2                      4                      4                      4                      -
    rel-c1                      8                      8                      8                      -
  rel-fade                      8                      4                  16384                      -
recommended                     64                     16                  32768                      -

== subset3 ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                    128                      1                      -
      rev2                      2                      2                      1                      -
    fixed4                      2                      2                      1                      -
  relative                      2                      2                      1                      -
 relative2                      2                      2                      1                      -
    rel-c1                      2                      2                      1                      -
  rel-fade                      2                      2                      1                      -
recommended                      2                      2                      1                      -

== subset3+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                    256                      1                      -
      rev2                      2                      2                      2                      -
    fixed4                      2                      2                      2                      -
  relative                      2                      2                      2                      -
 relative2                      2                      2                      2                      -
    rel-c1                      2                      2                      2                      -
  rel-fade                      2                      2                      2                      -
recommended                      4                      4                      2                      -

== lane ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      -                    128
      rev2                    n/a                    n/a                  65536                    128
    fixed4                    n/a                    n/a                    128                      1
  relative                    n/a                    n/a                      8                      1
 relative2                    n/a                    n/a                     16                      1
    rel-c1                    n/a                    n/a                    256                      1
  rel-fade                    n/a                    n/a                      2                    0.5
recommended                    n/a                    n/a                      4                    0.5

== lane+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      -                    128
      rev2                    n/a                    n/a                  65536                    128
    fixed4                    n/a                    n/a                     64                      1
  relative                    n/a                    n/a                      8                      1
 relative2                    n/a                    n/a                     16                      1
    rel-c1                    n/a                    n/a                    256                      1
  rel-fade                    n/a                    n/a                      2                    0.5
recommended                    n/a                    n/a                      4                    0.5

== spike ==
      rule                  equal                 skewed               nokawpow                 launch
       raw         0/3, peak 0.35         1/3, peak 1.22         0/3, peak 0.96            0/3, peak 0
      rev2        0/3, peak 0.272        0/3, peak 0.257        0/3, peak 0.303            0/3, peak 0
    fixed4        0/3, peak 0.272        0/3, peak 0.257        0/3, peak 0.295            0/3, peak 0
  relative        0/3, peak 0.361        0/3, peak 0.343        0/3, peak 0.301            0/3, peak 0
 relative2        0/3, peak 0.361        0/3, peak 0.343        0/3, peak 0.301            0/3, peak 0
    rel-c1        0/3, peak 0.262        0/3, peak 0.247        0/3, peak 0.282            0/3, peak 0
  rel-fade        0/3, peak 0.361        0/3, peak 0.343        0/3, peak 0.301            0/3, peak 0
recommended        0/3, peak 0.262        0/3, peak 0.247        0/3, peak 0.282            0/3, peak 0

== spike+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw        0/3, peak 0.394         1/3, peak 1.22         0/3, peak 0.93            0/3, peak 0
      rev2        0/3, peak 0.305        0/3, peak 0.287        0/3, peak 0.301            0/3, peak 0
    fixed4        0/3, peak 0.305        0/3, peak 0.287        0/3, peak 0.294            0/3, peak 0
  relative        0/3, peak 0.407        0/3, peak 0.383        0/3, peak 0.306            0/3, peak 0
 relative2        0/3, peak 0.407        0/3, peak 0.383        0/3, peak 0.306            0/3, peak 0
    rel-c1        0/3, peak 0.293        0/3, peak 0.276        0/3, peak 0.282            0/3, peak 0
  rel-fade        0/3, peak 0.407        0/3, peak 0.383        0/3, peak 0.306            0/3, peak 0
recommended        0/3, peak 0.293        0/3, peak 0.276        0/3, peak 0.282            0/3, peak 0
```

`python tools/multialgo-sim/sim.py all 6 raw,relative,recommended` (6 blocks deep):

```
== inactive ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                    0.5                      2                      -
  relative                      2                      2                      8                      -
recommended                      2                      2                      8                      -

== inactive+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                    0.5                      2                      -
  relative                      2                      2                      8                      -
recommended                      2                      2                      8                      -

== dormant ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      1                    n/a
  relative                    n/a                    n/a                      1                    n/a
recommended                    n/a                    n/a                      2                    n/a

== dormant+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      1                    n/a
  relative                    n/a                    n/a                      1                    n/a
recommended                    n/a                    n/a                      4                    n/a

== weakest ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                      -                  32768                      1
  relative                      2                      2                     16                      1
recommended                      2                      2                     16                      1

== weakest+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                      -                  32768                      1
  relative                      2                      2                     64                      1
recommended                      2                      2                      -                      1

== subset2 ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                  16384                    128                      -
  relative                      2                      1                      4                      -
recommended                      2                      1                      4                      -

== subset2+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                  16384                    128                      -
  relative                      2                      2                      4                      -
recommended                      2                      2                      4                      -

== subset3 ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      1                     64                      1                      -
  relative                      1                      2                      1                      -
recommended                      2                      2                      1                      -

== subset3+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                      2                    128                      1                      -
  relative                      2                      2                      1                      -
recommended                      2                      2                      1                      -

== lane ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      -                    128
  relative                    n/a                    n/a                      4                      1
recommended                    n/a                    n/a                      2                    0.5

== lane+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw                    n/a                    n/a                      -                    128
  relative                    n/a                    n/a                      4                      1
recommended                    n/a                    n/a                      2                    0.5

== spike ==
      rule                  equal                 skewed               nokawpow                 launch
       raw         2/3, peak 4.16         3/3, peak 21.7         2/3, peak 5.68            0/3, peak 0
  relative         2/3, peak 4.37         2/3, peak 4.37         2/3, peak 2.46            0/3, peak 0
recommended         2/3, peak 3.16         2/3, peak 3.16         2/3, peak 2.07            0/3, peak 0

== spike+warp ==
      rule                  equal                 skewed               nokawpow                 launch
       raw          2/3, peak 2.7         3/3, peak 21.9         2/3, peak 5.51            0/3, peak 0
  relative         2/3, peak 2.81         2/3, peak 2.65         2/3, peak 1.57            0/3, peak 0
recommended         2/3, peak 1.99         2/3, peak 1.88         2/3, peak 1.46            0/3, peak 0
```

`python tools/multialgo-sim/sim.py ref` (REF0 sensitivity, `fixed4` and `relative`; `recommended` is checked the same way in `multi-algo.md` §6.3):

```
#### REF0 x 1000/1
== inactive ==
    fixed4                    0.5                    0.5                    0.5                      -
  relative                     64                     64                     64                      -
== weakest ==
    fixed4                    0.5                    0.5                    0.5                      1
  relative                     64                     64                     64                      1
#### REF0 x 1/1000
== inactive ==
    fixed4                      -                      -                      -                      -
  relative                     64                     64                     64                      -
== weakest ==
    fixed4                      -                      -                      -                      1
  relative                     64                     64                     64                      1
```

`python tools/multialgo-sim/escape_loss.py` (honest work lost to the escape's literal wording, `multi-algo.md` §7):

```
                     profile   blocks   late   late %  work lost %  capped
             equal (4 lanes)    30089      2   0.007%       0.006%       0
            skewed (4 lanes)    30092      2   0.007%       0.006%       0
          nokawpow (3 lanes)    22597     23   0.102%       0.103%     420
               3 equal lanes    22597     23   0.102%       0.103%     420
   2 lanes (SHA-256, Scrypt)    15033    108   0.718%       0.729%       0
               2 equal lanes    15033    108   0.718%       0.729%       0
            1 lane (RandomX)     7536    612   8.121%       8.255%       0
```

`python tools/multialgo-sim/backdate.py` (a backdating attacker, ADR 0070's pre-testnet re-run; 3 days × 3 runs, §6.1's rule). The attacker holds a share of every mined algorithm's hashrate, publishes normally, and stamps each block at the median time past + 1, so the next honest block, stamped at real time, may land 600 s or more after it. Columns: honest blocks that added no work; the attacker's share of counted work over its share of blocks (1 = no gain); how far the tip's stamp trails real time at the end (largest over runs); blocks per day as a share of the target. `A` is ADR 0070's template policy (at most parent + 599 s); `A+c` adds a catch-up (stamp at real time when the parent trails by more than 30 minutes); `B` is the alternative escape wording.

```
                   profile share                  literal, none                     literal, A                        B, none                           B, A                   literal, A+c
                                       lost %  amp    lag  rate       lost %  amp    lag  rate       lost %  amp    lag  rate       lost %  amp    lag  rate       lost %  amp    lag  rate
           equal (4 lanes)  0.10       2.09% 1.02      0m  100%       0.00% 1.00      0m  100%       0.00% 1.00      0m  100%       0.00% 1.00      0m  100%       0.00% 1.00      0m  100%
           equal (4 lanes)  0.25       8.89% 1.07     12m   99%       0.00% 1.00      4m   99%       0.00% 1.00     12m   99%       0.00% 1.00      4m   99%       0.01% 1.00      4m   99%
           equal (4 lanes)  0.40      22.46% 1.16     10m   99%       0.00% 1.00     14m   97%       0.00% 1.00     10m   99%       0.00% 1.00     14m   97%       1.31% 1.01     21m   98%
          skewed (4 lanes)  0.10       2.01% 1.02      0m  100%       0.00% 1.00      5m  100%       0.00% 1.00      0m  100%       0.00% 1.00      5m  100%       0.00% 1.00      5m  100%
          skewed (4 lanes)  0.25       8.47% 1.07     15m  100%       0.00% 1.00     15m   99%       0.00% 1.00     15m  100%       0.00% 1.00     15m   99%       0.01% 1.00     15m   99%
          skewed (4 lanes)  0.40      22.14% 1.16      0m   99%       0.00% 1.00      1m   98%       0.00% 1.00      0m   99%       0.00% 1.00      1m   98%       1.14% 1.01     21m   98%
        nokawpow (3 lanes)  0.10       5.35% 1.05      0m  100%       0.00% 1.00      0m   99%       0.00% 1.00      0m  100%       0.00% 1.00      0m   99%       0.01% 1.00      0m   99%
        nokawpow (3 lanes)  0.25      16.04% 1.14     19m   99%       0.00% 1.00      0m   99%       0.00% 1.00     19m   99%       0.00% 1.00      0m   99%       0.29% 1.00     11m   99%
        nokawpow (3 lanes)  0.40      31.84% 1.24      0m   98%       0.00% 1.00    316m   87%       0.00% 1.00      0m   98%       0.00% 1.00    316m   87%       5.64% 1.03     26m   96%
 2 lanes (SHA-256, Scrypt)  0.10       9.18% 1.09     13m   99%       0.00% 1.00      0m   99%       0.00% 1.00     13m   99%       0.00% 1.00      0m   99%       0.36% 1.00     13m   99%
 2 lanes (SHA-256, Scrypt)  0.25      23.27% 1.21     14m   99%       0.00% 1.00     74m   97%       0.00% 1.00     14m   99%       0.00% 1.00     74m   97%       3.62% 1.03     19m   98%
 2 lanes (SHA-256, Scrypt)  0.40      37.86% 1.30     44m   97%       0.00% 0.99   3415m   33%       0.00% 1.00     44m   97%       0.00% 0.99   3415m   33%      13.95% 1.09     39m   94%
          1 lane (RandomX)  0.10      18.15% 1.19      0m  100%       0.00% 0.99     26m  100%       0.00% 1.00      0m  100%       0.00% 0.99     26m  100%       5.53% 1.05      7m  100%
          1 lane (RandomX)  0.25      31.28% 1.32     51m   99%       0.00% 1.00   3475m   31%       0.00% 1.00     51m   99%       0.00% 1.00   3475m   31%      17.13% 1.16     13m   99%
          1 lane (RandomX)  0.40      44.99% 1.38      0m   97%       0.00% 1.00   4915m   11%       0.00% 1.00      0m   97%       0.00% 1.00   4915m   11%      33.69% 1.26     27m   96%
```

Read: option A removes the amplifier everywhere (no honest loss, amplifier 1.00). With one or two algorithms mined (or three, against 40%), it lets the attacker hold the chain's clock back by days, and LWMA, seeing short solve times, slows the chain to 11–33% of its block rate. A catch-up bounds the lag but brings the amplifier back. Option B's wording has neither cost; it lowers the private-branch defence slightly (`multi-algo.md` §7). With four algorithms mined (ADR 0066's founder lanes, to block 20,160), option A costs at most 14 minutes of lag and 3% of the block rate.

**Model limits**, stated so the numbers aren't over-read:
- Stake voting is left out. Under header v4 a zero-stake branch gets no work at all; these runs measure the second line of defence, for an attacker who also holds stake, or for the time before voting starts.
- Hashrates are fixed per run, and honest miners don't react to the attack.
- The future-time limit is applied at publication: the attacker may stamp ahead of real time but can't publish until every stamp is within 360 s of its own clock.
- One block finder per algorithm per branch (no pools, no propagation delay).
