// Settings: spending safety, display, notifications, chat, connection,
// and the recovery-phrase check-up.
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import {
  api,
  errorText,
  type BtcSettings,
  type LtcSettings,
  type SolSettings,
  type EthSettings,
  type XmrSettings,
  type LimitsInfo,
  type Mode,
  type Overview,
  type Preferences,
  type SafetyInfo,
  type UsdLimitsInfo,
} from "../api";
import { ErrorNote, Field, LoadNote } from "../components";
import { fill, LanguagePicker, messages, useMessages } from "../i18n";
import { oneAtATime } from "../oneAtATime";
import { RelayFields, named, relayLine } from "./Chat";
import { ConnectionChoice, ReachNote } from "./Connection";
import { FamilyRecovery } from "./Family";
import { Inheritance } from "./Inheritance";
import { MoneroExport } from "./Monero";
import { NEVER_ASKS } from "./Notices";
import { TEXT_SIZES } from "./Onboarding";
import { takePendingSettingsTab, UpdatesCard } from "./Updates";

function when(time: number): string {
  return new Date(time * 1000).toLocaleString();
}

/** Choices for a select: the presets, plus the current value if it is not one. */
function options(presets: (string | null)[], current: string | null): (string | null)[] {
  return presets.includes(current) ? presets : [current, ...presets];
}

// A select can only hold strings; "none" stands for null.
const toValue = (v: string | null) => v ?? "none";
const fromValue = (v: string) => (v === "none" ? null : v);

/** One set of limits: its unit, presets and how it is changed. `null` is "none". */
type LimitKind = {
  title: string;
  note: string;
  money: (amount: string) => string;
  limits: (string | null)[];
  large: (string | null)[];
  recommended: { limit: string; large: string };
  change: (limit: string | null, large: string | null, password: string | null) => Promise<number | null>;
  cancel: () => Promise<void>;
};

// One wallet-wide limit in dollars across every coin with a price (ADR 0090
// #11); KSTD keeps its own until it has a market price (ADR 0016 #35).
// Title and note are read when shown, in the language showing then.
const DOLLARS: LimitKind = {
  get title() {
    return messages().settings.limits.dollarsTitle;
  },
  get note() {
    return messages().settings.limits.dollarsNote;
  },
  money: (a) => `$${a}`,
  // wallet-safety.md's options.
  limits: ["500", "1000", "5000", null],
  large: ["50", "100", "200", "500", "1000", null],
  recommended: { limit: "1000", large: "200" },
  change: (limit, large, password) => api.changeUsdSafety(limit, large, password),
  cancel: () => api.cancelUsdSafetyChange(),
};

const KSTD: LimitKind = {
  get title() {
    return messages().settings.limits.kstdTitle;
  },
  get note() {
    return messages().settings.limits.kstdNote;
  },
  money: (a) => `${a} KSTD`,
  limits: ["100", "1000", "5000", null],
  large: ["50", "100", "250", "500", "1000", null],
  recommended: { limit: "1000", large: "100" },
  change: (limit, large, password) => api.changeSafety(limit, large, password),
  cancel: () => api.cancelSafetyChange(),
};

