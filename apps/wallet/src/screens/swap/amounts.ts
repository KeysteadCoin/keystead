// Amount text for the Post-an-offer form, in integers only (no floating
// point for money): KSTD, BTC and LTC all have 8 decimal places.

const DECIMALS = 8;
const SCALE = 10n ** BigInt(DECIMALS);

/** "0.00214" → 214000n base units; null for anything that isn't a plain
 * decimal number above zero with at most 8 decimal places. */
export function parseUnits(text: string): bigint | null {
  const t = text.trim();
  const m = /^(\d+)(?:\.(\d*))?$/.exec(t) ?? /^\.(\d+)$/.exec(t);
  if (!m) return null;
  const [whole, frac] = m.length === 3 ? [m[1], m[2] ?? ""] : ["0", m[1]];
  if (frac.length > DECIMALS) return null;
  const units = BigInt(whole) * SCALE + BigInt((frac + "0".repeat(DECIMALS)).slice(0, DECIMALS) || "0");
  return units > 0n ? units : null;
}

/** Base units as text with all 8 places: 2140n → "0.00002140". */
export function unitsText(units: bigint): string {
  const whole = units / SCALE;
  const frac = (units % SCALE).toString().padStart(DECIMALS, "0");
  return `${whole}.${frac}`;
}

/** "1 KSTD = 0.00002140 BTC", worked out as Rust's offers.rs rate_text
 * does (rounded down), or null until both amounts are valid. */
export function rateText(kstd: string, coinAmount: string, coin: string): string | null {
  const k = parseUnits(kstd);
  const c = parseUnits(coinAmount);
  if (k === null || c === null) return null;
  return `1 KSTD = ${unitsText((c * SCALE) / k)} ${coin}`;
}
