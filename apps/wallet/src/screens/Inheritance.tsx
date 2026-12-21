// Inheritance plans (ADR 0051): the owner names an heir, who can claim the
// money only if it sits untouched for the chosen wait. Every move is built
// and signed in Rust; this screen sees amounts, public codes and file paths.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorText, type InheritanceInfo, type SendPreview } from "../api";
import { ErrorNote, Field, LoadNote, Money } from "../components";
import { fill, messages, useMessages } from "../i18n";

type Move = "start" | "refresh" | "end" | "leftovers" | "claim" | "unstake";

/** What a confirmation shows: a payment-like move, or an heir's unstake. */
type MovePreview = Pick<SendPreview, "amount" | "fee"> &
  Partial<Pick<SendPreview, "high_fee" | "cancels_dropped">>;

/** One sentence saying exactly what a move does. */
function sentence(move: Move, wait: string | null): string {
  const t = messages().setup.inheritance;
  if (move === "start") {
    return t.startSentence(wait ?? t.wholeWait);
  }
  if (move === "unstake") {
    return t.unstakeSentence(wait ?? t.wholeWait);
  }
  return t.sentences[move];
}

// Each move's title and button are in the catalog: setup.inheritance.titles
// and setup.inheritance.buttons, keyed by Move.

/** The confirmation every move goes through, amount in large type. */
function ConfirmMove({
  move,
  preview,
  wait,
  onDone,
}: {
  move: Move;
  preview: MovePreview;
  wait: string | null;
  onDone: (sent: boolean) => void;
}) {
  const m = useMessages();
  const t = m.setup.inheritance;
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      await api.confirmMove(move);
      onDone(true);
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  }

  async function back() {
    // An unstake is held as a staking move, apart from payments.
    await (move === "unstake" ? api.cancelStaking() : api.cancelSend());
    onDone(false);
  }

  return (
    <div className="card narrow" role="group" aria-label={t.titles[move]}>
      <h2>{t.titles[move]}</h2>
      <p className="balance">
        <Money kstd={preview.amount} size="large" />
      </p>
      <p>{sentence(move, wait)}</p>
      <p>{fill(t.networkFee, { amount: <Money kstd={preview.fee} /> })}</p>
      {preview.high_fee && (
        <p className="note note-warn" role="alert">
          {t.highFee}
        </p>
      )}
      {preview.cancels_dropped && (
        <p className="note">{t.cancelsDropped}</p>
      )}
      {/* An unstake moves nothing out of the wallet, but is approved too (review M4). */}
      <p className="muted">{move === "unstake" ? m.common.approveMoveHint : m.common.approveHint}</p>
      <ErrorNote message={error} />
      <div className="row">
        <button type="button" onClick={back} disabled={busy}>
          {t.goBack}
        </button>
        <button type="button" className="primary" onClick={confirm} disabled={busy}>
          {busy ? t.working : t.buttons[move]}
        </button>
      </div>
    </div>
  );
}

/** Prepares a move and shows its confirmation; reports when finished. */
function useMove(onFinished: () => void) {
  const [pending, setPending] = useState<{
    move: Move;
    preview: MovePreview;
    wait: string | null;
  } | null>(null);
  // Which move failed, so its error shows beside its button.
  const [error, setError] = useState<{ move: Move; text: string } | null>(null);
  const [done, setDone] = useState<string | null>(null);

  async function start(move: Move, prepare: () => Promise<MovePreview>, wait: string | null = null) {
    setError(null);
    setDone(null);
    try {
      setPending({ move, preview: await prepare(), wait });
    } catch (err) {
      setError({ move, text: errorText(err) });
    }
  }

  const view = pending && (
    <ConfirmMove
      move={pending.move}
      preview={pending.preview}
      wait={pending.wait}
      onDone={(sent) => {
        setPending(null);
        if (sent) {
          setDone(messages().setup.inheritance.sent);
        }
        onFinished();
      }}
    />
  );
  return {
    start,
    view,
    error: error?.text ?? null,
    errorMove: error?.move ?? null,
    done,
    busy: pending !== null,
  };
}

