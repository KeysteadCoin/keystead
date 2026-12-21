// Liquidity pools (wallet-prototype.dc.html, Pools): what the user has in
// pools, every pool's depth and fees, how adding works (pool, amount,
// review), how the pools work, and the proof of reserves.
//
// A preview until the Keystead market and its pools exist. Picking a pool,
// an amount and a commitment can be tried on sample figures; the last step
// cannot add anything, and nothing can be withdrawn or checked yet.
import { useState } from "react";
import type { Figures } from "../../api";
import { formatAmount } from "../../components";
import { useMessages } from "../../i18n";
import { figuresHint, PreviewNote, SoonButton, SoonTitle, Stat, usd } from "./common";
import { SAMPLE_POOLS, type Pool, type PoolsData } from "./Pools.data";
import { fmtAmount, money } from "./Trade.data";
import "./pools.css";

const name = (p: Pool) => `${p.base} / ${p.quote}`;

/** The LP fund's KSTD on chain, from the overview (the one real figure here). */
export type LpFund = { total: string | null; figures: Figures };

export function Pools({
  data = SAMPLE_POOLS,
  lpFund,
}: {
  advanced?: boolean;
  go?: (to: string) => void;
  data?: PoolsData;
  lpFund?: LpFund;
}) {
  const m = useMessages();
  const t = m.soon.pools;
  const WHY = t.why;
  const [all, setAll] = useState(false);
  /** The add-to-a-pool steps: 0 closed, then 1 pool, 2 amount, 3 review. */
  const [step, setStep] = useState(0);
  const [pool, setPool] = useState(0);
  const [sideIdx, setSideIdx] = useState<0 | 1>(0);
  const [amount, setAmount] = useState("");
  const [tier, setTier] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const sorted = data.pools.map((_, i) => i).sort((a, b) => data.pools[b].depthUsd - data.pools[a].depthUsd);
  const shown = all ? sorted : sorted.slice(0, 8);
  const myValue = data.positions.reduce((t, p) => t + p.valueUsd, 0);
  const myFees = data.positions.reduce((t, p) => t + p.feesUsd, 0);
  const tvl = data.pools.reduce((t, p) => t + p.depthUsd, 0);

  const start = (i: number) => {
    setPool(i);
    setSideIdx(0);
    setAmount("");
    setTier(0);
    setError(null);
    setStep(1);
  };

  const dp = data.pools[pool];
  const coin = sideIdx === 0 ? dp.base : dp.quote;
  const other = sideIdx === 0 ? dp.quote : dp.base;
  const info = (c: string) => data.coins.find((x) => x.coin === c);
  const n = Number(amount.replace(/,/g, "")) || 0;
  const valueUsd = n * (info(coin)?.usd ?? 0);
  const impact = Math.min(0.2, valueUsd / 2 / (dp.depthUsd / 2));
  const have = info(coin)?.balance ?? 0;

  function next() {
    if (step === 2) {
      if (!n) return setError(t.enterAmount);
      if (n > have) return setError(t.onlyHave(fmtAmount(have), coin));
    }
    setError(null);
    setStep(step + 1);
  }

  return (
    <section className="soon-page pools-page" aria-label={t.title}>
      <SoonTitle title={t.title} sub={t.sub} />
      <PreviewNote>{t.previewNote}</PreviewNote>
      <div className="stat-grid">
        <Stat label={t.yourPoolsWorth} value={usd(myValue)} />
        <Stat label={t.feesEarnedTotal} value={`+${usd(myFees)}`} tone="pos" />
        <Stat label={t.allPoolsCombined} value={money(tvl)} hint={t.acrossPools(data.pools.length)} />
        <Stat
          label={t.lpFund}
          value={lpFund?.total ? `${formatAmount(lpFund.total, "short")} KSTD` : "—"}
          hint={figuresHint(lpFund?.figures ?? "unavailable")}
        />
      </div>

      <div className="pools-split">
        <div className="pools-main">
          <div className="soon-card">
            <div className="pools-head">
              <h2>{t.yourPositions}</h2>
              <button type="button" className="primary" onClick={() => start(sorted[0])}>
                {t.addToAPoolButton}
              </button>
            </div>
            {data.positions.length === 0 && <p className="soon-fine">{t.noPositions}</p>}
            {data.positions.map((p) => {
              const tierRow = data.tiers.find((x) => x.days === p.tierDays);
              const net = p.valueUsd + p.feesUsd - p.heldUsd;
              return (
                <div key={p.pool} className="position">
                  <div className="position-head">
                    <h3>{p.pool}</h3>
                    <span className={p.state === "earning" ? "stat-pos" : "position-wait"}>
                      {p.state === "earning" ? t.stateEarning : p.state === "warming-up" ? t.stateWarmingUp : t.stateWithdrawing}
                    </span>
                  </div>
                  <dl className="position-figures">
                    <div>
                      <dt>{t.worthNow}</dt>
                      <dd>{usd(p.valueUsd)}</dd>
                    </div>
                    <div>
                      <dt>{t.ifHeld}</dt>
                      <dd>{usd(p.heldUsd)}</dd>
                    </div>
                    <div>
                      <dt>{t.feesEarned}</dt>
                      <dd className="stat-pos">+{usd(p.feesUsd)}</dd>
                    </div>
                    <div>
                      <dt>{t.commitment}</dt>
                      <dd>
                        {p.tierDays && tierRow
                          ? `${tierRow.label} · ${tierRow.share.replace(" share", "")}${p.daysLeft ? ` · ${t.daysLeft(p.daysLeft)}` : ""}`
                          : t.none}
                      </dd>
                    </div>
                  </dl>
                  <p className="position-net">
                    {p.state === "warming-up"
                      ? t.warmingUpNote
                      : t.netResult(`${net >= 0 ? "+" : "−"}${usd(Math.abs(net))}`)}
                  </p>
                  <div className="position-actions">
                    <SoonButton why={WHY}>{t.withdraw}</SoonButton>
                    {p.tierDays > 0 && p.daysLeft > 0 && (
                      <span className="soon-fine">{t.leavingEarly}</span>
                    )}
                  </div>
                </div>
              );
            })}
          </div>

          <div className="soon-card">
            <div className="pools-head">
              <h2>{t.allPools}</h2>
              <span className="soon-fine">{t.pastResults}</span>
            </div>
            <div className="soon-table pools-table" role="table" aria-label={t.allPools}>
              <div className="soon-table-head" role="row">
                <span role="columnheader">{t.colPool}</span>
                <span role="columnheader">{t.colDepth}</span>
                <span role="columnheader">{t.colVolume}</span>
                <span role="columnheader">{t.colFees}</span>
                <span role="columnheader">
                  <span className="sr-only">{t.add}</span>
                </span>
              </div>
              {shown.map((i) => {
                const p = data.pools[i];
                return (
                  <div key={name(p)} className="soon-table-row" role="row">
                    <span role="cell">
                      <strong>{name(p)}</strong>
                    </span>
                    <span role="cell">{money(p.depthUsd)}</span>
                    <span role="cell">{money(p.volume24hUsd)}</span>
                    <span role="cell" className="stat-pos">
                      {money(p.fees7dUsd)}
                    </span>
                    <span role="cell">
                      <button type="button" className="small" aria-label={t.addTo(name(p))} onClick={() => start(i)}>
                        {t.add}
                      </button>
                    </span>
                  </div>
                );
              })}
            </div>
            <button type="button" className="pools-toggle" onClick={() => setAll(!all)}>
              {all ? t.showTop8 : t.showAll(data.pools.length)}
            </button>
          </div>
        </div>

        <div className="pools-side">
          {step > 0 && (
            <div className="soon-card deposit" role="group" aria-label={t.addToAPool}>
              <ol className="deposit-steps">
                {[t.stepPool, t.stepAmount, t.stepReview].map((l, i) => (
                  <li
                    key={i}
                    className={i + 1 === step ? "step-now" : i + 1 < step ? "step-done" : undefined}
                    aria-current={i + 1 === step ? "step" : undefined}
                  >
                    {i + 1} {l}
                  </li>
                ))}
              </ol>
              {step === 1 && (
                <>
                  <h2>{t.whichPool}</h2>
                  <div className="choice-grid" role="group" aria-label={t.colPool}>
                    {sorted
                      .slice(0, 10)
                      .concat(sorted.indexOf(pool) >= 10 ? [pool] : [])
                      .map((i) => (
                        <button
                          key={i}
                          type="button"
                          className="choice"
                          aria-pressed={i === pool}
                          onClick={() => {
                            setPool(i);
                            setSideIdx(0);
                          }}
                        >
                          {name(data.pools[i])}
                        </button>
                      ))}
                  </div>
                  <p className="deposit-q">{t.whichCoin}</p>
                  <div className="choice-grid choice-2" role="group" aria-label={t.coinToAdd}>
                    {([0, 1] as const).map((k) => {
                      const c = k === 0 ? dp.base : dp.quote;
                      return (
                        <button key={k} type="button" className="choice" aria-pressed={k === sideIdx} onClick={() => setSideIdx(k)}>
                          <span className="choice-main">{c}</span>
                          <span className="choice-sub">{t.youHave(fmtAmount(info(c)?.balance ?? 0), c)}</span>
                        </button>
                      );
                    })}
                  </div>
                  <p className="soon-fine">{t.swapHalf(other)}</p>
                </>
              )}
              {step === 2 && (
                <>
                  <h2>{t.howMuch}</h2>
                  <label className="field">
                    <span className="field-label">{t.amountOf(coin)}</span>
                    <input inputMode="decimal" placeholder="0.00" value={amount} onChange={(e) => setAmount(e.target.value)} />
                  </label>
                  <p className="soon-fine">{t.youHaveAbout(fmtAmount(have), coin, usd(valueUsd))}</p>
                  <p className="deposit-q">{t.commitPrompt}</p>
                  <div className="choice-grid choice-2" role="group" aria-label={t.commitment}>
                    {data.tiers.map((x, k) => (
                      <button key={x.days} type="button" className="choice" aria-pressed={k === tier} onClick={() => setTier(k)}>
                        <span className="choice-main">{x.label}</span>
                        <span className="choice-sub">{x.share}</span>
                      </button>
                    ))}
                  </div>
                  <p className="soon-fine">{t.leaveEarly}</p>
                </>
              )}
              {step === 3 && (
                <>
                  <h2>{t.stepReview}</h2>
                  <dl className="deposit-review">
                    <div>
                      <dt>{t.colPool}</dt>
                      <dd>{name(dp)}</dd>
                    </div>
                    <div>
                      <dt>{t.youAdd}</dt>
                      <dd>
                        {fmtAmount(n)} {coin}
                      </dd>
                    </div>
                    <div>
                      <dt>{t.value}</dt>
                      <dd>{usd(valueUsd)}</dd>
                    </div>
                    <div>
                      <dt>{t.halfSwappedTo}</dt>
                      <dd>{t.priceImpact(other, (impact * 100).toFixed(2))}</dd>
                    </div>
                    <div>
                      <dt>{t.commitment}</dt>
                      <dd>
                        {data.tiers[tier].days
                          ? `${data.tiers[tier].label} (${data.tiers[tier].share})`
                          : t.noneOneShare}
                      </dd>
                    </div>
                    <div>
                      <dt>{t.startsEarning}</dt>
                      <dd>{t.after24h}</dd>
                    </div>
                    <div>
                      <dt>{t.withdrawals}</dt>
                      <dd>{t.anyTime}</dd>
                    </div>
                  </dl>
                  <p className="pools-warn">{t.ilWarning(dp.base, dp.quote)}</p>
                </>
              )}
              {error && (
                <p className="note note-error" role="alert">
                  {error}
                </p>
              )}
              <div className="deposit-nav">
                <button type="button" onClick={() => (step <= 1 ? setStep(0) : setStep(step - 1))}>
                  {step <= 1 ? t.cancel : m.common.back}
                </button>
                {step < 3 ? (
                  <button type="button" className="primary" onClick={next}>
                    {t.next}
                  </button>
                ) : (
                  <SoonButton primary why={WHY}>
                    {t.addToPool}
                  </SoonButton>
                )}
              </div>
            </div>
          )}

          <div className="soon-card pools-info">
            <h2>{t.howTitle}</h2>
            <p>{t.howFees}</p>
            <p>{t.howCommit}</p>
            <p>{t.howWarmUp}</p>
          </div>

          <div className="soon-card pools-info">
            <h2>{t.proofTitle}</h2>
            <p>{t.proofText}</p>
            <dl className="proof">
              <div>
                <dt>{t.lastProof}</dt>
                <dd>{t.lastProofValue(data.proof.block.toLocaleString("en-US"), data.proof.when)}</dd>
              </div>
              <div>
                <dt>{t.reservesVsOwed}</dt>
                <dd className={data.proof.coveragePct >= 100 ? "stat-pos" : "stat-neg"}>
                  <strong>{t.covered(data.proof.coveragePct.toFixed(1))}</strong>
                </dd>
              </div>
              <div>
                <dt>{t.yourBalance}</dt>
                <dd>
                  <strong>
                    {data.proof.mine === "not-checked"
                      ? t.notCheckedYet
                      : data.proof.mine === "included"
                        ? t.included
                        : t.notInProof}
                  </strong>
                </dd>
              </div>
            </dl>
            <SoonButton wide why={WHY}>
              {t.verify}
            </SoonButton>
          </div>
        </div>
      </div>
    </section>
  );
}
