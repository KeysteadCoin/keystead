// Sign or verify a message: proof of owning an address, without moving money.
// Signing happens in Rust; only the text goes in and the signature comes out.
import { useEffect, useState, type FormEvent } from "react";
import { api, errorText } from "../api";
import { ErrorNote, Field } from "../components";
import { useMessages } from "../i18n";

/** Characters as the signing rules count them (not UTF-16 units). */
function characters(text: string): number {
  return [...text].length;
}

function SignTab({ address: initial }: { address: string }) {
  const t = useMessages().tools.signMessage;
  const [address, setAddress] = useState(initial);
  const [message, setMessage] = useState("");
  const [signature, setSignature] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => setAddress(initial), [initial]);

  async function sign(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setSignature(null);
    setCopied(false);
    try {
      setSignature(await api.signMessage(address, message));
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function copy() {
    if (!signature) return;
    try {
      await navigator.clipboard.writeText(signature);
      setCopied(true);
    } catch {
      setError(t.copyFailed);
    }
  }

  return (
    <form onSubmit={sign}>
      <p className="note note-warn">
        {t.signWarning}
      </p>
      <Field label={t.signWith}>
        <input
          className="mono"
          spellCheck={false}
          value={address}
          onChange={(e) => setAddress(e.target.value)}
        />
      </Field>
      <Field
        label={t.message}
        hint={t.messageHint(characters(message))}
      >
        <textarea
          rows={4}
          value={message}
          onChange={(e) => {
            setMessage(e.target.value);
            setSignature(null);
          }}
        />
      </Field>
      <p className="muted">
        {t.approveNote}
      </p>
      <ErrorNote message={error} />
      <button className="primary" type="submit" disabled={message === "" || address === ""}>
        {t.sign}
      </button>
      {signature && (
        <>
          <Field label={t.signature} hint={t.signatureHint}>
            <textarea className="mono" rows={3} readOnly value={signature} />
          </Field>
          <button type="button" onClick={copy}>
            {copied ? t.copied : t.copySignature}
          </button>
        </>
      )}
    </form>
  );
}

function VerifyTab() {
  const t = useMessages().tools.signMessage;
  const [address, setAddress] = useState("");
  const [message, setMessage] = useState("");
  const [signature, setSignature] = useState("");
  const [result, setResult] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function verify(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setResult(null);
    try {
      setResult(await api.verifyMessage(address, message, signature));
    } catch (err) {
      setError(errorText(err));
    }
  }

  // Any edit makes an earlier result stale.
  const edit = (set: (v: string) => void) => (v: string) => {
    set(v);
    setResult(null);
  };

  return (
    <form onSubmit={verify}>
      <Field label={t.theirAddress}>
        <input
          className="mono"
          spellCheck={false}
          value={address}
          onChange={(e) => edit(setAddress)(e.target.value)}
        />
      </Field>
      <Field
        label={t.theMessage}
        hint={t.theMessageHint}
      >
        <textarea rows={4} value={message} onChange={(e) => edit(setMessage)(e.target.value)} />
      </Field>
      <Field label={t.theSignature}>
        <textarea
          className="mono"
          rows={3}
          spellCheck={false}
          value={signature}
          onChange={(e) => edit(setSignature)(e.target.value)}
        />
      </Field>
      <ErrorNote message={error} />
      <button
        className="primary"
        type="submit"
        disabled={address === "" || message === "" || signature === ""}
      >
        {t.check}
      </button>
      {result === true && (
        <p className="note" role="status">
          {t.valid}
        </p>
      )}
      {result === false && (
        <p className="note note-error" role="status">
          {t.notValid}
        </p>
      )}
    </form>
  );
}

export function SignMessage({ address }: { address: string }) {
  const t = useMessages().tools.signMessage;
  const [tab, setTab] = useState<"sign" | "verify">("sign");
  // Opened from Receive's "Sign or verify a message" (ux-guide §4).
  return (
    <section className="inset" aria-labelledby="sign-heading">
      <h3 id="sign-heading">{t.heading}</h3>
      <p>{t.intro}</p>
      <div className="row" role="group" aria-label={t.signOrVerify}>
        <button type="button" aria-pressed={tab === "sign"} onClick={() => setTab("sign")}>
          {t.signWithMine}
        </button>
        <button type="button" aria-pressed={tab === "verify"} onClick={() => setTab("verify")}>
          {t.verifyOther}
        </button>
      </div>
      {tab === "sign" ? <SignTab address={address} /> : <VerifyTab />}
    </section>
  );
}
