// Run a helper node (owner, 2026-12-09; docs/design/helper-node-ui.md
// Screen 2, helper-create-mock.html, the prototype's Earn screen): the
// always-on expectation first, the register form (no fee, commission left
// empty for the operator to choose, 0-10%), where it runs, then the
// dashboard with chain-verified figures kept apart from what this
// computer's own node reports. Everything that signs is in Rust; the page
// only ever sees the helper's public key.
import { useEffect, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type HelperRecordPreview,
  type HelperSetup,
  type MyHelper,
  type RunsOn,
  type StakingPreview,
} from "../api";
import { ErrorNote, Field, LoadNote } from "../components";
import { useMessages } from "../i18n";
import { useOneAtATime } from "../oneAtATime";
import { waitText } from "./Stake";

function duration(secs: number): string {
  if (secs < 3600) return `${Math.max(1, Math.round(secs / 60))} min`;
  if (secs < 172_800) return `${Math.round(secs / 3600)} h`;
  return `${Math.round(secs / 86_400)} d`;
}

/** The Earn screen's entry: this wallet's helper, or the invitation. */
export function HelperEntry({ open, selected }: { open: () => void; selected: boolean }) {
  const t = useMessages().earn.helperRun;
  const [setup, setSetup] = useState<HelperSetup | null>(null);
  const rounds = useOneAtATime(() => api.helperSetup().then(setSetup, () => undefined));
  useEffect(() => {
    rounds.now();
    const timer = setInterval(rounds.poll, 30_000);
    return () => clearInterval(timer);
  }, [rounds]);
  const mine = setup?.mine;
  return (
    <div className="earn-helper-entry">
      {mine ? (
        <button type="button" className="wide" aria-pressed={selected} onClick={open}>
          <strong>{t.entryTitle}</strong>{" "}
          <span className="muted">{t.entryLine(mine.delegations, t.status(mine.stage))}</span>
        </button>
      ) : (
        <>
          <p className="muted earn-fine">{t.entryPitch}</p>
          <button type="button" className="wide" aria-pressed={selected} onClick={open}>
            {t.entryButton}
          </button>
        </>
      )}
    </div>
  );
}

export function HelperRun() {
  const t = useMessages().earn.helperRun;
  const [setup, setSetup] = useState<HelperSetup | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const rounds = useOneAtATime(() =>
    api.helperSetup().then(
      (s) => {
        setSetup(s);
        setLoadError(null);
      },
      (e) => setLoadError(errorText(e)),
    ),
  );
  useEffect(() => {
    rounds.now();
    const timer = setInterval(rounds.poll, 10_000);
    return () => clearInterval(timer);
  }, [rounds]);

  if (!setup) return <LoadNote error={loadError} onRetry={rounds.now} />;
  return (
    <section aria-label={t.title}>
      <h2>{t.title}</h2>
      {!setup.mine?.registered && <p>{t.intro}</p>}
      {!setup.available ? (
        <p className="note" role="status">
          {setup.opens_at !== null
            ? t.notOpen(setup.opens_at, waitText(Math.ceil((setup.opens_in_secs ?? 0) / 60)))
            : setup.reason}
        </p>
      ) : setup.mine?.registered ? (
        <Dashboard mine={setup.mine} refresh={rounds.now} />
      ) : (
        <Register setup={setup} refresh={rounds.now} />
      )}
    </section>
  );
}

