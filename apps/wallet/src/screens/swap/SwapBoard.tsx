// The swap offers board (selfcustody-swap-offers-mock.html): the open
// channel of offers, each read from the viewer's side (they would take
// it). Accept is open only where Rust says it can be (`can_accept`: the
// maker is online, it isn't the user's own, the coin is open here), and
// otherwise says why in Rust's words.
import { useState } from "react";
import type { SwapBoardView, SwapOfferItem } from "../../api";
import { useMessages } from "../../i18n";
import { Chips } from "../soon/common";
import { Presence } from "./SwapReview";

type Direction = "buy" | "sell";
type CoinFilter = "all" | "BTC" | "LTC";

export function SwapBoard({ board, error, onAccept, onPost, onBack }: {
  board: SwapBoardView | undefined;
  error: string | null;
  onAccept: (offer: SwapOfferItem) => void;
  onPost: () => void;
  onBack: () => void;
}) {
  const t = useMessages().soon.selfSwap;
  const [direction, setDirection] = useState<Direction>("buy");
  const [coin, setCoin] = useState<CoinFilter>("all");
  const offers = (board?.offers ?? []).filter(
    (o) => o.maker_gives_kstd === (direction === "buy") && (coin === "all" || o.coin === coin),
  );
  return (
    <div className="sx-page">
      <div className="sx-top">
        <button type="button" onClick={onBack}>
          {t.back}
        </button>
        <button type="button" onClick={onPost} disabled={board ? !board.available : true}>
          {t.postOffer}
        </button>
      </div>
      <div>
        <h2 className="sx-title">{t.boardTitle}</h2>
        <p className="muted">{t.boardSub}</p>
      </div>
      <BoardNotes board={board} error={error} />
      <div className="sx-controls">
        <Chips
          label={t.direction}
          options={[
            ["buy", t.buyKstd],
            ["sell", t.sellKstd],
          ]}
          value={direction}
          onChange={setDirection}
        />
        <Chips
          label={t.coinFilter}
          size="small"
          options={[["all", t.all], "BTC", "LTC"]}
          value={coin}
          onChange={setCoin}
        />
      </div>
      {board === undefined && !error ? (
        <p className="muted">{t.loading}</p>
      ) : offers.length === 0 ? (
        <p className="muted">{t.noOffers}</p>
      ) : (
        <ul className="sx-offers" aria-label={t.offersList}>
          {offers.map((o) => (
            <OfferRow key={o.id} offer={o} onAccept={() => onAccept(o)} />
          ))}
        </ul>
      )}
    </div>
  );
}

/** Why the board can't be used here, and any trouble reading it. */
export function BoardNotes({ board, error }: { board: SwapBoardView | undefined; error: string | null }) {
  return (
    <>
      {board && !board.available && board.note && (
        <p className="note note-warn" role="note">
          {board.note}
        </p>
      )}
      {board?.problem && (
        <p className="note note-warn" role="alert">
          {board.problem}
        </p>
      )}
      {error && (
        <p className="note note-error" role="alert">
          {error}
        </p>
      )}
    </>
  );
}

function OfferRow({ offer: o, onAccept }: { offer: SwapOfferItem; onAccept: () => void }) {
  const t = useMessages().soon.selfSwap;
  const whyId = `sx-why-${o.id}`;
  return (
    <li className={o.can_accept ? "sx-offer" : "sx-offer sx-offer-dim"}>
      <div>
        <p className="sx-offer-get">{t.rowGet(o.you_get_amount, o.you_get)}</p>
        <p className="sx-offer-pay">{t.rowPay(o.you_pay_amount, o.you_pay)}</p>
        <p className="sx-offer-meta">
          <span className="sx-offer-rate">{o.rate}</span>
          <span>{t.ends(o.expires)}</span>
          <span className="mono">{t.makerKey(o.maker)}</span>
          <Presence online={o.online} />
        </p>
      </div>
      <div className="sx-offer-act">
        <span className={`sx-coin sx-coin-${o.coin.toLowerCase()}`}>{o.coin}</span>
        <button
          type="button"
          className="primary"
          disabled={!o.can_accept}
          aria-label={t.acceptOffer(o.you_get_amount, o.you_get)}
          aria-describedby={o.why_not ? whyId : undefined}
          onClick={onAccept}
        >
          {t.accept}
        </button>
        {o.why_not && (
          <p className="sx-why" id={whyId}>
            {o.why_not}
          </p>
        )}
      </div>
    </li>
  );
}
