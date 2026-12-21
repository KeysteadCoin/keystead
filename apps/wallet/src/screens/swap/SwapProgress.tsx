// Swap progress (selfcustody-swap-mock.html): one swap, asked again every
// 5 seconds. Rust's `status` is the main line and `deadline` the keep-open
// banner's time, both shown as they come.
//
// The 4-step ladder (Terms agreed → You locked → They locked → Swapped,
// "They locked" first for the taker, who locks second) is drawn from
// `state` alone, never guessed from the status text: an open swap shows
// "Terms agreed" done and the rest "not yet, or under way", with `status`
// saying exactly where it is; a swapped one shows every step done. A swap
// that ended any other way shows its ending instead of the ladder, so the
// ladder never claims a step that may not have happened.
import type { SwapItem } from "../../api";
import { api } from "../../api";
import { useMessages } from "../../i18n";
import { CustodyBadge } from "../soon/common";
import { usePoll } from "./usePoll";

const POLL_MS = 5_000;

type Mark = "done" | "todo";

export function SwapProgress({ swap: first, onBack }: { swap: SwapItem; onBack: () => void }) {
  const t = useMessages().soon.selfSwap;
  const poll = usePoll(() => api.swapDetail(first.counter), POLL_MS, first.counter);
  // null: Rust no longer has it; keep the last known terms on screen.
  const missing = poll.data === null;
  const swap = poll.data ?? first;
  const open = swap.state === "open";

  const terms = { label: t.stepTerms, mark: "done" as Mark };
  const mark: Mark = swap.state === "swapped" ? "done" : "todo";
  const you = { label: t.stepYou(swap.give_amount, swap.give), mark };
  const them = { label: t.stepThem(swap.get_amount, swap.get), mark };
  const done = { label: t.stepSwapped, mark };
  const steps = swap.role === "maker" ? [terms, you, them, done] : [terms, them, you, done];
  const showLadder = open || swap.state === "swapped";

  return (
    <div className="sx-page">
      <div className="sx-top">
        <button type="button" onClick={onBack}>
          {t.back}
        </button>
        <CustodyBadge kind="self" explain={t.custody} />
      </div>
      <div className="sx-card">
        <h2 className="sx-title">{t.progressTitle(swap.give, swap.get)}</h2>
        <Legs give={`${swap.give_amount} ${swap.give}`} get={`${swap.get_amount} ${swap.get}`} />

        {showLadder && (
          <ol className="sx-ladder" aria-label={t.ladder}>
            {steps.map((s, i) => (
              <li key={i} className={`sx-step sx-step-${s.mark}`}>
                <span className="sx-dot" aria-hidden="true">
                  {s.mark === "done" ? "✓" : i + 1}
                </span>
                <span className="sx-step-text">
                  <span className="sx-step-label">{s.label}</span>{" "}
                  <span className="sx-step-mark">({s.mark === "done" ? t.stepDone : t.stepNotYet})</span>
                </span>
              </li>
            ))}
          </ol>
        )}

        <div className="sx-status" role="status">
          <p className="sx-status-label">{t.whereItStands}</p>
          <p className="sx-status-line">{swap.status}</p>
        </div>

        {open && <KeepOpen deadline={swap.deadline} />}

        {swap.state === "swapped" && (
          <Ending tone="ok" word={t.state.swapped} text={t.endSwapped(swap.get_amount, swap.get)} />
        )}
        {swap.state === "refunded" && (
          <Ending tone="ref" word={t.state.refunded} text={t.endRefunded(swap.give_amount, swap.give)} />
        )}
        {swap.state === "nothing_locked" && <Ending tone="ref" word={t.state.nothing_locked} text={t.endNothing} />}
        {swap.state === "lost" && <Lost swap={swap} />}

        {swap.problem && (
          <div className="note note-warn sx-problem" role="alert">
            <strong>{t.problem}:</strong> {swap.problem}
          </div>
        )}
        {missing && <p className="note note-warn">{t.missing}</p>}
        {poll.error && <p className="note note-error" role="alert">{poll.error}</p>}

        {open && <p className="sx-safe">{t.safe(swap.give_amount, swap.give)}</p>}

        {swap.restored && <p className="muted">{t.restored}</p>}
        <div className="sx-meta">
          <span>{swap.role === "maker" ? t.roleMaker : t.roleTaker}</span>
          <span>{t.started(new Date(swap.created * 1000).toLocaleString())}</span>
        </div>
      </div>
    </div>
  );
}

/** You give → You get, large. */
export function Legs({ give, get }: { give: string; get: string }) {
  const t = useMessages().soon.selfSwap;
  return (
    <div className="sx-legs">
      <div>
        <p className="sx-leg-label">{t.youGive}</p>
        <p className="sx-leg-amount mono">{give}</p>
      </div>
      <span className="sx-arrow" aria-hidden="true">
        →
      </span>
      <div className="sx-leg-right">
        <p className="sx-leg-label">{t.youGet}</p>
        <p className="sx-leg-amount mono">{get}</p>
      </div>
    </div>
  );
}

/** The loud keep-open banner on every swap still in progress. */
export function KeepOpen({ deadline, text }: { deadline: string | null; text?: string }) {
  const t = useMessages().soon.selfSwap;
  return (
    <div className="sx-keep" role="note">
      <span className="sx-keep-icon" aria-hidden="true">
        ⏱
      </span>
      <div>
        {/* Rust's deadline already says "Keep Keystead open until …": it
            leads, with only the risk under it, so the banner never says it
            twice. */}
        {deadline ? (
          <>
            <p className="sx-keep-main">{deadline}</p>
            <p className="sx-keep-deadline">{text ?? t.keepOpenRisk}</p>
          </>
        ) : (
          <p className="sx-keep-main">{text ?? t.keepOpenBanner}</p>
        )}
      </div>
    </div>
  );
}

function Ending({ tone, word, text }: { tone: "ok" | "ref"; word: string; text: string }) {
  return (
    <div className={`sx-ending sx-ending-${tone}`}>
      <span className="sx-pill">{word}</span>
      <p>{text}</p>
    </div>
  );
}

/** `lost`, shown honestly: what happened, and what to do now. */
function Lost({ swap }: { swap: SwapItem }) {
  const t = useMessages().soon.selfSwap;
  return (
    <div className="sx-ending sx-ending-lost" role="alert">
      <span className="sx-pill">{t.state.lost}</span>
      <div>
        <p className="sx-lost-title">{t.lostTitle}</p>
        <p>{t.lostText(`${swap.give_amount} ${swap.give}`, swap.get)}</p>
        <p className="sx-lost-next">{t.lostNext}</p>
        <ul>
          <li>{t.lost1}</li>
          <li>{t.lost2}</li>
          <li>{t.lost3}</li>
          <li>{t.lost4}</li>
        </ul>
      </div>
    </div>
  );
}