function LimitsForm({
  kind,
  limits,
  onSaved,
}: {
  kind: LimitKind;
  limits: LimitsInfo;
  onSaved: () => void;
}) {
  const m = useMessages();
  const [limit, setLimit] = useState<string | null>(limits.daily_limit);
  const [large, setLarge] = useState<string | null>(limits.large_send);
  // Back to what is in force when this form's own settings change on a
  // reload (a save here), leaving unsaved choices in the other form alone.
  const pendingAt = limits.pending?.effective_at;
  useEffect(() => {
    setLimit(limits.daily_limit);
    setLarge(limits.large_send);
  }, [limits.daily_limit, limits.large_send, pendingAt]);
  const [password, setPassword] = useState("");
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const limitText = (v: string | null) =>
    v === null ? m.settings.limits.noLimit : m.settings.limits.perDay(kind.money(v));
  const largeText = (v: string | null) =>
    v === null ? m.settings.limits.neverWait : m.settings.limits.orMore(kind.money(v));

  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setResult(null);
    try {
      const hadPending = limits.pending != null;
      const at = await kind.change(limit, large, password === "" ? null : password);
      setResult(
        at !== null
          ? m.settings.limits.savedLater(when(at))
          : hadPending
            ? m.settings.limits.savedPendingCancelled
            : m.settings.limits.savedNow,
      );
      onSaved();
    } catch (err) {
      setError(errorText(err));
    }
    // The password is not kept, whether or not saving worked.
    setPassword("");
  }

  async function cancelPending() {
    setError(null);
    try {
      await kind.cancel();
      setResult(m.settings.limits.cancelled);
      onSaved();
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <fieldset className="choice">
      <legend>{kind.title}</legend>
      <ul className="plain">
        <li>
          <strong>{m.settings.limits.sendingLimitLabel}</strong> {limitText(limits.daily_limit)}
          {limits.left_today !== null && (
            <span className="muted"> · {m.settings.limits.leftNow(kind.money(limits.left_today))}</span>
          )}
        </li>
        <li>
          <strong>{m.settings.limits.largeWaitLabel}</strong> {largeText(limits.large_send)}
        </li>
      </ul>
      {limits.pending && (
        <div className="note note-warn" role="status">
          <p>
            {m.settings.limits.pending(
              when(limits.pending.effective_at),
              limitText(limits.pending.daily_limit).toLowerCase(),
              largeText(limits.pending.large_send).toLowerCase(),
            )}
          </p>
          <p>{m.settings.limits.notYou}</p>
          <button type="button" onClick={cancelPending}>
            {m.settings.limits.cancelChange}
          </button>
        </div>
      )}
      <form onSubmit={save}>
        <Field label={m.settings.limits.sendingLimit}>
          <select value={toValue(limit)} onChange={(e) => setLimit(fromValue(e.target.value))}>
            {options(kind.limits, limits.daily_limit).map((v) => (
              <option key={toValue(v)} value={toValue(v)}>
                {v === kind.recommended.limit ? m.settings.limits.recommended(limitText(v)) : limitText(v)}
              </option>
            ))}
          </select>
        </Field>
        <Field label={m.settings.limits.countsAsLarge}>
          <select value={toValue(large)} onChange={(e) => setLarge(fromValue(e.target.value))}>
            {options(kind.large, limits.large_send).map((v) => (
              <option key={toValue(v)} value={toValue(v)}>
                {v === kind.recommended.large ? m.settings.limits.recommended(largeText(v)) : largeText(v)}
              </option>
            ))}
          </select>
        </Field>
        <Field label={m.settings.password} hint={m.settings.limits.passwordHint}>
          <input
            type="password"
            autoComplete="current-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </Field>
        <p className="muted">{kind.note}</p>
        {result && (
          <p className="note" role="status">
            {result}
          </p>
        )}
        <ErrorNote message={error} />
        <button className="primary" type="submit">
          {m.settings.save}
        </button>
      </form>
    </fieldset>
  );
}

/** Fetching prices (ADR 0090 #12): off waits 24 hours and needs the password. */
function PriceFeed({ usd, onSaved }: { usd: UsdLimitsInfo; onSaved: () => void }) {
  const m = useMessages();
  const [password, setPassword] = useState("");
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function turn(on: boolean, e?: FormEvent) {
    e?.preventDefault();
    setError(null);
    setResult(null);
    try {
      const at = await api.setPriceFeed(on, on || password === "" ? null : password);
      setResult(
        at !== null
          ? m.settings.prices.stopsOnUndo(when(at))
          : on
            ? m.settings.prices.fetchedAgain
            : m.settings.saved,
      );
      onSaved();
    } catch (err) {
      setError(errorText(err));
    }
    // The password is not kept, whether or not saving worked.
    setPassword("");
  }

  return (
    <fieldset className="choice">
      <legend>{m.settings.prices.title}</legend>
      <p>
        {usd.price_feed
          ? m.settings.prices.fetched
          : m.settings.prices.notFetched}
      </p>
      <p className="muted">{m.settings.prices.offTakesTime}</p>
      {usd.price_feed_off_at !== null && (
        <div className="note note-warn" role="status">
          <p>{m.settings.prices.stopsOn(when(usd.price_feed_off_at))}</p>
          <p>{m.settings.prices.notYou}</p>
          <button type="button" onClick={() => turn(true)}>
            {m.settings.prices.keepFetching}
          </button>
        </div>
      )}
      {usd.price_feed && usd.price_feed_off_at === null && (
        <form onSubmit={(e) => turn(false, e)}>
          <Field label={m.settings.password}>
            <input
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
          <button type="submit">{m.settings.prices.stop}</button>
        </form>
      )}
      {!usd.price_feed && (
        <button type="button" onClick={() => turn(true)}>
          {m.settings.prices.fetchAgain}
        </button>
      )}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </fieldset>
  );
}

