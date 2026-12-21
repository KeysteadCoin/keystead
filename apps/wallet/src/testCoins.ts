// Test coins have no value (owner, 2026-12-20): from 1.0.0 one app runs
// mainnet and the test networks, so no dollar figure may appear beside a
// test network's coins, wherever amounts are shown. The Rust side already
// sends no price there (price::shown_price); this also covers prices the
// interface knows itself (USDC's $1.00). Set from the app's status before
// any coin's screen is shown; until then no dollars are shown either.

let network: string | null = null;

/** Called with the app's status network ("mainnet", "testnet", "regtest"). */
export function setShownNetwork(name: string | null): void {
  network = name;
}

/** Whether amounts may carry a dollar value: on mainnet only. */
export function dollarsShown(): boolean {
  return network === "mainnet";
}

/** On a test network (known to be one, not merely not yet known). */
export function onTestNetwork(): boolean {
  return network !== null && network !== "mainnet";
}
