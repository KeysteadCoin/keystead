// The staking tab: lock coins, see what is locked, and unlock them again.
import { useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type DelegationPreview,
  type HelperNodeItem,
  type HelperView,
  type StakingInfo,
  type StakingPreview,
} from "../api";
import { ErrorNote, Field, formatAmount, Money } from "../components";
import { fill, messages, useMessages } from "../i18n";
import { useOneAtATime } from "../oneAtATime";
import { HelperEntry, HelperRun } from "./HelperRun";

/** "about 20 minutes" / "about 1 day": blocks arrive about once a minute. */
export function waitText(blocks: number): string {
  const t = messages().earn.stake;
  if (blocks <= 1) return t.aboutAMinute;
  if (blocks < 90) return t.aboutMinutes(blocks);
  // From 20 hours up, say it in days: "about 1 day" reads better than "24 hours".
  if (blocks < 20 * 60) return t.aboutHours(Math.round(blocks / 60));
  const days = Math.round(blocks / 1440);
  return t.aboutDays(days);
}

/** Before the network's staking start (ADR 0036): when it comes, and that staking early is fine. */
export function startText(info: StakingInfo): string {
  const lockBy = Math.max(0, info.voting_starts_at - info.stake_age_blocks);
  return messages().earn.stake.startText(
    info.voting_starts_at.toLocaleString("en-US"),
    waitText(info.blocks_until_voting),
    info.min_voting_stakes,
    lockBy.toLocaleString("en-US"),
    waitText(info.stake_age_blocks),
  );
}

/** What finality signing is doing on this computer, in plain words (finality.md §12). */
export function finalityText(info: StakingInfo): string {
  const t = messages().earn.stake;
  switch (info.finality_signing) {
    case "on":
      return t.finalityOn;
    case "watching":
      return info.finality_long_watch
        ? t.finalityWatchingLong(waitText(info.finality_blocks_until_on))
        : t.finalityWatching(waitText(info.finality_blocks_until_on));
    case "confirming":
      // No seeds pinned in this release: only the groups' path is open.
      if (info.finality_confirming_seeds === null) {
        return t.finalityConfirmingGroups(info.finality_confirming_groups ?? 0);
      }
      // No seed server reachable either: said plainly (ADR 0120).
      return info.finality_seeds_connected === 0
        ? t.finalityNoSeeds(info.finality_confirming_groups ?? 0)
        : t.finalityConfirming(
            info.finality_confirming_groups ?? 0,
            info.finality_confirming_seeds,
          );
    case "conflict":
      return t.finalityConflict;
    case "stopped":
      return t.finalityStopped;
    default:
      return t.finalityOff;
  }
}

