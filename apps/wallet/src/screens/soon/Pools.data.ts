// What the Liquidity pools screen needs, and sample figures from
// wallet-prototype.dc.html until the Keystead market and its pools exist
// (roadmap phase 9; Open Decision #3's key holders still open; fees ADR
// 0065; no withdrawal wait, ADR 0069). `PoolsData` is the
// wiring contract: WIRING.md says where each field comes from.
//
// Sample numbers are plain numbers for the preview only. Real amounts must
// arrive as exact decimal strings, like everything else in api.ts.
import { SAMPLE_COIN_FIGURES, SAMPLE_MARKET_FIGURES, type Coin } from "./Trade.data";

export type Pool = {
  base: Coin;
  quote: Coin;
  /** Both sides together, in dollars. */
  depthUsd: number;
  volume24hUsd: number;
  /** Fees paid to the people in the pool over the last 7 days. */
  fees7dUsd: number;
};

/** Commit for longer, get a bigger share of the fees. */
export type Tier = { days: number; label: string; share: string };

export type Position = {
  pool: string;
  valueUsd: number;
  /** What the coins put in would be worth if just held. */
  heldUsd: number;
  feesUsd: number;
  /** Days committed (0 = none) and days left. */
  tierDays: number;
  daysLeft: number;
  state: "earning" | "warming-up" | "withdrawing";
};

export type ReserveProof = {
  /** The block the latest fingerprint was posted in, and when. */
  block: number;
  when: string;
  /** Reserves divided by what is owed, in percent. */
  coveragePct: number;
  /** This wallet's own check of its balance in the proof. */
  mine: "not-checked" | "included" | "missing";
};

export type PoolsData = {
  pools: Pool[];
  positions: Position[];
  tiers: Tier[];
  proof: ReserveProof;
  /** Prices and what this wallet holds, for the deposit steps. */
  coins: { coin: Coin; usd: number; balance: number }[];
};

export const SAMPLE_POOLS: PoolsData = {
  pools: SAMPLE_MARKET_FIGURES.map((m) => ({
    base: m.base,
    quote: m.quote,
    depthUsd: m.depthUsd,
    volume24hUsd: m.depthUsd * 0.45,
    // The depositors' 0.30% of each hop (ADR 0065).
    fees7dUsd: m.depthUsd * 0.45 * 7 * 0.003,
  })),
  positions: [{ pool: "KSTD / BTC", valueUsd: 620, heldUsd: 624.2, feesUsd: 31.4, tierDays: 90, daysLeft: 41, state: "earning" }],
  tiers: [
    { days: 0, label: "No commitment", share: "1× share" },
    { days: 30, label: "30 days", share: "1.25× share" },
    { days: 90, label: "90 days", share: "1.5× share" },
    { days: 180, label: "180 days", share: "2× share" },
  ],
  proof: { block: 184320, when: "today", coveragePct: 100.4, mine: "not-checked" },
  coins: SAMPLE_COIN_FIGURES.map((c) => ({ coin: c.coin, usd: c.usd, balance: c.balance })),
};
