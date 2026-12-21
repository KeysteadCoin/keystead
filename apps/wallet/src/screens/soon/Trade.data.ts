// What the Trade screen needs from the Keystead market, and sample figures
// taken from wallet-prototype.dc.html until the market exists (roadmap
// phase 9; a custodial AMM, Open Decision #5, ADR 0010). The `TradeData` type is the wiring
// contract: WIRING.md says where each field comes from.
//
// Every amount, price and rate is an exact decimal string ("0.000001895",
// "41200.00", "-0.6"), the shape the backend sends (api.ts, trade.rs), and
// the screen only formats it, never computes with it. `null` is a figure
// that can't be had; it is shown as "–". On mainnet the sample below fills
// the same shape (its own made-up maths, done here, never in the screen);
// on test networks the test market does (Trade.live.ts, ADR 0123).

export const COINS = ["KSTD", "BTC", "ETH", "XMR", "LTC", "DOGE", "USDC"] as const;
export type Coin = (typeof COINS)[number];

export const isCoin = (c: string): c is Coin => (COINS as readonly string[]).includes(c);

export const TIMEFRAMES = ["1D", "1W", "1M", "1Y"] as const;
export type Timeframe = (typeof TIMEFRAMES)[number];

/** A figure that can't be had: shown in its place, never sample data. */
export const DASH = "–";

/** One candle of a market's price history (in the quote coin). Numbers:
 * they only place the chart's marks; the low and high shown in words are
 * the only figures read from them. */
export type Candle = { open: number; high: number; low: number; close: number; volume: number };

export type CoinInfo = {
  coin: Coin;
  /** Price in dollars (from the market's own pools; no outside oracle). */
  usd: string | null;
  /** Change over 24 hours, in percent. */
  change24h: string | null;
  /** What this wallet holds (or, on a test network, its test balance). */
  balance: string | null;
};

export type Market = {
  base: Coin;
  quote: Coin;
  /** One base coin in the quote coin. Before a KSTD pool trades, the price
   * its opening window would open at now. */
  price: string | null;
  /** The market's change over 24 hours, in percent ("3.6", "-0.6"). */
  change24h: string | null;
  volume24hUsd: string | null;
  /** Pool depth in dollars (both sides). */
  depthUsd: string | null;
  /** Starred by the user (kept on this computer). */
  favorite: boolean;
  /** Pool price compared with the big exchanges, e.g. "+0.2%". */
  driftVsExchanges: string | null;
  /** How far a $1,000 and a $10,000 trade move the price, in percent. */
  impact1kPct: string | null;
  impact10kPct: string | null;
};

export type PublicTrade = {
  side: "buy" | "sell";
  /** Amount of the base coin. */
  amount: string;
  /** Price in the quote coin. */
  price: string;
  usd: string;
  /** Seconds ago (live trades) or clock time (recent trades). */
  ago: string;
};

/** Waiting limit and stop orders added up at one price. */
export type BookLevel = { price: string; total: string };

export type OpenOrder = {
  id: string;
  kind: "limit-buy" | "limit-sell" | "stop-loss";
  market: string;
  amount: string;
  triggerPrice: string;
  expires: string;
};

export type PastTrade = { date: string; trade: string; paid: string; received: string; feeUsd: string };

export type PoolPositionSummary = {
  pool: string;
  valueUsd: string;
  heldUsd: string;
  feesUsd: string;
  commitment: string;
};

/** What a swap would do: the estimate the review would show. */
export type SwapQuote = {
  payUsd: string | null;
  get: string | null;
  /** The least that will be received (the slippage limit). */
  min: string | null;
  /** One `from` coin in the `to` coin. */
  rate: string | null;
  /** The fee in dollars, or else each hop's fee in the coin paid in. */
  feeUsd: string | null;
  fees: { amount: string; coin: string }[] | null;
  /** The price impact, in percent. */
  impactPct: string | null;
  impactWarning: boolean;
  /** The coins passed through; null: straight from one to the other. */
  route: string[] | null;
};

