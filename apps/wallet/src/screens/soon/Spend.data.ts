// Spend's sample data (wallet-prototype.dc.html, Spend). The types are the
// wiring contract: a gift-card provider's catalogue and quotes replace the
// samples (WIRING.md, Spend).

/** A store in the provider's catalogue. */
export type SpendStore = {
  id: string;
  name: string;
  /** What it sells, in a word or two: "Shopping", "Food delivery". */
  kind: string;
};

/** A coin the wallet can pay with, and whether the provider takes it as is
 * (otherwise it is swapped in the Keystead market first). */
export type SpendCoin = {
  ticker: "KSTD" | "BTC" | "LTC" | "DOGE" | "USDC";
  /** Sample dollar price of one coin. */
  usd: number;
  /** Decimals shown in the quote. */
  decimals: number;
  direct: boolean;
};

export type SpendData = {
  stores: SpendStore[];
  /** Card values offered, in dollars. */
  amounts: number[];
  coins: SpendCoin[];
  /** The market's swap fee for coins the provider doesn't take (0.004 = 0.40%). */
  swapFee: number;
};

export const SAMPLE_SPEND: SpendData = {
  stores: [
    { id: "amazon", name: "Amazon", kind: "Shopping" },
    { id: "walmart", name: "Walmart", kind: "Shopping" },
    { id: "target", name: "Target", kind: "Shopping" },
    { id: "home-depot", name: "Home Depot", kind: "Home and tools" },
    { id: "uber-eats", name: "Uber Eats", kind: "Food delivery" },
    { id: "doordash", name: "DoorDash", kind: "Food delivery" },
    { id: "starbucks", name: "Starbucks", kind: "Coffee" },
    { id: "steam", name: "Steam", kind: "Games" },
  ],
  amounts: [25, 50, 100, 200],
  coins: [
    { ticker: "KSTD", usd: 0.12, decimals: 2, direct: false },
    { ticker: "BTC", usd: 63317, decimals: 6, direct: true },
    { ticker: "LTC", usd: 68, decimals: 4, direct: true },
    { ticker: "DOGE", usd: 0.11, decimals: 2, direct: true },
    { ticker: "USDC", usd: 1, decimals: 2, direct: true },
  ],
  swapFee: 0.004,
};

/** What a card of `amount` dollars costs in `coin`, swap fee included when
 * the provider doesn't take the coin directly. Sample arithmetic only: real
 * quotes come from the provider and the market, computed in Rust. */
export function quote(data: SpendData, amount: number, coin: SpendCoin): number {
  return coin.direct ? amount / coin.usd : (amount * (1 + data.swapFee)) / coin.usd;
}
