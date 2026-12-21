// Bitcoin (ADR 0090), and Litecoin on the same screens (phase 8 L4):
// balance, receive, send under the dollar limit, payments waiting out their
// 24 hours, history and (Bitcoin only) speeding a payment up. Every check
// and every signature is in Rust; this page only shows them.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type BtcHistoryItem,
  type BtcScheduledItem,
  type BtcSendPreview,
  type BtcStatus,
  type GettingReady,
  type ReceiveInfo,
} from "../api";
import { ErrorNote, Field, formatAmount, QrCode, shorten } from "../components";
import { coinNet } from "../coinNet";
import { fill, messages, useMessages } from "../i18n";
import { useOneAtATime } from "../oneAtATime";
import { dollarsShown, onTestNetwork } from "../testCoins";

/** A coin kept with Bitcoin's wallet code: its words and its calls. */
export interface CoinDef {
  /** "Bitcoin" */
  name: string;
  /** "bitcoin", mid-sentence, in the language showing */
  lower: string;
  ticker: string;
  /** The fee-rate unit: satoshis or litoshis per virtual byte. */
  feeUnit: string;
  /** Prefix for element ids. */
  id: string;
  /** Said under the review, about how long it takes. */
  confirmWords: string;
  receive: () => Promise<ReceiveInfo>;
  /** A new wallet's first sync, while it runs; Receive shows it until then. */
  gettingReady?: () => Promise<GettingReady | null>;
  prepareSend: (address: string, amount: string, rate: number | null) => Promise<BtcSendPreview>;
  confirmSend: () => Promise<string>;
  cancelSend: () => Promise<void>;
  scheduleSend: (address: string, amount: string) => Promise<BtcScheduledItem>;
  scheduled: () => Promise<BtcScheduledItem[]>;
  cancelScheduled: (id: number) => Promise<void>;
  prepareScheduled: (id: number) => Promise<BtcSendPreview>;
  history: (limit: number) => Promise<BtcHistoryItem[]>;
  /** Bitcoin only, for now. */
  speedUp?: (txid: string) => Promise<string>;
}

export const BITCOIN: CoinDef = {
  name: "Bitcoin",
  get lower() {
    return messages().coins.names.bitcoin;
  },
  ticker: "BTC",
  feeUnit: "sat/vB",
  id: "btc",
  // Read when shown, so it follows the language chosen.
  get confirmWords() {
    return messages().coins.btc.confirmWords;
  },
  receive: () => api.btcReceive(),
  gettingReady: () => api.btcGettingReady(),
  prepareSend: (a, amount, rate) => api.prepareBtcSend(a, amount, rate),
  confirmSend: () => api.confirmBtcSend(),
  cancelSend: () => api.cancelBtcSend(),
  scheduleSend: (a, amount) => api.scheduleBtcSend(a, amount),
  scheduled: () => api.btcScheduled(),
  cancelScheduled: (id) => api.cancelBtcScheduled(id),
  prepareScheduled: (id) => api.prepareScheduledBtcSend(id),
  history: (limit) => api.btcHistory(limit),
  speedUp: (txid) => api.speedUpBtcSend(txid),
};

export const LITECOIN: CoinDef = {
  name: "Litecoin",
  get lower() {
    return messages().coins.names.litecoin;
  },
  ticker: "LTC",
  feeUnit: "lit/vB",
  id: "ltc",
  get confirmWords() {
    return messages().coins.ltc.confirmWords;
  },
  receive: () => api.ltcReceive(),
  prepareSend: (a, amount, rate) => api.prepareLtcSend(a, amount, rate),
  confirmSend: () => api.confirmLtcSend(),
  cancelSend: () => api.cancelLtcSend(),
  scheduleSend: (a, amount) => api.scheduleLtcSend(a, amount),
  scheduled: () => api.ltcScheduled(),
  // The dollar bucket's own schedule: the same call cancels either coin's.
  cancelScheduled: (id) => api.cancelBtcScheduled(id),
  prepareScheduled: (id) => api.prepareScheduledLtcSend(id),
  history: (limit) => api.ltcHistory(limit),
  // ADR 0117 #2: Litecoin payments are sped up as Bitcoin's are.
  speedUp: (txid) => api.speedUpLtcSend(txid),
};