export function Stake({
  advanced = false,
  light = false,
  go,
}: {
  advanced?: boolean;
  light?: boolean;
  /** Opens another section (Pools, from "More ways to earn"). */
  go?: (to: "pools") => void;
}) {
  const m = useMessages();
  const t = m.earn.stake;
  const [info, setInfo] = useState<StakingInfo | null>(null);
  /** The stake shown on the right, or "new" for the new-stake form; null
   * picks the first stake, or the form when there is none (prototype). */
  const [selected, setSelected] = useState<string | null>(null);
  const [amount, setAmount] = useState("");
  /** "Name your stake" (ux-guide §4, Earn): optional, local only. */
  const [name, setName] = useState("");
  const [renaming, setRenaming] = useState<string | null>(null);
  const [newName, setNewName] = useState("");
  const [preview, setPreview] = useState<StakingPreview | null>(null);
  const [done, setDone] = useState<StakingPreview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState<string | null>(null);
  /** Helper nodes and who signs each stake's votes (ADR 0075). */
  const [helpers, setHelpers] = useState<HelperView | null>(null);
  /** "Helper node" chosen on the shown stake: the list of helpers is open. */
  const [picking, setPicking] = useState(false);
  const [delegPreview, setDelegPreview] = useState<DelegationPreview | null>(null);

  // One round at a time (useOneAtATime): a slow answer never has the next
  // poll's call sent beside it.
  const infoRounds = useOneAtATime(() =>
    api.stakingInfo().then(setInfo, (e) => setError(errorText(e))),
  );
  const helperRounds = useOneAtATime(() => api.helperNodes().then(setHelpers, () => undefined));
  const refresh = infoRounds.now;
  const refreshHelpers = helperRounds.now;

  useEffect(() => {
    infoRounds.now();
    const timer = setInterval(infoRounds.poll, 2000);
    return () => clearInterval(timer);
  }, [infoRounds]);
  useEffect(() => {
    helperRounds.now();
    const timer = setInterval(helperRounds.poll, 10000);
    return () => clearInterval(timer);
  }, [helperRounds]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  const review = (e: FormEvent) => {
    e.preventDefault();
    void run(async () => setPreview(await api.prepareStake(amount)));
  };
  const reviewUnstake = (id: string) => run(async () => setPreview(await api.prepareUnstake(id)));
  const confirm = () =>
    run(async () => {
      const txid = await api.confirmStaking();
      // The name goes with the transaction that made the stake.
      if (preview?.action === "stake" && name.trim() !== "") {
        await api.setStakeName(txid, name).catch(() => undefined);
      }
      setDone(preview);
      setPreview(null);
      setAmount("");
      setName("");
      refresh();
    });
  const rename = (id: string) =>
    run(async () => {
      await api.setStakeName(id, newName);
      setRenaming(null);
      refresh();
    });
  const back = () => {
    void api.cancelStaking();
    setPreview(null);
    setError(null);
  };
  const reviewDelegation = (id: string, helper: string | null) =>
    run(async () => setDelegPreview(await api.prepareDelegation([id], helper)));
  const confirmDelegation = () =>
    run(async () => {
      await api.confirmDelegation();
      setDelegPreview(null);
      setPicking(false);
      refreshHelpers();
    });
  const backDelegation = () => {
    void api.cancelDelegation();
    setDelegPreview(null);
    setError(null);
  };

  if (delegPreview) {
    const handing = delegPreview.action === "delegate";
    const wait = waitText(delegPreview.blocks_until_effective);
    return (
      <section className="card narrow">
        <h1>{handing ? t.checkDelegate : t.checkRevoke}</h1>
        <p className="balance">
          <Money kstd={delegPreview.amount} size="large" />
        </p>
        <dl className="earn-review-rows">
          {handing && (
            <>
              <dt>{t.rowHelper}</dt>
              <dd>{delegPreview.helper}</dd>
              <dt>{t.commissionLabel}</dt>
              <dd>{t.rowCommission(delegPreview.commission_percent ?? "")}</dd>
            </>
          )}
          <dt>{t.rowTakesEffect}</dt>
          <dd>{t.rowIn(wait)}</dd>
        </dl>
        <p>
          {fill(
            handing
              ? t.delegateConfirm(delegPreview.helper ?? "", delegPreview.commission_percent ?? "", delegPreview.fee, wait)
              : t.revokeConfirm(delegPreview.fee, wait),
            { amount: <strong>{delegPreview.amount} KSTD</strong> },
          )}
        </p>
        <p className="muted">{t.noPasswordNote}</p>
        <p className="muted">{m.common.approveMoveHint}</p>
        <ErrorNote message={error} />
        <div className="row">
          <button onClick={backDelegation} disabled={busy}>
            {t.goBack}
          </button>
          <button className="primary" onClick={confirmDelegation} disabled={busy}>
            {busy ? t.approveInWindow : handing ? t.delegateNow : t.revokeNow}
          </button>
        </div>
      </section>
    );
  }

  if (done) {
    return (
      <section className="card narrow">
        <h1>{done.action === "stake" ? t.staked : t.unlockingStarted}</h1>
        <p className="lead">
          {done.action === "stake"
            ? t.stakedDone(done.amount)
            : t.unlockingDone(done.amount, waitText(done.wait_blocks))}
        </p>
        <button className="primary" onClick={() => setDone(null)}>
          {t.done}
        </button>
      </section>
    );
  }

  if (preview) {
    const staking = preview.action === "stake";
    return (
      <section className="card narrow">
        <h1>{staking ? t.checkStake : t.checkUnstake}</h1>
        <p className="balance">
          <Money kstd={preview.amount} size="large" />
        </p>
        {staking ? (
          <p>
            {/* The unlocking time, not the preview's wait (the stake's age before
                it counts): the same on testnet and mainnet, apart on regtest. */}
            {fill(t.stakeConfirm(preview.fee, waitText(info?.unlock_delay_blocks ?? preview.wait_blocks)), {
              amount: <strong>{preview.amount} KSTD</strong>,
            })}
          </p>
        ) : (
          <p>
            {fill(t.unstakeConfirm(preview.fee, waitText(preview.wait_blocks)), {
              amount: <strong>{preview.amount} KSTD</strong>,
            })}
          </p>
        )}
        <p className="muted">{m.common.approveMoveHint}</p>
        <ErrorNote message={error} />
        <div className="row">
          <button onClick={back} disabled={busy}>
            {t.goBack}
          </button>
          <button className="primary" onClick={confirm} disabled={busy}>
            {busy ? t.approveInWindow : staking ? t.stakeNow : t.unstakeNow}
          </button>
        </div>
      </section>
    );
  }

  const unverified = info?.figures === "nodes" ? t.notVerified : "";
  const stakes = info?.stakes ?? [];
  const current =
    selected === "new" || selected === "helper"
      ? null
      : (stakes.find((st) => st.id === selected) ?? (selected === null ? stakes[0] : null) ?? null);
  const paying = !!info && info.apr_percent !== "" && info.apr_percent !== "0.00";
  const deleg = current && helpers?.available ? helpers.stakes.find((d) => d.id === current.id) : undefined;
  const helperOf = (key: string | null | undefined) =>
    key ? helpers?.helpers.find((h) => h.key === key) : undefined;
  const helperName = (h: HelperNodeItem) => h.name || `${h.key.slice(0, 12)}…`;
  const nameOfKey = (key: string) => {
    const h = helperOf(key);
    return h ? helperName(h) : `${key.slice(0, 12)}…`;
  };
  /** Who votes for stake `id` now: its helper's name, or this computer (the stake list). */
  const earnsByName = (id: string) => {
    const h = helperOf(helpers?.available ? helpers.stakes.find((d) => d.id === id)?.current : null);
    return h ? helperName(h) : t.thisComputer;
  };
  /** The helper signing this stake's votes now, if any. */
  const byHelper = helperOf(deleg?.current);
  const pendingTo = deleg?.pending ?? null;
  const canChange = !!helpers?.available && !!deleg?.delegable;
  const canStake = !light && !(info && !info.can_stake);

  const form = !canStake ? (
    <div className="earn-pane">
      <p className="note note-warn" role="note">
        {t.needsFullNode}
      </p>
      <ErrorNote message={error} />
    </div>
  ) : (
    <form className="earn-pane" onSubmit={review}>
      <h2>{t.howMuch}</h2>
      <p>{t.intro(info ? waitText(info.unlock_delay_blocks) : t.aboutADay)}</p>
      {info && !info.rewards_live && (
        <p className="note note-warn" role="note">
          {t.rewardsOff}
        </p>
      )}
      {info && info.rewards_live && (
        <p className="note" role="note">
          {info.apr_percent === ""
            ? t.rateUnavailable
            : info.blocks_until_voting > 0
              ? startText(info)
              : info.apr_percent === "0.00"
                ? t.paysOnceVoting
                : t.paysAbout(info.apr_percent, unverified)}
        </p>
      )}
      <Field
        label={t.amountLabel}
        hint={info ? t.amountHint(info.min_stake, formatAmount(info.spendable, "short")) : undefined}
      >
        <input inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} />
      </Field>
      <Field label={t.nameLabel} hint={t.nameHint}>
        <input value={name} onChange={(e) => setName(e.target.value)} />
      </Field>
      <ErrorNote message={error} />
      <button className="primary wide" type="submit" disabled={busy || amount === ""}>
        {t.review}
      </button>
    </form>
  );

  // The chosen stake (prototype's right-hand panel): what it is, what it
  // earns, how, and unstaking. Each stake is its own lock on chain, so
  // "add funds" is a new stake (the backend has no top-up).
  const detail = current && (
    <div className="earn-pane">
      <div className="earn-stake-head">
        <h2>{current.name ?? t.stakeFallbackName}</h2>
        <button
          className="small"
          aria-expanded={renaming === current.id}
          onClick={() => {
            setRenaming(renaming === current.id ? null : current.id);
            setNewName(current.name ?? "");
          }}
        >
          {current.name ? t.rename : t.nameIt}
        </button>
      </div>
      {renaming === current.id && (
        <div className="row label-edit">
          <input aria-label={t.stakeName} value={newName} onChange={(e) => setNewName(e.target.value)} />
          <button className="small" onClick={() => rename(current.id)} disabled={busy}>
            {t.saveName}
          </button>
        </div>
      )}
      <div className="earn-tiles">
        <div>
          <span className="muted">{t.amount}</span>
          <strong>{formatAmount(current.amount, "short")} KSTD</strong>
        </div>
        <div>
          <span className="muted">{t.perYear}</span>
          <strong>
            {paying && current.blocks_until_counting === 0
              ? t.perYearAbout(formatAmount(((Number(current.amount) * Number(info!.apr_percent)) / 100).toFixed(2), "short"))
              : t.nothingYet}
          </strong>
        </div>
        <div>
          <span className="muted">{t.earnsBy}</span>
          <strong>{byHelper ? helperName(byHelper) : t.thisComputer}</strong>
        </div>
      </div>
      <h3>{t.howItEarns}</h3>
      <div className="earn-ways" role="group" aria-label={t.howItEarns}>
        <button
          type="button"
          className={`earn-way${!byHelper && !picking ? " earn-way-on" : ""}`}
          aria-pressed={!byHelper && !picking}
          disabled={busy || !canChange}
          onClick={() => {
            setPicking(false);
            if (byHelper && current) void reviewDelegation(current.id, null);
          }}
        >
          <strong>{t.whileOpen}</strong>
          <span className="muted">{t.whileOpenText}</span>
        </button>
        <button
          type="button"
          className={`earn-way${byHelper || picking ? " earn-way-on" : ""}`}
          aria-pressed={!!byHelper || picking}
          disabled={busy || !canChange}
          onClick={() => setPicking(true)}
        >
          <strong>{t.helperNode}</strong>
          <span className="muted">{t.helperNodeText}</span>
        </button>
      </div>
      {helpers && !helpers.available && helpers.reason && <p className="muted">{helpers.reason}</p>}
      {deleg && !deleg.delegable && <p className="muted">{t.notDelegable}</p>}
      {pendingTo && (
        <p className="note" role="status">
          {pendingTo === "revoke"
            ? t.comesBack(waitText(helpers!.blocks_until_boundary))
            : t.movesTo(nameOfKey(pendingTo), waitText(helpers!.blocks_until_boundary))}
        </p>
      )}
      {(picking || byHelper) && canChange && (
        <div className="earn-helpers" role="group" aria-label={t.pickHelper}>
          <p className="muted">{t.pickHelper}</p>
          {helpers!.helpers.length === 0 && <p className="note">{t.noHelpers}</p>}
          {helpers!.helpers.map((h) => {
            const chosen = (pendingTo ?? deleg?.current) === h.key;
            // How close it is to the concentration cap: nearly full steers
            // stake elsewhere (helper-node-ui.md, screen 1).
            const cap = Number(h.cap);
            const used = cap > 0 ? Math.min(100, Math.round((Number(h.claimed) / cap) * 100)) : 100;
            const nearlyFull = used >= 85;
            return (
              <div
                key={h.key}
                className={`earn-helper-card${chosen ? " earn-helper-chosen" : ""}`}
                role="group"
                aria-label={helperName(h)}
              >
                <div className="earn-helper-top">
                  <strong>{helperName(h)}</strong>
                  {h.founder_run && <span className="badge badge-founder">{t.founderRun}</span>}
                  <span className={`badge badge-helper-${h.status.replace(" ", "-")}`}>{t.helperStatus[h.status]}</span>
                  {/* The key beside the name: a name alone can be copied (review L2). */}
                  <span className="muted mono">{h.key.slice(0, 12)}…</span>
                </div>
                <div className="earn-helper-stats">
                  <div>
                    <span className="muted">{t.commissionLabel}</span>
                    <strong>{h.commission_percent}%</strong>
                  </div>
                  <div>
                    <span className="muted">{t.votesCarriedLabel}</span>
                    <strong>
                      {h.seats > 0 ? `${h.carried} / ${h.seats}` : "–"}{" "}
                      <span className="earn-verified" title={t.verifiedTitle}>
                        ✓
                      </span>
                    </strong>
                  </div>
                  <div>
                    <span className="muted">{t.selfStakeLabel}</span>
                    <strong className="mono">{formatAmount(h.self_stake, "short")}</strong>
                  </div>
                </div>
                <div className="earn-helper-cap">
                  <div className="muted">
                    <span>{t.capacityLabel}</span>
                    <span>{nearlyFull ? t.nearlyFull(used) : `${used}%`}</span>
                  </div>
                  <div className={`earn-bar${nearlyFull ? " earn-bar-full" : ""}`} aria-hidden="true">
                    <span style={{ width: `${used}%` }} />
                  </div>
                </div>
                <div className="earn-helper-act">
                  <button
                    type="button"
                    className={chosen ? undefined : "primary"}
                    disabled={busy || chosen || !h.open}
                    onClick={() => current && void reviewDelegation(current.id, h.key)}
                  >
                    {chosen ? t.chosenHelper : !h.open ? t.helperFull : t.delegateTo(helperName(h))}
                  </button>
                </div>
              </div>
            );
          })}
          <p className="muted earn-fine">{t.verifiedNote}</p>
        </div>
      )}
      <p className="muted earn-fine">
        {byHelper ? t.feeLineHelper(byHelper.commission_percent) : t.feeLineOpen}
      </p>
      <button type="button" className="link-button earn-add" onClick={() => setSelected("new")}>
        {t.stakeMore}
      </button>
      {advanced && (
        <p className="muted mono wrap" aria-label={t.stakeDetailsLabel}>
          {t.stakeDetails(current.id, current.locked_at, current.counts_from)}
        </p>
      )}
      <ErrorNote message={error} />
      <div className="earn-unstake">
        <p className="muted">
          {t.unstakeNote(info ? waitText(info.unlock_delay_blocks) : t.aboutADay)}
        </p>
        <button className="danger-quiet" onClick={() => reviewUnstake(current.id)} disabled={busy}>
          {t.unstake}
        </button>
      </div>
    </div>
  );

  return (
    <>
      <h1 tabIndex={-1}>{t.title}</h1>
      <button type="button" className="earn-more" onClick={() => go?.("pools")}>
        <span>{fill(t.moreWays, { label: <strong>{t.moreWaysLabel}</strong> })}</span>
        <span className="soon">{m.earn.comingSoon}</span>
        <span aria-hidden="true">→</span>
      </button>
      {/* The prototype's four figures above the rest (ux-guide §4, Earn). */}
      {info && (
        <dl className="cards earn-figures" aria-label={t.atAGlance}>
          <div className="panel">
            <dt className="muted">{t.stakedFigure}</dt>
            <dd className="summary-figure">{formatAmount(info.staked, "short")} KSTD</dd>
          </div>
          <div className="panel">
            <dt className="muted">{t.available}</dt>
            <dd className="summary-figure">{formatAmount(info.spendable, "short")} KSTD</dd>
          </div>
          <div className="panel">
            <dt className="muted">{t.currentRate}</dt>
            <dd>
              <span className="summary-figure">{paying ? t.rateAYear(info.apr_percent) : t.notPayingYet}</span>
              <span className="muted">
                {paying ? t.changesWithStake(unverified) : t.startsWithVoting}
              </span>
            </dd>
          </div>
          <div className="panel">
            <dt className="muted">{t.earnedSoFar}</dt>
            {info.rewards_earned === "0" ? (
              <dd className="summary-figure">{t.nothingYet}</dd>
            ) : (
              <dd className="summary-figure" aria-label={t.rewardsEarned}>
                {info.rewards_earned} KSTD
              </dd>
            )}
          </div>
        </dl>
      )}

      <section className="earn-split" aria-label={t.yourStakedCoins}>
        <div className="card earn-list">
          <h2>{t.yourStakes}</h2>
          {info && stakes.length > 0 && (
            <p className="note" role="status">
              {!info.can_stake
                ? t.lightNoVotes
                : info.voting_active === null
                  ? t.votingUnknown
                  : info.voting_active
                    ? t.votingOn(info.votes_cast)
                    : info.blocks_until_voting > 0
                      ? startText(info)
                      : t.votingNotStarted(info.min_voting_stakes)}
            </p>
          )}
          {stakes.length === 0 ? (
            <p className="note">{t.nothingStaked}</p>
          ) : (
            <ul className="plain stake-cards">
              {stakes.map((stake) => (
                <li key={stake.id}>
                  <button
                    type="button"
                    className="stake-card"
                    aria-pressed={current?.id === stake.id}
                    onClick={() => setSelected(stake.id)}
                  >
                    <span className="stake-card-top">
                      <strong>{stake.name ?? t.stakeFallbackName}</strong>
                      <span className="stake-amount">{formatAmount(stake.amount, "short")} KSTD</span>
                    </span>
                    <span className="stake-card-bottom">
                      <span className="muted">{earnsByName(stake.id)}</span>
                      <span className={stake.blocks_until_counting > 0 ? "stake-wait" : "stake-on"}>
                        {stake.blocks_until_counting > 0
                          ? t.startsCountingIn(waitText(stake.blocks_until_counting))
                          : t.counting}
                      </span>
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          {canStake && (
            <button
              type="button"
              className="primary wide"
              aria-pressed={current === null && selected !== "helper"}
              onClick={() => setSelected("new")}
            >
              {t.newStake}
            </button>
          )}
          <p className="muted earn-fine">{t.splitNote}</p>
          {!light && <HelperEntry open={() => setSelected("helper")} selected={selected === "helper"} />}

          <h3>{t.unlocking}</h3>
          {!info || info.unlocking_coins.length === 0 ? (
            <p className="note">{t.nothingUnlocking}</p>
          ) : (
            <ul className="history">
              {info.unlocking_coins.map((coin, i) => (
                <li key={i}>
                  <div>
                    <Money kstd={coin.amount} />
                    <span className="badge badge-wait">{t.spendableIn(waitText(coin.blocks_until_spendable))}</span>
                  </div>
                </li>
              ))}
            </ul>
          )}

          <div className="earn-helper">
            <h3>{fill(t.yourHelperNode, { soon: <span className="soon">{m.earn.comingSoon}</span> })}</h3>
            <p className="muted">{t.helperNodeIntro}</p>
            <button type="button" className="wide" disabled title={t.laterVersion}>
              {t.runHelperNode}
            </button>
          </div>
        </div>

        <div className="card earn-detail">{selected === "helper" ? <HelperRun /> : current ? detail : form}</div>
      </section>

      {info && info.burned !== "0" && (
        <div className="note note-warn" role="alert" aria-label={t.burnedLabel}>
          <p>{fill(t.burned, { amount: <Money kstd={info.burned} /> })}</p>
          <p>{t.burnedWhy}</p>
        </div>
      )}

      {/* Finality signing: one line in Simple mode (ux-guide §6); a stop
          because the key signed elsewhere is a burn risk, so it shows in full. */}
      {info && info.can_stake && stakes.length > 0 && (
        <section className="card advanced earn-signing" aria-label={t.finalitySigning}>
          {!advanced ? (
            <>
              {info.finality_signing === "stopped" ? (
                <p className="note note-warn" role="alert">
                  {finalityText(info)}
                </p>
              ) : (
                <p className="note">
                  {info.finality_signing === "on"
                    ? t.signingOn
                    : info.finality_signing === "off"
                      ? t.signingOff
                      : t.signingStarting(finalityText(info))}
                </p>
              )}
              {(info.finality_signing === "stopped" || info.finality_signing === "off") && (
                <p className="muted">{t.changeInAdvanced}</p>
              )}
            </>
          ) : (
            <>
              <p
                className={info.finality_signing === "stopped" ? "note note-warn" : "note"}
                role={info.finality_signing === "stopped" ? "alert" : undefined}
              >
                {finalityText(info)}
              </p>
              {info.finality_signing !== "stopped" && info.finality_signing !== "off" ? (
                <button
                  onClick={() => run(async () => { await api.setFinalitySigning(false); refresh(); })}
                  disabled={busy}
                >
                  {t.stopSigning}
                </button>
              ) : (
                // No in-page step: the app's own window asks next, naming the
                // risk (ADR 0086 item 11).
                <button
                  onClick={() =>
                    run(async () => {
                      await api.setFinalitySigning(true);
                      refresh();
                    })
                  }
                  disabled={busy}
                >
                  {t.signHere}
                </button>
              )}
            </>
          )}
        </section>
      )}
      {advanced && info && (
        <section className="card advanced">
          {info.can_stake && (
          <p className="muted">
            {t.movingSigning}{" "}
            <button
              onClick={() =>
                run(async () => {
                  // False when the user closed the save dialog.
                  if (await api.exportSigningHistory()) {
                    setLoaded(messages().earn.stake.historySaved);
                  }
                })
              }
              disabled={busy}
            >
              {t.saveHistory}
            </button>{" "}
            <button
              onClick={() =>
                run(async () => {
                  const taken = await api.importSigningHistory();
                  if (taken) {
                    setLoaded(messages().earn.stake.historyLoaded(taken.votes, taken.highest_epoch));
                  }
                  refresh();
                })
              }
              disabled={busy}
            >
              {t.loadHistory}
            </button>
            {loaded && (
              <span role="status" aria-label={t.signingHistory}>
                {" "}
                {loaded}
              </span>
            )}
          </p>
          )}
          {info && (
            <ul className="plain muted" aria-label={t.breakdown}>
              <li>
                {fill(t.networkStake, {
                  value:
                    info.network_voting_stake === ""
                      ? t.notAvailable
                      : `${info.network_voting_stake} KSTD${unverified}`,
                  note: info.voting_active === false ? t.startsVotingLater : "",
                })}
              </li>
              <li>
                {fill(t.yearlyRate, {
                  value: info.apr_percent === "" ? t.notAvailable : `${info.apr_percent}%${unverified}`,
                })}
              </li>
              <li>{t.votesSinceOpened(info.votes_cast)}</li>
              <li>{t.stakeTiming(info.stake_age_blocks, info.unlock_delay_blocks)}</li>
            </ul>
          )}
        </section>
      )}
    </>
  );
}
