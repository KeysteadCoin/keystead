// ETH and USDC (ADR 0098): the balances as independent servers agree on
// them, receiving, sending under the dollar limit, and speeding up or
// cancelling a payment on its way. Every check and every signature is in
// Rust; this page only shows them.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type BtcScheduledItem,
  type EthHistory,
  type EthHistoryItem,
  type EthReplacePreview,
  type EthSendPreview,
  type EthStatus,
  type EthWaitingItem,
  type ReceiveInfo,
} from "../api";
import { ErrorNote, Field, formatAmount, QrCode, shorten } from "../components";
import { fill, messages, useMessages } from "../i18n";
import { btcDollars } from "./Bitcoin";
import { dollarsShown } from "../testCoins";
import { useOneAtATime } from "../oneAtATime";

export type EthAsset = "ETH" | "USDC";

const NAMES: Record<EthAsset, string> = { ETH: "Ethereum", USDC: "USD Coin" };

/** An ETH or USDC amount with its dollar value beside it. USDC is shown at
 * $1 (the limit counts it at its price or $1, whichever is higher). */
function EthMoney({
  amount,
  asset,
  status,
  size = "normal",
  short = false,
}: {
  amount: string;
  asset: EthAsset;
  status: EthStatus;
  size?: "normal" | "large";
  short?: boolean;
}) {
  const m = useMessages();
  const price = asset === "ETH" ? status.price_usd : "1.00";
  return (
    <span className={`money money-${size}`}>
      <span className="money-kstd" title={short ? `${formatAmount(amount)} ${asset}` : undefined}>
        {formatAmount(amount, short ? "short" : "exact")} {asset}
      </span>
      <span className="money-fiat">
        {btcDollars(amount, price)}
        {asset === "ETH" && price !== null && !status.price_fresh ? m.coins.shared.priceOutOfDate : ""}
      </span>
    </span>
  );
}

function syncClass(status: EthStatus): string {
  return status.sync === "ok" ? "muted" : status.sync === "starting" ? "note" : "note note-warn";
}

function known(status: EthStatus): boolean {
  return status.running && status.sync !== "starting" && status.sync !== "problem";
}

/** Home's line for ETH or USDC, while ETH is on. */
export function EthereumLine({
  status,
  asset,
  onOpen,
}: {
  status: EthStatus;
  asset: EthAsset;
  onOpen: () => void;
}) {
  const m = useMessages();
  const id = `${asset.toLowerCase()}-line`;
  const spendable = asset === "ETH" ? status.eth_spendable : status.usdc_spendable;
  const confirming = asset === "ETH" ? status.eth_confirming : status.usdc_confirming;
  const usdcUnread = asset === "USDC" && status.usdc_problem !== null;
  return (
    <section className="coin-line" aria-labelledby={id}>
      <button type="button" className="coin-row coin-open" aria-label={m.coins.shared.open(NAMES[asset])} onClick={onOpen}>
        <span className="coin-name">
          <span className={`coin-icon coin-${asset.toLowerCase()}`} aria-hidden="true">
            {asset}
          </span>
          <span className="coin-label">
            <strong id={id}>{NAMES[asset]}</strong>
            <span className="muted">{asset === "USDC" ? m.coins.eth.usdcOnEthereum : "ETH"}</span>
          </span>
        </span>
        {known(status) && !usdcUnread ? (
          <span className="coin-amount">
            <EthMoney amount={spendable} asset={asset} status={status} short />
            {confirming !== "0" && (
              <span className="muted">
                {m.coins.shared.plusNotSpendableYet(confirming, asset)}
              </span>
            )}
          </span>
        ) : (
          <span className="coin-amount muted">{usdcUnread ? status.usdc_problem : status.sync_words}</span>
        )}
      </button>
    </section>
  );
}