/** `text` ("0.0105") in units of 10^-decimals, or null if it isn't a plain amount. */
function units(text: string, decimals: number): bigint | null {
  const m = /^(\d+)(?:\.(\d+))?$/.exec(text.trim());
  if (!m) return null;
  const frac = (m[2] ?? "").slice(0, decimals).padEnd(decimals, "0");
  return BigInt(m[1]) * 10n ** BigInt(decimals) + BigInt(frac || "0");
}

/** The dollar value of `btc` at `price` (dollars per coin), to the cent.
 * On a test network none, whatever the price (test coins have no value). */
export function btcDollars(btc: string, price: string | null): string {
  const t = messages().coins.shared;
  if (onTestNetwork()) return t.testCoins;
  if (!dollarsShown()) return t.priceNotAvailable;
  const sats = units(btc, 8);
  const cents = price === null ? null : units(price, 2);
  if (sats === null || cents === null) return t.priceNotAvailable;
  const total = (sats * cents) / 100_000_000n;
  const whole = (total / 100n).toLocaleString("en-US");
  return t.aboutDollars(`$${whole}.${(total % 100n).toString().padStart(2, "0")}`);
}

/** An amount of the coin with its dollar value beside it, as every amount must have. */
export function BtcMoney({
  btc,
  status,
  size = "normal",
  coin = BITCOIN,
  short = false,
}: {
  btc: string;
  status: BtcStatus | null;
  size?: "normal" | "large";
  coin?: CoinDef;
  /** Home's coin list: two decimals, the exact amount as the tooltip. */
  short?: boolean;
}) {
  const m = useMessages();
  const price = status?.price_usd ?? null;
  const shown = formatAmount(btc, short ? "short" : "exact");
  return (
    <span className={`money money-${size}`}>
      <span className="money-kstd" title={short ? `${formatAmount(btc)} ${coin.ticker}` : undefined}>
        {shown} {coin.ticker}
      </span>
      <span className="money-fiat">
        {btcDollars(btc, price)}
        {price !== null && status && !status.price_fresh ? m.coins.shared.priceOutOfDate : ""}
      </span>
    </span>
  );
}

function when(time: number): string {
  return new Date(time * 1000).toLocaleString();
}

/**
 * A restore's progress in the user's language, while it checks the coin's
 * history from an older checkpoint (Litecoin's; LTC review M-4). It
 * can take an hour, so it says how far it has got. `null` otherwise.
 */
function restoringText(status: BtcStatus, coin: CoinDef, m: ReturnType<typeof useMessages>): string | null {
  if (status.sync !== "starting" || !status.restoring) return null;
  return m.coins.btc.restoringHistory(coin.name, status.restoring.block, status.restoring.of);
}

function Balance({ status, left, coin }: { status: BtcStatus; left: string | null; coin: CoinDef }) {
  const m = useMessages();
  const parts: [string, string][] = [
    [status.incoming, m.coins.btc.arriving],
    [status.confirming, status.confirming_words],
    [status.change, m.coins.btc.change],
    [status.maturing, m.coins.btc.maturing],
  ];
  return (
    <section className="card">
      <h1>{coin.name}</h1>
      <p className="muted">{m.coins.shared.inYourWallet}</p>
      <p className="balance">
        <BtcMoney btc={status.spendable} status={status} size="large" coin={coin} />
      </p>
      <p>{m.coins.shared.canBeSentNow}</p>
      {status.not_spendable_yet !== "0" && (
        <div className="note" role="status">
          <p>
            <strong>
              {m.coins.shared.notSpendableYet(`${status.not_spendable_yet} ${coin.ticker}`)}
            </strong>
          </p>
          <ul className="plain">
            {parts
              .filter(([amount]) => amount !== "0")
              .map(([amount, why]) => (
                <li key={why}>
                  {amount} {coin.ticker}: {why}
                </li>
              ))}
          </ul>
        </div>
      )}
      {left !== null && (
        <p className="muted">{m.coins.btc.leftToday(left)}</p>
      )}
      <p
        className={
          status.sync === "ok" ? "muted" : status.sync === "starting" ? "note" : "note note-warn"
        }
        role="status"
      >
        {restoringText(status, coin, m) ?? status.sync_words}
      </p>
    </section>
  );
}

