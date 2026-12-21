// Predict's sample data (wallet-prototype.dc.html, Predict;
// PREDICTION_MARKETS.md). Every question is answered by Keystead's own
// chain data: no oracle, no outside events. The types are the wiring
// contract (WIRING.md, Predict).

export type PredictQuestion = {
  id: string;
  /** Which template family: "Staking", "Mining", "Network growth", "Milestones". */
  kind: string;
  question: string;
  /** Pool ratios, not odds anyone sets: YES pool / total, in percent. */
  yesPct: number;
};

export type PredictData = {
  questions: PredictQuestion[];
  /** Share of winnings to the dev fund and liquidity pool (0.01 = 1%). */
  fee: number;
};

export const SAMPLE_PREDICT: PredictData = {
  questions: [
    { id: "stake-40", kind: "Staking", question: "Will 40% of all KSTD be staked by block 300,000?", yesPct: 62 },
    { id: "randomx-week", kind: "Mining", question: "Will RandomX mine the most blocks next week?", yesPct: 47 },
    { id: "helpers-100", kind: "Network growth", question: "Will there be 100 helper nodes by the end of the month?", yesPct: 71 },
    { id: "halving-2031", kind: "Milestones", question: "Will the first halving happen before January 2031?", yesPct: 55 },
  ],
  fee: 0.01,
};