/**
 * Home's reminder when the heir's wait is near its end. Checked again each
 * time the wallet scans a new block (`height`), so it appears once a sync
 * catches up and on a wallet left open for weeks.
 */
export function StillHereBanner({ height }: { height: number | null }) {
  const m = useMessages();
  const t = m.setup.inheritance;
  const [info, setInfo] = useState<InheritanceInfo | null>(null);
  const load = useCallback(() => {
    api.inheritanceInfo().then(setInfo, () => setInfo(null));
  }, []);
  useEffect(load, [load, height]);
  const move = useMove(load);
  const plan = info?.plan;
  if (!plan?.refresh_due && !move.view && !move.done) {
    return null;
  }
  return (
    <section className="note note-warn" aria-label={t.reminderLabel}>
      {move.view ?? (
        <>
          {plan?.refresh_due && (
            <>
              <p role="alert">
                {fill(t.restartReminder, {
                  warning: (
                    <strong>
                      {plan.claimable_now
                        ? t.heirCanClaimNow
                        : t.heirCouldClaimIn(
                            plan.days_until_claimable === 0
                              ? t.lessThanADay
                              : t.aboutDays(plan.days_until_claimable),
                          )}
                    </strong>
                  ),
                })}
              </p>
              <button
                type="button"
                className="primary"
                onClick={() => move.start("refresh", api.preparePlanRefresh)}
              >
                {t.buttons.refresh}
              </button>
            </>
          )}
          <ErrorNote message={move.error} />
          {move.done && <p role="status">{move.done}</p>}
        </>
      )}
    </section>
  );
}

function Coverage() {
  const t = useMessages().setup.inheritance;
  return (
    <div>
      <h3>{t.coverageTitle}</h3>
      <ul className="plain" aria-label={t.coverageLabel}>
        <li>{fill(t.coverageKstd, { coin: <strong>{t.coverageKstdName}</strong> })}</li>
        <li>{fill(t.coverageSoon, { coin: <strong>{t.coverageSoonName}</strong> })}</li>
        <li>{fill(t.coverageNever, { coin: <strong>{t.coverageNeverName}</strong> })}</li>
      </ul>
    </div>
  );
}

function Limits() {
  const t = useMessages().setup.inheritance;
  return (
    <div className="note note-warn">
      <p>{t.beforeYouStart}</p>
      <ul>
        <li>{fill(t.onlyStillHere, { warning: <strong>{t.untouchedWarning}</strong> })}</li>
        <li>{t.stakedDuring}</li>
        <li>{t.stakedBefore}</li>
        <li>{t.letterNoSecret}</li>
      </ul>
    </div>
  );
}

function SetUp({
  info,
  error,
  onStart,
}: {
  info: InheritanceInfo;
  error: string | null;
  onStart: (heirCode: string, waitBlocks: number, waitLabel: string) => void;
}) {
  const t = useMessages().setup.inheritance;
  const [code, setCode] = useState("");
  const [wait, setWait] = useState(info.default_wait);

  function review(e: FormEvent) {
    e.preventDefault();
    onStart(code.trim(), wait, info.wait_choices.find((c) => c.blocks === wait)?.label ?? "");
  }

  return (
    <form onSubmit={review}>
      <Limits />
      <Field label={t.heirCode} hint={t.heirCodeHint}>
        <textarea
          rows={2}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          value={code}
          onChange={(e) => setCode(e.target.value)}
        />
      </Field>
      <fieldset className="choice">
        <legend>{t.howLong}</legend>
        {info.wait_choices.map((c) => (
          <label key={c.blocks} className="check">
            <input
              type="radio"
              name="wait"
              checked={wait === c.blocks}
              onChange={() => setWait(c.blocks)}
            />
            {c.label}
          </label>
        ))}
      </fieldset>
      <ErrorNote message={error} />
      <button className="primary" type="submit" disabled={code.trim() === ""}>
        {t.review}
      </button>
    </form>
  );
}