/** How often Receive asks again while a new wallet gets ready. */
const READY_POLL_MS = 2000;

/** A new wallet's first sync: plain words, progress and about how long (ux-guide, waiting states). */
function ReadyNote({ ready, coin }: { ready: GettingReady; coin: CoinDef }) {
  const t = useMessages().coins.btc;
  return (
    <div className="note ready-note">
      {/* Only the heading is announced: the counts change every poll. */}
      <p role="status">
        <strong>{t.gettingReady(coin.lower)}</strong>
      </p>
      {ready.of_about > 0 ? (
        <>
          <progress
            className="ready-progress"
            value={ready.checked}
            max={ready.of_about}
            aria-label={t.gettingReady(coin.lower)}
          />
          <p>
            {t.readyChecked(ready.checked, ready.of_about)} · {t.readyLeft(ready.secs_left)}
          </p>
        </>
      ) : (
        // No count to show (a local test network): the time alone.
        <p>{t.readyLeft(ready.secs_left)}</p>
      )}
      <p>{t.readyThen}</p>
    </div>
  );
}

function Receive({ coin }: { coin: CoinDef }) {
  const m = useMessages();
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [ready, setReady] = useState<GettingReady | null>(null);

  // A new wallet's first sync is shown until it ends, then the address.
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function load() {
      const waiting = coin.gettingReady ? await coin.gettingReady().catch(() => null) : null;
      if (stopped) return;
      setReady(waiting);
      if (waiting) {
        timer = setTimeout(load, READY_POLL_MS);
        return;
      }
      coin.receive().then(
        (i) => !stopped && setInfo(i),
        (e) => !stopped && setError(errorText(e)),
      );
    }
    void load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [coin]);

  async function copy() {
    if (!info) return;
    try {
      await navigator.clipboard.writeText(info.address);
      setCopied(true);
    } catch {
      setError(m.coins.shared.copyFailed);
    }
  }

  return (
    <section className="card narrow">
      <h2>{m.coins.shared.receive(coin.lower)}</h2>
      <p>{m.coins.shared.giveAddress(coin.lower)}</p>
      <p className="muted">{m.coins.btc.onlySendHere(coin.lower)}</p>
      <ErrorNote message={error} />
      {ready && <ReadyNote ready={ready} coin={coin} />}
      {info && (
        <>
          <QrCode modules={info.qr} label={m.coins.shared.qrLabel(coin.lower)} />
          <p className="mono wrap address" aria-label={m.coins.shared.yourAddress(coin.lower)}>
            {info.address}
          </p>
          <button className="primary" onClick={copy}>
            {copied ? m.coins.shared.copied : m.coins.shared.copyAddress}
          </button>
        </>
      )}
    </section>
  );
}