function Register({ setup, refresh }: { setup: HelperSetup; refresh: () => void }) {
  const t = useMessages().earn.helperRun;
  const mine = setup.mine;
  const [name, setName] = useState("");
  // Empty on purpose (owner, 2026-12-09): the operator chooses it.
  const [commission, setCommission] = useState("");
  const [payout, setPayout] = useState("");
  const [stake, setStake] = useState("");
  const [runsOn, setRunsOn] = useState<RunsOn>(mine?.runs_on ?? "this_computer");
  const [password, setPassword] = useState("");
  // Typed twice when the key file is made (helper review L3): a typo would
  // leave a file nobody can open, with the self-stake already locked to it.
  const [password2, setPassword2] = useState("");
  const [stakePreview, setStakePreview] = useState<StakingPreview | null>(null);
  const [recordPreview, setRecordPreview] = useState<HelperRecordPreview | null>(null);
  const [sent, setSent] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.helperPayoutAddress().then((a) => a && setPayout((p) => p || a), () => undefined);
  }, [mine?.stage]);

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
  const unreachable = runsOn === "this_computer" && setup.reachability.reachable === false;
  const staked = mine !== null && mine.stage === "ready to register";

  const lockStake = (e: FormEvent) => {
    e.preventDefault();
    void run(async () => {
      if (runsOn === "server" && password !== password2) throw new Error(t.passwordsDiffer);
      const preview = await api.prepareHelperStake(stake, runsOn, runsOn === "server" ? password : undefined);
      if (preview) setStakePreview(preview);
    });
  };
  const register = (e: FormEvent) => {
    e.preventDefault();
    void run(async () =>
      setRecordPreview(
        await api.prepareHelperRecord("register", {
          name,
          commission,
          payout: payout || undefined,
          password: mine?.runs_on === "server" ? password : undefined,
        }),
      ),
    );
  };

  return (
    <>
      <div className="note" role="note">
        <p>{t.alwaysOn(setup.min_self_stake)}</p>
        <p className="muted">{t.capNote(setup.cap, setup.active_helpers)}</p>
      </div>
      {unreachable && (
        <p className="note note-warn" role="alert">
          {t.unreachable}
        </p>
      )}
      <form onSubmit={staked ? register : lockStake}>
        <Field label={t.nameLabel} hint={t.nameHint}>
          <input value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field label={t.commissionLabel} hint={t.commissionHint}>
          <input
            inputMode="decimal"
            placeholder="0-10"
            value={commission}
            onChange={(e) => setCommission(e.target.value)}
          />
        </Field>
        <Field label={t.payoutLabel} hint={t.payoutHint}>
          <input
            className="mono"
            spellCheck={false}
            autoComplete="off"
            value={payout}
            onChange={(e) => setPayout(e.target.value)}
          />
        </Field>
        {!staked && (
          <>
            <Field label={t.stakeLabel} hint={t.stakeHint(setup.min_self_stake, setup.spendable)}>
              <input inputMode="decimal" value={stake} onChange={(e) => setStake(e.target.value)} />
            </Field>
            <fieldset className="choice">
              <legend>{t.whereLabel}</legend>
              <label className="check">
                <input
                  type="radio"
                  name="helper-where"
                  checked={runsOn === "this_computer"}
                  onChange={() => setRunsOn("this_computer")}
                />
                {t.thisComputer}
              </label>
              <p className="muted">{t.thisComputerNote}</p>
              <label className="check">
                <input
                  type="radio"
                  name="helper-where"
                  checked={runsOn === "server"}
                  onChange={() => setRunsOn("server")}
                />
                {t.server}
              </label>
              <p className="muted">{t.serverNote}</p>
            </fieldset>
          </>
        )}
        {(staked ? mine?.runs_on : runsOn) === "server" && (
          <Field label={t.passwordLabel} hint={t.passwordHint}>
            <input
              type="password"
              autoComplete="new-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
        )}
        {!staked && runsOn === "server" && (
          <Field label={t.passwordAgain}>
            <input
              type="password"
              autoComplete="new-password"
              value={password2}
              onChange={(e) => setPassword2(e.target.value)}
            />
          </Field>
        )}
        <p className="muted">{t.noFee}</p>
        {staked ? (
          <button className="primary" type="submit" disabled={busy}>
            {t.step2}
          </button>
        ) : mine?.stage === "staking" ? (
          <p className="muted">{t.step2Wait}</p>
        ) : (
          <button className="primary" type="submit" disabled={busy}>
            {t.step1}
          </button>
        )}
      </form>
      {stakePreview && (
        <div className="review" role="dialog" aria-label={t.step1}>
          <p>{t.reviewStake(stakePreview.amount, stakePreview.fee)}</p>
          <div className="row">
            <button type="button" onClick={() => setStakePreview(null)}>
              {t.cancel}
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() =>
                run(async () => {
                  await api.confirmStaking();
                  setStakePreview(null);
                  setSent(true);
                  setPassword("");
                  refresh();
                })
              }
            >
              {t.confirm}
            </button>
          </div>
        </div>
      )}
      {recordPreview && (
        <div className="review" role="dialog" aria-label={t.step2}>
          <p>{t.reviewRegister(recordPreview.name || "—", recordPreview.commission_percent ?? "", recordPreview.fee)}</p>
          <div className="row">
            <button type="button" onClick={() => setRecordPreview(null)}>
              {t.cancel}
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() =>
                run(async () => {
                  await api.confirmHelperRecord();
                  setRecordPreview(null);
                  setSent(true);
                  setPassword("");
                  refresh();
                })
              }
            >
              {t.confirm}
            </button>
          </div>
        </div>
      )}
      {sent && (
        <p className="note" role="status">
          {t.sent} {t.startsWhen}
        </p>
      )}
      <ErrorNote message={error} />
    </>
  );
}

