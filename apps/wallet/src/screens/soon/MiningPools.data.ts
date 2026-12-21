// Mining pools for Mine's "Join a pool" (wallet-prototype.dc.html, Mine).
// On test networks the list is real (`api.miningPools()`: the official pool
// from its own stats). Mainnet lists none until pool mining opens there:
// no sample pools, so no invented figure can reach it.

/** One mining pool as the wallet will list it (the wiring contract). */
export type MiningPool = {
  id: string;
  name: string;
  /** One line: who runs it and how it pays (PPLNS, PPS, P2Pool). */
  note: string;
  /** Pool power per lane, as the backend formats it ("411 kH/s"). */
  cpuRate: string;
  gpuRate: string;
  /** Fee taken from the pool's rewards, in basis points (100 = 1%);
   * null where the pool didn't say (shown as "–"). */
  feeBp: number | null;
  /** Share of the network's recent blocks found by the pool, basis points. */
  shareBp: number | null;
  miners: number | null;
  /** Smallest payout, as shown ("1 KSTD", "Paid in blocks"). */
  minPayout: string;
  /** The official Keystead pool (its 1% goes to the dev fund and LP). */
  official: boolean;
  /** Where the built-in miner connects, per lane (Advanced shows and edits
   * these). The processor mines RandomX, the graphics card KawPow. */
  cpuUrl: string;
  gpuUrl: string;
  /** The pool's lanes for mining machines (ASICs), if it has any. */
  asic: AsicLane[];
};

/** A pool lane for SHA-256 or Scrypt mining machines (pool_mining.rs). */
export type AsicLane = {
  algo: "sha256d" | "scrypt" | string;
  /** "stratum+tcp://host:port", or "stratum+ssl://host:port" for the official pool (ADR 0118). */
  url: string;
  /** The lane's pool power, formatted, or "–". */
  rate: string;
  /** In the lane's own units, formatted ("65,536"). */
  startDifficulty: string;
  minDifficulty: string;
  /** The real parent chain the lane also mines ("BTC", "LTC"), or null. */
  parent: string | null;
};


/** A pool finding this much of the network's blocks gets the
 * decentralization nudge (prototype: "This pool finds a large share"). */
export const LARGE_POOL_BP = 3000;
