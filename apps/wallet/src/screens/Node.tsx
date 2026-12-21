// Advanced mode's Node tab (ADR 0032): sync details, peers, the app's event
// log, and a console that only reads from the embedded node. Nothing here
// can send money: the console refuses every command that is not read-only.
import { useEffect, useRef, useState, type FormEvent } from "react";
import { api, errorText, type ForkApproval, type LogLine, type NodeInfo, type StakeCheck } from "../api";
import { ErrorNote } from "../components";
import { fill, useMessages } from "../i18n";
import { en } from "../i18n/en";

/** How often the tab re-reads the node and the log. */
const REFRESH_MS = 2000;
/** Console entries kept on screen (never saved). */
const MAX_ENTRIES = 50;

type Entry = { command: string; output: string; failed: boolean };

function when(time: number): string {
  return new Date(time * 1000).toLocaleString();
}

function logText(lines: LogLine[]): string {
  return lines.map((l) => `${new Date(l.time * 1000).toISOString()}  ${l.text}`).join("\n");
}

/**
 * A node that showed another key than the one first seen (ADR 0043): not
 * used. Trusting its new key is for when its operator says it changed.
 */
function KeyChanged({ address, shown }: { address: string; shown: string }) {
  const t = useMessages().tools.node;
  const [trusted, setTrusted] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function trust() {
    setError(null);
    try {
      await api.trustNodeKey(address, shown);
      setTrusted(true);
    } catch (err) {
      setError(errorText(err));
    }
  }
  if (trusted) {
    return (
      <p className="note" role="status">
        {fill(t.keyTrusted, { address: <span className="mono">{address}</span> })}
      </p>
    );
  }
  return (
    <div className="note note-warn" role="alert">
      <p>
        {fill(t.keyChanged, { address: <span className="mono">{address}</span> })}
      </p>
      <p>
        {t.keyShowsNow}
        <br />
        <span className="mono wrap" aria-label={t.keyShowsNowLabel(address)}>
          {shown}
        </span>
      </p>
      {/* No in-page "are you sure": the app's own window asks next, in the
          same words (ADR 0086 item 11). */}
      <button type="button" onClick={trust}>
        {t.trustNewKey}
      </button>
      <ErrorNote message={error} />
    </div>
  );
}

/**
 * A reorganisation deeper than light mode follows by itself (header-v4
 * §4.5). Only here, on Advanced mode's Node tab, and only after typing
 * the words: a Simple-mode user can't judge which side is honest, and this
 * is the moment someone would coach them into the wrong one.
 */
function ApproveFork({ approval }: { approval: ForkApproval }) {
  const t = useMessages().tools.node;
  // The words shown are in the language showing; the English ones are
  // accepted too, so a guide written in English still works.
  const approveWords = t.approveWords;
  const [typed, setTyped] = useState("");
  const [sent, setSent] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const said = typed.trim().toLowerCase();
  const ready =
    said === approveWords.toLowerCase() || said === en.tools.node.approveWords.toLowerCase();
  async function approve(e: FormEvent) {
    e.preventDefault();
    if (!ready) return;
    setError(null);
    try {
      await api.approveLightFork(approval.fork, approval.tip);
      setSent(true);
    } catch (err) {
      setError(errorText(err));
    }
  }
  if (sent) {
    return (
      <p className="note" role="status">
        {t.approved(approval.tip_height)}
      </p>
    );
  }
  return (
    <form className="note note-warn" aria-label={t.approveOtherBranch} onSubmit={approve}>
      <p role="alert">
        {t.splitAlert(
          approval.fork_height,
          approval.tip_height,
          approval.reason === "too_deep"
            ? t.reasonTooDeep(approval.blocks)
            : t.reasonTooFar(approval.blocks),
        )}
      </p>
      <p>
        {t.attackerWarning}
      </p>
      <p className="mono wrap">
        {t.splitAt(approval.fork)}
        <br />
        {t.otherBranchAt(approval.tip)}
      </p>
      <p className="muted" id="approve-hint">
        {t.approveHint}
      </p>
      <label>
        {fill(t.typeToApprove, { words: <strong>{approveWords}</strong> })}
        <br />
        <input
          type="text"
          value={typed}
          autoComplete="off"
          spellCheck={false}
          aria-describedby="approve-hint"
          onChange={(e) => setTyped(e.target.value)}
        />
      </label>{" "}
      <button type="submit" disabled={!ready} aria-describedby="approve-ready">
        {t.approve}
      </button>
      {!ready && (
        <span className="muted" id="approve-ready">
          {" "}
          {t.typeTheWords}
        </span>
      )}
      <ErrorNote message={error} />
    </form>
  );
}