/** The review step: what leaves, to whom, and the warnings, before the app's own approval window. */
function Review({
  preview,
  status,
  busy,
  error,
  coin,
  onBack,
  onSend,
  onSchedule,
}: {
  preview: BtcSendPreview;
  status: BtcStatus | null;
  busy: boolean;
  error: string | null;
  coin: CoinDef;
  onBack: () => void;
  onSend: () => void;
  onSchedule: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  if (preview.needs_wait) {
    return (
      <section className="card narrow">
        <h2>{t.waitTitle}</h2>
        <p>
          {fill(t.waitBody, {
            amount: (
              <strong>
                {preview.amount} {coin.ticker}
              </strong>
            ),
            address: <span className="mono wrap">{preview.address}</span>,
          })}
        </p>
        {preview.lookalike_of && (
          <p className="note note-warn" role="alert">
            {fill(m.main.send.lookalike, {
              address: <span className="mono wrap">{preview.lookalike_of}</span>,
            })}
          </p>
        )}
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
        <BtcMoney btc={preview.amount} status={status} size="large" coin={coin} />
      </p>
      <p>
        {fill(t.youAreSending, {
          amount: (
            <strong>
              {preview.amount} {coin.ticker}
            </strong>
          ),
          address: <span className="mono wrap">{preview.address}</span>,
          fee: `${preview.fee} ${coin.ticker}`,
          total: (
            <strong>
              {preview.total} {coin.ticker}
            </strong>
          ),
        })}
      </p>
      <p className="muted">{coin.confirmWords}</p>
      {preview.high_fee && (
        <div className="note note-warn" role="alert">
          <p className="lead">
            {fill(m.coins.btc.highFee, {
              fee: <strong>{m.coins.btc.highFeeStrong(`${preview.fee} ${coin.ticker}`)}</strong>,
            })}
          </p>
          <p>{m.coins.btc.highFeeHelp}</p>
        </div>
      )}
      {preview.fee_note && (
        <p className="note note-warn" role="status">
          {preview.fee_note}
        </p>
      )}
      {preview.price_note && (
        <p className="note note-warn" role="status">
          {preview.price_note}
        </p>
      )}
      {preview.lookalike_of ? (
        <p className="note note-warn" role="alert">
          {fill(m.main.send.lookalike, {
            address: <span className="mono wrap">{preview.lookalike_of}</span>,
          })}
        </p>
      ) : (
        preview.new_recipient && (
          <p className="note note-warn" role="alert">
            {t.newRecipient}
          </p>
        )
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

function Send({
  status,
  advanced,
  waiting,
  coin,
  onChange,
}: {
  status: BtcStatus | null;
  advanced: boolean;
  waiting: BtcScheduledItem[];
  coin: CoinDef;
  onChange: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [address, setAddress] = useState("");
  const [amount, setAmount] = useState("");
  const [fee, setFee] = useState("");
  const [preview, setPreview] = useState<BtcSendPreview | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [scheduled, setScheduled] = useState<BtcScheduledItem | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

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
      onChange();
    }
  }

  async function review(e: FormEvent) {
    e.preventDefault();
    setDone(null);
    setScheduled(null);
    const rate = fee.trim() === "" ? null : Number(fee);
    if (rate !== null && !(Number.isInteger(rate) && rate > 0)) {
      setError(m.coins.btc.feeWholeNumber(coin.feeUnit));
      return;
    }
    const shown = await act(() => coin.prepareSend(address, amount, rate));
    if (shown) setPreview(shown);
  }

  async function send() {
    const txid = await act(() => coin.confirmSend());
    if (txid) {
      setPreview(null);
      setDone(txid);
      setAddress("");
      setAmount("");
    }
  }

  async function schedule() {
    if (!preview) return;
    const item = await act(() => coin.scheduleSend(preview.address, preview.amount));
    if (item) {
      setPreview(null);
      setScheduled(item);
    }
  }

  async function reviewWaiting(id: number) {
    setDone(null);
    setScheduled(null);
    const shown = await act(() => coin.prepareScheduled(id));
    if (shown) setPreview(shown);
  }

  if (preview) {
    return (
      <Review
        preview={preview}
        status={status}
        busy={busy}
        error={error}
        coin={coin}
        onBack={() => {
          void coin.cancelSend();
          setPreview(null);
          setError(null);
        }}
        onSend={send}
        onSchedule={schedule}
      />
    );
  }

  return (
    <>
      {waiting.length > 0 && (
        <section className="card narrow" aria-labelledby={`${coin.id}-waiting`}>
          <h2 id={`${coin.id}-waiting`}>{t.paymentsWaiting(coin.name)}</h2>
          <ul className="plain">
            {waiting.map((w) => (
              <li key={w.id}>
                {fill(t.waitingItem, {
                  amount: (
                    <strong>
                      {w.amount} {coin.ticker}
                    </strong>
                  ),
                  address: <span className="mono">{shorten(w.address)}</span>,
                })}
                {w.ready ? t.readyToSend : t.canBeSentFrom(when(w.ready_at))}
                <div className="row">
                  {w.ready && (
                    <button className="primary" onClick={() => reviewWaiting(w.id)} disabled={busy}>
                      {t.reviewAndSend}
                    </button>
                  )}
                  <button onClick={() => act(() => coin.cancelScheduled(w.id))} disabled={busy}>
                    {t.cancelThisPayment}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
      <section className="card narrow">
        <h2 className="sr-only">{t.send(coin.lower)}</h2>
        {status && (
          <p className="muted">
            {fill(t.canSendUpTo, {
              amount: <BtcMoney btc={status.spendable} status={status} coin={coin} />,
            })}
          </p>
        )}
        {done && (
          <p className="note" role="status">
            {fill(t.sentOnItsWay(coin.name), { txid: <span className="mono">{shorten(done)}</span> })}
          </p>
        )}
        {scheduled && (
          <div className="note" role="status">
            <p>
              {t.scheduled(
                `${scheduled.amount} ${coin.ticker}`,
                when(scheduled.ready_at),
                t.paymentsWaiting(coin.name),
              )}
            </p>
            {scheduled.price_note && <p>{scheduled.price_note}</p>}
          </div>
        )}
        <form onSubmit={review}>
          <Field label={t.theirAddress(coin.name)}>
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
                {coin.ticker}
              </span>
            </span>
          </Field>
          {advanced && (
            <Field
              label={m.coins.btc.feeRate(coin.feeUnit)}
              hint={m.coins.btc.feeRateHint}
            >
              <input inputMode="numeric" value={fee} onChange={(e) => setFee(e.target.value)} />
            </Field>
          )}
          <ErrorNote message={error} />
          <button className="primary wide" type="submit" disabled={busy || !address || !amount}>
            {t.reviewSend}
          </button>
        </form>
      </section>
    </>
  );
}

function History({
  items,
  coin,
  needed,
  onChange,
}: {
  items: BtcHistoryItem[];
  coin: CoinDef;
  /** Blocks a payment from others needs before it can be spent. */
  needed: number;
  onChange: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  async function speedUp(txid: string) {
    if (!coin.speedUp) return;
    setBusy(txid);
    setError(null);
    try {
      await coin.speedUp(txid);
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(null);
    onChange();
  }

  return (
    <section className="card" aria-labelledby={`${coin.id}-history`}>
      <h2 id={`${coin.id}-history`}>{t.history(coin.name)}</h2>
      <ErrorNote message={error} />
      {items.length === 0 ? (
        <p className="muted">{t.noPayments(coin.lower)}</p>
      ) : (
        <ul className="plain">
          {items.map((item) => {
            // Received less sent: `sent` alone includes the change.
            const { out, amount } = coinNet(item);
            return (
              <li key={item.txid}>
                <strong>
                  {out ? t.sent(amount, coin.ticker) : t.received(amount, coin.ticker)}
                </strong>
                {" · "}
                {item.confirmations === 0
                  ? t.notInBlockYet
                  : item.confirming
                    ? t.confirming(item.confirmations, needed)
                    : t.confirmed(item.confirmations)}
                {item.time !== null && <span className="muted"> · {when(item.time)}</span>}
                {item.can_speed_up && coin.speedUp && (
                  <div className="row">
                    <button onClick={() => speedUp(item.txid)} disabled={busy !== null}>
                      {busy === item.txid ? t.approveInWindow : t.speedUp}
                    </button>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

/** Send and receive's Send tab with the coin chosen (ADR 0094, step 5). */
export function BitcoinSend({
  status,
  advanced,
  coin = BITCOIN,
}: {
  status: BtcStatus | null;
  advanced: boolean;
  coin?: CoinDef;
}) {
  const m = useMessages();
  const [waiting, setWaiting] = useState<BtcScheduledItem[]>([]);
  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([coin.scheduled().then(setWaiting, () => undefined)]),
    [coin],
  );
  const refreshRounds = useOneAtATime(refreshRound);
  const refresh = refreshRounds.now;
  useEffect(() => {
    refreshRounds.now();
    const timer = setInterval(refreshRounds.poll, 3000);
    return () => clearInterval(timer);
  }, [refreshRounds, refreshRound]);
  if (!status?.running) {
    return (
      <section className="card narrow">
        <h2 className="sr-only">{m.coins.shared.send(coin.lower)}</h2>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  return (
    <Send status={status} advanced={advanced} waiting={waiting} coin={coin} onChange={refresh} />
  );
}

/** Send and receive's Receive tab with the coin chosen. */
export function BitcoinReceive({ coin = BITCOIN }: { coin?: CoinDef }) {
  return <Receive key={coin.id} coin={coin} />;
}

/**
 * The coin's own page, opened from its line on Home (ADR 0094, step 5): the
 * balance and the history. Sending and receiving are in Send and receive,
 * as a coin choice.
 */
export function Bitcoin({
  status,
  advanced,
  coin = BITCOIN,
  onSend,
  onReceive,
}: {
  status: BtcStatus | null;
  advanced: boolean;
  coin?: CoinDef;
  onSend: () => void;
  onReceive: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [history, setHistory] = useState<BtcHistoryItem[]>([]);
  const [waiting, setWaiting] = useState<BtcScheduledItem[]>([]);
  const [left, setLeft] = useState<string | null>(null);

  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () =>
      Promise.all([
        coin.history(50).then(setHistory, () => undefined),
        coin.scheduled().then(setWaiting, () => undefined),
        api.btcLeftToday().then(setLeft, () => undefined),
      ]),
    [coin],
  );
  const refreshRounds = useOneAtATime(refreshRound);
  const refresh = refreshRounds.now;
  useEffect(() => {
    refreshRounds.now();
    const timer = setInterval(refreshRounds.poll, 3000);
    return () => clearInterval(timer);
  }, [refreshRounds, refreshRound]);

  if (!status?.running) {
    return (
      <section className="card narrow">
        <h1>{coin.name}</h1>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  return (
    <>
      <Balance status={status} left={left} coin={coin} />
      <div className="row">
        <button className="primary" onClick={onSend}>
          {t.send(coin.lower)}
        </button>
        <button onClick={onReceive}>{t.receive(coin.lower)}</button>
      </div>
      {waiting.length > 0 && (
        <p className="note" role="status">
          {m.coins.btc.waitingNote(waiting.length, coin.lower)}
        </p>
      )}
      <History items={history} coin={coin} needed={status.confirmations_needed} onChange={refresh} />
      {advanced && (
        <p className="muted">
          {coin.name} {status.network}
          {t.atBlock(String(status.tip_height))}
          {dollarsShown() && status.price_usd !== null && t.perCoin(status.price_usd, coin.ticker)}
          {dollarsShown() && status.price_usd !== null && !status.price_fresh && t.outOfDate}
        </p>
      )}
    </>
  );
}

/** Home's line for the coin, while it is on. */
export function BitcoinLine({
  status,
  coin = BITCOIN,
  onOpen,
}: {
  status: BtcStatus;
  coin?: CoinDef;
  onOpen: () => void;
}) {
  const m = useMessages();
  // One row of Home's "Your coins" list; the whole row opens the coin.
  return (
    <section className="coin-line" aria-labelledby={`${coin.id}-line`}>
      <button type="button" className="coin-row coin-open" aria-label={m.coins.shared.open(coin.name)} onClick={onOpen}>
        <span className="coin-name">
          <span className={`coin-icon coin-${coin.id}`} aria-hidden="true">
            {coin.ticker}
          </span>
          <span className="coin-label">
            <strong id={`${coin.id}-line`}>{coin.name}</strong>
            <span className="muted">{coin.ticker}</span>
          </span>
        </span>
        {status.running ? (
          <span className="coin-amount">
            <BtcMoney btc={status.spendable} status={status} coin={coin} short />
            {status.not_spendable_yet !== "0" && (
              <span className="muted">
                {m.coins.shared.plusNotSpendableYet(status.not_spendable_yet, coin.ticker)}
              </span>
            )}
            {restoringText(status, coin, m) !== null && (
              <span className="muted">{restoringText(status, coin, m)}</span>
            )}
          </span>
        ) : (
          <span className="coin-amount muted">{status.sync_words}</span>
        )}
      </button>
    </section>
  );
}
