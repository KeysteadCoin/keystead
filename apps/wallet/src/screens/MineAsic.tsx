// "Have a mining machine (ASIC)?": where SHA-256 and Scrypt mining machines
// connect to the chosen pool (docs/plans/asic-lanes.md, part 7). The wallet
// never drives a machine: it shows the settings to type into the machine's
// own setup page. With a real parent chain, a machine also mines test
// Bitcoin or Litecoin, paid to the addresses the wallet links to the pool
// with a message signed by the mining address's key (never through the
// machine's password: anyone can log in as any address). What the pool
// holds for the wallet is shown below (PoolHeld). Not in the prototype
// (ADR 0094): built to ux-guide.md, and noted for the owner.
import { useEffect, useState } from "react";
import { api, errorText, type PoolHoldings, type PoolLinkInfo } from "../api";
import { ErrorNote, Field } from "../components";
import { messages, useMessages } from "../i18n";
import { oneAtATime } from "../oneAtATime";
import type { AsicLane, MiningPool } from "./soon/MiningPools.data";

/** Each lane's words (earn.asic.lanes), in the language showing now. */
function laneWords(): Record<string, { title: string; examples: string }> {
  return messages().earn.asic.lanes;
}

const COIN_NAMES: Record<string, string> = { BTC: "Bitcoin", LTC: "Litecoin", KSTD: "Keystead" };

/** The worker name machines get unless Advanced mode sets another. */
const DEFAULT_WORKER = "rig1";

function CopyRow({ label, value, hint }: { label: string; value: string; hint?: string }) {
  const t = useMessages().earn.asic;
  const [copied, setCopied] = useState(false);
  const [failed, setFailed] = useState(false);
  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }
  return (
    <li className="asic-row">
      <span className="asic-label">{label}</span>
      <code className="mono asic-value">{value}</code>
      <button type="button" onClick={copy} aria-label={t.copyThe(label.toLowerCase())}>
        {copied ? t.copied : t.copy}
      </button>
      {hint && <span className="muted asic-hint">{hint}</span>}
      {failed && <span className="muted asic-hint">{t.copyFailed}</span>}
    </li>
  );
}

/** What the password line says. */
function passwordHint(parent: string | null): string {
  const t = messages().earn.asic;
  if (!parent) return t.passwordAnything;
  const name = COIN_NAMES[parent] ?? parent;
  return t.passwordAnythingParent(name.toLowerCase());
}

function Lane({ lane, user, advanced }: { lane: AsicLane; user: string; advanced: boolean }) {
  const t = useMessages().earn.asic;
  const words = laneWords()[lane.algo] ?? { title: lane.algo, examples: "" };
  const parent = lane.parent ? COIN_NAMES[lane.parent] ?? lane.parent : null;
  return (
    <section className="asic-lane" aria-label={words.title}>
      <h3>{words.title}</h3>
      {words.examples && <p className="muted">{capitalize(t.examplesSentence(words.examples))}</p>}
      {parent && (
        <p className="muted">{t.mergedWith(parent.toLowerCase(), parent)}</p>
      )}
      <ul className="plain">
        <CopyRow label={t.poolAddress} value={lane.url} />
        <CopyRow label={t.worker} value={user} hint={t.workerHint} />
        <CopyRow label={t.password} value="x" hint={passwordHint(lane.parent)} />
        <li className="asic-row">
          <span className="asic-label">{t.startingDifficulty}</span>
          <span>{lane.startDifficulty}</span>
          <span className="muted asic-hint">{t.startingDifficultyHint}</span>
        </li>
        <li className="asic-row">
          <span className="asic-label">{t.poolPower}</span>
          <span>{lane.rate}</span>
        </li>
      </ul>
      {advanced && (
        <ul className="plain mono asic-details" aria-label={t.detailsLabel(words.title)}>
          <li>{t.protocol}{lane.algo === "scrypt" ? t.litecoinUnits : ""}</li>
          <li>{t.lowestDifficulty(lane.minDifficulty)}</li>
          <li>{t.difficultyAim}</li>
          <li>{t.versionRolling}</li>
          <li>{t.extranonce}</li>
          <li>{t.mergedMining}</li>
        </ul>
      )}
    </section>
  );
}

