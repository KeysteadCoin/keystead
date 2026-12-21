// Swap's "Self-custody swap" method (docs/design/self-custody-swap-ui.md):
// two people swap KSTD for BTC or LTC straight between their wallets
// through hash-locked payments; Keystead holds nothing.
//
// Five screens, one showing at a time:
// 1. the panel: Post an offer, Browse offers, the user's own offer (its
//    accepts, each confirmed here), the user's swaps, and the keep-open
//    hold while any swap is open;
// 2. the offers board (SwapBoard);
// 3. Post an offer (PostOffer);
// 4. Review and start: the taker's review, or the maker's confirm
//    (SwapReview);
// 5. one swap's progress (SwapProgress).
//
// Everything is display data from Rust: every action goes through a Rust
// command that shows its own native approval, and Rust's words (status,
// deadline, why_not, problem, errors) are shown as they come, as text.
import { useState } from "react";
import {
  api,
  errorText,
  type MyOffer,
  type OfferAcceptItem,
  type SwapBoardView,
  type SwapItem,
  type SwapOfferItem,
} from "../../api";
import { useMessages } from "../../i18n";
import { BoardNotes, SwapBoard } from "./SwapBoard";
import { PostOffer } from "./PostOffer";
import { MakerConfirm, TakerReview, makerTerms } from "./SwapReview";
import { SwapProgress } from "./SwapProgress";
import { usePoll, type Poll } from "./usePoll";
import "./swap.css";

/** How often the board, the swaps and the hold are asked again. */
const POLL_MS = 5_000;

type View =
  | { kind: "panel" }
  | { kind: "board" }
  | { kind: "post" }
  | { kind: "review"; offer: SwapOfferItem }
  | { kind: "confirm"; accept: OfferAcceptItem }
  | { kind: "progress"; swap: SwapItem };

/** The user's offer is still up (or going up): no second one. */
function offerLive(mine: MyOffer | null | undefined): boolean {
  return mine?.state === "paying" || mine?.state === "posted";
}

export function SelfSwap() {
  const [view, setView] = useState<View>({ kind: "panel" });
  // The board is asked for while a screen that shows it is up.
  const boardShown = view.kind === "panel" || view.kind === "board" || view.kind === "post" || view.kind === "confirm";
  const board = usePoll(() => api.swapBoard(), POLL_MS, null, boardShown);
  const panel = () => {
    setView({ kind: "panel" });
    board.refresh();
  };
  const progress = (swap: SwapItem) => setView({ kind: "progress", swap });

  switch (view.kind) {
    case "board":
      return (
        <SwapBoard
          board={board.data}
          error={board.error}
          onAccept={(offer) => setView({ kind: "review", offer })}
          onPost={() => setView({ kind: "post" })}
          onBack={panel}
        />
      );
    case "post":
      return <PostOffer board={board.data} error={board.error} onBack={panel} onPosted={panel} />;
    case "review":
      return <TakerReview offer={view.offer} onBack={() => setView({ kind: "board" })} onStarted={progress} />;
    case "confirm": {
      const mine = board.data?.mine;
      const accept = mine?.accepts.find((a) => a.id === view.accept.id) ?? view.accept;
      const offer = mine?.offer;
      if (!offer) return <Gone onBack={panel} />;
      return <MakerConfirm offer={offer} accept={accept} onBack={panel} onStarted={progress} />;
    }
    case "progress":
      return <SwapProgress swap={view.swap} onBack={panel} />;
    default:
      return (
        <Panel
          board={board}
          onBrowse={() => setView({ kind: "board" })}
          onPost={() => setView({ kind: "post" })}
          onConfirm={(accept) => setView({ kind: "confirm", accept })}
          onOpen={progress}
        />
      );
  }
}

function Gone({ onBack }: { onBack: () => void }) {
  const t = useMessages().soon.selfSwap;
  return (
    <div className="sx-page">
      <p className="note note-warn">{t.offerGone}</p>
      <div className="sx-top">
        <button type="button" onClick={onBack}>
          {t.back}
        </button>
      </div>
    </div>
  );
}