function SpendingSafety() {
  const m = useMessages();
  const [info, setInfo] = useState<SafetyInfo | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    setError(null);
    api.safetyInfo().then(
      (i) => {
        setInfo(i);
        setError(null);
      },
      (e) => setError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  return (
    <section className="card" aria-labelledby="safety-heading">
      <h2 id="safety-heading">{m.settings.spending.title}</h2>
      <p>{m.settings.spending.intro}</p>
      {info?.paused && (
        <p className="note note-warn" role="status">
          {m.settings.spending.paused}{" "}
          {info.paused_until !== null
            ? m.settings.spending.startsOn(when(info.paused_until))
            : m.settings.spending.startsAfterSync}
        </p>
      )}
      {info ? (
        <>
          <LimitsForm kind={DOLLARS} limits={info.usd} onSaved={load} />
          <PriceFeed usd={info.usd} onSaved={load} />
          <LimitsForm kind={KSTD} limits={info} onSaved={load} />
          <ErrorNote message={error} />
        </>
      ) : (
        <LoadNote error={error} onRetry={load} />
      )}
    </section>
  );
}

function Display({
  preferences,
  onChange,
}: {
  preferences: Preferences;
  onChange: (p: Preferences) => void;
}) {
  const m = useMessages();
  return (
    <section className="card" aria-labelledby="display-heading">
      <h2 id="display-heading">{m.settings.display.title}</h2>
      <LanguagePicker id="settings-language" />
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.advanced}
          onChange={(e) => onChange({ ...preferences, advanced: e.target.checked })}
        />
        {m.settings.display.advanced}
      </label>
      <fieldset className="choice choice-pills">
        <legend>{m.settings.display.textSize}</legend>
        <div className="pills">
        {TEXT_SIZES().map((s) => (
          <label key={s.value} className="check">
            <input
              type="radio"
              name="settings-text-size"
              checked={preferences.text_size === s.value}
              onChange={() => onChange({ ...preferences, text_size: s.value })}
            />
            {s.label}
          </label>
        ))}
        </div>
      </fieldset>
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.high_contrast}
          onChange={(e) => onChange({ ...preferences, high_contrast: e.target.checked })}
        />
        {m.settings.display.highContrast}
      </label>
      <fieldset className="choice choice-pills">
        <legend>{m.settings.display.theme}</legend>
        <div className="pills">
        {(
          [
            ["system", m.settings.display.themeSystem],
            ["light", m.settings.display.themeLight],
            ["dark", m.settings.display.themeDark],
          ] as const
        ).map(([value, label]) => (
          <label key={value} className="check">
            <input
              type="radio"
              name="settings-theme"
              checked={(preferences.theme ?? "system") === value}
              onChange={() => onChange({ ...preferences, theme: value })}
            />
            {label}
          </label>
        ))}
        </div>
      </fieldset>
    </section>
  );
}

function NotificationSettings({
  preferences,
  onChange,
}: {
  preferences: Preferences;
  onChange: (p: Preferences) => void;
}) {
  const m = useMessages();
  return (
    <section className="card" aria-labelledby="notifications-heading">
      <h2 id="notifications-heading">{m.settings.notifications.title}</h2>
      <p>{m.settings.notifications.intro}</p>
      <p className="note note-warn">{NEVER_ASKS()}</p>
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.notify_received}
          onChange={(e) => onChange({ ...preferences, notify_received: e.target.checked })}
        />
        {m.settings.notifications.received}
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.notify_rewards}
          onChange={(e) => onChange({ ...preferences, notify_rewards: e.target.checked })}
        />
        {m.settings.notifications.rewards}
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.notify_amounts}
          onChange={(e) => onChange({ ...preferences, notify_amounts: e.target.checked })}
        />
        {m.settings.notifications.amounts}
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={preferences.notify_chat}
          onChange={(e) => onChange({ ...preferences, notify_chat: e.target.checked })}
        />
        {m.settings.notifications.chat}
      </label>
      <label className="check">
        <input type="checkbox" checked disabled />
        {m.settings.notifications.security}
      </label>
    </section>
  );
}

