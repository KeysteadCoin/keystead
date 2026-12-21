// Meme Markets: the shapes the screen draws, and sample data until the
// market exists (wallet-prototype.dc.html, Meme Markets; ADR 0062).
// These types are the wiring contract: the backend fills them (WIRING.md).
// Display only: amounts here are for showing; anything that moves money is
// built, reviewed and signed in Rust.

/** What a token is for. Changes only the hints and the label buyers see. */
export type TokenKind = "meme" | "community" | "creator" | "rewards" | "game";

/** Where a token is in its life: the 10-block launch batch, the price
 * curve, or graduated to a pool locked forever. */
export type TokenStage = "batch" | "curve" | "grad";

/** One token as listed and as on its page. */
export type MemeToken = {
  /** The token id (its creation transaction's hash); tickers aren't unique. */
  id: string;
  /** The id shortened for lists ("7f3a…c91e") and for the token page. */
  idShort: string;
  idLong: string;
  name: string;
  ticker: string;
  kind: TokenKind;
  stage: TokenStage;
  description: string;
  /** Picture: one of PICTURE_COLORS until uploads exist. */
  color: string;
  /** Days since creation, for "Newest"; and how the age is said. */
  ageDays: number;
  ageText: string;
  holders: number;
  /** KSTD raised on the curve (or ordered in the batch). */
  raisedKstd: number;
  /** Price per token in KSTD; 0 while in the batch. */
  priceKstd: number;
  /** KSTD in the locked pool, once graduated. */
  poolKstd?: number;
  /** Minutes until the launch batch settles. */
  batchMinutes?: number;
  supply: number;
  /** Decimal places: 0, 2 or 8. */
  decimals: 0 | 2 | 8;
  /** Share of supply the creator holds, in percent. */
  creatorPct: number;
  /** Months the creator's tokens are locked from launch (0: not locked). */
  lockMonths: number;
  /** Months of monthly release after the lock (0: none). */
  vestMonths: number;
  rewardPct: number;
  rewardYears: number;
  /** Percent of holders' tokens staked now, when there are rewards. */
  stakedPct?: number;
  burnable: boolean;
  /** Extra supply released to a treasury on a public schedule (percent). */
  treasuryPct: number;
  treasuryYears: number;
  /** Creator tokens and treasury need 2 of 3 keys. */
  multisig: boolean;
  /** Percent of supply held by the top 10 holders. */
  top10Pct: number;
  traders24h: number;
  /** Volume in KSTD, and the part that looks like self-trading (left out). */
  volume24hKstd: number;
  selfTrades24hKstd: number;
  /** A link the creator added, not checked by Keystead. */
  site?: string;
};

/** A token this wallet holds. */
export type HeldToken = { id: string; balance: number };

export type MemeMarketsData = {
  /** KSTD in US dollars, for "about $" lines (null until a price exists). */
  kstdUsd: number | null;
  /** Creation fee in KSTD, to the dev and LP funds. Placeholder: not decided. */
  creationFeeKstd: number;
  /** KSTD raised on the curve at which a token graduates. Placeholder. */
  graduateAtKstd: number;
  /** Date locks are counted from (the batch settling); ISO date. */
  launchDate: string;
  tokens: MemeToken[];
  held: HeldToken[];
  /** Ids of tokens this wallet created. */
  createdIds: string[];
};

/** The form for a new token. Everything here is fixed once created. */
export type TokenDraft = {
  kind: TokenKind;
  name: string;
  ticker: string;
  description: string;
  color: number;
  site: string;
  supply: "1m" | "100m" | "1b" | "10b" | "1t" | "custom";
  customSupply: string;
  decimals: 0 | 2 | 8;
  rewards: boolean;
  rewardPct: 5 | 10 | 20 | 30;
  rewardYears: 1 | 2 | 4 | 8;
  rewardCurve: "flat" | "front";
  burnable: boolean;
  firstBuy: string;
  lock: "none" | "1m" | "6m" | "1y" | "2y";
  vest: boolean;
  vestMonths: 6 | 12 | 24;
  multisig: boolean;
  treasury: boolean;
  treasuryPct: 5 | 10 | 20;
  treasuryYears: 1 | 2 | 4;
};

export const NEW_DRAFT: TokenDraft = {
  kind: "meme",
  name: "",
  ticker: "",
  description: "",
  color: 0,
  site: "",
  supply: "1b",
  customSupply: "",
  decimals: 8,
  rewards: false,
  rewardPct: 10,
  rewardYears: 2,
  rewardCurve: "flat",
  burnable: true,
  firstBuy: "",
  lock: "1y",
  vest: false,
  vestMonths: 12,
  multisig: false,
  treasury: false,
  treasuryPct: 10,
  treasuryYears: 2,
};

/** The kinds of token. Each kind's label, hint and example description
 * are in the catalog (soon.meme.kinds), by id; the example name and ticker
 * are sample token names and stay here. */
