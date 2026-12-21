// Family recovery (ADR 0024/0025): pieces of the recovery words for trusted
// people, on paper. Pieces go from Rust straight to files; this screen only
// ever sees file names. Typed pieces go into Rust, never back out.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorText, type FamilyInfo } from "../api";
import { ErrorNote, Field, LoadNote } from "../components";
import { fill, messages, useMessages } from "../i18n";

// Labels are looked up at render, in the language showing then.
const SPLITS: {
  threshold: number;
  count: number;
  label: "twoOfThree" | "threeOfFive";
}[] = [
  { threshold: 2, count: 3, label: "twoOfThree" },
  { threshold: 3, count: 5, label: "threeOfFive" },
];

function day(unix: number): string {
  return new Date(unix * 1000).toLocaleDateString();
}

/** One typed piece, checked word by word against the public list. */
function PieceInput({
  label,
  value,
  onChange,
  known,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  known: Set<string> | null;
}) {
  const m = useMessages();
  const words = value.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const unknown = known ? words.findIndex((w) => !known.has(w)) : -1;
  const hint =
    words.length === 0
      ? m.setup.family.pieceEmpty
      : unknown >= 0
        ? m.setup.family.pieceUnknownWord(unknown + 1)
        : m.setup.family.pieceWordCount(words.length);
  return (
    <Field label={label} hint={hint}>
      <textarea
        rows={3}
        autoComplete="off"
        autoCapitalize="none"
        spellCheck={false}
        aria-invalid={unknown >= 0}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
    </Field>
  );
}

function usePieceWords(): Set<string> | null {
  const [known, setKnown] = useState<Set<string> | null>(null);
  useEffect(() => {
    api.pieceWordList().then(
      (all) => setKnown(new Set(all)),
      () => setKnown(null),
    );
  }, []);
  return known;
}

function Limits({ threshold }: { threshold: number }) {
  // The same three warnings everywhere, with the right number in them.
  const m = useMessages();
  return (
    <div className="note note-warn">
      <p>{m.setup.family.beforeYouStart}</p>
      <ul>
        <li>
          {fill(m.setup.family.chooseWisely, {
            warning: <strong>{m.setup.family.anyCanTake(threshold)}</strong>,
          })}
        </li>
        <li>{m.setup.family.lostPiece}</li>
        <li>{m.setup.family.oldPiecesStillWork(threshold)}</li>
      </ul>
    </div>
  );
}

function MakePieces({ replacing, onDone }: { replacing: boolean; onDone: () => void }) {
  const m = useMessages();
  const [split, setSplit] = useState(SPLITS[0]);
  const [names, setNames] = useState<string[]>(["", "", ""]);
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  function choose(s: (typeof SPLITS)[number]) {
    setSplit(s);
    setNames(Array.from({ length: s.count }, (_, i) => names[i] ?? ""));
  }

  async function make(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      await api.makeFamilyPieces(password, split.threshold, split.count, names);
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
    // The password is not kept, whether or not it worked.
    setPassword("");
    setBusy(false);
  }

  return (
    <form onSubmit={make}>
      <Limits threshold={split.threshold} />
      {replacing && (
        <p className="note note-warn">{m.setup.family.replacingNote}</p>
      )}
      <fieldset className="choice">
        <legend>{m.setup.family.howManyPeople}</legend>
        {SPLITS.map((s) => (
          <label key={s.count} className="check">
            <input type="radio" name="split" checked={split === s} onChange={() => choose(s)} />
            {m.setup.family.splits[s.label]}
          </label>
        ))}
      </fieldset>
      {names.map((name, i) => (
        <Field key={i} label={m.setup.family.personN(i + 1)} hint={m.setup.family.personHint}>
          <input
            value={name}
            maxLength={40}
            onChange={(e) => setNames(names.map((n, j) => (j === i ? e.target.value : n)))}
          />
        </Field>
      ))}
      <Field label={m.setup.family.yourPassword} hint={m.setup.family.passwordHint}>
        <input
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </Field>
      <p className="muted">{m.setup.family.folderNext}</p>
      <p className="note note-warn">{m.setup.family.folderWarning}</p>
      <ErrorNote message={error} />
      <button
        className="primary"
        type="submit"
        disabled={busy || password === "" || names.some((n) => n.trim() === "")}
      >
        {busy ? m.setup.family.saving : m.setup.family.savePages}
      </button>
    </form>
  );
}