/** Send and receive's Receive tab with ETH or USDC chosen: one address for both. */
export function EthereumReceive({ asset }: { asset: EthAsset }) {
  const m = useMessages();
  const t = m.coins.shared;
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    api.ethReceive().then(setInfo, (e) => setError(errorText(e)));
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
      <h2>{t.receive(asset)}</h2>
      <p>{m.coins.eth.giveAddress}</p>
      <p className="muted">
        {asset === "USDC" ? m.coins.eth.receiveNoteUsdc : m.coins.eth.receiveNoteEth}
      </p>
      {asset === "USDC" && (
        <p className="muted">{m.coins.eth.usdcFreeze}</p>
      )}
      <ErrorNote message={error} />
      {info && (
        <>
          <QrCode modules={info.qr} label={t.qrLabel("Ethereum")} />
          <p className="mono wrap address" aria-label={t.yourAddress("Ethereum")}>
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
  preview: EthSendPreview;
  status: EthStatus;
  busy: boolean;
  error: string | null;
  onBack: () => void;
  onSend: () => void;
  onSchedule: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const asset = preview.asset as EthAsset;
  const warning = preview.warning && (
    <p className="note note-warn" role="alert">
      {preview.warning}
    </p>
  );
  const priceNote = preview.price_note && (
    <p className="note note-warn" role="status">
      {preview.price_note}
    </p>
  );
  if (preview.needs_wait) {
    return (
      <section className="card narrow">
        <h2>{t.waitTitle}</h2>
        <p>
          {fill(t.waitBody, {
            amount: (
              <strong>
                {preview.amount} {asset}
              </strong>
            ),
            address: <span className="mono wrap">{preview.address}</span>,
          })}
        </p>
        {warning}
        {priceNote}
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
        <EthMoney amount={preview.amount} asset={asset} status={status} size="large" />
      </p>
      {asset === "ETH" ? (
        <p>
          {fill(m.coins.eth.youAreSendingEth, {
            amount: <strong>{preview.amount} ETH</strong>,
            address: <span className="mono wrap">{preview.address}</span>,
            fee: `${preview.fee} ETH`,
            total: <strong>{preview.total} ETH</strong>,
          })}
        </p>
      ) : (
        <>
          <p>
            {fill(m.coins.eth.youAreSendingUsdc, {
              amount: <strong>{preview.amount} USDC</strong>,
              address: <span className="mono wrap">{preview.address}</span>,
              fee: `${preview.fee} ETH`,
            })}
          </p>
          <p className="muted">{m.coins.eth.usdcFeeInEth}</p>
        </>
      )}
      <p className="muted">{m.coins.eth.timing}</p>
      {warning}
      {preview.high_fee && (
        <p className="note note-warn" role="alert">
          {m.coins.eth.highFee}
        </p>
      )}
      {priceNote}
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

/** Send and receive's Send tab with ETH or USDC chosen. */
export function EthereumSend({
  status,
  asset,
  advanced,
}: {
  status: EthStatus | null;
  asset: EthAsset;
  advanced: boolean;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [address, setAddress] = useState("");
  const [amount, setAmount] = useState("");
  const [speed, setSpeed] = useState<"low" | "medium" | "high">("medium");
  const [preview, setPreview] = useState<EthSendPreview | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [scheduled, setScheduled] = useState<BtcScheduledItem | null>(null);
  const [waiting, setWaiting] = useState<BtcScheduledItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.ethScheduled().then(setWaiting, () => undefined)]),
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
    const shown = await act(() => api.prepareEthSend(asset, address, amount, advanced ? speed : "medium"));
    if (shown) setPreview(shown);
  }

  async function send() {
    const id = await act(() => api.confirmEthSend());
    if (id) {
      setPreview(null);
      setDone(id);
      setAddress("");
      setAmount("");
    }
  }

  async function schedule() {
    if (!preview) return;
    const item = await act(() => api.scheduleEthSend(preview.asset, preview.address, preview.amount));
    if (item) {
      setPreview(null);
      setScheduled(item);
    }
  }

  async function reviewWaiting(id: number) {
    setDone(null);
    setScheduled(null);
    const shown = await act(() => api.prepareScheduledEthSend(id));
    if (shown) setPreview(shown);
  }

  if (!status?.running) {
    return (
      <section className="card narrow">
        <h2 className="sr-only">{t.send(asset)}</h2>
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
          void api.cancelEthSend();
          setPreview(null);
          setError(null);
        }}
        onSend={send}
        onSchedule={schedule}
      />
    );
  }
  const spendable = asset === "ETH" ? status.eth_spendable : status.usdc_spendable;
  return (
    <>
      {waiting.length > 0 && (
        <section className="card narrow" aria-labelledby="eth-scheduled">
          <h2 id="eth-scheduled">{m.coins.eth.paymentsWaiting}</h2>
          <ul className="plain">
            {waiting.map((w) => (
              <li key={w.id}>
                {fill(t.waitingItem, {
                  amount: <strong>{w.amount}</strong>,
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
        <h2 className="sr-only">{t.send(asset)}</h2>
        {known(status) ? (
          <p className="muted">
            {fill(asset === "ETH" ? t.canSendUpToLessFee : m.coins.eth.canSendUpToUsdc, {
              amount: <EthMoney amount={spendable} asset={asset} status={status} />,
            })}
          </p>
        ) : (
          <p className="note" role="status">
            {status.sync_words}
          </p>
        )}
        {status.delegation_warning && (
          <p className="note note-warn" role="alert">
            {status.delegation_warning}
          </p>
        )}
        {done && (
          <p className="note" role="status">
            {fill(t.sentOnItsWay("Ethereum"), { txid: <span className="mono">{shorten(done)}</span> })}
          </p>
        )}
        {scheduled && (
          <div className="note" role="status">
            <p>
              {t.scheduled(scheduled.amount, when(scheduled.ready_at), m.coins.eth.paymentsWaiting)}
            </p>
            {scheduled.price_note && <p>{scheduled.price_note}</p>}
          </div>
        )}
        <form onSubmit={review}>
          <Field label={t.theirAddress("Ethereum")}>
            <input
              className="mono"
              value={address}
              onChange={(e) => setAddress(e.target.value)}
              autoComplete="off"
              spellCheck={false}
              placeholder="0x…"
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
                {asset}
              </span>
            </span>
          </Field>
          {advanced && (
            <fieldset className="choices">
              <legend>{m.coins.eth.networkFee}</legend>
              {(["low", "medium", "high"] as const).map((s) => (
                <label key={s} className="check">
                  <input type="radio" name="eth-speed" checked={speed === s} onChange={() => setSpeed(s)} />
                  {s === "low" ? m.coins.eth.speedLow : s === "medium" ? m.coins.eth.speedMedium : m.coins.eth.speedHigh}
                </label>
              ))}
            </fieldset>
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

/** This wallet's payments on their way: each can be sped up or cancelled. */
function OnTheirWay({ status }: { status: EthStatus }) {
  const m = useMessages();
  const e = m.coins.eth;
  const [items, setItems] = useState<EthWaitingItem[]>([]);
  const [shown, setShown] = useState<EthReplacePreview | null>(null);
  const [highFee, setHighFee] = useState<{ id: string; kind: string } | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.ethWaiting().then(setItems, () => undefined)]),
    [],
  );
  const refreshRounds = useOneAtATime(refreshRound);
  const refresh = refreshRounds.now;
  useEffect(() => {
    refreshRounds.now();
    const timer = setInterval(refreshRounds.poll, 3000);
    return () => clearInterval(timer);
  }, [refreshRounds, refreshRound]);

  async function prepare(id: string, kind: string, confirmHighFee: boolean) {
    setBusy(true);
    setError(null);
    setDone(null);
    setHighFee(null);
    try {
      setShown(await api.prepareEthReplace(id, kind, confirmHighFee));
    } catch (err) {
      const text = errorText(err);
      setError(text);
      // A fee over the usual limit: offered once more, confirmed on purpose.
      if (!confirmHighFee && /confirm it to go ahead/.test(text)) setHighFee({ id, kind });
    } finally {
      setBusy(false);
    }
  }

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      setDone(await api.confirmEthReplace());
      setShown(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
      refresh();
    }
  }

  if (items.length === 0 && !shown && !done) return null;
  if (shown) {
    const cancel = shown.kind === "cancel";
    return (
      <section className="card narrow" aria-labelledby="eth-replace">
        <h2 id="eth-replace">{cancel ? e.cancelTitle : e.speedUpTitle}</h2>
        <p>
          {fill(m.coins.shared.waitingItem, {
            amount: `${shown.amount} ${shown.asset}`,
            address: <span className="mono wrap">{shown.to}</span>,
          })}
        </p>
        {cancel ? (
          <p>{e.cancelExplain}</p>
        ) : (
          <p>{e.speedUpExplain}</p>
        )}
        <p>{fill(e.newFee(shown.extra_fee), { fee: <strong>{shown.new_fee} ETH</strong> })}</p>
        <p className="muted">{m.common.approveHint}</p>
        <ErrorNote message={error} />
        <div className="row">
          <button
            onClick={() => {
              void api.cancelEthReplace();
              setShown(null);
              setError(null);
            }}
            disabled={busy}
          >
            {m.coins.shared.goBack}
          </button>
          <button className="primary" onClick={confirm} disabled={busy}>
            {busy ? m.coins.shared.approveInWindow : cancel ? e.cancelThePayment : e.speedItUp}
          </button>
        </div>
      </section>
    );
  }
  return (
    <section className="card" aria-labelledby="eth-on-way">
      <h2 id="eth-on-way">{e.onTheirWay}</h2>
      {status.waiting_words && (
        <p className="note note-warn" role="status">
          {status.waiting_words}
        </p>
      )}
      {done && (
        <p className="note" role="status">
          {fill(e.sentToNetwork, { txid: <span className="mono">{shorten(done)}</span> })}
        </p>
      )}
      <ul className="plain">
        {items.map((w) => (
          <li key={w.id}>
            {fill(m.coins.shared.waitingItem, {
              amount: (
                <strong>
                  {w.cancelled ? e.cancelling(`${w.amount} ${w.asset}`) : `${w.amount} ${w.asset}`}
                </strong>
              ),
              address: <span className="mono">{shorten(w.to)}</span>,
            })}
            <span className="muted">
              {" "}
              {e.signedAgo(w.minutes, w.max_fee)}
            </span>
            <div className="row">
              <button onClick={() => prepare(w.id, "speed_up", false)} disabled={busy}>
                {w.cancelled ? e.speedUpCancel : m.coins.shared.speedUp}
              </button>
              {!w.cancelled && (
                <button onClick={() => prepare(w.id, "cancel", false)} disabled={busy}>
                  {e.cancelPayment}
                </button>
              )}
            </div>
          </li>
        ))}
      </ul>
      <ErrorNote message={error} />
      {highFee && (
        <button className="primary" onClick={() => prepare(highFee.id, highFee.kind, true)} disabled={busy}>
          {e.useHigherFee}
        </button>
      )}
    </section>
  );
}

/** What the ETH and USDC history says beside its rows: how it was checked
 * when that wasn't plainly fine, and what isn't listed and why. Never an
 * empty list with no reason. */
export function ethNotes(history: EthHistory): string[] {
  return [...(history.sync === "ok" ? [] : [history.sync_words]), ...history.notes];
}

/** One row's words: what it was, in its own asset, and to or from whom. */
function rowWhat(item: EthHistoryItem): string {
  const t = messages().coins.shared;
  return item.direction === "sent" ? t.sent(item.amount, item.asset) : t.received(item.amount, item.asset);
}

/** The page's history, as Solana's page has one: read from what the wallet
 * keeps, so opening it asks no server. ETH and USDC together. */
function EthHistoryList({ history }: { history: EthHistory | null }) {
  const m = useMessages();
  const e = m.coins.eth;
  const notes = history ? ethNotes(history) : [];
  const items = history?.items ?? [];
  return (
    <section className="card" aria-labelledby="eth-history">
      <h2 id="eth-history">{m.coins.shared.history("Ethereum")}</h2>
      {notes.map((n) => (
        <p key={n} className="note" role="status">
          {n}
        </p>
      ))}
      {history?.incomplete && (
        <p className="muted">{e.stillChecking}</p>
      )}
      {items.length === 0 ? (
        history?.sync === "ok" && <p className="muted">{e.noPayments}</p>
      ) : (
        <ul className="plain">
          {items.map((item) => (
            <li key={`${item.id}-${item.asset}-${item.direction}`}>
              <strong>{rowWhat(item)}</strong>
              {item.counterparty !== null &&
                fill(item.direction === "sent" ? e.toAddress : e.fromAddress, {
                  address: <span className="mono">{shorten(item.counterparty)}</span>,
                })}
              {" · "}
              {item.status_words}
              {item.derived && (
                <span className="muted">{e.derived}</span>
              )}
              {item.fee !== null && (
                <span className="muted">
                  {" "}
                  {item.fee_is_max ? e.feeUpTo(item.fee) : e.fee(item.fee)}
                </span>
              )}
              {item.time !== null ? (
                <span className="muted">
                  {" "}
                  {item.time_estimated ? e.aboutTime(when(item.time)) : `· ${when(item.time)}`}
                </span>
              ) : (
                item.block !== null && <span className="muted">{e.ethereumBlock(item.block)}</span>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** Ethereum's own page, opened from the ETH or USDC line on Home. */
export function Ethereum({
  status,
  onSend,
  onReceive,
}: {
  status: EthStatus | null;
  onSend: (asset: EthAsset) => void;
  onReceive: (asset: EthAsset) => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [history, setHistory] = useState<EthHistory | null>(null);
  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.ethHistory(50).then(setHistory, () => undefined)]),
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
        <h1>Ethereum</h1>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  const shown = known(status);
  return (
    <>
      <section className="card">
        <h1>Ethereum</h1>
        <p className="muted">{t.inYourWallet}</p>
        {status.delegation_warning && (
          <p className="note note-warn" role="alert">
            {status.delegation_warning}
          </p>
        )}
        {shown && (
          <>
            <p className="balance">
              <EthMoney amount={status.eth_spendable} asset="ETH" status={status} size="large" />
            </p>
            {status.usdc_problem === null ? (
              <p className="balance">
                <EthMoney amount={status.usdc_spendable} asset="USDC" status={status} size="large" />
              </p>
            ) : (
              <p className="note note-warn" role="status">
                {status.usdc_problem}
              </p>
            )}
            <p>{t.canBeSentNow}</p>
            {(status.eth_confirming !== "0" || status.usdc_confirming !== "0") && (
              <div className="note" role="status">
                <p>
                  <strong>
                    {t.notSpendableYet(
                      [
                        status.eth_confirming !== "0" ? `${status.eth_confirming} ETH` : null,
                        status.usdc_confirming !== "0" ? `${status.usdc_confirming} USDC` : null,
                      ]
                        .filter(Boolean)
                        .join(m.coins.eth.and),
                    )}
                  </strong>
                </p>
                <p>{m.coins.eth.confirmingNote}</p>
              </div>
            )}
          </>
        )}
        <p className={syncClass(status)} role="status">
          {status.sync_words}
        </p>
      </section>
      <div className="row">
        <button className="primary" onClick={() => onSend("ETH")}>
          {t.send("ETH")}
        </button>
        <button onClick={() => onSend("USDC")}>{t.send("USDC")}</button>
        <button onClick={() => onReceive("ETH")}>{m.coins.eth.receiveButton}</button>
      </div>
      <OnTheirWay status={status} />
      <EthHistoryList history={history} />
      <p className="muted">
        Ethereum {status.network}
        {dollarsShown() && status.price_usd !== null && t.perCoin(status.price_usd, "ETH")}
        {dollarsShown() && status.price_usd !== null && !status.price_fresh && t.outOfDate}
      </p>
    </>
  );
}