export const KINDS: readonly { id: TokenKind; name: string; ticker: string }[] = [
  { id: "meme", name: "Frog Key", ticker: "FROG" },
  { id: "community", name: "Riverside Run Club", ticker: "RUNS" },
  { id: "creator", name: "Night Shift Radio", ticker: "NSR" },
  { id: "rewards", name: "Corner Cafe Points", ticker: "BEAN" },
  { id: "game", name: "Dungeon Gold", ticker: "DGOLD" },
];

export type PictureColor = "green" | "blue" | "purple" | "orange" | "red" | "slate";

/** Colour id and value; each colour's name is in the catalog
 * (soon.meme.colors). */
export const PICTURE_COLORS: readonly (readonly [PictureColor, string])[] = [
  ["green", "#1F7A5A"],
  ["blue", "#2B5FA8"],
  ["purple", "#6A3FA0"],
  ["orange", "#B85A12"],
  ["red", "#A8322B"],
  ["slate", "#43525C"],
];

/** Supply choices and their size; labels in the catalog (soon.meme.supplies). */
export const SUPPLIES: readonly (readonly [TokenDraft["supply"], number])[] = [
  ["1m", 1e6],
  ["100m", 1e8],
  ["1b", 1e9],
  ["10b", 1e10],
  ["1t", 1e12],
  ["custom", 0],
];

/** Lock choices in months; labels in the catalog (soon.meme.locks). */
export const LOCKS: readonly (readonly [TokenDraft["lock"], number])[] = [
  ["none", 0],
  ["1m", 1],
  ["6m", 6],
  ["1y", 12],
  ["2y", 24],
];

/** Tickers of main-market coins: allowed, but buyers are warned. */
export const MAIN_TICKERS = ["KSTD", "BTC", "ETH", "XMR", "USDC", "LTC", "DOGE", "SOL", "USDT"];

export const SAMPLE_MEME_MARKETS: MemeMarketsData = {
  kstdUsd: 0.12,
  creationFeeKstd: 10,
  graduateAtKstd: 50000,
  launchDate: "2026-10-26",
  tokens: [
    { id: "frog", idShort: "7f3a…c91e", idLong: "7f3a 91d2 … 0b6c c91e", name: "Frog Key", ticker: "FROGKEY", kind: "meme", stage: "batch", description: "A frog that guards your keys. Just for fun.", color: "#1F7A5A", ageDays: 0.003, ageText: "4 min old", holders: 212, raisedKstd: 3100, priceKstd: 0, batchMinutes: 6, supply: 1e9, decimals: 8, creatorPct: 0.8, lockMonths: 12, vestMonths: 0, rewardPct: 0, rewardYears: 0, burnable: true, treasuryPct: 0, treasuryYears: 0, multisig: false, top10Pct: 0, traders24h: 212, volume24hKstd: 0, selfTrades24hKstd: 0 },
    { id: "tip", idShort: "a91c…20de", idLong: "a91c 4e07 … 7d31 20de", name: "Tip Jar", ticker: "TIPJAR", kind: "creator", stage: "curve", description: "Tip your favourite Keystead streamers. Holders get shout-outs on the weekly show.", color: "#2B5FA8", ageDays: 2, ageText: "2 days old", holders: 1284, raisedKstd: 31200, priceKstd: 0.000061, supply: 1e9, decimals: 8, creatorPct: 1.0, lockMonths: 6, vestMonths: 0, rewardPct: 10, rewardYears: 2, stakedPct: 38, burnable: true, treasuryPct: 0, treasuryYears: 0, multisig: true, top10Pct: 18, traders24h: 340, volume24hKstd: 9800, selfTrades24hKstd: 1200 },
    { id: "moon", idShort: "02bd…4a7f", idLong: "02bd 9c1a … e5f0 4a7f", name: "Moon Box", ticker: "MOONBOX", kind: "meme", stage: "grad", description: "A box. On the moon. Graduated 3 days ago.", color: "#6A3FA0", ageDays: 12, ageText: "12 days old", holders: 3906, raisedKstd: 50000, priceKstd: 0.0042, poolKstd: 18400, supply: 1e9, decimals: 8, creatorPct: 6.5, lockMonths: 0, vestMonths: 0, rewardPct: 0, rewardYears: 0, burnable: false, treasuryPct: 0, treasuryYears: 0, multisig: false, top10Pct: 31, traders24h: 811, volume24hKstd: 52000, selfTrades24hKstd: 9400 },
    { id: "garden", idShort: "5c07…ee12", idLong: "5c07 b2aa … 19c4 ee12", name: "Garden Points", ticker: "GROW", kind: "rewards", stage: "curve", description: "Points for volunteers at the Elm Street community garden. 500 GROW = a seed box at the spring swap.", color: "#B85A12", ageDays: 5, ageText: "5 days old", holders: 96, raisedKstd: 12400, priceKstd: 0.000024, supply: 1e7, decimals: 0, creatorPct: 3.0, lockMonths: 24, vestMonths: 0, rewardPct: 0, rewardYears: 0, burnable: true, treasuryPct: 10, treasuryYears: 2, multisig: true, top10Pct: 44, traders24h: 41, volume24hKstd: 2100, selfTrades24hKstd: 900 },
  ],
  held: [
    { id: "tip", balance: 820000 },
    { id: "moon", balance: 12500 },
  ],
  createdIds: [],
};