function Dashboard({ mine, refresh }: { mine: MyHelper; refresh: () => void }) {
  const t = useMessages().earn.helperRun;
  const [commission, setCommission] = useState("");
  const [password, setPassword] = useState("");
  const [preview, setPreview] = useState<HelperRecordPreview | null>(null);
  const [steps, setSteps] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (mine.runs_on === "server") api.helperServerSteps().then(setSteps, () => undefined);
  }, [mine.runs_on]);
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
  const pw = mine.runs_on === "server" ? password : undefined;
  const yesNo = (v: boolean | null) => (v === null ? t.notKnown : v ? t.yes : t.no);
  return (
    <>
      <p>
        <strong>{mine.name || `${mine.key.slice(0, 12)}…`}</strong> · {t.status(mine.stage)}
      </p>
      <div className="stat-grid">
        <Tile label={t.delegations} value={t.delegationsValue(mine.delegations, mine.delegated)} note={t.verified} />
        <Tile label={t.votes} value={t.votesValue(mine.carried, mine.seats)} note={t.verified} />
        <Tile
          label={t.earned}
          value={mine.commission_earned !== null ? `${mine.commission_earned} KSTD` : t.earnedOutside}
          note={t.verified}
        />
        <Tile label={t.capacity} value={t.capacityValue(mine.claimed, mine.cap)} note={t.verified} />
        <Tile label={t.uptime} value={mine.uptime_secs !== null ? duration(mine.uptime_secs) : "—"} note={t.reported} />
        <Tile
          label={t.hadPeer}
          value={mine.had_peer_percent !== null ? `${mine.had_peer_percent}%` : "—"}
          note={t.reported}
        />
        <Tile label={t.reachableLabel} value={yesNo(mine.reachable)} note={t.reported} />
      </div>
      <p className="muted" role="status">
        {mine.runs_on === "server" ? t.onServer : mine.running_here ? t.runningHere : t.notRunningHere}
      </p>
      {steps && (
        <details>
          <summary>{t.serverSteps}</summary>
          <pre className="mono wrap">{steps}</pre>
        </details>
      )}
      <h3>{t.changeCommission}</h3>
      {mine.commission_percent && <p>{t.commissionNow(mine.commission_percent)}</p>}
      {mine.pending_commission_percent && mine.pending_commission_from !== null && (
        <p className="note">{t.commissionPending(mine.pending_commission_percent, mine.pending_commission_from)}</p>
      )}
      <p className="muted">{t.commissionRule}</p>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void run(async () =>
            setPreview(await api.prepareHelperRecord("update", { commission, password: pw })),
          );
        }}
      >
        <Field label={t.commissionLabel} hint={t.commissionHint}>
          <input inputMode="decimal" placeholder="0-10" value={commission} onChange={(e) => setCommission(e.target.value)} />
        </Field>
        {mine.runs_on === "server" && (
          <Field label={t.passwordLabel}>
            <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} />
          </Field>
        )}
        <div className="row">
          <button type="submit" disabled={busy}>
            {t.changeCommission}
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => run(async () => setPreview(await api.prepareHelperRecord("retire", { password: pw })))}
          >
            {t.retire}
          </button>
        </div>
      </form>
      <p className="muted">{t.retireNote}</p>
      {preview && (
        <div className="review" role="dialog" aria-label={preview.action === "retire" ? t.retire : t.changeCommission}>
          <p>
            {preview.action === "retire"
              ? t.reviewRetire(preview.fee)
              : t.reviewUpdate(preview.commission_percent ?? "", preview.fee)}
          </p>
          {preview.commission_from !== null && <p>{t.commissionFrom(preview.commission_from)}</p>}
          <div className="row">
            <button type="button" onClick={() => setPreview(null)}>
              {t.cancel}
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() =>
                run(async () => {
                  await api.confirmHelperRecord();
                  setPreview(null);
                  setPassword("");
                  setCommission("");
                  refresh();
                })
              }
            >
              {t.confirm}
            </button>
          </div>
        </div>
      )}
      <ErrorNote message={error} />
    </>
  );
}

function Tile({ label, value, note }: { label: string; value: string; note: string }) {
  return (
    <div className="stat">
      <span className="stat-label">{label}</span>
      <span className="stat-value">{value}</span>
      <span className="stat-hint">{note}</span>
    </div>
  );
}