function Panel({ board, onBrowse, onPost, onConfirm, onOpen }: {
  board: Poll<SwapBoardView>;
  onBrowse: () => void;
  onPost: () => void;
  onConfirm: (accept: OfferAcceptItem) => void;
  onOpen: (swap: SwapItem) => void;
}) {
  const t = useMessages().soon.selfSwap;
  const swaps = usePoll(() => api.swaps(), POLL_MS);
  const hold = usePoll(() => api.swapHold(), POLL_MS);
  const mine = board.data?.mine ?? null;
  const live = offerLive(mine);
  const list = swaps.data ?? [];
  const open = list.filter((s) => s.state === "open");
  const past = list.filter((s) => s.state !== "open");
  const h = hold.data;

  return (
    <div className="sx-page">
      {h && h.open > 0 && (
        <div className="sx-keep sx-hold" role="note">
          <span className="sx-keep-icon" aria-hidden="true">
            ⏱
          </span>
          <div>
            <p className="sx-keep-main">
              {h.until === "until it finishes" ? t.holdFinish(h.open) : t.holdUntil(h.open, h.until)}
            </p>
            <p>{t.holdWhy}</p>
          </div>
        </div>
      )}
      <BoardNotes board={board.data} error={board.error} />
      <div className="sx-panel-actions">
        <button
          type="button"
          className="primary"
          onClick={onBrowse}
          disabled={board.data ? !board.data.available : false}
        >
          {t.browseOffers}
        </button>
        <button
          type="button"
          onClick={onPost}
          disabled={live || (board.data ? !board.data.available : true)}
          aria-describedby={live ? "sx-post-blocked" : undefined}
        >
          {t.postOffer}
        </button>
      </div>
      {live && (
        <p className="muted" id="sx-post-blocked">
          {t.postBlocked}
        </p>
      )}

      {mine && <MyOfferCard mine={mine} onConfirm={onConfirm} onChanged={board.refresh} />}

      <section className="sx-card" aria-labelledby="sx-swaps-title">
        <h2 className="sx-title" id="sx-swaps-title">
          {t.yourSwaps}
        </h2>
        {swaps.error && (
          <p className="note note-error" role="alert">
            {swaps.error}
          </p>
        )}
        {swaps.data === undefined && !swaps.error ? (
          <p className="muted">{t.loading}</p>
        ) : list.length === 0 ? (
          <p className="muted">{t.noSwaps}</p>
        ) : (
          <>
            {open.length > 0 && <SwapList title={t.openSwaps} swaps={open} onOpen={onOpen} />}
            {past.length > 0 && <SwapList title={t.pastSwaps} swaps={past} onOpen={onOpen} />}
          </>
        )}
      </section>
    </div>
  );
}

function SwapList({ title, swaps, onOpen }: { title: string; swaps: SwapItem[]; onOpen: (s: SwapItem) => void }) {
  const t = useMessages().soon.selfSwap;
  return (
    <>
      <h3 className="sx-subhead">{title}</h3>
      <ul className="sx-swaps" aria-label={title}>
        {swaps.map((s) => (
          <li key={s.counter}>
            <button type="button" className={`sx-swap sx-swap-${s.state}`} onClick={() => onOpen(s)}>
              <span className="sx-swap-head">
                <span className="sx-swap-terms">{t.swapRow(s.give_amount, s.give, s.get_amount, s.get)}</span>
                <span className="sx-pill">{t.state[s.state]}</span>
              </span>
              <span className="sx-swap-status">{s.status}</span>
              {s.problem && <span className="sx-swap-problem">{s.problem}</span>}
            </button>
          </li>
        ))}
      </ul>
    </>
  );
}

function MyOfferCard({ mine, onConfirm, onChanged }: {
  mine: MyOffer;
  onConfirm: (accept: OfferAcceptItem) => void;
  onChanged: () => void;
}) {
  const t = useMessages().soon.selfSwap;
  const [sure, setSure] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const terms = mine.offer ? makerTerms(mine.offer) : null;
  const withdrawable = offerLive(mine);

  const withdraw = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.withdrawSwapOffer();
      setSure(false);
      onChanged();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="sx-card" aria-labelledby="sx-mine-title">
      <h2 className="sx-title" id="sx-mine-title">
        {t.yourOffer}
      </h2>
      {terms && (
        <p className="sx-mine-terms">{t.offerTerms(terms.giveAmount, terms.give, terms.getAmount, terms.get)}</p>
      )}
      {mine.offer && <p className="muted">{mine.offer.rate}</p>}
      <p>{mine.status}</p>
      {mine.problem && (
        <p className="note note-warn" role="alert">
          {mine.problem}
        </p>
      )}
      {error && (
        <p className="note note-error" role="alert">
          {error}
        </p>
      )}
      {withdrawable &&
        (sure ? (
          <div className="sx-sure" role="group" aria-label={t.withdraw}>
            <p>{t.withdrawSure}</p>
            <div className="sx-actions">
              <button type="button" onClick={() => setSure(false)} disabled={busy}>
                {t.withdrawKeep}
              </button>
              <button type="button" className="sx-danger" onClick={withdraw} disabled={busy}>
                {busy ? t.withdrawing : t.withdrawYes}
              </button>
            </div>
          </div>
        ) : (
          <button type="button" onClick={() => setSure(true)}>
            {t.withdraw}
          </button>
        ))}
      {mine.state === "posted" && (
        <>
          <h3 className="sx-subhead">{t.acceptsTitle}</h3>
          {mine.accepts.length === 0 ? (
            <p className="muted">{t.noAccepts}</p>
          ) : (
            <ul className="sx-accepts" aria-label={t.acceptsTitle}>
              {mine.accepts.map((a) => (
                <li key={a.id} className="sx-accept">
                  <span>{t.acceptLapses(a.lapses)}</span>
                  {a.ok && mine.offer ? (
                    <button type="button" className="primary" onClick={() => onConfirm(a)}>
                      {t.confirm}
                    </button>
                  ) : (
                    a.why_not && <span className="sx-why">{a.why_not}</span>
                  )}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
    </section>
  );
}
