// What another coin's payment (BTC, LTC, SOL) did to this wallet, shared by
// Home's Activity and each coin's own history. btc_history's `sent` is
// everything the wallet put in (BDK's sent_and_received), change included,
// so `sent` alone overstates a payment by its change. SOL's figures are the
// address's own balance change, so the same rule holds.

/** A decimal amount ("0.0015") as base units, for display arithmetic only. */
function units(text: string, decimals: number): bigint {
  const m = new RegExp(`^(\\d+)(?:\\.(\\d{1,${decimals}}))?$`).exec(text.trim());
  if (!m) return 0n;
  return BigInt(m[1]) * 10n ** BigInt(decimals) + BigInt((m[2] ?? "").padEnd(decimals, "0"));
}

/** Base units as a decimal string with trailing zeros trimmed. */
function fromUnits(amount: bigint, decimals: number): string {
  const scale = 10n ** BigInt(decimals);
  const whole = amount / scale;
  const frac = (amount % scale).toString().padStart(decimals, "0").replace(/0+$/, "");
  return `${whole}${frac ? `.${frac}` : ""}`;
}

/** Received less sent, so change coming back never counts (and an outgoing
 * figure includes its fee). Bitcoin and Litecoin have 8 decimals, SOL 9. */
export function coinNet(
  item: { sent: string; received: string },
  decimals = 8,
): { out: boolean; amount: string } {
  const net = units(item.received, decimals) - units(item.sent, decimals);
  const out = net < 0n;
  return { out, amount: fromUnits(out ? -net : net, decimals) };
}