export const NO_QUOTE: SwapQuote = {
  payUsd: null,
  get: null,
  min: null,
  rate: null,
  feeUsd: null,
  fees: null,
  impactPct: null,
  impactWarning: false,
  route: null,
};

export type TradeData = {
  /** The whole swap fee per pool hop, as a fraction ("0.004" = 0.40%, ADR
   * 0065): the depositors' part plus the protocol fee. */
  feeRate: string | null;
  /** The depositors' part ("0.003" = 0.30%) and the protocol fee ("0.001"
   * = 0.10%, half to the dev fund and half to the LP fund). */
  poolFeeRate: string | null;
  protocolFeeRate: string | null;
  coins: CoinInfo[];
  markets: Market[];
  /** Price history per market (key "BASE/QUOTE") and timeframe. */
  history: (market: string, timeframe: Timeframe) => Candle[];
  liveTrades: (market: string) => PublicTrade[];
  recentTrades: (market: string) => PublicTrade[];
  book: (market: string) => { asks: BookLevel[]; bids: BookLevel[] };
  openOrders: OpenOrder[];
  pastTrades: PastTrade[];
  realizedProfitUsd: string | null;
  myPools: PoolPositionSummary[];
  /** The pools' value plus fees, less what holding would be worth. */
  myPoolsNetUsd: string | null;
  /** The sample's own estimate (the test market's comes from Rust). */
  quote: (market: Market, from: Coin, to: Coin, amount: string, slippageBps: number) => SwapQuote;
  /** The price a new limit or stop order starts at. */
  orderPrice: (market: Market, kind: "limit" | "stop", side: "buy" | "sell") => string | null;
};

// ---- samples (wallet-prototype.dc.html) ----

const USD: Record<Coin, number> = { KSTD: 0.12, BTC: 63317, ETH: 3351, XMR: 162, LTC: 68, DOGE: 0.11, USDC: 1 };
const CHG: Record<Coin, number> = { KSTD: 4.8, BTC: 1.2, ETH: -0.6, XMR: 2.1, LTC: 1.6, DOGE: 3.4, USDC: 0 };
const BAL: Record<Coin, number> = { KSTD: 10450, BTC: 0.0381, ETH: 0.185, XMR: 1.42, LTC: 2.4, DOGE: 1500, USDC: 250 };

const PAIRS: [Coin, Coin, number][] = [
  ["KSTD", "BTC", 41200], ["KSTD", "ETH", 18900], ["KSTD", "XMR", 12400], ["KSTD", "USDC", 26300],
  ["ETH", "BTC", 386000], ["XMR", "BTC", 96000], ["XMR", "ETH", 48000], ["BTC", "USDC", 512000],
  ["ETH", "USDC", 274000], ["XMR", "USDC", 71000], ["KSTD", "LTC", 14800], ["LTC", "BTC", 142000],
  ["LTC", "ETH", 39000], ["XMR", "LTC", 21000], ["LTC", "USDC", 88000], ["KSTD", "DOGE", 9800],
  ["DOGE", "BTC", 64000], ["DOGE", "ETH", 21000], ["DOGE", "LTC", 12000], ["XMR", "DOGE", 8000],
  ["DOGE", "USDC", 52000],
];
const FAVS = [0, 4, 9];
const DRIFT = ["+0.2%", "−0.1%", "+0.3%", "+0.1%", "0.0%", "−0.2%", "+0.1%", "0.0%", "+0.1%", "−0.1%", "+0.2%",
  "0.0%", "−0.1%", "+0.2%", "0.0%", "+0.3%", "−0.1%", "0.0%", "+0.2%", "−0.2%", "+0.1%"];

