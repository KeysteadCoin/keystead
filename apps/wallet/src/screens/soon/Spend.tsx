// Spend (wallet-prototype.dc.html, Spend; WIRING.md, Spend): gift
// cards for everyday stores, paid straight from the wallet to a partner
// provider. Three steps: pick a store, choose an amount and coin, confirm.
// Picking works on the preview; buying is disabled until a provider is
// chosen and the market is open.
import { useState } from "react";
import { useMessages } from "../../i18n";
import { PreviewNote, SoonButton, SoonTitle } from "./common";
import { SAMPLE_SPEND, quote, type SpendData } from "./Spend.data";
import "./spend.css";

export function Spend({
  data = SAMPLE_SPEND,
}: {
  advanced?: boolean;
  go?: (to: string) => void;
  data?: SpendData;
}) {
  const m = useMessages();
  const t = m.soon.spend;
  const [store, setStore] = useState<string | null>(null);
  const [amount, setAmount] = useState(data.amounts[1] ?? data.amounts[0]);
  const [ticker, setTicker] = useState(data.coins[0].ticker);
  const picked = data.stores.find((s) => s.id === store) ?? null;
  const coin = data.coins.find((c) => c.ticker === ticker) ?? data.coins[0];
  const pay = quote(data, amount, coin);

  return (
    <section className="soon-page spend" aria-label={t.title}>
      <SoonTitle title={t.title} />
      <p className="spend-intro">{t.intro}</p>
      <PreviewNote>{t.previewNote}</PreviewNote>

      {!picked ? (
        <>
          <p className="spend-step">{t.stepStore}</p>
          <div className="spend-stores" role="group" aria-label={t.stores}>
            {data.stores.map((s) => (
              <button key={s.id} type="button" className="spend-store" onClick={() => setStore(s.id)}>
                <span className="spend-initial" aria-hidden="true">
                  {s.name[0]}
                </span>
                <span>
                  <span className="spend-store-name">{s.name}</span>
                  <span className="spend-store-kind">{s.kind}</span>
                </span>
              </button>
            ))}
          </div>
        </>
      ) : (
        <div className="soon-card spend-order">
          <div className="spend-order-head">
            <h2>{t.giftCard(picked.name)}</h2>
            <button type="button" onClick={() => setStore(null)}>
              {t.changeStore}
            </button>
          </div>
          <p className="spend-step">{t.stepAmount}</p>
          <div className="spend-choices" role="group" aria-label={t.cardValue}>
            {data.amounts.map((a) => (
              <button
                key={a}
                type="button"
                className="spend-choice"
                aria-pressed={a === amount}
                onClick={() => setAmount(a)}
              >
                ${a}
              </button>
            ))}
          </div>
          <p className="spend-step">{t.payWith}</p>
          <div className="spend-choices" role="group" aria-label={t.payWith}>
            {data.coins.map((c) => (
              <button
                key={c.ticker}
                type="button"
                className="spend-choice"
                aria-pressed={c.ticker === ticker}
                onClick={() => setTicker(c.ticker)}
              >
                {c.ticker}
              </button>
            ))}
          </div>
          <div className="spend-total">
            <div className="spend-total-row">
              <span>{t.youPay}</span>
              <span className="mono spend-total-amount">
                {pay.toLocaleString("en-US", {
                  minimumFractionDigits: Math.min(coin.decimals, 2),
                  maximumFractionDigits: coin.decimals,
                })}{" "}
                {coin.ticker}
              </span>
            </div>
            <p className="spend-total-note">
              {coin.direct
                ? t.paidDirect
                : t.paidSwapped((data.swapFee * 100).toFixed(2))}
            </p>
          </div>
          <SoonButton primary wide why={t.buyWhy}>
            {t.buy(amount, picked.name)}
          </SoonButton>
        </div>
      )}

      <p className="soon-fine">{t.fine((data.swapFee * 100).toFixed(2))}</p>
    </section>
  );
}