function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function MineAsic({
  pool,
  advanced,
  testNetwork = true,
}: {
  pool: MiningPool;
  advanced: boolean;
  /** On mainnet the lanes run on a standalone parent and pay KSTD only (owner, 2026-12-20). */
  testNetwork?: boolean;
}) {
  const t = useMessages().earn.asic;
  const [address, setAddress] = useState<string | null>(null);
  const [link, setLink] = useState<PoolLinkInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [worker, setWorker] = useState(DEFAULT_WORKER);

  // The address is asked for only when the section is opened.
  async function opened(open: boolean) {
    if (!open || address !== null) return;
    try {
      const [mining, linked] = await Promise.all([api.miningAddress(), api.poolLink()]);
      setLink(linked);
      setAddress(mining);
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (pool.asic.length === 0) return null;
  // A worker name is letters, digits, "-" and "_" only, at most 24.
  const name = worker.replace(/[^A-Za-z0-9_-]/g, "").slice(0, 24);
  const user = address === null ? "" : name ? `${address}.${name}` : address;
  return (
    <details className="card mine-asic" onToggle={(e) => opened((e.currentTarget as HTMLDetailsElement).open)}>
      <summary>
        <h2>{t.title}</h2>
      </summary>
      <p>{t.intro(pool.name)}</p>
      <p className="note" role="note">
        {pool.asic.some((l) => l.parent)
          ? t.earnsWithParent
          : testNetwork
            ? t.earnsKstdOnly
            : t.earnsKstdOnlyMainnet}
      </p>
      <ErrorNote message={error} />
      {advanced && (
        <Field label={t.machineName} hint={t.machineNameHint}>
          <input value={worker} onChange={(e) => setWorker(e.target.value)} spellCheck={false} maxLength={24} />
        </Field>
      )}
      {address === null && !error ? (
        <p className="note">{t.gettingAddress}</p>
      ) : (
        address !== null &&
        pool.asic.map((lane) => <Lane key={lane.algo} lane={lane} user={user} advanced={advanced} />)
      )}
      {address !== null && link && pool.asic.some((l) => l.parent) && (
        <ParentLink link={link} onLinked={setLink} />
      )}
    </details>
  );
}

/**
 * "Get paid in Bitcoin and Litecoin": links this wallet's Bitcoin and
 * Litecoin addresses to the pool, by a message signed with the mining
 * address's key that the user approves in a separate dialog.
 */
function ParentLink({ link, onLinked }: { link: PoolLinkInfo; onLinked: (l: PoolLinkInfo) => void }) {
  const t = useMessages().earn.asic;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const changed = link.linked && (link.linkedBtc !== link.btc || link.linkedLtc !== link.ltc);
  // "Linked" only as the pool confirms it: a link it no longer has (its
  // record lost, say) is offered again.
  const lost = link.linked && link.confirmed === false;
  async function linkNow() {
    setBusy(true);
    setError(null);
    try {
      onLinked(await api.linkPoolAddresses());
      setDone(true);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }
  const nothing = !link.btc && !link.ltc;
  return (
    <section className="asic-lane" aria-label={t.getPaid}>
      <h3>{t.getPaid}</h3>
      {lost ? (
        <p className="note">{t.linkLost}</p>
      ) : link.linked ? (
        <p>
          {link.linkedLtc && link.linkedBtc
            ? t.linkedBoth
            : link.linkedLtc
              ? t.linkedLtc
              : link.linkedBtc
                ? t.linkedBtc
                : t.linkedNone}
        </p>
      ) : (
        <p>{t.notLinked}</p>
      )}
      {link.linked && link.confirmed === null && (
        <p className="muted">{t.couldNotCheck}</p>
      )}
      {link.linkedBtc && !lost && (
        <p className="muted">{t.btcTestnet4}</p>
      )}
      <p className="muted">{t.linkingExplained}</p>
      {nothing ? (
        <p className="note">{t.turnOnCoins}</p>
      ) : (
        (!link.linked || changed || lost) && (
          <button type="button" onClick={linkNow} disabled={busy}>
            {busy ? t.waitingApproval : link.linked ? t.linkNew : t.link}
          </button>
        )
      )}
      {done && <p role="status">{t.linked}</p>}
      <ErrorNote message={error} />
    </section>
  );
}

/** How often what the pool holds is asked again while Mine shows it. */
const HELD_EVERY_MS = 60_000;

/**
 * "Held for you by the pool": what the official pool holds for this wallet
 * in each coin, from the pool's own answer. It is not in the wallet yet, so
 * it is never added to the balance (ux-guide.md §4, the two money lines).
 */
export function PoolHeld() {
  const t = useMessages().earn.asic;
  const [held, setHeld] = useState<PoolHoldings | null>(null);
  useEffect(() => {
    let live = true;
    // One round at a time: never a second call beside a slow one.
    const load = oneAtATime(() =>
      api.poolHoldings().then(
        (h) => {
          if (live) setHeld(h);
        },
        () => undefined,
      ),
    );
    load();
    const timer = setInterval(load, HELD_EVERY_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);
  if (!held || !held.coins.some((c) => c.any)) return null;
  return (
    <section className="card pool-held" aria-labelledby="pool-held-heading">
      <h2 id="pool-held-heading">{t.heldTitle}</h2>
      <p className="muted">{t.heldIntro}</p>
      <ul className="plain">
        {held.coins
          .filter((c) => c.any)
          .map((c) => (
            <li key={c.coin} className="pool-held-coin">
              <strong>{COIN_NAMES[c.coin] ?? c.coin}</strong>
              <ul className="plain">
                {c.maturing !== "0" && (
                  <li>{t.maturing(c.maturing, c.coin)}</li>
                )}
                {c.owed !== "0" && (
                  <li>{t.owed(c.owed, c.coin)}</li>
                )}
                {c.inPayout !== "0" && (
                  <li>{t.inPayout(c.inPayout, c.coin)}</li>
                )}
                {c.coin !== "KSTD" && !c.addressSet && (
                  <li className="note">{t.noAddress(COIN_NAMES[c.coin] ?? c.coin)}</li>
                )}
                {c.coin === "BTC" && c.addressSet && (
                  <li className="muted">{t.paidOnTestnet4}</li>
                )}
              </ul>
            </li>
          ))}
      </ul>
    </section>
  );
}
