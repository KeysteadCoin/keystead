// XMR (ADR 0059, ADR 0098; XMR stage 5): the balance this computer found
// itself with the view key, receiving, and sending under the dollar limit.
// The keys, every check and the signature are in Rust; this page only shows
// them.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type BtcScheduledItem,
  type ReceiveInfo,
  type SavedXmrExport,
  type XmrExportView,
  type XmrHistoryItem,
  type XmrPriority,
  type XmrSendPreview,
  type XmrStatus,
} from "../api";
import { ErrorNote, Field, formatAmount, QrCode, shorten } from "../components";
import { fill, messages, useMessages } from "../i18n";
import { btcDollars } from "./Bitcoin";
import { dollarsShown } from "../testCoins";
import { oneAtATime, useOneAtATime } from "../oneAtATime";

/** An XMR amount with its dollar value beside it. */
function XmrMoney({
  xmr,
  status,
  size = "normal",
  short = false,
}: {
  xmr: string;
  status: XmrStatus;
  size?: "normal" | "large";
  /** Home's coin list: two decimals, the exact amount as the tooltip. */
  short?: boolean;
}) {
  const m = useMessages();
  const price = status.price_usd;
  return (
    <span className={`money money-${size}`}>
      <span className="money-kstd" title={short ? `${formatAmount(xmr)} XMR` : undefined}>
        {formatAmount(xmr, short ? "short" : "exact")} XMR
      </span>
      <span className="money-fiat">
        {/* XMR has 12 decimals; the dollar value reads the first 8, plenty for cents. */}
        {btcDollars(xmr, price)}
        {price !== null && !status.price_fresh ? m.coins.shared.priceOutOfDate : ""}
      </span>
    </span>
  );
}

/** Whether the balance can be shown: found, and nothing stopping the scan. */
function known(status: XmrStatus): boolean {
  return status.sync === "ok" || status.sync === "scanning";
}

function syncClass(status: XmrStatus): string {
  return status.sync === "ok" ? "muted" : status.sync === "problem" || status.sync === "heavy" ? "note note-warn" : "note";
}

/** Home's line for XMR, while it is on. */
export function MoneroLine({ status, onOpen }: { status: XmrStatus; onOpen: () => void }) {
  const m = useMessages();
  return (
    <section className="coin-line" aria-labelledby="xmr-line">
      <button type="button" className="coin-row coin-open" aria-label={m.coins.shared.open("Monero")} onClick={onOpen}>
        <span className="coin-name">
          <span className="coin-icon coin-xmr" aria-hidden="true">
            XMR
          </span>
          <span className="coin-label">
            <strong id="xmr-line">Monero</strong>
            <span className="muted">XMR</span>
          </span>
        </span>
        {status.running && known(status) ? (
          <span className="coin-amount">
            <XmrMoney xmr={status.spendable} status={status} short />
            {status.locked !== "0" && (
              <span className="muted">{m.coins.shared.plusNotSpendableYet(status.locked, "XMR")}</span>
            )}
            {status.sync === "scanning" && <span className="muted">{m.coins.xmr.stillLooking}</span>}
          </span>
        ) : (
          <span className="coin-amount muted">{status.sync_words}</span>
        )}
      </button>
    </section>
  );
}

/** Send and receive's Receive tab with XMR chosen: a fresh subaddress each
 * time (ADR 0059 #4); the primary address only in Advanced mode. */
