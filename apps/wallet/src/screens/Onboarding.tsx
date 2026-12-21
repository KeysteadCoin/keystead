// First-run screens: create or restore a wallet, back up the recovery
// words, and unlock on later runs.
import { useEffect, useState, type ClipboardEvent, type FormEvent } from "react";
import { api, errorText, type Mode, type Preferences, type TextSize } from "../api";
import { applyPreferences, ErrorNote, Field, KstdCoin, passwordProblem } from "../components";
import { LanguagePicker, messages, useMessages } from "../i18n";

type Done = () => void;

export function Welcome({
  onCreate,
  onRestore,
  onPeople,
  mode,
  onConnection,
  testnetWalletHere,
}: {
  onCreate: Done;
  onRestore: Done;
  /** Only on networks where family recovery is offered. */
  onPeople?: Done;
  /** The connection mode running now, and a way to change it. */
  mode?: Mode;
  onConnection?: Done;
  /** A testnet wallet is on this computer (mainnet's first screen). */
  testnetWalletHere?: boolean;
}) {
  const m = useMessages();
  // A mode saved but not running yet (it starts after a restart).
  const [savedMode, setSavedMode] = useState<Mode | null>(null);
  useEffect(() => {
    if (!onConnection) return;
    let live = true;
    api.connectionSettings().then(
      (s) => live && setSavedMode(s.mode),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [onConnection]);
  return (
    <section className="card narrow login-card">
      <div className="login-coin">
        <KstdCoin size={120} />
      </div>
      <h1>{m.setup.welcome.title}</h1>
      <p className="lead">{m.setup.welcome.tagline}</p>
      <p className="welcome-text">{m.setup.welcome.intro}</p>
      {testnetWalletHere && <p className="note">{m.setup.welcome.testnetStillHere}</p>}
      <div className="stack">
        <button className="primary" onClick={onCreate}>
          {m.setup.welcome.create}
        </button>
        <button onClick={onRestore}>{m.setup.welcome.haveWords}</button>
        {onPeople && <button onClick={onPeople}>{m.setup.welcome.withPeople}</button>}
      </div>
      <p className="muted">{m.setup.welcome.duration}</p>
      <LanguagePicker id="welcome-language" />
      {onConnection && (
        <p className="muted">
          {mode === "light"
            ? m.setup.welcome.connectsLight
            : m.setup.welcome.connectsFull}{" "}
          {savedMode !== null && savedMode !== mode && (
            <strong>
              {savedMode === "light" ? m.setup.welcome.lightSaved : m.setup.welcome.fullSaved}{" "}
            </strong>
          )}
          <button type="button" onClick={onConnection}>
            {m.setup.welcome.changeConnection}
          </button>
        </p>
      )}
    </section>
  );
}

function PasswordFields({
  password,
  repeat,
  setPassword,
  setRepeat,
}: {
  password: string;
  repeat: string;
  setPassword: (v: string) => void;
  setRepeat: (v: string) => void;
}) {
  const m = useMessages();
  return (
    <>
      <Field label={m.setup.password.choose} hint={m.setup.password.chooseHint}>
        <input
          type="password"
          autoComplete="new-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </Field>
      <Field label={m.setup.password.repeat}>
        <input
          type="password"
          autoComplete="new-password"
          value={repeat}
          onChange={(e) => setRepeat(e.target.value)}
        />
      </Field>
    </>
  );
}

export function CreateWallet({ onDone, onBack }: { onDone: Done; onBack: Done }) {
  const m = useMessages();
  const [password, setPassword] = useState("");
  const [repeat, setRepeat] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: FormEvent) {
    e.preventDefault();
    const problem = passwordProblem(password, repeat);
    if (problem) return setError(problem);
    setBusy(true);
    try {
      await api.createWallet(password);
      onDone();
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  }

  return (
    <form className="card narrow" onSubmit={submit}>
      <h1>{m.setup.create.title}</h1>
      <PasswordFields
        password={password}
        repeat={repeat}
        setPassword={setPassword}
        setRepeat={setRepeat}
      />
      <p className="note">{m.setup.create.forgetNote}</p>
      <ErrorNote message={error} />
      <div className="row">
        <button type="button" onClick={onBack}>
          {m.common.back}
        </button>
        <button className="primary" type="submit" disabled={busy}>
          {busy ? m.setup.create.creating : m.setup.create.submit}
        </button>
      </div>
    </form>
  );
}

/** Splits typed or pasted text into lower-case words. */
function wordsOf(text: string): string[] {
  return text.trim().toLowerCase().split(/\s+/).filter(Boolean);
}

/**
 * Restore in steps: the recovery words (one box each, autocompleted from the
 * public BIP-39 list), then a new password.
 */
export function RestoreWallet({
  onDone,
  onBack,
  initial,
}: {
  onDone: Done;
  onBack: Done;
  /** Words already rebuilt (from family pieces): go straight to the password. */
  initial?: string[];
}) {
  const m = useMessages();
  const [words, setWords] = useState<string[]>(() => initial ?? Array<string>(12).fill(""));
  const [list, setList] = useState<Set<string> | null>(null);
  const [wordsOk, setWordsOk] = useState(initial !== undefined);
  const [wrong, setWrong] = useState<number | null>(null);
  const [password, setPassword] = useState("");
  const [repeat, setRepeat] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    // Autocomplete is a help, not a requirement: without the list the words
    // are still checked in Rust.
    api.recoveryWordList().then(
      (all) => setList(new Set(all)),
      () => setList(null),
    );
  }, []);

  function resize(count: number) {
    setWords(Array.from({ length: count }, (_, i) => words[i] ?? ""));
  }

  function setWord(index: number, value: string) {
    // Typing goes into one box only; a space typed inside a word is dropped
    // rather than spilling into the next box. Pasting is handled below.
    const word = value.replace(/\s+/g, "").toLowerCase();
    setWords(words.map((w, i) => (i === index ? word : w)));
    setWrong(null);
  }

  function pasteWords(index: number, e: ClipboardEvent<HTMLInputElement>) {
    // Numbers from a numbered list ("1." or "1)") are not words.
    const parts = wordsOf(e.clipboardData.getData("text")).filter((w) => !/^\d+[.):]?$/.test(w));
    if (parts.length <= 1) return; // One word: an ordinary paste into this box.
    e.preventDefault();
    setWrong(null);
    setError(null);
    // A whole phrase pasted into the first box sets the number of boxes.
    let count = words.length;
    if (index === 0 && (parts.length === 12 || parts.length === 24)) count = parts.length;
    else if (index + parts.length > count) count = 24;
    const next = Array.from({ length: count }, (_, i) => words[i] ?? "");
    parts.forEach((word, k) => {
      if (index + k < count) next[index + k] = word;
    });
    setWords(next);
    const dropped = index + parts.length - count;
    if (dropped > 0) {
      setError(messages().setup.restore.didNotFit(dropped));
    }
  }

  async function checkWords(e: FormEvent) {
    e.preventDefault();
    setError(null);
    // Name a misspelt word by its number: the list is public, so this check
    // reveals nothing. The checksum can never say which word is wrong.
    const unknown = list ? words.findIndex((w) => w !== "" && !list.has(w)) : -1;
    if (unknown >= 0) {
      setWrong(unknown);
      return setError(messages().setup.restore.unknownWord(unknown + 1, words[unknown]));
    }
    setBusy(true);
    try {
      await api.checkRecoveryWords(words.join(" "));
      setWordsOk(true);
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function restore(e: FormEvent) {
    e.preventDefault();
    const problem = passwordProblem(password, repeat);
    if (problem) return setError(problem);
    setBusy(true);
    try {
      await api.restoreWallet(words.join(" "), password);
      onDone();
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  }

  if (wordsOk) {
    return (
      <form className="card narrow" onSubmit={restore}>
        <h1>{m.setup.restore.passwordTitle}</h1>
        <p>{m.setup.restore.wordsCorrect}</p>
        <p className="note">{m.setup.restore.bitcoinTakesTime}</p>
        <PasswordFields
          password={password}
          repeat={repeat}
          setPassword={setPassword}
          setRepeat={setRepeat}
        />
        <ErrorNote message={error} />
        <div className="row">
          <button
            type="button"
            onClick={() => {
              // Rebuilt words are shown once: going back leaves restore
              // rather than putting them in the word boxes.
              if (initial) return onBack();
              setWordsOk(false);
              setError(null);
            }}
          >
            {m.common.back}
          </button>
          <button className="primary" type="submit" disabled={busy}>
            {busy ? m.setup.restore.restoring : m.setup.restore.submit}
          </button>
        </div>
      </form>
    );
  }

  return (
    <form className="card" onSubmit={checkWords}>
      <h1>{m.setup.restore.title}</h1>
      <p>{m.setup.restore.intro}</p>
      <fieldset className="choice">
        <legend>{m.setup.restore.howMany}</legend>
        {[12, 24].map((count) => (
          <label key={count} className="check">
            <input
              type="radio"
              name="word-count"
              checked={words.length === count}
              onChange={() => resize(count)}
            />
            {m.setup.restore.wordCount(count)}
          </label>
        ))}
      </fieldset>
      <ol className="word-grid" aria-label={m.setup.restore.wordsLabel}>
        {words.map((word, i) => (
          <li key={i}>
            <input
              aria-label={m.setup.restore.wordN(i + 1)}
              aria-invalid={wrong === i}
              list="recovery-word-list"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              value={word}
              onChange={(e) => setWord(i, e.target.value)}
              onPaste={(e) => pasteWords(i, e)}
            />
          </li>
        ))}
      </ol>
      {list && (
        <datalist id="recovery-word-list">
          {[...list].map((w) => (
            <option key={w} value={w} />
          ))}
        </datalist>
      )}
      <ErrorNote message={error} />
      <div className="row">
        <button type="button" onClick={onBack}>
          {m.common.back}
        </button>
        <button className="primary" type="submit" disabled={busy || words.some((w) => w === "")}>
          {m.setup.restore.continue}
        </button>
      </div>
    </form>
  );
}
export function Unlock({ onDone }: { onDone: Done }) {
  const m = useMessages();
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      await api.unlock(password);
      onDone();
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  }

  return (
    <form className="card narrow login-card" onSubmit={submit}>
      <div className="login-coin">
        <KstdCoin size={120} />
      </div>
      <h1>{m.setup.unlock.title}</h1>
      <Field label={m.setup.unlock.password}>
        <input
          type="password"
          autoComplete="current-password"
          autoFocus
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </Field>
      <ErrorNote message={error} />
      <button className="primary" type="submit" disabled={busy || password.length === 0}>
        {busy ? m.setup.unlock.opening : m.setup.unlock.submit}
      </button>
    </form>
  );
}

/** Shows the recovery words, then checks the user really wrote them down. */
export function Backup({ onDone }: { onDone: Done }) {
  const m = useMessages();
  const [words, setWords] = useState<string[] | null>(null);
  const [written, setWritten] = useState(false);
  const [quiz, setQuiz] = useState<number[] | null>(null);
  const [answers, setAnswers] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.backupWords().then(setWords, (e) => setError(errorText(e)));
  }, []);

  async function startQuiz() {
    try {
      const positions = await api.backupQuiz();
      setAnswers(positions.map(() => ""));
      setQuiz(positions);
      setError(null);
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function check(e: FormEvent) {
    e.preventDefault();
    try {
      if (await api.confirmBackup(answers)) return onDone();
      setError(messages().setup.backup.noMatch);
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (quiz) {
    return (
      <form className="card narrow" onSubmit={check}>
        <h1>{m.setup.backup.checkTitle}</h1>
        <p>{m.setup.backup.checkIntro}</p>
        {quiz.map((position, i) => (
          <Field key={position} label={m.setup.backup.wordNumber(position)}>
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
          <button
            type="button"
            onClick={() => {
              setQuiz(null);
              setError(null);
            }}
          >
            {m.setup.backup.showAgain}
          </button>
          <button className="primary" type="submit">
            {m.setup.backup.check}
          </button>
        </div>
      </form>
    );
  }

  return (
    <section className="card">
      <h1>{m.setup.backup.title}</h1>
      <p className="lead">{m.setup.backup.onlyWay}</p>
      <p>{m.setup.backup.howToKeep}</p>
      <p className="note note-warn">{m.setup.backup.neverType}</p>
      <ErrorNote message={error} />
      {words && (
        <ol className="words" aria-label={m.setup.backup.wordsLabel}>
          {words.map((word, i) => (
            <li key={i}>{word}</li>
          ))}
        </ol>
      )}
      <label className="check">
        <input type="checkbox" checked={written} onChange={(e) => setWritten(e.target.checked)} />
        {words ? m.setup.backup.wroteAll(words.length) : m.setup.backup.wroteAllUnknown}
      </label>
      <button className="primary" disabled={!written || !words} onClick={startQuiz}>
        {m.setup.backup.continue}
      </button>
    </section>
  );
}

/** The text sizes with their labels, in the language showing now. */
export function TEXT_SIZES(): { value: TextSize; label: string }[] {
  const p = messages().setup.preferences;
  return [
    { value: "normal", label: p.sizeNormal },
    { value: "large", label: p.sizeLarge },
    { value: "larger", label: p.sizeLarger },
  ];
}

/** The last setup step: how much to show, and how big. */
export function PreferencesStep({ initial, onDone }: { initial: Preferences; onDone: Done }) {
  const m = useMessages();
  const [advanced, setAdvanced] = useState(initial.advanced);
  const [size, setSize] = useState<TextSize>(initial.text_size);
  const [contrast, setContrast] = useState(initial.high_contrast);
  const [error, setError] = useState<string | null>(null);

  // Shown at once, so each choice can be judged by eye.
  function chooseSize(next: TextSize) {
    setSize(next);
    applyPreferences({ ...initial, text_size: next, high_contrast: contrast });
  }

  function chooseContrast(on: boolean) {
    setContrast(on);
    applyPreferences({ ...initial, text_size: size, high_contrast: on });
  }

  async function save(e: FormEvent) {
    e.preventDefault();
    try {
      await api.setPreferences({
        ...initial,
        advanced,
        text_size: size,
        high_contrast: contrast,
        chosen: true,
      });
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <form className="card narrow" onSubmit={save}>
      <h1>{m.setup.preferences.title}</h1>
      <fieldset className="choice">
        <legend>{m.setup.preferences.howMuch}</legend>
        <label className="check">
          <input type="radio" name="mode" checked={!advanced} onChange={() => setAdvanced(false)} />
          {m.setup.preferences.simple}
        </label>
        <label className="check">
          <input type="radio" name="mode" checked={advanced} onChange={() => setAdvanced(true)} />
          {m.setup.preferences.advanced}
        </label>
      </fieldset>
      <fieldset className="choice">
        <legend>{m.setup.preferences.textSize}</legend>
        {TEXT_SIZES().map((s) => (
          <label key={s.value} className="check">
            <input
              type="radio"
              name="text-size"
              checked={size === s.value}
              onChange={() => chooseSize(s.value)}
            />
            {s.label}
          </label>
        ))}
      </fieldset>
      <label className="check">
        <input
          type="checkbox"
          checked={contrast}
          onChange={(e) => chooseContrast(e.target.checked)}
        />
        {m.setup.preferences.highContrast}
      </label>
      <p className="note">{m.setup.preferences.comingLater}</p>
      <p>{m.setup.preferences.changeLater}</p>
      <ErrorNote message={error} />
      <button className="primary" type="submit">
        {m.setup.preferences.finish}
      </button>
    </form>
  );
}