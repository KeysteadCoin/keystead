// How the app reaches the network (ADR 0034): its own full node, or light
// mode through other people's nodes. Used in Settings and before setup.
import { useEffect, useRef, useState, type FormEvent } from "react";
import { api, errorText, type ConnectionSettings, type Mode, type Reachability } from "../api";
import { ErrorNote, Field } from "../components";
import { messages, useMessages } from "../i18n";

/**
 * Said wherever light mode can be chosen (ADR 0034, "The limit of a light
 * wallet", as changed by header-v4 §4.6: the votes are checked here now).
 */
export function LIGHT_WARNING(): string {
  return messages().tools.connection.lightWarning;
}

/** The honest limit of the check after time away (header-v4 §4.5, "Staleness"). */
export function LIGHT_AWAY_NOTE(): string {
  return messages().tools.connection.lightAwayNote;
}

/** Said when light mode's list is the built-in seed nodes (ADR 0083). */
export function SEEDS_NOTE(): string {
  return messages().tools.connection.seedsNote;
}

/** Said beside the switch that makes this computer findable (ADR 0084). */
export function ACCEPT_NOTE(): string {
  return messages().tools.connection.acceptNote;
}

export function UPNP_NOTE(): string {
  return messages().tools.connection.upnpNote;
}

function parseNodes(text: string): string[] {
  return text
    .split(/[\s,]+/)
    .map((s) => s.trim())
    .filter((s) => s !== "");
}

/**
 * One calm note when other nodes can't reach this computer (owner,
 * 2026-12-09): what it means and how to fix it. Shown only when the wallet's
 * node accepts connections and a seed found it couldn't connect back; never
 * repeated elsewhere.
 */