/** The sample's numbers for Pools' own preview (Pools.data.ts). */
export const SAMPLE_MARKET_FIGURES = PAIRS.map(([base, quote, depthUsd]) => ({ base, quote, depthUsd }));
export const SAMPLE_COIN_FIGURES = COINS.map((coin) => ({ coin, usd: USD[coin], balance: BAL[coin] }));

/** A sample number as a decimal string (the backend's shape). */
function dec(n: number): string {
  return Number.isFinite(n) ? n.toFixed(14) : "0";
}

/** The same made-up walk the prototype draws, so the preview matches it. */
function series(seed: number, tf: number, n: number): Candle[] {
  let x = (seed * 7919 + tf * 104729 + 17) % 233280;
  const rnd = () => {
    x = (x * 9301 + 49297) % 233280;
    return x / 233280;
  };
  const vol = [1.2, 2, 3.2, 5][tf];
  let v = 100;
  const out: Candle[] = [];
  for (let i = 0; i < n; i++) {
    const open = v;
    v += (rnd() - 0.45) * vol;
    const close = v;
    out.push({
      open,
      close,
      high: Math.max(open, close) + rnd() * vol * 0.6,
      low: Math.min(open, close) - rnd() * vol * 0.6,
      volume: 0.25 + rnd() * 0.75,
    });
  }
  return out;
}

const marketIndex = (key: string) => PAIRS.findIndex(([b, q]) => `${b}/${q}` === key);
const marketPrice = (key: string) => {
  const i = marketIndex(key);
  return i < 0 ? 1 : USD[PAIRS[i][0]] / USD[PAIRS[i][1]];
};

function sampleHistory(key: string, tf: Timeframe): Candle[] {
  const i = Math.max(0, marketIndex(key));
  const raw = series(i * 13 + 5, TIMEFRAMES.indexOf(tf), 32);
  // Scaled so the last close is today's price.
  const k = marketPrice(key) / raw[raw.length - 1].close;
  return raw.map((c) => ({ open: c.open * k, high: c.high * k, low: c.low * k, close: c.close * k, volume: c.volume }));
}

function rand(n: number, mi: number) {
  let x = (((n * 9301 + mi * 49297 + 233) % 233280) + 233280) % 233280;
  x = (x * 9301 + 49297) % 233280;
  return x / 233280;
}

function sampleLive(key: string): PublicTrade[] {
  const mi = Math.max(0, marketIndex(key));
  const base = PAIRS[mi][0];
  const price = marketPrice(key);
  const out: PublicTrade[] = [];
  for (let q = 0; q < 10; q++) {
    const n = -q;
    const r1 = rand(n * 3 + 1, mi);
    const r2 = rand(n * 3 + 2, mi);
    const r3 = rand(n * 3 + 3, mi);
    const usd = Math.round(20 + Math.pow(r2, 3) * 6000);
    out.push({
      side: r1 > 0.45 ? "buy" : "sell",
      usd: dec(usd),
      amount: dec(usd / USD[base]),
      price: dec(price * (1 + (r3 - 0.5) * 0.002)),
      ago: q === 0 ? "now" : `${Math.round(q * 2.5)}s ago`,
    });
  }
  return out;
}

function sampleRecent(key: string): PublicTrade[] {
  const mi = Math.max(0, marketIndex(key));
  const base = PAIRS[mi][0];
  const price = marketPrice(key);
  const sides: ("buy" | "sell")[] = ["buy", "sell", "buy", "buy", "sell", "buy"];
  const usd = [400, 1200, 90, 2600, 310, 780];
  const offs = [0, 0.0006, -0.0004, 0.0011, -0.0009, 0.0003];
  const times = ["12:48:09", "12:46:51", "12:41:30", "12:39:02", "12:33:47", "12:30:15"];
  return sides.map((side, i) => ({
    side,
    usd: dec(usd[i]),
    amount: dec(usd[i] / USD[base]),
    price: dec(price * (1 + offs[i])),
    ago: times[i],
  }));
}