/** Light mode: what this app checked itself (header-v4 §4). */
function StakeChecking({ check }: { check: StakeCheck }) {
  const t = useMessages().tools.node;
  return (
    <section className="card" aria-labelledby="checks-heading">
      <h2 id="checks-heading">{t.checkedHere}</h2>
      <dl className="details">
        <div>
          <dt>{t.whatThisAppChecks}</dt>
          <dd>
            {check.label === "verified"
              ? t.checksVerified
              : t.checksWorkOnly(check.work_only_from)}
          </dd>
        </div>
        <div>
          <dt>{t.checkingStartedAt}</dt>
          <dd>
            {check.started_from === null
              ? t.firstBlock
              : t.startedFrom(check.started_from)}
          </dd>
        </div>
        <div>
          <dt>{t.otherBranches}</dt>
          <dd>
            {check.branch === "up_to_date"
              ? t.noHeavierBranch
              : check.branch === "heavier_pending"
                ? t.heavierPending(check.pending_height)
                : t.needsApproval}
          </dd>
        </div>
        {check.upgrade_from !== null && (
          <div>
            <dt>{t.updateNeeded}</dt>
            <dd className="note note-warn">
              {t.upgradeFrom(check.upgrade_from)}
            </dd>
          </div>
        )}
        {check.checkpoint_outdated && (
          <div>
            <dt>{t.appVersion}</dt>
            <dd className="note note-warn">
              {t.checkpointOutdated}
            </dd>
          </div>
        )}
      </dl>
      {/* A new split starts a new form: nothing typed for one carries to another. */}
      {check.approval && <ApproveFork key={check.approval.fork} approval={check.approval} />}
    </section>
  );
}

export function Node({ light = false }: { light?: boolean }) {
  const t = useMessages().tools.node;
  const [info, setInfo] = useState<NodeInfo | null>(null);
  const [logs, setLogs] = useState<LogLine[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    let live = true;
    let reading = false;
    const load = async () => {
      if (reading) return;
      reading = true;
      try {
        const [next, lines] = await Promise.all([api.nodeInfo(), api.logs()]);
        if (!live) return;
        setInfo(next);
        setLogs(lines);
        setError(null);
      } catch (err) {
        if (live) setError(errorText(err));
      } finally {
        reading = false;
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), REFRESH_MS);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, []);

  async function copyLogs() {
    try {
      await navigator.clipboard.writeText(logText(logs));
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      setError(t.copyLogFailed);
    }
  }

  return (
    <>
      <section className="card" aria-labelledby="sync-heading">
        <h1 id="sync-heading">{t.heading}</h1>
        <ErrorNote message={error} />
        {info && (
          <dl className="details">
            <div>
              <dt>{t.network}</dt>
              <dd>{info.network}</dd>
            </div>
            <div>
              <dt>{t.mode}</dt>
              <dd>
                {info.mode === "light"
                  ? t.modeLight
                  : t.modeFull}
              </dd>
            </div>
            {info.own_key && (
              <div>
                <dt>{t.ownKey}</dt>
                <dd>
                  <span className="mono wrap" aria-label={t.ownKey}>
                    {info.own_key}
                  </span>
                </dd>
              </div>
            )}
            <div>
              <dt>{t.bestBlock}</dt>
              <dd>
                {t.bestBlockAt(info.chain_height, when(info.best_block_time))}
                <br />
                <span className="mono wrap" aria-label={t.bestBlockHash}>
                  {info.best_block_hash}
                </span>
              </dd>
            </div>
            <div>
              <dt>{t.walletCheckedUpTo}</dt>
              <dd>{t.walletHeight(info.wallet_height)}</dd>
            </div>
            {info.waiting_transactions !== null && (
              <div>
                <dt>{t.waitingTransactions}</dt>
                <dd>{info.waiting_transactions}</dd>
              </div>
            )}
            {info.mode === "light" && (
              <div>
                <dt>{t.maybeCancelled}</dt>
                <dd>
                  {info.uncertain_blocks === 0
                    ? t.none
                    : t.uncertainBlocks(info.uncertain_blocks)}
                </dd>
              </div>
            )}
            {info.queue_incomplete && (
              <div>
                <dt>{t.paymentsOnTheirWay}</dt>
                <dd>
                  {t.queueIncomplete}
                </dd>
              </div>
            )}
            <div>
              <dt>{t.lastSyncWithNews}</dt>
              <dd>
                {info.last_sync
                  ? t.lastSync(
                      when(info.last_sync.time),
                      info.last_sync.height,
                      info.last_sync.blocks_checked,
                      info.last_sync.blocks_downloaded,
                      info.last_sync.blocks_undone,
                    )
                  : t.nothingNew}
              </dd>
            </div>
            {info.last_sync_error && (
              <div>
                <dt>{t.lastSyncProblem}</dt>
                <dd className="note note-error">{info.last_sync_error}</dd>
              </div>
            )}
          </dl>
        )}
      </section>

      {info?.stake_check && <StakeChecking check={info.stake_check} />}

      <section className="card" aria-labelledby="peers-heading">
        <h2 id="peers-heading">
          {info?.mode === "light"
            ? t.nodesInUseCount(info?.peers.length ?? 0)
            : t.peersCount(info?.peers.length ?? 0)}
        </h2>
        {info?.key_changed_nodes.map((changed) => (
          <KeyChanged
            key={`${changed.node} ${changed.key}`}
            address={changed.node}
            shown={changed.key}
          />
        ))}
        {info && info.banned_nodes.length > 0 && (
          <p className="note note-warn" role="status">
            {fill(t.bannedNodes, {
              nodes: <span className="mono">{info.banned_nodes.join(", ")}</span>,
            })}
          </p>
        )}
        <p className="muted">
          {info?.mode === "light"
            ? t.encryptionLight
            : t.encryptionFull}
        </p>
        {info && info.peers.length === 0 ? (
          <p className="note">{t.notConnected}</p>
        ) : info?.mode === "light" ? (
          <ul className="plain mono" aria-label={t.nodesInUse}>
            {info.peers.map((peer) => (
              <li key={peer.id}>
                {peer.address}
                <br />
                <span className="wrap">{peer.key}</span>
              </li>
            ))}
          </ul>
        ) : (
          <div style={{ overflowX: "auto" }}>
          <table className="peers">
            <thead>
              <tr>
                <th scope="col">#</th>
                <th scope="col">{t.address}</th>
                <th scope="col">{t.direction}</th>
                <th scope="col">{t.theirBlock}</th>
                <th scope="col">{t.key}</th>
              </tr>
            </thead>
            <tbody>
              {(info?.peers ?? []).map((peer) => (
                <tr key={peer.id}>
                  <td>{peer.id}</td>
                  <td className="mono">{peer.address}</td>
                  <td>
                    {peer.client
                      ? t.clientPeer
                      : peer.inbound
                        ? t.inboundPeer
                        : t.outboundPeer}
                  </td>
                  <td>{peer.height_at_connect ?? "—"}</td>
                  <td className="mono wrap">{peer.key}</td>
                </tr>
              ))}
            </tbody>
          </table>
          </div>
        )}
      </section>

      {info && info.relay_keys.length > 0 && (
        <section className="card" aria-labelledby="relay-keys-heading">
          <h2 id="relay-keys-heading">{t.chatRelays}</h2>
          <p className="muted">
            {t.relayKeysIntro}
          </p>
          <ul className="plain" aria-label={t.relayKeys}>
            {info.relay_keys.map((r) => (
              <li key={r.relay}>
                <span className="mono">{r.relay}</span>
                <br />
                <span className="mono wrap">{r.key ?? t.notSeenYet}</span>
              </li>
            ))}
          </ul>
        </section>
      )}

      <section className="card" aria-labelledby="log-heading">
        <h2 id="log-heading">{t.log}</h2>
        <p className="muted">
          {t.logIntro}
        </p>
        <button type="button" onClick={copyLogs} disabled={logs.length === 0}>
          {copied ? t.copied : t.copyLog}
        </button>
        {logs.length === 0 ? (
          <p className="note">{t.nothingLogged}</p>
        ) : (
          <ol className="plain mono log-lines" aria-label={t.logLines} reversed>
            {[...logs].reverse().map((line, i) => (
              <li key={`${line.time}-${logs.length - i}`}>
                <span className="muted">{when(line.time)}</span> {line.text}
              </li>
            ))}
          </ol>
        )}
      </section>

      {/* The console reads from this computer's own node, which light mode has none of. */}
      {light ? (
        <section className="card" aria-labelledby="console-heading">
          <h2 id="console-heading">{t.console}</h2>
          <p className="note">
            {t.consoleNeedsFull}
          </p>
        </section>
      ) : (
        <Console />
      )}
    </>
  );
}

