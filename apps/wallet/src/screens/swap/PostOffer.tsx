// Post an offer (selfcustody-swap-offers-mock.html, the form): sell or buy
// KSTD for BTC or LTC (never XMR: Monero has no hash locks), both amounts
// (which set the rate), and how long it stays up (1 to 168 hours). Posting
// pays the posting fee in force (SwapBoardView.fee) to the dev fund after
// Rust's native approval, and locks nothing. Rust checks everything again
// and its errors are shown as they come.
import { useId, useState, type FormEvent } from "react";
import { api, errorText, type MyOffer, type SwapBoardView } from "../../api";
import { useMessages } from "../../i18n";
import { Chips } from "../soon/common";
import { parseUnits, rateText } from "./amounts";
import { BoardNotes } from "./SwapBoard";

type Side = "sell" | "buy";
type Coin = "BTC" | "LTC";

type Preset = "24" | "72" | "168";

export function PostOffer({ board, error: boardError, onBack, onPosted }: {
  board: SwapBoardView | undefined;
  error: string | null;
  onBack: () => void;
  onPosted: (mine: MyOffer) => void;
}) {
  const t = useMessages().soon.selfSwap;
  const id = useId();
  const [side, setSide] = useState<Side>("sell");
  const [coin, setCoin] = useState<Coin>("BTC");
  const [kstd, setKstd] = useState("");
  const [other, setOther] = useState("");
  const [hours, setHours] = useState("24");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const rate = rateText(kstd, other, coin);
  const fee = board?.fee;
  const blocked = !board || !board.available;

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    if (parseUnits(kstd) === null || parseUnits(other) === null) {
      setError(t.needAmounts);
      return;
    }
    const h = Number(hours);
    if (!/^\d+$/.test(hours.trim()) || h < 1 || h > 168) {
      setError(t.hoursRange);
      return;
    }
    setBusy(true);
    try {
      const mine = await api.postSwapOffer({
        sell_kstd: side === "sell",
        coin: coin === "BTC" ? "btc" : "ltc",
        kstd_amount: kstd.trim(),
        coin_amount: other.trim(),
        hours: h,
      });
      onPosted(mine);
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  };

  const kstdField = (
    <AmountField id={`${id}-kstd`} label={side === "sell" ? t.give : t.want} unit="KSTD" value={kstd} onChange={setKstd} />
  );
  const coinField = (
    <AmountField id={`${id}-coin`} label={side === "sell" ? t.want : t.give} unit={coin} value={other} onChange={setOther} />
  );

  return (
    <div className="sx-page">
      <div className="sx-top">
        <button type="button" onClick={onBack} disabled={busy}>
          {t.back}
        </button>
      </div>
      <form className="sx-card sx-form" onSubmit={submit} noValidate>
        <h2 className="sx-title">{t.postOffer}</h2>
        <p className="muted">{t.postSub}</p>
        <BoardNotes board={board} error={boardError} />
        <div className="sx-field">
          <span className="field-label">{t.side}</span>
          <Chips
            label={t.side}
            options={[
              ["sell", t.sellKstd],
              ["buy", t.buyKstd],
            ]}
            value={side}
            onChange={setSide}
          />
        </div>
        <div className="sx-field">
          <span className="field-label">{t.coin}</span>
          <Chips label={t.coin} options={["BTC", "LTC"]} value={coin} onChange={setCoin} />
        </div>
        <div className="sx-amounts">
          {side === "sell" ? (
            <>
              {kstdField}
              {coinField}
            </>
          ) : (
            <>
              {coinField}
              {kstdField}
            </>
          )}
        </div>
        {rate && (
          <p className="sx-rate" aria-live="polite">
            {t.rate(rate)}
          </p>
        )}
        <div className="sx-field">
          <span className="field-label">{t.howLong}</span>
          <Chips
            label={t.presets}
            options={[
              ["24", t.oneDay],
              ["72", t.threeDays],
              ["168", t.oneWeek],
            ]}
            value={hours.trim() as Preset}
            onChange={setHours}
          />
          <label className="sx-hours" htmlFor={`${id}-hours`}>
            <span className="muted">{t.hours}</span>
            <input
              id={`${id}-hours`}
              inputMode="numeric"
              value={hours}
              onChange={(e) => setHours(e.target.value)}
            />
          </label>
        </div>
        <p className="sx-fee">{fee ? t.fee(fee) : t.loading}</p>
        <p className="sx-protect">
          <span aria-hidden="true">{"\u{1F512}"} </span>
          {t.oneOffer}
        </p>
        {error && (
          <p className="note note-error" role="alert">
            {error}
          </p>
        )}
        <button type="submit" className="primary wide" disabled={busy || blocked || !fee}>
          {busy ? t.waitingApproval : fee ? t.submit(fee) : t.postOffer}
        </button>
      </form>
    </div>
  );
}

function AmountField({ id, label, unit, value, onChange }: {
  id: string;
  label: string;
  unit: string;
  value: string;
  onChange: (v: string) => void;
}) {
  const t = useMessages().soon.selfSwap;
  return (
    <div className="sx-amount">
      <label className="field-label" htmlFor={id}>
        {label} <span className="muted sx-inline">({t.amountOf(unit)})</span>
      </label>
      <div className="sx-amount-row">
        <input
          id={id}
          className="mono"
          inputMode="decimal"
          autoComplete="off"
          placeholder="0.00"
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
        <span className="sx-unit" aria-hidden="true">
          {unit}
        </span>
      </div>
    </div>
  );
}
