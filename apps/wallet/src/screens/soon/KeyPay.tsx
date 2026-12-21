// KeyPay (wallet-prototype.dc.html, KeyPay; the till follows
// keypay-pos-prototype.dc.html, trimmed for v1): a shop types an amount,
// the customer picks Bitcoin or Litecoin and scans a code for an address
// used for this sale only, and the till says Paid once the full amount is
// in a block. Every amount is added up and priced in Rust (keypay.rs);
// nothing here signs or sends.
import { useCallback, useEffect, useState } from "react";
import { api, errorText, type KeypaySale } from "../../api";
import { ErrorNote, QrCode } from "../../components";
import { fill, useMessages } from "../../i18n";
import { useOneAtATime } from "../../oneAtATime";
import { SoonTitle } from "./common";
import "./keypay.css";

type Coin = "BTC" | "LTC";

// Each part's title and line are in the catalog (soon.keypay.parts), by id.
const PARTS = ["charge", "getPaid", "yourKeys"] as const;

const KEYS = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "00", "0", "del"];

/** Typed cents as dollars ("475" → "4.75"): formatting only, no maths. */
function dollars(digits: string): string {
  const d = digits.padStart(3, "0");
  return `${d.slice(0, -2).replace(/^0+(?=\d)/, "")}.${d.slice(-2)}`;
}

function clock(secs: number): string {
  return `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, "0")}`;
}

export function KeyPay(_: { advanced?: boolean; go?: (to: string) => void }) {
  const m = useMessages();
  const t = m.soon.keypay;
  const [open, setOpen] = useState(false);
  if (!open) {
    return (
      <section className="soon-page keypay" aria-label={t.title}>
        <SoonTitle title={t.title} soon={false} />
        <div className="soon-card keypay-card">
          <h2>{t.heading}</h2>
          <p className="keypay-text">{t.intro}</p>
          <ul className="keypay-parts">
            {PARTS.map((id) => (
              <li key={id}>
                <p className="keypay-part-title">{t.parts[id].title}</p>
                <p className="keypay-part-text">{t.parts[id].text}</p>
              </li>
            ))}
          </ul>
          <div className="keypay-foot">
            <p className="soon-fine">{t.oneTill}</p>
            <button className="primary" onClick={() => setOpen(true)}>
              {t.openTill}
            </button>
          </div>
        </div>
      </section>
    );
  }
  return <Till onClose={() => setOpen(false)} />;
}

function Till({ onClose }: { onClose: () => void }) {
  const m = useMessages();
  const t = m.soon.keypay;
  const [typed, setTyped] = useState("");
  const [lines, setLines] = useState<string[]>([]);
  const [total, setTotal] = useState("0.00");
  const [paying, setPaying] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.keypayTotal(lines).then(
      (t) => {
        setTotal(t);
        setError(null);
      },
      (e) => setError(errorText(e)),
    );
  }, [lines]);

  function press(key: string) {
    if (key === "del") setTyped((t) => t.slice(0, -1));
    else if (key === "00") setTyped((t) => (t ? `${t}00` : t).slice(0, 8));
    else setTyped((t) => `${t}${key}`.replace(/^0+/, "").slice(0, 8));
  }

  function add() {
    if (!typed) return;
    setLines((l) => [...l, dollars(typed)]);
    setTyped("");
  }

  if (paying) {
    return (
      <Pay
        total={total}
        onDone={() => {
          setPaying(false);
          setLines([]);
        }}
        onBack={() => setPaying(false)}
      />
    );
  }
  return (
    <section className="keypay-till" aria-label={t.till}>
      <div className="till-bar">
        <span className="till-logo" aria-hidden="true">
          KP
        </span>
        <div className="till-name">
          <strong>{t.title}</strong>
          <span className="muted">{t.paymentsGoHere}</span>
        </div>
        <button onClick={onClose}>{t.closeTill}</button>
      </div>
      <div className="till-body">
        <div className="till-pad">
          <p className="till-amount">
            <span className="muted">{t.amount}</span>
            <strong aria-live="polite">${dollars(typed)}</strong>
          </p>
          <div className="till-keys">
            {KEYS.map((k) => (
              <button key={k} aria-label={k === "del" ? t.delete : k} onClick={() => press(k)}>
                {k === "del" ? "⌫" : k}
              </button>
            ))}
          </div>
          <button className="till-add" onClick={add} disabled={!typed}>
            {t.addToOrder(dollars(typed))}
          </button>
        </div>
        <div className="till-order" aria-labelledby="till-order">
          <div className="till-order-head">
            <h2 id="till-order">{t.order}</h2>
            {lines.length > 0 && (
              <button onClick={() => setLines([])}>
                {t.clear}
              </button>
            )}
          </div>
          {lines.length === 0 ? (
            <p className="muted till-empty">{t.emptyOrder}</p>
          ) : (
            <ul className="plain till-lines">
              {lines.map((line, i) => (
                <li key={`${i}-${line}`}>
                  <span>{t.amount}</span>
                  <strong>${line}</strong>
                  <button
                    aria-label={t.remove(line)}
                    onClick={() => setLines((l) => l.filter((_, j) => j !== i))}
                  >
                    −
                  </button>
                </li>
              ))}
            </ul>
          )}
          <p className="till-total">
            <span>{t.total}</span>
            <strong>${total}</strong>
          </p>
          <ErrorNote message={error} />
          <button
            className="primary till-charge"
            disabled={lines.length === 0 || error !== null}
            onClick={() => setPaying(true)}
          >
            {t.charge(total)}
          </button>
        </div>
      </div>
    </section>
  );
}

