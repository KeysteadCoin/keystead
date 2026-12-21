// Taxes and reports' sample data (wallet-prototype.dc.html, Taxes and
// reports). The types are the wiring contract: the figures are computed in
// Rust from this wallet's own history (WIRING.md, Reports).

/** One year's totals, valued in dollars at the time each thing happened. */
export type TaxYear = {
  year: number;
  miningIncome: number;
  stakingIncome: number;
  poolFees: number;
  /** Swaps and filled orders. */
  trades: number;
  /** Realised gain (positive) or loss (negative) from trades closed. */
  gains: number;
  networkFees: number;
};

export type ReportsData = {
  /** Years offered, newest first; one without totals had no activity. */
  years: number[];
  totals: TaxYear[];
};

export const SAMPLE_REPORTS: ReportsData = {
  years: [2026, 2025],
  totals: [
    {
      year: 2026,
      miningIncome: 412.3,
      stakingIncome: 268.9,
      poolFees: 31.4,
      trades: 14,
      gains: 86.2,
      networkFees: 3.4,
    },
  ],
};