function sampleBook(key: string) {
  const mi = Math.max(0, marketIndex(key));
  const base = PAIRS[mi][0];
  const price = marketPrice(key);
  const level = (sign: 1 | -1): BookLevel[] =>
    [1, 2, 3, 4, 5].map((q) => ({
      price: dec(price * (1 + sign * q * 0.004)),
      total: dec(((0.4 + rand(q * 7 + (sign > 0 ? 11 : 17), mi) * 1.6) * 1500) / USD[base]),
    }));
  return { asks: level(1), bids: level(-1) };
}

const SAMPLE_FEE = 0.004;

/** The sample's estimate: fee, price impact, minimum out. */
function sampleQuote(market: Market, from: Coin, to: Coin, amount: string, slippageBps: number): SwapQuote {
  const n = Number(amount.replace(/,/g, ""));
  const pay = Number.isFinite(n) && n > 0 ? n : 0;
  const depthUsd = PAIRS[Math.max(0, marketIndex(`${market.base}/${market.quote}`))][2];
  const payUsd = pay * USD[from];
  const impact = Math.min(0.2, payUsd / (depthUsd / 2));
  const get = ((pay * USD[from]) / USD[to]) * (1 - SAMPLE_FEE) * (1 - impact);
  return {
    payUsd: dec(payUsd),
    get: dec(get),
    min: dec(get * (1 - slippageBps / 10_000)),
    rate: dec(USD[from] / USD[to]),
    feeUsd: dec(payUsd * SAMPLE_FEE),
    fees: null,
    impactPct: dec(impact * 100),
    impactWarning: impact > 0.03,
    route: null,
  };
}

function sampleOrderPrice(market: Market, kind: "limit" | "stop", side: "buy" | "sell"): string {
  const price = USD[market.base] / USD[market.quote];
  return dec(price * (kind === "stop" ? 0.9 : side === "buy" ? 0.95 : 1.05));
}

const impactOf = (depthUsd: number, n: number) => dec((Math.pow(1 + n / (depthUsd / 2), 2) - 1) * 100);

const SAMPLE_POOLS: { pool: string; valueUsd: number; heldUsd: number; feesUsd: number; commitment: string }[] = [
  { pool: "KSTD / BTC", valueUsd: 620, heldUsd: 624.2, feesUsd: 31.4, commitment: "90 days · 1.5× · 41 left" },
];

export const SAMPLE_TRADE: TradeData = {
  feeRate: "0.004",
  poolFeeRate: "0.003",
  protocolFeeRate: "0.001",
  coins: COINS.map((coin) => ({ coin, usd: dec(USD[coin]), change24h: dec(CHG[coin]), balance: dec(BAL[coin]) })),
  markets: PAIRS.map(([base, quote, depthUsd], i) => ({
    base,
    quote,
    price: dec(USD[base] / USD[quote]),
    change24h: dec(CHG[base] - CHG[quote]),
    volume24hUsd: dec(depthUsd * 0.45),
    depthUsd: dec(depthUsd),
    favorite: FAVS.includes(i),
    driftVsExchanges: DRIFT[i],
    impact1kPct: impactOf(depthUsd, 1000),
    impact10kPct: impactOf(depthUsd, 10000),
  })),
  history: sampleHistory,
  liveTrades: sampleLive,
  recentTrades: sampleRecent,
  book: sampleBook,
  openOrders: [
    { id: "o1", kind: "limit-buy", market: "KSTD/BTC", amount: "5,000 KSTD", triggerPrice: "0.000001800 BTC", expires: "6 days" },
    { id: "o2", kind: "stop-loss", market: "XMR/USDC", amount: "0.50 XMR", triggerPrice: "145.00 USDC", expires: "29 days" },
  ],
  pastTrades: [
    { date: "Oct 12", trade: "BTC → KSTD", paid: "0.0100 BTC", received: "5,195 KSTD", feeUsd: "$1.90" },
    { date: "Oct 9", trade: "ETH → BTC", paid: "0.1000 ETH", received: "0.005285 BTC", feeUsd: "$1.01" },
    { date: "Oct 3", trade: "XMR → USDC", paid: "1.00 XMR", received: "161.21 USDC", feeUsd: "$0.49" },
    { date: "Sep 28", trade: "USDC → ETH", paid: "500.00 USDC", received: "0.1485 ETH", feeUsd: "$1.50" },
  ],
  realizedProfitUsd: "184.20",
  myPools: SAMPLE_POOLS.map((p) => ({
    ...p,
    valueUsd: dec(p.valueUsd),
    heldUsd: dec(p.heldUsd),
    feesUsd: dec(p.feesUsd),
  })),
  myPoolsNetUsd: dec(SAMPLE_POOLS.reduce((t, p) => t + p.valueUsd + p.feesUsd - p.heldUsd, 0)),
  quote: sampleQuote,
  orderPrice: sampleOrderPrice,
};

