// SOL (ADR 0091; phase 8 S2, S3): the balance as independent servers agree
// on it, receiving, and sending under the dollar limit. Every check and the
// signature are in Rust; this page only shows them.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type BtcScheduledItem,
  type ReceiveInfo,
  type SolHistory,
  type SolSendPreview,
  type SolStatus,
} from "../api";
import { coinNet } from "../coinNet";
import { ErrorNote, Field, formatAmount, QrCode, shorten } from "../components";
import { fill, useMessages } from "../i18n";
import { btcDollars } from "./Bitcoin";
import { dollarsShown } from "../testCoins";
import { useOneAtATime } from "../oneAtATime";

/** A SOL amount with its dollar value beside it. */
function SolMoney({
  sol,
  status,
  size = "normal",
  short = false,
}: {
  sol: string;
  status: SolStatus;
  size?: "normal" | "large";
  /** Home's coin list: two decimals, the exact amount as the tooltip. */
  short?: boolean;
}) {
  const m = useMessages();
  const price = status.price_usd;
  return (
    <span className={`money money-${size}`}>
      <span className="money-kstd" title={short ? `${formatAmount(sol)} SOL` : undefined}>
        {formatAmount(sol, short ? "short" : "exact")} SOL
      </span>
      <span className="money-fiat">
        {/* SOL has 9 decimals; the dollar value reads the first 8, plenty for cents. */}
        {btcDollars(sol, price)}
        {price !== null && !status.price_fresh ? m.coins.shared.priceOutOfDate : ""}
      </span>
    </span>
  );
}

function syncClass(status: SolStatus): string {
  return status.sync === "ok" ? "muted" : status.sync === "starting" ? "note" : "note note-warn";
}

/** Home's line for SOL, while it is on. */
export function SolanaLine({ status, onOpen }: { status: SolStatus; onOpen: () => void }) {
  const m = useMessages();
  // One row of Home's "Your coins" list; the whole row opens the coin.
  return (
    <section className="coin-line" aria-labelledby="sol-line">
      <button type="button" className="coin-row coin-open" aria-label={m.coins.shared.open("Solana")} onClick={onOpen}>
        <span className="coin-name">
          <span className="coin-icon coin-sol" aria-hidden="true">
            SOL
          </span>
          <span className="coin-label">
            <strong id="sol-line">Solana</strong>
            <span className="muted">SOL</span>
          </span>
        </span>
        {status.running && status.sync !== "starting" && status.sync !== "problem" ? (
          <span className="coin-amount">
            <SolMoney sol={status.spendable} status={status} short />
            {status.not_spendable_yet !== "0" && (
              <span className="muted">{m.coins.sol.keptForRent(status.not_spendable_yet)}</span>
            )}
          </span>
        ) : (
          <span className="coin-amount muted">{status.sync_words}</span>
        )}
      </button>
    </section>
  );
}

/** Send and receive's Receive tab with SOL chosen. */
export function SolanaReceive() {
  const m = useMessages();
  const t = m.coins.shared;
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    api.solReceive().then(setInfo, (e) => setError(errorText(e)));
  }, []);

  async function copy() {
    if (!info) return;
    try {
      await navigator.clipboard.writeText(info.address);
      setCopied(true);
    } catch {
      setError(t.copyFailed);
    }
  }

  return (
    <section className="card narrow">
      <h2>{t.receive("SOL")}</h2>
      <p>{t.giveAddress("SOL")}</p>
      <p className="muted">{m.coins.sol.receiveNote}</p>
      <ErrorNote message={error} />
      {info && (
        <>
          <QrCode modules={info.qr} label={t.qrLabel("SOL")} />
          <p className="mono wrap address" aria-label={t.yourAddress("SOL")}>
            {info.address}
          </p>
          <button className="primary" onClick={copy}>
            {copied ? t.copied : t.copyAddress}
          </button>
        </>
      )}
    </section>
  );
}

function when(time: number): string {
  return new Date(time * 1000).toLocaleString();
}