function ChatSettings({ advanced }: { advanced: boolean }) {
  const m = useMessages();
  const [ready, setReady] = useState<boolean | null>(null);
  const [name, setName] = useState("");
  const [relays, setRelays] = useState<string[]>([]);
  /** What is saved, for the one-line summary; `relays` is being edited. */
  const [savedRelays, setSavedRelays] = useState<string[]>([]);
  const [project, setProject] = useState<string[]>([]);
  const [backedUp, setBackedUp] = useState<number | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Loading failed: said as such, with a retry, never as "not set up".
  const [loadError, setLoadError] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoadError(null);
    api.chatStatus().then(
      (status) => {
        setReady(status.ready);
        setName(status.name);
        setRelays(status.relays);
        setSavedRelays(status.relays);
        setProject(status.project_relays);
        setBackedUp(status.backed_up);
      },
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function save(what: string, action: () => Promise<void>) {
    setSaved(null);
    setError(null);
    try {
      await action();
      setSaved(what);
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <section className="card" aria-labelledby="chat-settings-heading">
      <h2 id="chat-settings-heading">{m.settings.chat.title}</h2>
      {ready === null ? (
        <LoadNote error={loadError} onRetry={load} />
      ) : !ready ? (
        <p>{m.settings.chat.notSetUp}</p>
      ) : (
        <>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void save(m.settings.chat.nameSaved, () => api.chatSetName(name));
            }}
          >
            <Field label={m.settings.chat.nameLabel} hint={m.settings.chat.nameHint}>
              <input value={name} onChange={(e) => setName(e.target.value)} />
            </Field>
            <button type="submit">{m.settings.chat.saveName}</button>
          </form>
          {/* Simple mode: one line; the relays themselves in Advanced
              (ADR 0094). With none yet, the boxes show anyway. */}
          {!advanced && savedRelays.length > 0 ? (
            <>
              <h3>{m.settings.chat.relays}</h3>
              <p>{relayLine(savedRelays, project)}</p>
              <p className="muted">{m.settings.turnOnAdvanced}</p>
            </>
          ) : (
            <form
              onSubmit={(e) => {
                e.preventDefault();
                const next = named(relays);
                void save(m.settings.chat.relaysSaved, async () => {
                  await api.chatSetRelays(next);
                  setSavedRelays(next);
                });
              }}
            >
              <h3>{m.settings.chat.relays}</h3>
              <p className="muted">{m.chat.relaysExplained}</p>
              <RelayFields value={relays} onChange={setRelays} project={project} />
              <button type="submit">{m.settings.chat.saveRelays}</button>
            </form>
          )}
          <p className="muted">
            {backedUp === null
              ? m.settings.chat.backupPending
              : m.settings.chat.backedUpAt(when(backedUp))}
          </p>
          {saved && (
            <p className="note note-ok" role="status">
              {saved}
            </p>
          )}
        </>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/** Simple mode's one line about the connection (ux-guide §6). */
function connectedLine(o: Overview): string {
  const m = messages().settings.connection;
  if (o.connection === "offline") return m.offline;
  const nodes = m.connectedTo(o.peers);
  switch (o.connection) {
    case "syncing":
      return m.syncing(nodes);
    case "stuck":
      return m.stuck(nodes);
    default:
      return m.upToDate(nodes);
  }
}

/** Simple mode: one status line; the choices are Advanced mode's (ux-guide §4, §6). */
function ConnectionLine() {
  const m = useMessages();
  const [overview, setOverview] = useState<Overview | null>(null);
  useEffect(() => {
    let live = true;
    // One round at a time: never a second call beside a slow one.
    const load = oneAtATime(() =>
      api.overview().then((o) => live && setOverview(o), () => undefined),
    );
    load();
    const timer = setInterval(load, 5000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);
  return (
    <section className="card" aria-labelledby="connection-heading">
      <h2 id="connection-heading">{m.settings.connection.title}</h2>
      <p>{overview ? connectedLine(overview) : m.settings.connection.checking}</p>
      <ReachNote />
      <p className="muted">{m.settings.connection.turnOnAdvanced}</p>
    </section>
  );
}

function Connection({ running }: { running: Mode }) {
  const m = useMessages();
  return (
    <section className="card" aria-labelledby="connection-heading">
      <h2 id="connection-heading">{m.settings.connection.title}</h2>
      <p>
        {fill(m.settings.connection.runningNow, {
          mode: (
            <strong>
              {running === "light" ? m.settings.connection.light : m.settings.connection.full}
            </strong>
          ),
        })}
      </p>
      <ReachNote />
      <ConnectionChoice running={running} showStats />
    </section>
  );
}

function Security() {
  const m = useMessages();
  const [checkedAt, setCheckedAt] = useState<number | null>(null);
  // Not "never" before the answer is in (owner report on 0.2.2).
  const [loaded, setLoaded] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [step, setStep] = useState<"idle" | "password" | "words" | "passed">("idle");
  const [password, setPassword] = useState("");
  const [positions, setPositions] = useState<number[]>([]);
  const [answers, setAnswers] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoadError(null);
    api.safetyInfo().then(
      (i) => {
        setCheckedAt(i.phrase_checked_at);
        setLoaded(true);
      },
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);
  // Each start, stop and leaving the screen moves this on: a start that
  // finishes after the user stopped or left cancels again, since the
  // first cancel may have run before Rust began the check-up.
  const attempt = useRef(0);
  // Leaving the screen ends a check-up, so the phrase leaves memory.
  useEffect(
    () => () => {
      attempt.current += 1;
      void api.cancelCheckup().catch(() => undefined);
    },
    [],
  );

  async function start(e: FormEvent) {
    e.preventDefault();
    setError(null);
    const mine = ++attempt.current;
    try {
      const asked = await api.startCheckup(password);
      if (attempt.current !== mine) {
        void api.cancelCheckup().catch(() => undefined);
        return;
      }
      setPassword("");
      setPositions(asked);
      setAnswers(asked.map(() => ""));
      setStep("words");
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function check(e: FormEvent) {
    e.preventDefault();
    setError(null);
    try {
      if (await api.finishCheckup(answers)) {
        setAnswers([]);
        setStep("passed");
        load();
      } else {
        setError(m.settings.security.noMatch);
      }
    } catch (err) {
      setError(errorText(err));
    }
  }

  function stop() {
    attempt.current += 1;
    void api.cancelCheckup().catch(() => undefined);
    setStep("idle");
    setPassword("");
    setAnswers([]);
    setError(null);
  }

  return (
    <section className="card" aria-labelledby="security-heading">
      <h2 id="security-heading">{m.settings.security.title}</h2>
      <p className="note note-warn">{m.settings.security.neverAsks}</p>
      <div className="set-row">
        <div>
          <strong>{m.settings.security.checkup}</strong>
          {loaded ? (
            <span className="muted">
              {m.settings.security.lastChecked(
                checkedAt === null
                  ? m.settings.security.never
                  : new Date(checkedAt * 1000).toLocaleDateString(),
              )}
            </span>
          ) : (
            <LoadNote error={loadError} onRetry={load} />
          )}
        </div>
        {step === "idle" && (
          <button type="button" className="primary" onClick={() => setStep("password")}>
            {m.settings.security.checkWords}
          </button>
        )}
      </div>
      {step === "password" && (
        <form onSubmit={start}>
          <p>{m.settings.security.passwordIntro}</p>
          <Field label={m.settings.security.yourPassword}>
            <input
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
          <ErrorNote message={error} />
          <div className="row">
            <button type="button" onClick={stop}>
              {m.settings.cancel}
            </button>
            <button className="primary" type="submit" disabled={password === ""}>
              {m.settings.security.continue}
            </button>
          </div>
        </form>
      )}
      {step === "words" && (
        <form onSubmit={check}>
          {positions.map((position, i) => (
            <Field key={position} label={m.settings.security.wordNumber(position)}>
              <input
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                value={answers[i] ?? ""}
                onChange={(e) =>
                  setAnswers(answers.map((a, j) => (j === i ? e.target.value : a)))
                }
              />
            </Field>
          ))}
          <ErrorNote message={error} />
          <div className="row">
            <button type="button" onClick={stop}>
              {m.settings.cancel}
            </button>
            <button className="primary" type="submit">
              {m.settings.security.check}
            </button>
          </div>
        </form>
      )}
      {step === "passed" && (
        <p className="note" role="status">
          {m.settings.security.passed}
        </p>
      )}
    </section>
  );
}

/** Changing the password (wallet-safety.md): the current one first. The
 * recovery words don't change; the password only protects this computer. */
function PasswordChange() {
  const m = useMessages();
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const [busy, setBusy] = useState(false);

  function reset() {
    setCurrent("");
    setNext("");
    setAgain("");
    setError(null);
  }

  async function change(e: FormEvent) {
    e.preventDefault();
    setError(null);
    if (next.length < 8) return setError(m.settings.passwordChange.tooShort);
    if (next !== again) return setError(m.settings.passwordChange.differ);
    setBusy(true);
    try {
      await api.changePassword(current, next);
      reset();
      setOpen(false);
      setDone(true);
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  return (
    <section className="card" aria-labelledby="password-heading">
      <h2 id="password-heading">{m.settings.passwordChange.title}</h2>
      <div className="set-row">
        <div>
          <strong>{m.settings.password}</strong>
          <span className="muted">{m.settings.passwordChange.about}</span>
        </div>
        {!open && (
          <button
            type="button"
            onClick={() => {
              setDone(false);
              setOpen(true);
            }}
          >
            {m.settings.passwordChange.change}
          </button>
        )}
      </div>
      {done && (
        <p className="note note-ok" role="status">
          {m.settings.passwordChange.done}
        </p>
      )}
      {!open ? null : (
        <form onSubmit={change}>
          <Field label={m.settings.passwordChange.current}>
            <input
              type="password"
              autoComplete="current-password"
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
            />
          </Field>
          <Field label={m.settings.passwordChange.new}>
            <input
              type="password"
              autoComplete="new-password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
            />
          </Field>
          <Field label={m.settings.passwordChange.again}>
            <input
              type="password"
              autoComplete="new-password"
              value={again}
              onChange={(e) => setAgain(e.target.value)}
            />
          </Field>
          <ErrorNote message={error} />
          <div className="row">
            <button
              type="button"
              onClick={() => {
                reset();
                setOpen(false);
              }}
            >
              {m.settings.cancel}
            </button>
            <button className="primary" type="submit" disabled={busy || current === ""}>
              {m.settings.passwordChange.change}
            </button>
          </div>
        </form>
      )}
    </section>
  );
}

/**
 * Bitcoin in this wallet (ADR 0090 #2, #6): Advanced mode, test networks
 * only. Rust refuses it on mainnet whatever is asked here.
 */
function BitcoinSettings() {
  const m = useMessages();
  const [settings, setSettings] = useState<BtcSettings | null>(null);
  // Unknown until the status answers: shown as loading meanwhile, not hidden.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Turning Bitcoin off asks for the password first (ADR 0093).
  const [turningOff, setTurningOff] = useState(false);
  const [password, setPassword] = useState("");

  const load = useCallback(() => {
    setLoadError(null);
    api.btcSettings().then(setSettings, (e) => setLoadError(errorText(e)));
    api.btcStatus().then(
      (s) => setAvailable(s.available),
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function change(next: BtcSettings, pass: string | null = null) {
    setError(null);
    setResult(null);
    try {
      setSettings(await api.setBtcSettings(next, pass));
      setResult(m.settings.saved);
      setTurningOff(false);
    } catch (err) {
      setError(errorText(err));
    }
    // The password is not kept, whether or not saving worked.
    setPassword("");
  }

  if (available === false) return null;
  return (
    <section className="card" aria-labelledby="btc-settings-heading">
      <h2 id="btc-settings-heading">{m.settings.bitcoin.title}</h2>
      <p>{m.settings.bitcoin.intro}</p>
      {!settings || available === null ? (
        <LoadNote error={loadError} onRetry={load} />
      ) : (
        <>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.enabled}
              onChange={(e) => {
                if (e.target.checked) {
                  setTurningOff(false);
                  change({ ...settings, enabled: true });
                } else {
                  setError(null);
                  setResult(null);
                  setTurningOff(true);
                }
              }}
            />
            {m.settings.bitcoin.use}
          </label>
          {turningOff && (
            <form
              onSubmit={(e) => {
                e.preventDefault();
                change({ ...settings, enabled: false }, password === "" ? null : password);
              }}
            >
              <p className="muted">{m.settings.bitcoin.offNeedsPassword}</p>
              <Field label={m.settings.password}>
                <input
                  type="password"
                  autoComplete="current-password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                />
              </Field>
              <div className="row">
                <button
                  type="button"
                  onClick={() => {
                    setTurningOff(false);
                    setPassword("");
                  }}
                >
                  {m.settings.bitcoin.keepOn}
                </button>
                <button type="submit">{m.settings.bitcoin.turnOff}</button>
              </div>
            </form>
          )}
          <label className="check">
            <input
              type="checkbox"
              checked={settings.keep_in_tray}
              onChange={(e) => change({ ...settings, keep_in_tray: e.target.checked })}
            />
            {m.settings.bitcoin.tray}
          </label>
          <p className="muted">{m.settings.bitcoin.trayNote}</p>
        </>
      )}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/**
 * Litecoin in this wallet (phase 8 L4): Advanced mode, test networks only,
 * like Bitcoin. Turning it off asks for the password first, as Bitcoin
 * does (owner, 2026-11-26): Litecoin swaps depend on it too.
 */
function LitecoinSettings() {
  const m = useMessages();
  const [settings, setSettings] = useState<LtcSettings | null>(null);
  // Unknown until the status answers: shown as loading meanwhile, not hidden.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [turningOff, setTurningOff] = useState(false);
  const [password, setPassword] = useState("");

  const load = useCallback(() => {
    setLoadError(null);
    api.ltcSettings().then(setSettings, (e) => setLoadError(errorText(e)));
    api.ltcStatus().then(
      (s) => setAvailable(s.available),
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function change(next: LtcSettings, pass: string | null = null) {
    setError(null);
    setResult(null);
    try {
      setSettings(await api.setLtcSettings(next, pass));
      setResult(m.settings.saved);
      setTurningOff(false);
    } catch (err) {
      setError(errorText(err));
    }
    // The password is not kept, whether or not saving worked.
    setPassword("");
  }

  if (available === false) return null;
  return (
    <section className="card" aria-labelledby="ltc-settings-heading">
      <h2 id="ltc-settings-heading">{m.settings.litecoin.title}</h2>
      <p>{m.settings.litecoin.intro}</p>
      {!settings || available === null ? (
        <LoadNote error={loadError} onRetry={load} />
      ) : (
        <>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.enabled}
              onChange={(e) => {
                if (e.target.checked) {
                  setTurningOff(false);
                  change({ enabled: true });
                } else {
                  setError(null);
                  setResult(null);
                  setTurningOff(true);
                }
              }}
            />
            {m.settings.litecoin.use}
          </label>
          {turningOff && (
            <form
              onSubmit={(e) => {
                e.preventDefault();
                change({ enabled: false }, password === "" ? null : password);
              }}
            >
              <p className="muted">{m.settings.litecoin.offNeedsPassword}</p>
              <Field label={m.settings.password}>
                <input
                  type="password"
                  autoComplete="current-password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                />
              </Field>
              <div className="row">
                <button
                  type="button"
                  onClick={() => {
                    setTurningOff(false);
                    setPassword("");
                  }}
                >
                  {m.settings.litecoin.keepOn}
                </button>
                <button type="submit">{m.settings.litecoin.turnOff}</button>
              </div>
            </form>
          )}
        </>
      )}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/**
 * SOL in this wallet (phase 8 S2): Advanced mode, devnet only. Rust refuses
 * it on mainnet whatever is asked here.
 */
function SolanaSettings() {
  const m = useMessages();
  const [settings, setSettings] = useState<SolSettings | null>(null);
  // Unknown until the status answers: shown as loading meanwhile, not hidden.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoadError(null);
    api.solSettings().then(setSettings, (e) => setLoadError(errorText(e)));
    api.solStatus().then(
      (s) => setAvailable(s.available),
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function change(next: SolSettings) {
    setError(null);
    setResult(null);
    try {
      setSettings(await api.setSolSettings(next));
      setResult(m.settings.saved);
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (available === false) return null;
  return (
    <section className="card" aria-labelledby="sol-settings-heading">
      <h2 id="sol-settings-heading">{m.settings.solana.title}</h2>
      <p>{m.settings.solana.intro}</p>
      <p className="muted">{m.settings.solana.privacy}</p>
      {!settings || available === null ? (
        <LoadNote error={loadError} onRetry={load} />
      ) : (
        <label className="check">
          <input
            type="checkbox"
            checked={settings.enabled}
            onChange={(e) => change({ enabled: e.target.checked })}
          />
          {m.settings.solana.use}
        </label>
      )}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/**
 * ETH and USDC in this wallet (ADR 0098): Advanced mode, Sepolia only. Rust
 * refuses them on mainnet whatever is asked here.
 */
function EthereumSettings() {
  const m = useMessages();
  const [settings, setSettings] = useState<EthSettings | null>(null);
  // Unknown until the status answers: shown as loading meanwhile, not hidden.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoadError(null);
    api.ethSettings().then(setSettings, (e) => setLoadError(errorText(e)));
    api.ethStatus().then(
      (s) => setAvailable(s.available),
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function change(next: EthSettings) {
    setError(null);
    setResult(null);
    try {
      setSettings(await api.setEthSettings(next));
      setResult(m.settings.saved);
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (available === false) return null;
  return (
    <section className="card" aria-labelledby="eth-settings-heading">
      <h2 id="eth-settings-heading">{m.settings.ethereum.title}</h2>
      <p>{m.settings.ethereum.intro}</p>
      <p className="muted">{m.settings.ethereum.privacy}</p>
      <p className="muted">{m.settings.ethereum.usdcFreeze}</p>
      {!settings || available === null ? (
        <LoadNote error={loadError} onRetry={load} />
      ) : (
        <label className="check">
          <input
            type="checkbox"
            checked={settings.enabled}
            onChange={(e) => change({ enabled: e.target.checked })}
          />
          {m.settings.ethereum.use}
        </label>
      )}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/**
 * XMR in this wallet (ADR 0059, ADR 0098): Advanced mode, stagenet only.
 * Rust refuses it on mainnet whatever is asked here. Where scanning starts is
 * always shown, with "Search earlier" (ADR 0059 #5).
 */
function MoneroSettings() {
  const t = useMessages();
  const [settings, setSettings] = useState<XmrSettings | null>(null);
  // Unknown until the status answers: shown as loading meanwhile, not hidden.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [from, setFrom] = useState<number | null>(null);
  const [month, setMonth] = useState("");
  const [ownNode, setOwnNode] = useState("");
  const [nodePassword, setNodePassword] = useState("");
  const [exporting, setExporting] = useState(false);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(() => {
    setLoadError(null);
    api.xmrSettings().then(setSettings, (e) => setLoadError(errorText(e)));
    api.xmrStatus().then(
      (s) => {
        setAvailable(s.available);
        setFrom(s.scan_from);
      },
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(reload, [reload]);

  async function run(work: () => Promise<XmrSettings>, said: string) {
    setError(null);
    setResult(null);
    try {
      setSettings(await work());
      setResult(said);
      reload();
    } catch (err) {
      setError(errorText(err));
    }
  }

  /** A node not in use needs the password and waits 24 hours (XMR review
   * #3); the password is never kept, whether or not it worked. */
  function saveOwnNode(e: FormEvent) {
    e.preventDefault();
    const password = nodePassword;
    setNodePassword("");
    void run(
      () => api.setXmrOwnNode(ownNode.trim() || null, password === "" ? undefined : password),
      t.settings.saved,
    );
  }

  function earlier(e: FormEvent) {
    e.preventDefault();
    const m = /^(\d{4})-(\d{2})$/.exec(month);
    if (!m) {
      setError(t.settings.monero.chooseMonth);
      return;
    }
    const time = Date.UTC(Number(m[1]), Number(m[2]) - 1, 1) / 1000;
    void run(() => api.setXmrScanFromDate(time), t.settings.monero.searchingAgain);
  }

  if (available === false) return null;
  return (
    <section className="card" aria-labelledby="xmr-settings-heading">
      <h2 id="xmr-settings-heading">{t.settings.monero.title}</h2>
      <p>{t.settings.monero.intro}</p>
      <p className="muted">{t.settings.monero.nodes}</p>
      {!settings || available === null ? (
        <LoadNote error={loadError} onRetry={reload} />
      ) : (
        // A reload after a change that fails says so (review L3).
        <ErrorNote message={loadError} />
      )}
      {settings && (
        <label className="check">
          <input
            type="checkbox"
            checked={settings.enabled}
            onChange={(e) => run(() => api.setXmrEnabled(e.target.checked), t.settings.saved)}
          />
          {t.settings.monero.use}
        </label>
      )}
      {settings?.enabled && from !== null && (
        <form onSubmit={earlier}>
          <p className="muted">{t.settings.monero.scanFrom(from.toLocaleString("en-US"))}</p>
          <Field label={t.settings.monero.searchFrom}>
            <input type="month" value={month} onChange={(e) => setMonth(e.target.value)} />
          </Field>
          <button type="submit" disabled={!month}>
            {t.settings.monero.searchEarlier}
          </button>
        </form>
      )}
      {settings && (
        <form onSubmit={saveOwnNode}>
          <h3>{t.settings.monero.ownNodeTitle}</h3>
          <p className="muted">{t.settings.monero.ownNodeHelp}</p>
          {settings.own_node && (
            <p className="note">{t.settings.monero.ownNodeInUse(settings.own_node)}</p>
          )}
          {settings.own_node_waiting && settings.own_node_from != null && (
            <div className="note note-warn" role="status">
              <p>
                {t.settings.monero.ownNodeWaiting(
                  settings.own_node_waiting,
                  when(settings.own_node_from),
                )}
              </p>
              <button
                type="button"
                onClick={() =>
                  void run(
                    () => api.setXmrOwnNode(settings.own_node ?? null),
                    t.settings.saved,
                  )
                }
              >
                {t.settings.monero.ownNodeCancel}
              </button>
            </div>
          )}
          <Field label={t.settings.monero.ownNodeLabel}>
            <input
              type="url"
              inputMode="url"
              autoComplete="off"
              spellCheck={false}
              maxLength={200}
              placeholder="http://127.0.0.1:18081"
              value={ownNode}
              onChange={(e) => setOwnNode(e.target.value)}
            />
          </Field>
          <Field label={t.settings.password}>
            <input
              type="password"
              autoComplete="current-password"
              value={nodePassword}
              onChange={(e) => setNodePassword(e.target.value)}
            />
          </Field>
          <button type="submit" disabled={!ownNode.trim()}>
            {t.settings.monero.ownNodeSave}
          </button>
          {(settings.own_node || settings.own_node_waiting) && (
            <button
              type="button"
              onClick={() => {
                setOwnNode("");
                void run(() => api.setXmrOwnNode(null), t.settings.saved);
              }}
            >
              {t.settings.monero.ownNodeClear}
            </button>
          )}
        </form>
      )}
      {settings?.enabled && !exporting && (
        <button onClick={() => setExporting(true)}>{t.settings.monero.exportKeys}</button>
      )}
      {exporting && <MoneroExport onClose={() => setExporting(false)} />}
      {result && (
        <p className="note" role="status">
          {result}
        </p>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

export function Settings({
  preferences,
  onPreferences,
  onClose,
  familyAvailable,
  mode,
}: {
  preferences: Preferences;
  onPreferences: (p: Preferences) => void;
  onClose: () => void;
  familyAvailable: boolean;
  /** The connection mode running now. */
  mode: Mode;
}) {
  const m = useMessages();
  // Settings is grouped into sections, one shown at a time, so the page is a
  // short list of choices instead of one long scroll (owner, 2026-11-08;
  // supersedes the single-column order in ADR 0094). A section changes only
  // what is shown, never what Simple and Advanced allow: the coin section is
  // Advanced-only, exactly as the coin cards were before.
  const sections = (
    [
      ["security", m.settings.sections.security, true],
      ["spending", m.settings.sections.spending, true],
      ["display", m.settings.sections.display, true],
      ["notifications", m.settings.sections.notifications, true],
      ["chat", m.settings.sections.chat, true],
      ["connection", m.settings.sections.connection, true],
      ["coins", m.settings.sections.coins, preferences.advanced],
      ["about", m.settings.sections.about, true],
    ] as const
  ).filter(([, , show]) => show);
  type Section = (typeof sections)[number][0];

  // An update action (banner, critical notice or notification) opens Settings
  // on About & updates; a plain open starts on the first section.
  const [section, setSection] = useState<Section>(
    () => (takePendingSettingsTab() as Section | null) ?? "security",
  );
  // If Advanced is switched off while on an Advanced-only section, fall back.
  const shown = sections.some(([id]) => id === section) ? section : "security";

  return (
    <div className="page settings-page">
      <div className="row">
        <h1>{m.settings.title}</h1>
        <span className="spacer" />
        <button type="button" className="small" onClick={onClose}>
          {m.settings.backToWallet}
        </button>
      </div>
      <div className="tabs" role="tablist" aria-label={m.settings.sectionsLabel}>
        {sections.map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={shown === id}
            onClick={() => setSection(id)}
          >
            {label}
          </button>
        ))}
      </div>
      {shown === "security" && (
        <>
          <Security />
          <PasswordChange />
          {familyAvailable && <FamilyRecovery />}
          {familyAvailable && <Inheritance />}
        </>
      )}
      {shown === "spending" && <SpendingSafety />}
      {shown === "display" && <Display preferences={preferences} onChange={onPreferences} />}
      {shown === "notifications" && (
        <NotificationSettings preferences={preferences} onChange={onPreferences} />
      )}
      {shown === "chat" && <ChatSettings advanced={preferences.advanced} />}
      {shown === "connection" &&
        (preferences.advanced ? <Connection running={mode} /> : <ConnectionLine />)}
      {shown === "coins" && preferences.advanced && (
        <>
          <BitcoinSettings />
          <LitecoinSettings />
          <SolanaSettings />
          <EthereumSettings />
          <MoneroSettings />
        </>
      )}
      {shown === "about" && <UpdatesCard />}
    </div>
  );
}