/** Runs read-only node commands. History is on screen only, never saved. */
function Console() {
  const t = useMessages().tools.node;
  const [line, setLine] = useState("");
  const [entries, setEntries] = useState<Entry[]>([]);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  async function run(e: FormEvent) {
    e.preventDefault();
    const command = line.trim();
    if (command === "" || busy) return;
    setBusy(true);
    let entry: Entry;
    try {
      entry = { command, output: await api.rpcConsole(command), failed: false };
    } catch (err) {
      entry = { command, output: errorText(err), failed: true };
    }
    setEntries((old) => [entry, ...old].slice(0, MAX_ENTRIES));
    setLine("");
    setBusy(false);
    input.current?.focus();
  }

  return (
    <section className="card" aria-labelledby="console-heading">
      <h2 id="console-heading">{t.console}</h2>
      <p className="muted">
        {fill(t.consoleIntro, {
          info: <code>getblockchaininfo</code>,
          block: <code>getblock</code>,
        })}
      </p>
      <form className="row" onSubmit={run}>
        <label className="field" style={{ flex: 1 }}>
          <span className="field-label">{t.command}</span>
          <input
            ref={input}
            className="mono"
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            value={line}
            onChange={(e) => setLine(e.target.value)}
          />
        </label>
        <button className="primary" type="submit" disabled={busy || line.trim() === ""}>
          {busy ? t.running : t.run}
        </button>
      </form>
      {/* Not a live region: a reply can be 64 KB of JSON. The newest entry
          is first, right below the field. */}
      <div role="region" aria-label={t.consoleOutput}>
        {entries.map((entry, i) => (
          <div key={entries.length - i} className="console-entry">
            <p className="mono">&gt; {entry.command}</p>
            <pre className={entry.failed ? "note note-error" : "mono console-output"}>
              {entry.output}
            </pre>
          </div>
        ))}
      </div>
    </section>
  );
}