/** The review: what leaves, to whom, the warnings, before the app's own window. */
function Review({
  preview,
  status,
  busy,
  error,
  onBack,
  onSend,
  onSchedule,
}: {
  preview: SolSendPreview;
  status: SolStatus;
  busy: boolean;
  error: string | null;
  onBack: () => void;
  onSend: () => void;
  onSchedule: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const warning = preview.warning && (
    <p className="note note-warn" role="alert">
      {preview.warning}
    </p>
  );
  if (preview.needs_wait) {
    return (
      <section className="card narrow">
        <h2>{t.waitTitle}</h2>
        <p>
          {fill(t.waitBody, {
            amount: <strong>{preview.amount} SOL</strong>,
            address: <span className="mono wrap">{preview.address}</span>,
          })}
        </p>
        {warning}
        {preview.price_note && (
          <p className="note note-warn" role="status">
            {preview.price_note}
          </p>
        )}
        <ErrorNote message={error} />
        <div className="row">
          <button onClick={onBack} disabled={busy}>
            {t.goBack}
          </button>
          <button className="primary" onClick={onSchedule} disabled={busy}>
            {t.waitThenSend}
          </button>
        </div>
      </section>
    );
  }
  return (
    <section className="card narrow">
      <h2>{t.checkBeforeSend}</h2>
      <p className="balance">
        <SolMoney sol={preview.amount} status={status} size="large" />
      </p>
      <p>
        {fill(t.youAreSending, {
          amount: <strong>{preview.amount} SOL</strong>,
          address: <span className="mono wrap">{preview.address}</span>,
          fee: `${preview.fee} SOL`,
          total: <strong>{preview.total} SOL</strong>,
        })}
      </p>
      <p className="muted">{m.coins.sol.timing}</p>
      {warning}
      {preview.high_fee && (
        <p className="note note-warn" role="alert">
          {m.coins.sol.highFee}
        </p>
      )}
      {preview.price_note && (
        <p className="note note-warn" role="status">
          {preview.price_note}
        </p>
      )}
      {preview.new_recipient && (
        <p className="note note-warn" role="alert">
          {t.newRecipient}
        </p>
      )}
      <p className="muted">{m.common.approveHint}</p>
      <ErrorNote message={error} />
      <div className="row">
        <button onClick={onBack} disabled={busy}>
          {t.goBack}
        </button>
        <button className="primary" onClick={onSend} disabled={busy}>
          {busy ? t.approveInWindow : t.sendNow}
        </button>
      </div>
    </section>
  );
}

/** Send and receive's Send tab with SOL chosen. */
export function SolanaSend({ status }: { status: SolStatus | null }) {
  const m = useMessages();
  const t = m.coins.shared;
  const [address, setAddress] = useState("");
  const [amount, setAmount] = useState("");
  const [preview, setPreview] = useState<SolSendPreview | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [scheduled, setScheduled] = useState<BtcScheduledItem | null>(null);
  const [waiting, setWaiting] = useState<BtcScheduledItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.solScheduled().then(setWaiting, () => undefined)]),
    [],
  );
  const refreshRounds = useOneAtATime(refreshRound);
  const refresh = refreshRounds.now;
  useEffect(() => {
    refreshRounds.now();
    const timer = setInterval(refreshRounds.poll, 3000);
    return () => clearInterval(timer);
  }, [refreshRounds, refreshRound]);

  async function act<T>(work: () => Promise<T>): Promise<T | undefined> {
    setBusy(true);
    setError(null);
    try {
      return await work();
    } catch (err) {
      setError(errorText(err));
      return undefined;
    } finally {
      setBusy(false);
      refresh();
    }
  }

  async function review(e: FormEvent) {
    e.preventDefault();
    setDone(null);
    setScheduled(null);
    const shown = await act(() => api.prepareSolSend(address, amount));
    if (shown) setPreview(shown);
  }

  async function send() {
    const id = await act(() => api.confirmSolSend());
    if (id) {
      setPreview(null);
      setDone(id);
      setAddress("");
      setAmount("");
    }
  }

  async function schedule() {
    if (!preview) return;
    const item = await act(() => api.scheduleSolSend(preview.address, preview.amount));
    if (item) {
      setPreview(null);
      setScheduled(item);
    }
  }

  async function reviewWaiting(id: number) {
    setDone(null);
    setScheduled(null);
    const shown = await act(() => api.prepareScheduledSolSend(id));
    if (shown) setPreview(shown);
  }

  if (!status?.running) {
    return (
      <section className="card narrow">
        <h2 className="sr-only">{t.send("SOL")}</h2>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  if (preview) {
    return (
      <Review
        preview={preview}
        status={status}
        busy={busy}
        error={error}
        onBack={() => {
          void api.cancelSolSend();
          setPreview(null);
          setError(null);
        }}
        onSend={send}
        onSchedule={schedule}
      />
    );
  }
  const known = status.sync !== "starting" && status.sync !== "problem";
  return (
    <>
      {waiting.length > 0 && (
        <section className="card narrow" aria-labelledby="sol-waiting">
          <h2 id="sol-waiting">{t.paymentsWaiting("SOL")}</h2>
          <ul className="plain">
            {waiting.map((w) => (
              <li key={w.id}>
                {fill(t.waitingItem, {
                  amount: <strong>{w.amount} SOL</strong>,
                  address: <span className="mono">{shorten(w.address)}</span>,
                })}
                {w.ready ? t.readyToSend : t.canBeSentFrom(when(w.ready_at))}
                <div className="row">
                  {w.ready && (
                    <button className="primary" onClick={() => reviewWaiting(w.id)} disabled={busy}>
                      {t.reviewAndSend}
                    </button>
                  )}
                  <button onClick={() => act(() => api.cancelBtcScheduled(w.id))} disabled={busy}>
                    {t.cancelThisPayment}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
      <section className="card narrow">
        <h2 className="sr-only">{t.send("SOL")}</h2>
        {known ? (
          <p className="muted">
            {fill(t.canSendUpToLessFee, {
              amount: <SolMoney sol={status.spendable} status={status} />,
            })}
          </p>
        ) : (
          <p className="note" role="status">
            {status.sync_words}
          </p>
        )}
        {done && (
          <p className="note" role="status">
            {fill(t.sentOnItsWay("Solana"), { txid: <span className="mono">{shorten(done)}</span> })}
          </p>
        )}
        {scheduled && (
          <div className="note" role="status">
            <p>
              {t.scheduled(`${scheduled.amount} SOL`, when(scheduled.ready_at), t.paymentsWaiting("SOL"))}
            </p>
            {scheduled.price_note && <p>{scheduled.price_note}</p>}
          </div>
        )}
        <form onSubmit={review}>
          <Field label={t.theirAddress("Solana")}>
            <input
              className="mono"
              value={address}
              onChange={(e) => setAddress(e.target.value)}
              autoComplete="off"
              spellCheck={false}
            />
          </Field>
          <Field label={t.amount}>
            <span className="amount-field">
              <input
                className="amount-input"
                inputMode="decimal"
                placeholder="0"
                value={amount}
                onChange={(e) => setAmount(e.target.value)}
                autoComplete="off"
              />
              <span className="amount-unit" aria-hidden="true">
                SOL
              </span>
            </span>
          </Field>
          <ErrorNote message={error} />
          <button className="primary wide" type="submit" disabled={busy || !address || !amount}>
            {t.reviewSend}
          </button>
        </form>
      </section>
    </>
  );
}

/** What SOL's history says beside its rows: how it was checked when that
 * wasn't plainly fine (servers disagreeing, too few answering, still
 * starting), and what isn't shown and why. Never an empty list with no
 * reason. */
export function solNotes(history: SolHistory): string[] {
  return [...(history.sync === "ok" ? [] : [history.sync_words]), ...history.notes];
}

/** The page's history, as Bitcoin's page has one: read from what the wallet
 * keeps, so opening it asks no server. */
function SolHistoryList({ history }: { history: SolHistory | null }) {
  const m = useMessages();
  const t = m.coins.shared;
  const s = m.coins.sol;
  const notes = history ? solNotes(history) : [];
  const items = history?.items ?? [];
  return (
    <section className="card" aria-labelledby="sol-history">
      <h2 id="sol-history">{t.history("Solana")}</h2>
      {notes.map((n) => (
        <p key={n} className="note" role="status">
          {n}
        </p>
      ))}
      {history?.incomplete && (
        <p className="muted">{s.stillChecking}</p>
      )}
      {items.length === 0 ? (
        history?.sync === "ok" && <p className="muted">{t.noPayments("SOL")}</p>
      ) : (
        <ul className="plain">
          {items.map((item) => {
            // Received less sent: what this transaction did to the balance.
            const { out, amount } = coinNet(item, 9);
            const what = item.failed
              ? s.failed(amount)
              : item.other
                ? s.other(out ? "−" : "+", amount)
                : out
                  ? t.sent(amount, "SOL")
                  : t.received(amount, "SOL");
            return (
              <li key={item.txid}>
                <strong>{what}</strong>
                {" · "}
                {item.failed ? s.refused : s.confirmed}
                {item.time !== null && <span className="muted"> · {when(item.time)}</span>}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

/** SOL's own page, opened from its line on Home. */
export function Solana({
  status,
  onSend,
  onReceive,
}: {
  status: SolStatus | null;
  onSend: () => void;
  onReceive: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [history, setHistory] = useState<SolHistory | null>(null);
  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.solHistory(50).then(setHistory, () => undefined)]),
    [],
  );
  const refreshRounds = useOneAtATime(refreshRound);
  useEffect(() => {
    refreshRounds.now();
    const timer = setInterval(refreshRounds.poll, 3000);
    return () => clearInterval(timer);
  }, [refreshRounds, refreshRound]);

  if (!status?.running) {
    return (
      <section className="card narrow">
        <h1>Solana</h1>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  const known = status.sync !== "starting" && status.sync !== "problem";
  return (
    <>
      <section className="card">
        <h1>Solana</h1>
        <p className="muted">{t.inYourWallet}</p>
        {known && (
          <>
            <p className="balance">
              <SolMoney sol={status.spendable} status={status} size="large" />
            </p>
            <p>{t.canBeSentNow}</p>
            {status.not_spendable_yet !== "0" && (
              <div className="note" role="status">
                <p>
                  <strong>{t.notSpendableYet(`${status.not_spendable_yet} SOL`)}</strong>
                </p>
                <p>{m.coins.sol.rentNote}</p>
              </div>
            )}
          </>
        )}
        <p className={syncClass(status)} role="status">
          {status.sync_words}
        </p>
      </section>
      <div className="row">
        <button className="primary" onClick={onSend}>
          {t.send("SOL")}
        </button>
        <button onClick={onReceive}>{t.receive("SOL")}</button>
      </div>
      <SolHistoryList history={history} />
      <p className="muted">
        Solana {status.network}
        {dollarsShown() && status.price_usd !== null && t.perCoin(status.price_usd, "SOL")}
        {dollarsShown() && status.price_usd !== null && !status.price_fresh && t.outOfDate}
      </p>
    </>
  );
}