function Letter() {
  const t = useMessages().setup.inheritance;
  const [name, setName] = useState("");
  const [saved, setSaved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      setSaved(await api.writeInheritanceLetter(name));
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  return (
    <form onSubmit={save}>
      <h3>{t.letterTitle}</h3>
      <p className="muted">{t.letterIntro}</p>
      <Field label={t.heirName} hint={t.heirNameHint}>
        <input value={name} maxLength={40} onChange={(e) => setName(e.target.value)} />
      </Field>
      <ErrorNote message={error} />
      {saved && <p role="status">{t.letterSaved(saved)}</p>}
      <button type="submit" disabled={busy || name.trim() === ""}>
        {busy ? t.saving : t.saveLetter}
      </button>
    </form>
  );
}

function HeirSide({ info, reload }: { info: InheritanceInfo; reload: () => void }) {
  const t = useMessages().setup.inheritance;
  const [code, setCode] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [claim, setClaim] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const move = useMove(reload);

  async function show() {
    setError(null);
    try {
      setCode(await api.heirCode());
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function copy() {
    if (!code) return;
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
    } catch {
      setError(messages().setup.inheritance.copyFailed);
    }
  }

  async function add(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      await api.addClaim(claim.trim());
      setClaim("");
      reload();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  if (move.view) {
    return move.view;
  }
  return (
    <div>
      <h3>{t.heirTitle}</h3>
      {info.claims_lost && (
        <p className="note note-warn" role="alert">
          {t.claimsLost}
        </p>
      )}
      <button type="button" onClick={show}>
        {t.showHeirCode}
      </button>
      {code && (
        <div className="note">
          <p>{t.yourHeirCode}</p>
          <p className="mono">{code}</p>
          <button type="button" onClick={copy}>
            {copied ? t.copied : t.copyCode}
          </button>
        </div>
      )}
      <form onSubmit={add}>
        <Field label={t.addInheritance} hint={t.addInheritanceHint}>
          <textarea
            rows={2}
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            value={claim}
            onChange={(e) => setClaim(e.target.value)}
          />
        </Field>
        <button type="submit" disabled={busy || claim.trim() === ""}>
          {busy ? t.lookingForIt : t.add}
        </button>
      </form>
      <ErrorNote message={error ?? move.error} />
      {move.done && <p role="status">{move.done}</p>}
      {info.claims.length > 0 && (
        <ul className="plain" aria-label={t.inheritancesLabel}>
          {info.claims.map((c) => (
            <li key={c.index}>
              <p>
                {fill(t.waiting, {
                  amount: <Money kstd={c.waiting} />,
                  claimable:
                    c.waiting !== "0" && c.days_until_claimable !== null
                      ? (c.can_claim ? t.moreClaimableIn : t.firstClaimableIn)(
                          c.days_until_claimable === 0
                            ? t.lessThanADay
                            : t.aboutDays(c.days_until_claimable),
                        )
                      : null,
                  wait: t.waitLabel(c.wait_label),
                })}
              </p>
              {c.has_stakes && (
                <p className="muted">
                  {fill(t.stakedByOwner, { amount: <Money kstd={c.staked} /> })}
                </p>
              )}
              {c.stakes_ready > 0 && (
                <>
                  <p>{t.stakesReady(c.stakes_ready)}</p>
                  <button
                    type="button"
                    onClick={() =>
                      move.start("unstake", () => api.prepareClaimUnstake(c.index), c.wait_label)
                    }
                  >
                    {t.unstake}
                  </button>
                </>
              )}
              {c.can_claim && (
                <>
                  <p>{fill(t.readyToClaim, { amount: <Money kstd={c.claimable} /> })}</p>
                  <button
                    type="button"
                    className="primary"
                    onClick={() => move.start("claim", () => api.prepareClaim(c.index))}
                  >
                    {t.claim}
                  </button>
                </>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** Settings → Inheritance. */
export function Inheritance() {
  const t = useMessages().setup.inheritance;
  const [info, setInfo] = useState<InheritanceInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [setting, setSetting] = useState(false);
  const load = useCallback(() => {
    setError(null);
    api.inheritanceInfo().then(
      (i) => {
        setInfo(i);
        setError(null);
      },
      (err) => setError(errorText(err)),
    );
  }, []);
  useEffect(load, [load]);
  const move = useMove(() => {
    setSetting(false);
    load();
  });

  const plan = info?.plan ?? null;
  // A move's error shows beside the button that started it.
  const failed = move.errorMove;
  const errorAt =
    failed === "start" && !plan && setting
      ? "setup"
      : (failed === "refresh" || failed === "end") && plan?.confirmed
        ? "plan"
        : failed === "leftovers" && info?.has_leftovers
          ? "leftovers"
          : "top";
  return (
    <section className="card" aria-label={t.title}>
      <h2>{t.title}</h2>
      <p className="muted">{t.intro}</p>
      {info === null && !move.view ? (
        <LoadNote error={error} onRetry={load} />
      ) : (
        <ErrorNote message={error ?? (errorAt === "top" ? move.error : null)} />
      )}
      {move.done && <p role="status">{move.done}</p>}
      {move.view ??
        (info && (
          <>
            {!plan && !setting && (
              <button type="button" className="primary" onClick={() => setSetting(true)}>
                {t.setUp}
              </button>
            )}
            {!plan && setting && (
              <SetUp
                info={info}
                error={errorAt === "setup" ? move.error : null}
                onStart={(code, wait, label) =>
                  move.start("start", () => api.preparePlan(code, wait), label)
                }
              />
            )}
            {plan && !plan.confirmed && (
              <p className="note" role="status">
                {t.beingSetUp}
              </p>
            )}
            {plan && plan.confirmed && (
              <div>
                <p>{fill(t.inThePlan, { amount: <Money kstd={plan.covered} /> })}</p>
                <p>
                  {fill(t.untouchedFor, {
                    wait: <strong>{plan.wait_label}</strong>,
                    later: plan.claimable_now
                      ? t.claimSomeNow
                      : plan.days_until_claimable !== null
                        ? t.firstTakenIn(plan.days_until_claimable)
                        : null,
                  })}
                </p>
                {plan.has_stakes && (
                  <p className="muted">
                    {fill(t.stakedInPlan, {
                      amount: <Money kstd={plan.staked} />,
                      unstakeIn:
                        plan.stake_days_until_claimable !== null
                          ? t.heirUnstakeIn(plan.stake_days_until_claimable)
                          : null,
                    })}
                  </p>
                )}
                {plan.has_uncovered && (
                  <p className="note">
                    {fill(t.outsidePlan, { amount: <Money kstd={plan.uncovered} /> })}
                  </p>
                )}
                {plan.has_uncovered_later && (
                  <p className="note">
                    {fill(t.maturingOutside, { amount: <Money kstd={plan.uncovered_later} /> })}
                  </p>
                )}
                {plan.has_staked_outside && (
                  <p className="note note-warn">
                    {fill(t.stakedOutside, { amount: <Money kstd={plan.staked_outside} /> })}
                  </p>
                )}
                {errorAt === "plan" && <ErrorNote message={move.error} />}
                <div className="row">
                  <button
                    type="button"
                    onClick={() => move.start("refresh", api.preparePlanRefresh)}
                  >
                    {t.buttons.refresh}
                  </button>
                  <button type="button" onClick={() => move.start("end", api.prepareEndPlan)}>
                    {t.buttons.end}
                  </button>
                </div>
                <Letter />
              </div>
            )}
            {info.has_leftovers && (
              <div className="note note-warn">
                <p>{fill(t.leftovers, { amount: <Money kstd={info.leftovers} /> })}</p>
                {errorAt === "leftovers" && <ErrorNote message={move.error} />}
                <button
                  type="button"
                  onClick={() => move.start("leftovers", api.prepareMoveLeftovers)}
                >
                  {t.buttons.leftovers}
                </button>
              </div>
            )}
            <Coverage />
            <HeirSide info={info} reload={load} />
          </>
        ))}
    </section>
  );
}