export function ReachNote() {
  const t = useMessages().tools.connection;
  const [reach, setReach] = useState<Reachability | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let live = true;
    api.reachability().then(
      (r) => live && setReach(r),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, []);
  if (!reach || !reach.accepting || reach.reachable !== false) return null;
  const windows = reach.firewall_rule !== null;
  async function allow() {
    setError(null);
    setBusy(true);
    try {
      await api.allowThroughFirewall();
      setReach(await api.reachability());
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }
  return (
    <div className="note" role="note" aria-label={t.reachTitle}>
      <p>
        <strong>{t.reachTitle}</strong>
      </p>
      <p>{t.reachBody}</p>
      {windows ? (
        <>
          {reach.firewall_rule ? (
            <p>{t.firewallDone}</p>
          ) : (
            <>
              <button type="button" onClick={allow} disabled={busy}>
                {t.firewallAllow}
              </button>
              <p className="muted">{t.firewallAllowNote(reach.port)}</p>
            </>
          )}
          <p className="muted">{t.privateHow}</p>
          <p className="muted">{t.routerHow(reach.port)}</p>
          <p className="muted">{t.manualHow}</p>
        </>
      ) : (
        <p className="muted">{t.otherSystemsHow(reach.port)}</p>
      )}
      <ErrorNote message={error} />
    </div>
  );
}

export function ConnectionChoice({
  running,
  onSaved,
  walletExists = true,
  showStats = false,
}: {
  /** The mode running now; saved changes apply after a restart. */
  running: Mode;
  onSaved?: (settings: ConnectionSettings) => void;
  /** False before setup: there is no wallet to lock on restart. */
  walletExists?: boolean;
  /** Offer "Count this node in network stats": Advanced mode's Settings only. */
  showStats?: boolean;
}) {
  const t = useMessages().tools.connection;
  const [saved, setSaved] = useState<ConnectionSettings | null>(null);
  const [mode, setModeState] = useState<Mode>(running);
  const [nodes, setNodesState] = useState("");
  // On by default (owner 2026-11-20, ADR 0113).
  const [accept, setAcceptState] = useState(true);
  // Asking the router for a port while accepting (ADR 0113): on unless
  // turned off.
  const [upnp, setUpnpState] = useState(true);
  // The network page's count (docs/design/network-stats.md): on unless off.
  const [stats, setStatsState] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);
  // Saved while this screen is open: it applies after a restart.
  const [savedNow, setSavedNow] = useState(false);
  // The network's built-in seed nodes, offered as light mode's first
  // nodes when the list is empty (ADR 0083).
  const [seeds, setSeeds] = useState<string[]>([]);
  // The user has changed the form: a late answer must not overwrite it.
  const edited = useRef(false);
  const setMode = (m: Mode) => {
    edited.current = true;
    setModeState(m);
    if (m === "light" && parseNodes(nodes).length === 0 && seeds.length > 0) {
      setNodesState(seeds.join("\n"));
    }
  };
  const setNodes = (text: string) => {
    edited.current = true;
    setNodesState(text);
  };
  const setAccept = (on: boolean) => {
    edited.current = true;
    setAcceptState(on);
  };
  const setUpnp = (on: boolean) => {
    edited.current = true;
    setUpnpState(on);
  };
  const setStats = (on: boolean) => {
    edited.current = true;
    setStatsState(on);
  };

  useEffect(() => {
    let live = true;
    api.connectionSettings().then(
      (s) => {
        if (!live) return;
        setSaved(s);
        if (!edited.current) {
          setModeState(s.mode);
          setNodesState(s.nodes.join("\n"));
          setAcceptState(s.accept_connections ?? true);
          setUpnpState(!(s.upnp_off ?? false));
          setStatsState(s.count_in_stats ?? true);
        }
      },
      (e) => live && setError(errorText(e)),
    );
    api.seedNodes().then(
      (s) => live && setSeeds(s),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, []);

  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    try {
      const result = await api.setConnectionSettings({
        mode,
        nodes: parseNodes(nodes),
        accept_connections: accept,
        upnp_off: !upnp,
        count_in_stats: stats,
      });
      setSaved(result);
      setSavedNow(true);
      setNodesState(result.nodes.join("\n"));
      onSaved?.(result);
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function restart() {
    setRestarting(true);
    try {
      await api.restartApp();
    } catch (err) {
      setError(errorText(err));
    }
    // Normally the app has gone by now; if not, the button comes back.
    setRestarting(false);
  }

  const listed = parseNodes(nodes).length;
  const modeChange = saved !== null && saved.mode !== running;
  const pending = saved !== null && (savedNow || modeChange);
  // The form differs from what is saved: a restart would not apply it.
  const unsaved =
    saved !== null &&
    (mode !== saved.mode ||
      parseNodes(nodes).join("\n") !== saved.nodes.join("\n") ||
      accept !== (saved.accept_connections ?? true) ||
      upnp === (saved.upnp_off ?? false) ||
      stats !== (saved.count_in_stats ?? true));

  return (
    <form onSubmit={save}>
      <fieldset className="choice">
        <legend>{t.legend}</legend>
        <label className="check">
          <input
            type="radio"
            name="connection-mode"
            checked={mode === "full"}
            onChange={() => setMode("full")}
          />
          {t.full}
        </label>
        <label className="check">
          <input
            type="radio"
            name="connection-mode"
            checked={mode === "light"}
            onChange={() => setMode("light")}
          />
          {t.light}
        </label>
      </fieldset>
      {mode === "light" && (
        <>
          <p className="note note-warn" role="note">
            {LIGHT_WARNING()}
          </p>
          <p className="muted">{LIGHT_AWAY_NOTE()}</p>
        </>
      )}
      <Field
        label={mode === "light" ? t.nodesToUse : t.nodesToConnect}
        hint={t.nodesHint}
      >
        <textarea
          rows={3}
          value={nodes}
          spellCheck={false}
          autoCapitalize="none"
          onChange={(e) => setNodes(e.target.value)}
        />
      </Field>
      {mode === "light" && seeds.length > 0 && parseNodes(nodes).every((n) => seeds.includes(n)) && listed > 0 && (
        <p className="muted">{SEEDS_NOTE()}</p>
      )}
      {mode === "full" && (
        <>
          <label className="check">
            <input type="checkbox" checked={accept} onChange={(e) => setAccept(e.target.checked)} />
            {t.helpNetwork}
          </label>
          <p className="muted">{ACCEPT_NOTE()}</p>
          {accept && (
            <>
              <label className="check">
                <input type="checkbox" checked={upnp} onChange={(e) => setUpnp(e.target.checked)} />
                {t.openPort}
              </label>
              <p className="muted">{UPNP_NOTE()}</p>
            </>
          )}
          {showStats && (
            <>
              <label className="check">
                <input type="checkbox" checked={stats} onChange={(e) => setStats(e.target.checked)} />
                {t.countStats}
              </label>
              <p className="muted">{t.countStatsNote}</p>
            </>
          )}
        </>
      )}
      {mode === "light" && listed === 1 && (
        <p className="muted">
          {t.oneNode}
        </p>
      )}
      <ErrorNote message={error} />
      <div className="row">
        <button className="primary" type="submit">
          {t.save}
        </button>
        {pending && (
          <button type="button" onClick={restart} disabled={restarting || unsaved}>
            {restarting ? t.restarting : t.restartNow}
          </button>
        )}
      </div>
      {pending && (
        <p className="note" role="status">
          {t.saved}{" "}
          {modeChange
            ? saved.mode === "light"
              ? t.lightAfterRestart
              : t.fullAfterRestart
            : t.nodeListAfterRestart}
          {walletExists && t.lockedFirstSuffix}
        </p>
      )}
      {pending && unsaved && (
        <p className="muted">{t.saveFirst}</p>
      )}
    </form>
  );
}