// ---- number formats the prototype uses (numbers: Pools' preview) ----

/** A price: 0.000001895, 0.05292, 1.0909, 63,317. */
export function fmtPrice(n: number): string {
  if (n >= 1000) return n.toLocaleString("en-US", { maximumFractionDigits: 2 });
  if (n >= 1) return n.toFixed(4);
  if (n >= 0.01) return n.toFixed(5);
  return n.toPrecision(4);
}

/** An amount of a coin: 5,099, 2.40, 0.038100. */
export function fmtAmount(n: number): string {
  if (n >= 1000) return Math.round(n).toLocaleString("en-US");
  if (n >= 1) return n.toFixed(2);
  return n.toFixed(6);
}

/** Whole dollars: $41,200. */
export function money(n: number): string {
  return `$${Math.round(n).toLocaleString("en-US")}`;
}

/** A change in percent: +3.6%, −0.6%, 0.0%. */
export function pct(n: number): string {
  return `${n > 0 ? "+" : n < 0 ? "−" : ""}${Math.abs(n).toFixed(1)}%`;
}

// ---- the same formats for decimal strings (exact: BigInt, no floats) ----

type Dec = { neg: boolean; digits: bigint; scale: number };

/** "−1,234.5600" → its sign, digits and decimal places; null if not a number. */
function parseDec(text: string): Dec | null {
  const s = text.trim().replace(/,/g, "").replace(/^−/, "-");
  const m = /^([+-]?)(\d*)(?:\.(\d*))?$/.exec(s);
  if (!m || (m[2] === "" && (m[3] ?? "") === "")) return null;
  const frac = m[3] ?? "";
  return { neg: m[1] === "-", digits: BigInt((m[2] || "0") + frac), scale: frac.length };
}

const TEN = (n: number) => 10n ** BigInt(n);

/** The value with `places` decimals, rounded half up (or down), as digits. */
function toPlaces(d: Dec, places: number, down = false): bigint {
  if (places >= d.scale) return d.digits * TEN(places - d.scale);
  const unit = TEN(d.scale - places);
  const whole = d.digits / unit;
  if (down) return whole;
  return d.digits % unit >= unit / 2n ? whole + 1n : whole;
}

/** Digits with `places` decimals as text: "1,234.50" (grouped) or "1234.50". */
function show(digits: bigint, places: number, group = true): string {
  const s = digits.toString().padStart(places + 1, "0");
  const int = s.slice(0, s.length - places);
  const frac = s.slice(s.length - places);
  const head = group ? int.replace(/\B(?=(\d{3})+(?!\d))/g, ",") : int;
  return places > 0 ? `${head}.${frac}` : head;
}

/** At least `whole` (an integer, or a value given as digits and scale)? */
const atLeast = (d: Dec, digits: bigint, scale: number) => d.digits * TEN(scale) >= digits * TEN(d.scale);

