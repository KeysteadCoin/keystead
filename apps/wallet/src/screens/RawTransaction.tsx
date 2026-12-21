// Advanced mode: one of the wallet's transactions decoded, with its hex to
// copy or save (ADR 0033). Everything here is public on the chain. Only
// transactions already sent or received: a signed payment that was never
// sent is never shown or exported (ADR 0030).
import { useState } from "react";
import { api, errorText, type RawTx } from "../api";
import { ErrorNote } from "../components";
import { fill, useMessages } from "../i18n";

export function RawTransaction({ txid }: { txid: string }) {
  const m = useMessages();
  const t = m.tools.rawTransaction;
  const [raw, setRaw] = useState<RawTx | null>(null);
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  async function show() {
    setError(null);
    setNote(null);
    if (open) {
      setOpen(false);
      return;
    }
    try {
      const found = await api.rawTransaction(txid);
      if (!found) {
        setError(t.notOnNode);
        return;
      }
      setRaw(found);
      setOpen(true);
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function copy() {
    if (!raw) return;
    setError(null);
    setNote(null);
    try {
      await navigator.clipboard.writeText(raw.hex);
      setNote(t.copied);
    } catch {
      setError(t.copyFailed);
    }
  }

  async function save() {
    setError(null);
    setNote(null);
    try {
      if (await api.saveRawTransaction(txid)) setNote(t.saved);
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <div className="advanced" aria-label={t.label}>
      <button type="button" onClick={show} aria-expanded={open}>
        {open ? t.hide : t.show}
      </button>
      <ErrorNote message={error} />
      {open && raw && (
        <>
          <p className="muted">
            {t.summary(raw.size, raw.version, raw.lock_time)}
            {raw.coinbase ? t.coinbaseSuffix : ""}
          </p>
          {!raw.coinbase && (
            <>
              <h3>{t.spends}</h3>
              <ol className="plain mono raw-list" aria-label={t.inputs}>
                {raw.inputs.map((input) => (
                  <li key={input.spends}>
                    <span className="wrap">{input.spends}</span>
                    <br />
                    <span className="muted">
                      {input.yours ? t.yourCoin(input.amount) : t.notYourCoin}
                    </span>
                  </li>
                ))}
              </ol>
            </>
          )}
          <h3>{t.pays}</h3>
          <ol className="plain mono raw-list" aria-label={t.outputs} start={0}>
            {raw.outputs.map((output) => (
              <li key={output.index}>
                #{output.index} · {output.amount} KSTD · {t.kinds[output.kind]}
                {output.yours ? t.yoursSuffix : ""}
                <br />
                <span className="wrap">{output.address}</span>
                {output.reward_address && (
                  <>
                    <br />
                    <span className="muted">
                      {fill(t.rewardsTo, {
                        address: <span className="wrap">{output.reward_address}</span>,
                      })}
                      {output.reward_yours ? t.yoursSuffix : ""}
                    </span>
                  </>
                )}
              </li>
            ))}
          </ol>
          <label className="field">
            <span className="field-label">{t.hex}</span>
            <textarea className="mono" rows={6} readOnly value={raw.hex} />
          </label>
          <div className="row">
            <button type="button" onClick={copy}>
              {t.copyHex}
            </button>
            <button type="button" onClick={save}>
              {t.saveFile}
            </button>
          </div>
        </>
      )}
      {/* Always mounted, so screen readers announce "Copied." and "Saved." */}
      <p className="muted" role="status">
        {note}
      </p>
    </div>
  );
}
