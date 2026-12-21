// Review and start (selfcustody-swap-review-mock.html): the commit moment.
// The taker's review after Accept on the board, and the maker's matching
// "Someone accepted. Lock your …" confirm on an accept of their offer.
//
// The standard lock windows are fixed (offers.rs `windows`): the first
// lock (the maker's) refunds about 24 hours after it locked, the second
// (the taker's) about 11. Confirm hands over to Rust, which shows its own
// native approval with the exact deadlines; its errors are shown as they
// come.
import { useState } from "react";
import { api, errorText, type OfferAcceptItem, type SwapItem, type SwapOfferItem } from "../../api";
import { useMessages } from "../../i18n";
import { CustodyBadge, Row } from "../soon/common";
import { KeepOpen, Legs } from "./SwapProgress";

type Terms = {
  giveAmount: string;
  give: string;
  getAmount: string;
  get: string;
};

/** The offer's terms from the taker's side (as the board has them). */
function takerTerms(o: SwapOfferItem): Terms {
  return { giveAmount: o.you_pay_amount, give: o.you_pay, getAmount: o.you_get_amount, get: o.you_get };
}

/** The user's own offer, from the maker's side (the board's item is
 * written for a taker, so the sides swap). */
export function makerTerms(o: SwapOfferItem): Terms {
  return { giveAmount: o.you_get_amount, give: o.you_get, getAmount: o.you_pay_amount, get: o.you_pay };
}

function useStart(run: () => Promise<SwapItem>, onStarted: (s: SwapItem) => void) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const start = async () => {
    setBusy(true);
    setError(null);
    try {
      const swap = await run();
      onStarted(swap);
    } catch (e) {
      setError(errorText(e));
      setBusy(false);
    }
  };
  return { busy, error, start };
}

export function TakerReview({ offer, onBack, onStarted }: {
  offer: SwapOfferItem;
  onBack: () => void;
  onStarted: (swap: SwapItem) => void;
}) {
  const t = useMessages().soon.selfSwap;
  const terms = takerTerms(offer);
  const { busy, error, start } = useStart(() => api.acceptSwapOffer(offer.id), onStarted);
  return (
    <div className="sx-page">
      <div className="sx-top">
        <CustodyBadge kind="self" explain={t.custody} />
      </div>
      <div className="sx-card">
        <h2 className="sx-title">{t.reviewTitle}</h2>
        <p className="muted">{t.reviewFrom(offer.maker)}</p>
        <Legs give={`${terms.giveAmount} ${terms.give}`} get={`${terms.getAmount} ${terms.get}`} />
        <p className="sx-rate">{t.rate(offer.rate)}</p>
        <div className="sx-rows">
          <Row label={t.theOther}>
            <span className="mono">{offer.maker}</span> · <Presence online={offer.online} />
          </Row>
          <Row label={t.yourRefundLabel}>{t.after12}</Row>
          <Row label={t.theirRefundLabel}>{t.after24}</Row>
        </div>
        <p className="sx-protect">
          <span aria-hidden="true">{"\u{1F512}"} </span>
          {t.takerProtect(terms.give)}
        </p>
        <KeepOpen deadline={null} text={t.keepOpen} />
        <h3 className="sx-subhead">{t.nextTitle}</h3>
        <ol className="sx-next">
          <li>{t.takerNext1(terms.getAmount, terms.get)}</li>
          <li>{t.takerNext2(terms.giveAmount, terms.give)}</li>
          <li>{t.takerNext3(terms.get)}</li>
        </ol>
        {error && (
          <p className="note note-error" role="alert">
            {error}
          </p>
        )}
        <div className="sx-actions">
          <button type="button" onClick={onBack} disabled={busy}>
            {t.back}
          </button>
          <button type="button" className="primary" onClick={start} disabled={busy}>
            {busy ? t.waitingApproval : t.takerStart}
          </button>
        </div>
        <p className="muted sx-foot">{t.takerFoot}</p>
      </div>
    </div>
  );
}

export function MakerConfirm({ offer, accept, onBack, onStarted }: {
  /** The user's own offer as the board shows it. */
  offer: SwapOfferItem;
  accept: OfferAcceptItem;
  onBack: () => void;
  onStarted: (swap: SwapItem) => void;
}) {
  const t = useMessages().soon.selfSwap;
  const terms = makerTerms(offer);
  const { busy, error, start } = useStart(() => api.confirmSwapAccept(accept.id), onStarted);
  return (
    <div className="sx-page">
      <div className="sx-top">
        <CustodyBadge kind="self" explain={t.custody} />
      </div>
      <div className="sx-card">
        <h2 className="sx-title">{t.makerTitle(terms.give)}</h2>
        <p className="muted">{t.makerSub}</p>
        <Legs give={`${terms.giveAmount} ${terms.give}`} get={`${terms.getAmount} ${terms.get}`} />
        <p className="sx-rate">{t.rate(offer.rate)}</p>
        <div className="sx-rows">
          <Row label={t.yourRefundLabel}>{t.after24}</Row>
          <Row label={t.theirRefundLabel}>{t.after12}</Row>
        </div>
        <p className="muted">{t.acceptLapses(accept.lapses)}</p>
        <p className="sx-protect">
          <span aria-hidden="true">{"\u{1F512}"} </span>
          {t.makerProtect(terms.give)}
        </p>
        <KeepOpen deadline={null} text={t.keepOpen} />
        <h3 className="sx-subhead">{t.nextTitle}</h3>
        <ol className="sx-next">
          <li>{t.makerNext1(terms.giveAmount, terms.give)}</li>
          <li>{t.makerNext2(terms.getAmount, terms.get)}</li>
          <li>{t.makerNext3(terms.get)}</li>
        </ol>
        {!accept.ok && accept.why_not && (
          <p className="note note-warn" role="alert">
            {accept.why_not}
          </p>
        )}
        {error && (
          <p className="note note-error" role="alert">
            {error}
          </p>
        )}
        <div className="sx-actions">
          <button type="button" onClick={onBack} disabled={busy}>
            {t.back}
          </button>
          <button type="button" className="primary" onClick={start} disabled={busy || !accept.ok}>
            {busy ? t.waitingApproval : t.makerStart(terms.giveAmount, terms.give)}
          </button>
        </div>
        <p className="muted sx-foot">{t.makerFoot}</p>
      </div>
    </div>
  );
}

/** Online or offline: a dot and the word, never the colour alone. */
export function Presence({ online }: { online: boolean }) {
  const t = useMessages().soon.selfSwap;
  return (
    <span className={online ? "sx-presence sx-online" : "sx-presence sx-offline"}>
      <span className="sx-presence-dot" aria-hidden="true" />
      {online ? t.online : t.offline}
    </span>
  );
}
