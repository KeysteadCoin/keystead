// One transaction in plain words (ADR 0029): what happened, to whom, what it
// cost and where it stands. Read-only. "Final" only once a final checkpoint
// covers its block (finality.md §10); "Confirmed" never claims more.
import { useEffect, useRef, useState } from "react";
import { api, errorText, type TxDetails } from "../api";
import { ErrorNote, Money } from "../components";
import { messages, useMessages } from "../i18n";
import { RawTransaction } from "./RawTransaction";

/** How often the view re-reads, so a confirmation shows up by itself. */
const REFRESH_MS = 2000;

function headline(d: TxDetails): string {
  const t = messages().tools.details;
  const amount = `${d.amount} KSTD`;
  switch (d.kind) {
    case "sent":
      return t.sent(amount);
    case "sent_to_self":
      return d.amount === null ? t.movedToSelfUnknown : t.movedToSelf(amount);
    case "mined":
      return t.mined(amount);
    case "staking_reward":
      return t.stakingReward(amount);
    case "staked":
      return t.staked(amount);
    case "unstaked":
      return t.unstaked(amount);
    default:
      return d.confirmations === 0 ? t.onItsWay(amount) : t.received(amount);
  }
}

/**
 * A payment this wallet made that was still waiting when last seen: if it
 * then disappears, the network dropped it and the wallet took its coins back.
 */
function ownPayment(d: TxDetails | null): boolean {
  return d !== null && (d.kind === "sent" || d.kind === "sent_to_self") && d.confirmations === 0;
}

function Status({ d }: { d: TxDetails }) {
  const t = useMessages().tools.details;
  if (d.confirmations === 0) {
    return (
      <p>
        <span className="badge badge-wait">{t.waitingForConfirmation}</span>{" "}
        {d.kind === "received" ? t.confirmingReceived : t.confirming}
      </p>
    );
  }
  return (
    <>
      <p>
        {/* Never "Confirmed" for money that can't be spent yet, or that the
            stakers may have cancelled (ux-guide.md §1; ADR 0034). */}
        {d.blocks_until_spendable === 0 && !d.possibly_cancelled && d.kind !== "staked" && (
          <>
            <span className="badge">{t.confirmed}</span>{" "}
          </>
        )}
        {d.final && (
          <>
            <span className="badge">{t.final}</span>{" "}
          </>
        )}
        {t.inBlock(d.block)}
        {d.final && t.cantBeReversedSuffix}
      </p>
      {!d.final && d.blocks_until_final !== null && (
        <p className="muted">
          {/* Blocks come about a minute apart. */}
          {t.finalIn(d.blocks_until_final)}
        </p>
      )}
      {d.possibly_cancelled && (
        <p className="note note-warn" role="status">
          <span className="badge badge-wait">{t.possiblyCancelled}</span>{" "}
          {t.possiblyCancelledText}
        </p>
      )}
      {d.blocks_until_spendable > 0 && (
        <p>
          <span className="badge badge-wait">{t.notSpendableYet}</span>{" "}
          {t.spendableIn(d.blocks_until_spendable)}
        </p>
      )}
      {d.kind === "unstaked" && d.blocks_until_spendable > 0 && (
        <p className="muted">
          {t.unstakedUnlock}
        </p>
      )}
    </>
  );
}

export function Details({
  txid,
  advanced,
  onBack,
}: {
  txid: string;
  advanced: boolean;
  onBack: () => void;
}) {
  const m = useMessages();
  const t = m.tools.details;
  const heading = useRef<HTMLHeadingElement>(null);
  const [details, setDetails] = useState<TxDetails | null>(null);
  /** True once the wallet said it has no such transaction. */
  const [gone, setGone] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    let live = true;
    // One read at a time, so an old answer can never land after a newer
    // one (showing "Waiting" again after "Confirmed").
    let reading = false;
    const load = async () => {
      if (reading) return;
      reading = true;
      try {
        const found = await api.transactionDetails(txid);
        if (!live) return;
        setError(null);
        if (found) {
          setDetails(found);
          setGone(false);
        } else setGone(true);
      } catch (err) {
        if (live) setError(errorText(err));
      } finally {
        reading = false;
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), REFRESH_MS);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, [txid]);

  // Esc goes back, from anywhere on the view; focus starts on the heading,
  // once (the parent re-renders every few seconds).
  const back = useRef(onBack);
  back.current = onBack;
  useEffect(() => {
    heading.current?.focus();
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") back.current();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);

  async function copy() {
    try {
      await navigator.clipboard.writeText(txid);
      setCopied(true);
    } catch {
      setError(t.copyFailed);
    }
  }

  // "Copied" is a moment's confirmation, not a lasting state.
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 2000);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const d = details;
  return (
    <section className="card narrow" aria-labelledby="details-heading">
      <h1 id="details-heading" ref={heading} tabIndex={-1}>
        {gone
          ? ownPayment(d)
            ? t.didNotGoThrough
            : t.noLongerShowing
          : d
            ? headline(d)
            : t.loading}
      </h1>
      <ErrorNote message={error} />
      {gone && (
        <p className="note" role="status">
          {d?.kind === "received"
            ? t.receivedGone
            : ownPayment(d)
              ? t.ownPaymentDropped
              : t.notInHistory}
        </p>
      )}
      {d && !gone && (
        <>
          {d.amount !== null && (
            <p className="balance">
              <Money kstd={d.amount} size="large" />
            </p>
          )}
          <Status d={d} />
          {d.kind === "sent_to_self" && (
            <p className="muted">
              {d.amount === null ? t.toSelfPending : t.onlyFeeLeft}
            </p>
          )}
          <dl className="details">
            <div>
              <dt>{t.when}</dt>
              <dd>{new Date(d.time * 1000).toLocaleString()}</dd>
            </div>
            {(d.kind === "sent" || d.kind === "sent_to_self") && (
              <div>
                <dt>{t.to}</dt>
                <dd>
                  {d.recipient ? (
                    <span className="mono wrap" aria-label={t.recipientAddress}>
                      {d.recipient}
                    </span>
                  ) : (
                    t.recipientNotRecorded
                  )}
                </dd>
              </div>
            )}
            {d.kind === "received" && d.paid_to.length > 0 && (
              <div>
                <dt>{t.paidToYourAddress}</dt>
                {d.paid_to.map((address) => (
                  <dd key={address} className="mono wrap">
                    {address}
                  </dd>
                ))}
              </div>
            )}
            {d.fee !== null && (
              <div>
                <dt>{t.networkFee}</dt>
                <dd>
                  <Money kstd={d.fee} />
                </dd>
              </div>
            )}
            {d.kind === "sent" && d.total !== null && (
              <div>
                <dt>{t.totalLeft}</dt>
                <dd>
                  <Money kstd={d.total} />
                </dd>
              </div>
            )}
            {advanced && (
              <>
                <div>
                  <dt>{t.confirmations}</dt>
                  <dd>{d.confirmations}</dd>
                </div>
                <div>
                  <dt>{t.transactionId}</dt>
                  <dd className="mono wrap" aria-label={t.transactionId}>
                    {d.txid}
                  </dd>
                  <dd>
                    <button type="button" onClick={copy}>
                      {copied ? t.copied : t.copyId}
                    </button>
                  </dd>
                </div>
              </>
            )}
          </dl>
          {advanced && <RawTransaction txid={d.txid} />}
        </>
      )}
      <button type="button" onClick={onBack}>
        {m.common.back}
      </button>
    </section>
  );
}