/** The customer's screen: pick a coin, scan, wait for the block. */
function Pay({ total, onDone, onBack }: { total: string; onDone: () => void; onBack: () => void }) {
  const m = useMessages();
  const t = m.soon.keypay;
  const [on, setOn] = useState<Record<Coin, boolean>>({ BTC: false, LTC: false });
  const [sale, setSale] = useState<KeypaySale | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.btcStatus().then((s) => setOn((o) => ({ ...o, BTC: s.running })), () => undefined);
    api.ltcStatus().then((s) => setOn((o) => ({ ...o, LTC: s.running })), () => undefined);
  }, []);

  /** Sales this visit replaced (another coin, a new price): a customer may
   * already have paid one, slow to its block, so each is still watched and
   * the till shows Paid for it rather than asking twice. */
  const [earlier, setEarlier] = useState<number[]>([]);
  const [stopped, setStopped] = useState(false);

  // One round of checks: resolves once every call of it is answered, so
  // the next waits for it (useOneAtATime).
  const watchRound = useCallback((): Promise<unknown> => {
    if (stopped || !sale || sale.state === "paid") return Promise.resolve();
    const fail = (e: unknown) => {
      setError(errorText(e));
      setStopped(true);
    };
    const calls: Promise<unknown>[] = [];
    if (sale.state !== "cancelled") calls.push(api.keypaySale(sale.id).then(setSale, fail));
    for (const id of earlier) {
      calls.push(
        api.keypaySale(id).then((s) => {
          if (s.state === "paid") setSale(s);
        }, () => undefined),
      );
    }
    return Promise.all(calls);
  }, [sale, earlier, stopped]);
  const watch = useOneAtATime(watchRound);
  useEffect(() => {
    const timer = setInterval(watch.poll, 3000);
    return () => clearInterval(timer);
  }, [watch]);

  /** Prices the sale in `coin`, cancelling the one it replaces. */
  async function charge(coin: Coin, previous: KeypaySale | null) {
    setBusy(true);
    setError(null);
    try {
      if (previous) {
        await api.keypayCancel(previous.id);
        setEarlier((ids) => [...ids, previous.id]);
      }
      setSale(await api.keypayCharge(total, coin));
      setStopped(false);
    } catch (e) {
      setSale(null);
      setError(errorText(e));
    }
    setBusy(false);
  }

  function pick(coin: Coin) {
    if (busy || sale?.coin === coin) return;
    void charge(coin, sale);
  }

  async function cancel() {
    if (sale && sale.state !== "paid") await api.keypayCancel(sale.id).catch(() => undefined);
    onBack();
  }

  function reprice() {
    if (sale && !busy) void charge(sale.coin, sale);
  }

  if (sale?.state === "paid") {
    return (
      <section className="keypay-till till-paid" aria-label={t.paid}>
        <span className="till-tick" aria-hidden="true">
          <svg width="52" height="52" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round">
            <path d="M5 12l5 5 9-10" />
          </svg>
        </span>
        <h1>{t.thankYou}</h1>
        <p className="till-paid-what">{t.paidIn(sale.usd, sale.coin_name)}</p>
        <p role="status">{sale.state_words}</p>
        <p className="muted">{sale.spend_words}</p>
        <p className="till-note">{t.receiptsLater}</p>
        <button className="primary till-charge" onClick={onDone}>
          {t.newSale}
        </button>
      </section>
    );
  }

  const coins: { id: string; name: string; why?: string }[] = [
    { id: "KSTD", name: "Keystead", why: t.coinOncePriced("Keystead") },
    { id: "BTC", name: "Bitcoin", why: on.BTC ? undefined : t.coinOff("Bitcoin") },
    { id: "LTC", name: "Litecoin", why: on.LTC ? undefined : t.coinOff("Litecoin") },
    { id: "SOL", name: "Solana", why: t.coinLater("Solana") },
  ];
  return (
    <section className="keypay-till till-pay" aria-label={t.customerPays}>
      <div className="till-due">
        <p>{t.amountDue}</p>
        <strong>${total}</strong>
        <button onClick={cancel}>{t.cancelSale}</button>
      </div>
      <div className="till-pay-body">
        <h2>{t.payWith}</h2>
        <div className="till-coins" role="group" aria-label={t.payWith}>
          {coins.map((c) => (
            <button
              key={c.id}
              aria-pressed={sale?.coin === c.id}
              disabled={c.why !== undefined || busy}
              onClick={() => pick(c.id as Coin)}
            >
              <span className={`coin-icon coin-${c.id.toLowerCase()}`} aria-hidden="true">
                {c.id}
              </span>
              {c.why ?? c.name}
            </button>
          ))}
        </div>
        <ErrorNote message={error} />
        {sale ? (
          <div className="till-scan">
            <QrCode modules={sale.qr} label={t.qrLabel(sale.coin_name)} />
            <div className="till-scan-text">
              <p className="muted">{t.scanAndSend(sale.coin_name)}</p>
              <p className="till-crypto">
                {sale.amount} {sale.coin}
              </p>
              <p className="muted">
                {sale.state === "waiting" && (
                  <>
                    {fill(t.priceHeld, { time: <strong>{clock(sale.hold_left)}</strong> })}{" "}
                  </>
                )}
                {t.rate(sale.coin, sale.price_usd)}
              </p>
              <p className={`till-status till-${sale.state}`} role="status">
                {sale.state_words}
              </p>
              {sale.state === "expired" && <button onClick={reprice}>{t.newPrice}</button>}
              <p className="till-note">{sale.coin === "BTC" ? t.newAddressBtc : t.newAddressLtc}</p>
            </div>
          </div>
        ) : (
          !error && <p className="muted">{t.customerPicks}</p>
        )}
      </div>
    </section>
  );
}