function Practice({ threshold, onClose }: { threshold: number; onClose: () => void }) {
  const m = useMessages();
  const known = usePieceWords();
  const [pieces, setPieces] = useState<string[]>(() => Array<string>(threshold).fill(""));
  const [result, setResult] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function check(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setResult(null);
    setBusy(true);
    try {
      setResult(await api.practiceFamily(pieces));
      // The typed pieces are not needed any more.
      setPieces(pieces.map(() => ""));
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  return (
    <form onSubmit={check}>
      <p>{m.setup.family.practiceIntro(threshold)}</p>
      {pieces.map((piece, i) => (
        <PieceInput
          key={i}
          label={m.setup.family.pieceN(i + 1)}
          value={piece}
          known={known}
          onChange={(v) => {
            setPieces(pieces.map((p, j) => (j === i ? v : p)));
            setResult(null);
          }}
        />
      ))}
      <ErrorNote message={error} />
      {result === true && (
        <p className="note" role="status">
          {m.setup.family.practiceOk}
        </p>
      )}
      {result === false && (
        <p className="note note-error" role="status">
          {m.setup.family.practiceWrong}
        </p>
      )}
      <div className="row">
        <button type="button" onClick={onClose}>
          {m.setup.family.done}
        </button>
        <button className="primary" type="submit" disabled={busy || pieces.some((p) => p.trim() === "")}>
          {busy ? m.setup.family.checking : m.setup.family.check}
        </button>
      </div>
    </form>
  );
}

/** Settings → Security → Family recovery. */
export function FamilyRecovery() {
  const m = useMessages();
  const [info, setInfo] = useState<FamilyInfo | null>(null);
  const [mode, setMode] = useState<"view" | "make" | "practice">("view");
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // No pieces made yet is also `null`: "Set up" waits for the answer
  // (owner report on 0.2.2).
  const [loaded, setLoaded] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoadError(null);
    api.familyInfo().then(
      (i) => {
        setInfo(i);
        setLoaded(true);
      },
      (e) => setLoadError(errorText(e)),
    );
  }, []);
  useEffect(load, [load]);

  async function given(index: number, value: boolean) {
    try {
      await api.markPieceGiven(index, value);
      load();
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function deleteFiles() {
    try {
      const n = await api.deleteFamilyFiles();
      setMessage(messages().setup.family.deleted(n));
      load();
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <section className="card" aria-labelledby="family-heading">
      <h2 id="family-heading">{m.setup.family.title}</h2>
      <p>{m.setup.family.intro}</p>
      <p className="muted">{m.setup.family.testOnly}</p>
      {/* A reload that fails after the first load says so (review L3). */}
      <ErrorNote message={error ?? (loaded ? loadError : null)} />
      {message && (
        <p className="note" role="status">
          {message}
        </p>
      )}
      {mode === "make" && (
        <MakePieces
          replacing={info !== null}
          onDone={() => {
            setMode("view");
            setMessage(messages().setup.family.pagesSaved);
            load();
          }}
        />
      )}
      {mode === "practice" && info && (
        <Practice threshold={info.threshold} onClose={() => setMode("view")} />
      )}
      {mode === "view" && !loaded && <LoadNote error={loadError} onRetry={load} />}
      {mode === "view" && loaded && !info && (
        <button className="primary" onClick={() => setMode("make")}>
          {m.setup.family.setUp}
        </button>
      )}
      {mode === "view" && info && (
        <>
          <p>
            {fill(m.setup.family.madeOn, {
              people: <strong>{m.setup.family.anyOfPeople(info.threshold, info.count)}</strong>,
              date: day(info.created_at),
            })}
          </p>
          <ul className="plain" aria-label={m.setup.family.holdersLabel}>
            {info.holders.map((h, i) => (
              <li key={i}>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={h.given}
                    onChange={(e) => void given(i, e.target.checked)}
                  />
                  {m.setup.family.gaveTo(h.name)}
                </label>
              </li>
            ))}
          </ul>
          {info.holders.some((h) => !h.given) && (
            <p className="note note-warn">{m.setup.family.notAllGiven}</p>
          )}
          {info.files.length > 0 && (
            <div className="note note-warn">
              <p>{m.setup.family.stillSaved}</p>
              <ul>
                {info.files.map((f) => (
                  <li key={f} className="mono wrap">
                    {f}
                  </li>
                ))}
              </ul>
              <p>{m.setup.family.printThenDelete}</p>
              <button onClick={deleteFiles}>{m.setup.family.deleteFiles}</button>
            </div>
          )}
          <div className="row">
            <button onClick={() => setMode("practice")}>{m.setup.family.practice}</button>
            <button onClick={() => setMode("make")}>{m.setup.family.makeNew}</button>
          </div>
        </>
      )}
    </section>
  );
}

/** New install: rebuild the recovery words from pieces, to write down. */
export function RecoverWithPeople({
  onWords,
  onBack,
}: {
  onWords: (words: string[]) => void;
  onBack: () => void;
}) {
  const m = useMessages();
  const known = usePieceWords();
  const [pieces, setPieces] = useState<string[]>(["", ""]);
  const [words, setWords] = useState<string[] | null>(null);
  const [written, setWritten] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function rebuild(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      setWords(await api.recoverFromFamily(pieces.filter((p) => p.trim() !== "")));
      // Typed pieces are not needed any more.
      setPieces(pieces.map(() => ""));
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  if (words) {
    return (
      <section className="card">
        <h1>{m.setup.family.recoveredTitle}</h1>
        <p className="lead">{m.setup.family.recoveredLead}</p>
        <p>{m.setup.family.writeAgain}</p>
        <ol className="words" aria-label={m.setup.family.wordsLabel}>
          {words.map((w, i) => (
            <li key={i}>{w}</li>
          ))}
        </ol>
        <label className="check">
          <input type="checkbox" checked={written} onChange={(e) => setWritten(e.target.checked)} />
          {m.setup.family.wroteAll(words.length)}
        </label>
        <button className="primary" disabled={!written} onClick={() => onWords(words)}>
          {m.setup.family.continue}
        </button>
      </section>
    );
  }

  return (
    <form className="card" onSubmit={rebuild}>
      <h1>{m.setup.family.recoverTitle}</h1>
      <p>{m.setup.family.recoverIntro}</p>
      {pieces.map((piece, i) => (
        <PieceInput
          key={i}
          label={m.setup.family.pieceN(i + 1)}
          value={piece}
          known={known}
          onChange={(v) => setPieces(pieces.map((p, j) => (j === i ? v : p)))}
        />
      ))}
      {pieces.length < 5 && (
        <button type="button" onClick={() => setPieces([...pieces, ""])}>
          {m.setup.family.addPiece}
        </button>
      )}
      <ErrorNote message={error} />
      <div className="row">
        <button type="button" onClick={onBack}>
          {m.common.back}
        </button>
        <button
          className="primary"
          type="submit"
          disabled={busy || pieces.filter((p) => p.trim() !== "").length < 2}
        >
          {busy ? m.setup.family.rebuilding : m.setup.family.rebuild}
        </button>
      </div>
    </form>
  );
}