/** A price, as `fmtPrice`: 0.000001895, 0.05292, 1.0909, 63,317. */
export function priceText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  const sign = d.neg && d.digits > 0n ? "−" : "";
  if (atLeast(d, 1000n, 0)) {
    // Up to two decimals, trailing zeros dropped.
    const out = show(toPlaces(d, 2), 2);
    return sign + out.replace(/\.?0+$/, "");
  }
  if (atLeast(d, 1n, 0)) return sign + show(toPlaces(d, 4), 4);
  if (atLeast(d, 1n, 2)) return sign + show(toPlaces(d, 5), 5);
  if (d.digits === 0n) return "0.000";
  // Four significant digits.
  const lead = d.scale - d.digits.toString().length; // zeros after the point
  return sign + show(toPlaces(d, lead + 4), lead + 4);
}

/** An amount of a coin, as `fmtAmount`: 5,099, 2.40, 0.038100. `down`
 * never shows more than there is (a minimum, a balance to spend). */
export function amountText(text: string | null, down = false): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  const sign = d.neg && d.digits > 0n ? "−" : "";
  if (atLeast(d, 1000n, 0)) return sign + show(toPlaces(d, 0, down), 0);
  if (atLeast(d, 1n, 0)) return sign + show(toPlaces(d, 2, down), 2);
  return sign + show(toPlaces(d, 6, down), 6);
}

/** Whole dollars, as `money`: $41,200. */
export function moneyText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  return `${d.neg && d.digits > 0n ? "−" : ""}$${show(toPlaces(d, 0), 0)}`;
}

/** Dollars and cents, as `usd`: $1,254.00. */
export function usdText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  const cents = toPlaces(d, 2);
  return `${d.neg && cents > 0n ? "−" : ""}$${show(cents, 2)}`;
}

/** Positive, negative or neither (for the colour of a change). */
export function signOf(text: string | null): 1 | -1 | 0 {
  const d = text === null ? null : parseDec(text);
  if (!d || d.digits === 0n) return 0;
  return d.neg ? -1 : 1;
}

/** A change in percent, as `pct`: +3.6%, −0.6%, 0.0%. */
export function pctText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  const s = signOf(text);
  return `${s > 0 ? "+" : s < 0 ? "−" : ""}${show(toPlaces(d, 1), 1, false)}%`;
}

/** A percentage with `places` decimals: "0.42" → "0.42%". */
export function percentText(text: string | null, places = 2): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  return `${d.neg && d.digits > 0n ? "−" : ""}${show(toPlaces(d, places), places, false)}%`;
}

/** A fraction as a percentage: "0.004" → "0.40%". */
export function fractionText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  // ×100 is moving the point two places: exact.
  return percentText(`${d.neg ? "-" : ""}${show(d.digits * 100n, d.scale, false)}`);
}

/** A price impact in percent as the depth line words it: <0.01%, 0.42%, 3.1%. */
export function impactText(text: string | null): string {
  const d = text === null ? null : parseDec(text);
  if (!d) return DASH;
  if (!atLeast(d, 1n, 2)) return "<0.01%";
  return percentText(text, atLeast(d, 1n, 0) ? 1 : 2);
}

/** Exact order of two decimal strings (null last), for sorting. */
export function compareDec(a: string | null, b: string | null): number {
  const x = a === null ? null : parseDec(a);
  const y = b === null ? null : parseDec(b);
  if (!x || !y) return x ? -1 : y ? 1 : 0;
  const scale = Math.max(x.scale, y.scale);
  const vx = (x.neg ? -1n : 1n) * x.digits * TEN(scale - x.scale);
  const vy = (y.neg ? -1n : 1n) * y.digits * TEN(scale - y.scale);
  return vx < vy ? -1 : vx > vy ? 1 : 0;
}

/** A plain decimal for an input or a call: "0.006001", commas dropped. */
export function plainText(text: string): string {
  return text.replace(/,/g, "").trim();
}