export function MoneroReceive({ advanced = false }: { advanced?: boolean }) {
  const m = useMessages();
  const t = m.coins.shared;
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [primary, setPrimary] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const fresh = useCallback(() => {
    setCopied(false);
    setError(null);
    api.xmrReceive().then(setInfo, (e) => setError(errorText(e)));
  }, []);
  useEffect(fresh, [fresh]);
  useEffect(() => {
    if (advanced) api.xmrPrimaryAddress().then(setPrimary, () => undefined);
  }, [advanced]);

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
      <h2>{t.receive("XMR")}</h2>
      <p>{t.giveAddress("XMR")}</p>
      <p className="muted">{m.coins.xmr.receiveNote}</p>
      <p className="muted">{m.coins.xmr.receiveSpendNote}</p>
      <ErrorNote message={error} />
      {info && (
        <>
          <QrCode modules={info.qr} label={t.qrLabel("XMR")} />
          <p className="mono wrap address" aria-label={t.yourAddress("XMR")}>
            {info.address}
          </p>
          <div className="row">
            <button className="primary" onClick={copy}>
              {copied ? t.copied : t.copyAddress}
            </button>
            <button onClick={fresh}>{m.coins.xmr.newAddress}</button>
          </div>
        </>
      )}
      {advanced && info && primary && (
        <p className="muted">
          {fill(m.coins.xmr.mainAddress, {
            address: (
              <span className="mono wrap" aria-label={m.coins.xmr.yourMainAddress}>
                {primary}
              </span>
            ),
          })}
        </p>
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
  priority,
  status,
  busy,
  error,
  onBack,
  onSend,
  onSchedule,
}: {
  preview: XmrSendPreview;
  /** Advanced mode's choice, restated (XMR review #7); none in Simple mode. */
  priority?: XmrPriority;
  status: XmrStatus;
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
            amount: <strong>{preview.amount} XMR</strong>,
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
        <XmrMoney xmr={preview.amount} status={status} size="large" />
      </p>
      <p>
        {fill(m.coins.xmr.youAreSending, {
          amount: <strong>{preview.amount} XMR</strong>,
          address: <span className="mono wrap">{preview.address}</span>,
          fee: `${preview.max_fee} XMR`,
          total: <strong>{preview.total} XMR</strong>,
        })}
      </p>
      <p className="muted">{m.coins.xmr.timing}</p>
      {priority && (
        <p>
          {fill(m.coins.xmr.priorityChosen, {
            speed: (
              <strong>
                {
                  {
                    low: m.coins.xmr.priorityLow,
                    normal: m.coins.xmr.priorityNormal,
                    elevated: m.coins.xmr.priorityElevated,
                  }[priority]
                }
              </strong>
            ),
          })}
        </p>
      )}
      {preview.fee_capped && (
        <p className="note note-warn" role="alert">
          {m.coins.xmr.feeCapped}
        </p>
      )}
      {warning}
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

/** Send and receive's Send tab with XMR chosen. Advanced mode adds the fee
 * priority; Simple mode always sends at Normal and shows nothing of it. */
export function MoneroSend({
  status,
  advanced = false,
}: {
  status: XmrStatus | null;
  advanced?: boolean;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const x = m.coins.xmr;
  const [address, setAddress] = useState("");
  const [amount, setAmount] = useState("");
  const [priority, setPriority] = useState<XmrPriority>("normal");
  const [preview, setPreview] = useState<XmrSendPreview | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [scheduled, setScheduled] = useState<BtcScheduledItem | null>(null);
  const [waiting, setWaiting] = useState<BtcScheduledItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // One round at a time (useOneAtATime): a slow answer never has the
  // next poll's calls sent beside it.
  const refreshRound = useCallback(
    () => Promise.all([api.xmrScheduled().then(setWaiting, () => undefined)]),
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
    const shown = await act(() =>
      api.prepareXmrSend(address, amount, advanced ? priority : "normal"),
    );
    if (shown) setPreview(shown);
  }

  async function send() {
    const id = await act(() => api.confirmXmrSend());
    if (id) {
      setPreview(null);
      setDone(id);
      setAddress("");
      setAmount("");
    }
  }

  async function schedule() {
    if (!preview) return;
    const item = await act(() => api.scheduleXmrSend(preview.address, preview.amount));
    if (item) {
      setPreview(null);
      setScheduled(item);
    }
  }

  async function reviewWaiting(id: number) {
    setDone(null);
    setScheduled(null);
    const shown = await act(() => api.prepareScheduledXmrSend(id));
    if (shown) setPreview(shown);
  }

  if (!status?.running) {
    return (
      <section className="card narrow">
        <h2 className="sr-only">{t.send("XMR")}</h2>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  if (preview) {
    return (
      <Review
        preview={preview}
        priority={advanced ? priority : undefined}
        status={status}
        busy={busy}
        error={error}
        onBack={() => {
          void api.cancelXmrSend();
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
        <section className="card narrow" aria-labelledby="xmr-waiting">
          <h2 id="xmr-waiting">{t.paymentsWaiting("XMR")}</h2>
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
        <h2 className="sr-only">{t.send("XMR")}</h2>
        {known(status) ? (
          <p className="muted">
            {fill(t.canSendUpToLessFee, {
              amount: <XmrMoney xmr={status.spendable} status={status} />,
            })}
          </p>
        ) : (
          <p className="note" role="status">
            {status.sync_words}
          </p>
        )}
        {status.sync === "scanning" && (
          <p className="note" role="status">
            {status.sync_words}
          </p>
        )}
        {status.ring_retry && <RingRetry />}
        {done && (
          <p className="note" role="status">
            {fill(m.coins.xmr.handedToNodes, { txid: <span className="mono">{shorten(done)}</span> })}
          </p>
        )}
        {scheduled && (
          <div className="note" role="status">
            <p>
              {t.scheduled(scheduled.amount, when(scheduled.ready_at), t.paymentsWaiting("XMR"))}
            </p>
            {scheduled.price_note && <p>{scheduled.price_note}</p>}
          </div>
        )}
        <form onSubmit={review}>
          <Field label={t.theirAddress("Monero")}>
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
                XMR
              </span>
            </span>
          </Field>
          {advanced && (
            <fieldset className="choice">
              <legend>{x.priorityLegend}</legend>
              {(
                [
                  ["low", x.priorityLow],
                  ["normal", x.priorityNormal],
                  ["elevated", x.priorityElevated],
                ] as const
              ).map(([value, label]) => (
                <label className="check" key={value}>
                  <input
                    type="radio"
                    name="xmr-priority"
                    checked={priority === value}
                    onChange={() => setPriority(value)}
                  />
                  {label}
                </label>
              ))}
              <span className="field-hint">{x.priorityHint}</span>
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

/** A payment's decoy choice failed: trying again tells the nodes a little
 * more, so it waits for the user (review of XMR stage 3, H-A). */
function RingRetry() {
  const m = useMessages();
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function allow() {
    setError(null);
    try {
      await api.xmrAllowRingRetry();
      setDone(true);
    } catch (err) {
      setError(errorText(err));
    }
  }
  if (done) {
    return (
      <p className="note" role="status">
        {m.coins.xmr.tryAgainNow}
      </p>
    );
  }
  return (
    <div className="note note-warn" role="alert">
      <p>{fill(m.coins.xmr.ringExplain, { failed: <strong>{m.coins.xmr.ringFailed}</strong> })}</p>
      <ErrorNote message={error} />
      <button onClick={allow}>{m.coins.xmr.tryAgain}</button>
    </div>
  );
}

/** A restored wallet's question (ADR 0059 #5): Monero can't tell where this
 * wallet's money starts, so it asks. */
function WhenMade({ onDone }: { onDone: () => void }) {
  const m = useMessages();
  const x = m.coins.xmr;
  const [used, setUsed] = useState<"yes" | "no" | null>(null);
  const [month, setMonth] = useState("2026-10");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function choose(time: number) {
    setBusy(true);
    setError(null);
    try {
      await api.setXmrScanFromDate(time);
      onDone();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  function fromMonth(e: FormEvent) {
    e.preventDefault();
    // Not `m`: that name holds the messages here.
    const ym = /^(\d{4})-(\d{2})$/.exec(month);
    if (!ym) {
      setError(x.chooseMonth);
      return;
    }
    void choose(Date.UTC(Number(ym[1]), Number(ym[2]) - 1, 1) / 1000);
  }

  return (
    <section className="card narrow" aria-labelledby="xmr-when">
      <h2 id="xmr-when">{x.findTitle}</h2>
      <p>{x.findIntro}</p>
      <fieldset className="choice">
        <legend>{x.usedElsewhere}</legend>
        <label className="check">
          <input type="radio" name="xmr-used" checked={used === "yes"} onChange={() => setUsed("yes")} />
          {x.usedYes}
        </label>
        <label className="check">
          <input type="radio" name="xmr-used" checked={used === "no"} onChange={() => setUsed("no")} />
          {x.usedNo}
        </label>
      </fieldset>
      {used === "yes" && (
        <>
          <p className="muted">{x.searchAllNote}</p>
          <button className="primary" onClick={() => choose(0)} disabled={busy}>
            {x.searchEverything}
          </button>
        </>
      )}
      {used === "no" && (
        <form onSubmit={fromMonth}>
          <Field label={x.whenMade}>
            <input type="month" value={month} onChange={(e) => setMonth(e.target.value)} />
          </Field>
          <p className="muted">{x.whenMadeNote}</p>
          <button className="primary" type="submit" disabled={busy}>
            {x.startLooking}
          </button>
        </form>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/** A block too heavy to scan stopped the scan: the user may let it through. */
function HeavyBlock({ height }: { height: number }) {
  const m = useMessages();
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="note note-warn" role="alert">
      <p>{m.coins.xmr.heavyBlock(height)}</p>
      <ErrorNote message={error} />
      <button onClick={() => api.xmrAllowHeavyBlock().catch((e) => setError(errorText(e)))}>
        {m.coins.xmr.letThrough}
      </button>
    </div>
  );
}

/** "about 14 minutes" for `blocks` Monero blocks (about 2 minutes each). */
function blocksTime(blocks: number): string {
  const x = messages().coins.xmr;
  const minutes = Math.max(blocks, 1) * 2;
  if (minutes < 60) return x.aboutMinutes(minutes);
  const hours = Math.round(minutes / 60);
  return x.aboutHours(hours);
}

/** Where a row stands, in plain words; the chain's blocks, never this computer's clock. */
function xmrStateWords(item: XmrHistoryItem): string {
  const t = messages().coins.shared;
  const x = messages().coins.xmr;
  const n = item.confirmations;
  switch (item.state) {
    case "pending":
      return t.notInBlockYet;
    case "confirming":
      return item.outgoing
        ? t.confirming(n, item.needed)
        : x.confirmingIncoming(n, item.needed, blocksTime(item.needed - n));
    case "locked":
      return item.unlock_block !== null
        ? x.lockedUntilBlock(item.unlock_block.toLocaleString("en-US"))
        : item.unlock_time !== null
          ? x.lockedUntilTime(when(item.unlock_time))
          : x.locked;
    default:
      return t.confirmed(n);
  }
}

/** The XMR payments this wallet has found, newest first (from Rust, derived
 * from the scan; nothing here is asked of a node). */
function MoneroHistory({ items, status }: { items: XmrHistoryItem[]; status: XmrStatus }) {
  const m = useMessages();
  const t = m.coins.shared;
  const x = m.coins.xmr;
  return (
    <section className="card" aria-labelledby="xmr-history">
      <h2 id="xmr-history">{t.history("Monero")}</h2>
      {status.sync === "scanning" && (
        <p className="muted">{x.stillLookingHistory}</p>
      )}
      {items.length === 0 ? (
        <p className="muted">{t.noPayments("XMR")}</p>
      ) : (
        <ul className="plain">
          {items.map((item) => {
            const label = !item.outgoing
              ? item.miner
                ? x.miningReward(item.amount)
                : t.received(item.amount, "XMR")
              : item.at_most
                ? x.sendingAtMost(item.amount)
                : t.sent(item.amount, "XMR");
            return (
              <li key={item.txid}>
                <strong>{label}</strong>
                {dollarsShown() && (
                  <span className="muted"> ({btcDollars(item.amount, status.price_usd)})</span>
                )}
                {" · "}
                {xmrStateWords(item)}
                {item.outgoing && item.fee !== null && (
                  <span className="muted">{x.networkFee(item.fee)}</span>
                )}
                {item.outgoing && item.fee === null && !item.at_most && (
                  <span className="muted">{x.feeIncluded}</span>
                )}
                {item.at_most && <span className="muted">{x.someChange}</span>}
                {item.height !== null && (
                  <span className="muted">{t.atBlock(item.height.toLocaleString("en-US"))}</span>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

/** XMR's own page, opened from its line on Home. */
export function Monero({
  status,
  onSend,
  onReceive,
}: {
  status: XmrStatus | null;
  onSend: () => void;
  onReceive: () => void;
}) {
  const m = useMessages();
  const t = m.coins.shared;
  const [asked, setAsked] = useState(false);
  const [history, setHistory] = useState<XmrHistoryItem[]>([]);
  const running = status?.running ?? false;
  useEffect(() => {
    if (!running) return;
    // One round at a time: never a second call beside a slow one.
    const refresh = oneAtATime(() => api.xmrHistory(50).then(setHistory, () => undefined));
    refresh();
    const timer = setInterval(refresh, 3000);
    return () => clearInterval(timer);
  }, [running]);
  if (!status?.running) {
    return (
      <section className="card narrow">
        <h1>Monero</h1>
        <p role="status">{status?.sync_words ?? m.common.starting}</p>
      </section>
    );
  }
  if (status.sync === "needs_start" && !asked) {
    return (
      <>
        <section className="card narrow">
          <h1>Monero</h1>
        </section>
        <WhenMade onDone={() => setAsked(true)} />
      </>
    );
  }
  return (
    <>
      <section className="card">
        <h1>Monero</h1>
        <p className="muted">{t.inYourWallet}</p>
        {known(status) && (
          <>
            <p className="balance">
              <XmrMoney xmr={status.spendable} status={status} size="large" />
            </p>
            <p>{t.canBeSentNow}</p>
            {status.locked !== "0" && (
              <div className="note" role="status">
                <p>
                  <strong>{t.notSpendableYet(`${status.locked} XMR`)}</strong>
                </p>
                <p>{m.coins.xmr.lockedNote}</p>
              </div>
            )}
            {status.waiting > 0 && (
              <p className="note" role="status">
                {m.coins.xmr.onTheirWay(status.waiting)}
              </p>
            )}
          </>
        )}
        <p className={syncClass(status)} role="status">
          {status.sync_words}
        </p>
        {status.heavy_block !== null && <HeavyBlock height={status.heavy_block} />}
        {status.ring_retry && <RingRetry />}
      </section>
      <div className="row">
        <button className="primary" onClick={onSend}>
          {t.send("XMR")}
        </button>
        <button onClick={onReceive}>{t.receive("XMR")}</button>
      </div>
      <MoneroHistory items={history} status={status} />
      <p className="muted">
        Monero {status.network}
        {status.scan_from !== null && m.coins.xmr.lookingFrom(status.scan_from.toLocaleString("en-US"))}
        {dollarsShown() && status.price_usd !== null && t.perCoin(status.price_usd, "XMR")}
        {dollarsShown() && status.price_usd !== null && !status.price_fresh && t.outOfDate}
      </p>
    </>
  );
}

/** Stops copying from a shown secret (ADR 0059: "No clipboard"). */
function noCopy(e: React.ClipboardEvent) {
  e.preventDefault();
}

/** Advanced mode's "Export Monero keys" (ADR 0059, "Export and restore"):
 * the password first, every time; view-only by default; the full export
 * (the 25 words and the spend key) asks again, with a plain warning. On
 * screen only: no copying, screenshots blocked where the computer allows,
 * cleared when this closes or the wallet locks. "Save encrypted" seals it
 * under a password you choose; Rust picks the place. */
export function MoneroExport({ onClose }: { onClose: () => void }) {
  const m = useMessages();
  const x = m.coins.xmr;
  const [full, setFull] = useState(false);
  const [password, setPassword] = useState("");
  const [understood, setUnderstood] = useState(false);
  const [shown, setShown] = useState<XmrExportView | null>(null);
  const [protectedScreen, setProtectedScreen] = useState<boolean | null>(null);
  const [savePassword, setSavePassword] = useState("");
  const [filePassword, setFilePassword] = useState("");
  const [filePassword2, setFilePassword2] = useState("");
  const [saving, setSaving] = useState(false);
  const [cloud, setCloud] = useState(false);
  const [saved, setSaved] = useState<SavedXmrExport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // Screenshots blocked while this is open; lifted when it closes (also
  // when the wallet locks, which closes it).
  useEffect(() => {
    api.setScreenProtected(true).then(setProtectedScreen, () => setProtectedScreen(false));
    return () => {
      void api.setScreenProtected(false).catch(() => undefined);
    };
  }, []);

  // While keys are shown: no printing or saving the page (Ctrl/Cmd+P or S
  // would write them to a PDF or a file in the clear; review, M1).
  useEffect(() => {
    if (!shown) return;
    const block = (e: KeyboardEvent) => {
      const key = e.key.toLowerCase();
      if ((e.ctrlKey || e.metaKey) && (key === "p" || key === "s")) e.preventDefault();
    };
    window.addEventListener("keydown", block, true);
    return () => window.removeEventListener("keydown", block, true);
  }, [shown]);

  function close() {
    setShown(null);
    setPassword("");
    setSavePassword("");
    setFilePassword("");
    setFilePassword2("");
    onClose();
  }

  async function show(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      setShown(await api.xmrExport(password, full));
      setSaved(null);
      // Not kept while the keys are shown: saving asks for it again (L1).
      setPassword("");
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  async function save(allowCloud: boolean) {
    setError(null);
    if (filePassword !== filePassword2) {
      setError(x.filePasswordsDiffer);
      return;
    }
    setBusy(true);
    try {
      const done = await api.saveXmrExport(savePassword, full, filePassword, allowCloud);
      if (done) {
        setSaved(done);
        setSaving(false);
        setCloud(false);
        setSavePassword("");
        setFilePassword("");
        setFilePassword2("");
      }
    } catch (err) {
      const text = errorText(err);
      if (text.includes("synced to the cloud")) setCloud(true);
      setError(text);
    } finally {
      setBusy(false);
    }
  }

  const screenNote =
    protectedScreen === false ? (
      <p className="note note-warn" role="status">
        {x.screenNote}
      </p>
    ) : null;

  if (!shown) {
    return (
      <section className="card narrow" aria-labelledby="xmr-export-heading">
        <h2 id="xmr-export-heading">{x.exportTitle}</h2>
        <p>{x.exportIntro}</p>
        <fieldset className="choice">
          <legend>{x.whatToShow}</legend>
          <label className="check">
            <input type="radio" name="xmr-export" checked={!full} onChange={() => setFull(false)} />
            {x.viewOnly}
          </label>
          <label className="check">
            <input type="radio" name="xmr-export" checked={full} onChange={() => setFull(true)} />
            {x.everything}
          </label>
        </fieldset>
        {full && (
          <div className="note note-warn" role="alert">
            <p>{fill(x.fullWarning, { strong: <strong>{x.fullWarningStrong}</strong> })}</p>
            <label className="check">
              <input
                type="checkbox"
                checked={understood}
                onChange={(e) => setUnderstood(e.target.checked)}
              />
              {x.understood}
            </label>
          </div>
        )}
        {screenNote}
        <form onSubmit={show}>
          <Field label={x.walletPassword}>
            <input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
            />
          </Field>
          <ErrorNote message={error} />
          <div className="row">
            <button type="button" onClick={close} disabled={busy}>
              {x.cancel}
            </button>
            <button
              className="primary"
              type="submit"
              disabled={busy || !password || (full && !understood)}
            >
              {busy ? x.checking : x.show}
            </button>
          </div>
        </form>
      </section>
    );
  }

  return (
    <section
      className="card narrow secret-shown"
      aria-labelledby="xmr-export-shown"
      onCopy={noCopy}
      onCut={noCopy}
      onContextMenu={(e) => e.preventDefault()}
      onDragStart={(e) => e.preventDefault()}
    >
      <h2 id="xmr-export-shown">{shown.words ? x.yourKeys : x.yourViewOnly}</h2>
      {screenNote}
      <dl className="details secret">
        <dt>{x.network}</dt>
        <dd>{shown.network}</dd>
        <dt>{x.mainAddressLabel}</dt>
        <dd className="mono wrap">{shown.address}</dd>
        <dt>{x.restoreHeight}</dt>
        <dd>
          {shown.restore_height !== null
            ? shown.restore_height.toLocaleString("en-US")
            : x.restoreHeightUnknown}
        </dd>
        <dt>{x.privateViewKey}</dt>
        <dd className="mono wrap" aria-label={x.privateViewKey}>
          {shown.view_key}
        </dd>
        {shown.spend_key && (
          <>
            <dt>{x.privateSpendKey}</dt>
            <dd className="mono wrap" aria-label={x.privateSpendKey}>
              {shown.spend_key}
            </dd>
          </>
        )}
      </dl>
      {shown.words && (
        <>
          <h3>{x.seedTitle}</h3>
          <ol className="words" aria-label={x.seedTitle}>
            {shown.words.split(" ").map((word, i) => (
              <li key={i}>{word}</li>
            ))}
          </ol>
          <p className="muted">{x.restoreHelp}</p>
        </>
      )}
      <p className="muted">{x.writeDown}</p>
      {saved && (
        <p className="note" role="status">
          {fill(x.savedTo, { path: <span className="mono wrap">{saved.path}</span> })}
        </p>
      )}
      {saving ? (
        <div className="note">
          <p>{x.choosePassword}</p>
          <Field label={x.walletPassword}>
            <input
              type="password"
              value={savePassword}
              onChange={(e) => setSavePassword(e.target.value)}
              autoComplete="current-password"
            />
          </Field>
          <Field label={x.filePassword}>
            <input
              type="password"
              value={filePassword}
              onChange={(e) => setFilePassword(e.target.value)}
              autoComplete="new-password"
            />
          </Field>
          <Field label={x.filePasswordAgain}>
            <input
              type="password"
              value={filePassword2}
              onChange={(e) => setFilePassword2(e.target.value)}
              autoComplete="new-password"
            />
          </Field>
          <div className="row">
            <button type="button" onClick={() => setSaving(false)} disabled={busy}>
              {x.cancel}
            </button>
            <button
              className="primary"
              onClick={() => save(false)}
              disabled={busy || !savePassword || filePassword.length < 8}
            >
              {x.chooseWhere}
            </button>
            {cloud && (
              <button onClick={() => save(true)} disabled={busy}>
                {x.saveAnyway}
              </button>
            )}
          </div>
        </div>
      ) : (
        <button onClick={() => setSaving(true)}>{x.saveEncrypted}</button>
      )}
      <ErrorNote message={error} />
      <div className="row">
        <button className="primary" onClick={close}>
          {x.doneHide}
        </button>
      </div>
    </section>
  );
}

