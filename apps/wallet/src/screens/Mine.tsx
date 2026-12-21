// The miner tab: one Start/Stop button with sensible defaults. Mining is
// always the user's choice and its state is always on screen.
import { useEffect, useState } from "react";
import { api, errorText, type GpuIntensity, type GpuLaneInfo, type MinerInfo, type PoolShares } from "../api";
import { ErrorNote, Field } from "../components";
import { fill, messages, useLocale, useMessages } from "../i18n";
import { LARGE_POOL_BP, type MiningPool } from "./soon/MiningPools.data";
import { MineAsic, PoolHeld } from "./MineAsic";
import { oneAtATime, useOneAtATime } from "../oneAtATime";

/** 1234567 -> "1.2 million", so nobody has to count digits. */
export function plainNumber(n: number): string {
  const t = messages().earn.mine;
  if (n >= 1_000_000_000) return t.billion((n / 1_000_000_000).toFixed(1));
  if (n >= 1_000_000) return t.million((n / 1_000_000).toFixed(1));
  if (n >= 10_000) return t.thousand(Math.round(n / 1_000));
  return n.toLocaleString("en-US");
}

/** "Shares: 212 accepted · 1 rejected" while a lane mines for a pool. */
function sharesText(shares: PoolShares): string {
  return messages().earn.mine.shares(
    shares.accepted.toLocaleString("en-US"),
    shares.rejected.toLocaleString("en-US"),
  );
}

type MineMode = "pool" | "solo";

function pauseText(reason: string): string {
  const t = messages().earn.mine;
  if (reason === "battery") {
    return t.pausedBattery;
  }
  if (reason === "hot") return t.pausedHot;
  return t.paused;
}

/** Tenths of a GB as text: 28 -> "2.8". */
function gbText(tenths: number): string {
  return `${Math.floor(tenths / 10)}.${tenths % 10}`;
}

/** The headline while mining is switched on but no lane is hashing: every
 * running lane is held (at the cap, paused, or getting ready). The cap
 * where any lane is at it, else a pause, else getting ready; null while
 * any running lane is mining, so "Mining is on" is never said while
 * nothing is. */
export function heldHeadline(info: MinerInfo): "cap" | "paused" | "preparing" | null {
  if (!info.running) return null;
  const lanes: { capped: boolean; paused: boolean; preparing: boolean }[] = [];
  if (info.cpu) lanes.push({ capped: info.capped, paused: info.paused !== null, preparing: info.preparing });
  if (info.gpu) lanes.push({ capped: info.gpu.capped, paused: info.gpu.paused !== null, preparing: info.gpu.preparing });
  if (lanes.length === 0 || !lanes.every((l) => l.capped || l.paused || l.preparing)) return null;
  if (lanes.some((l) => l.capped)) return "cap";
  if (lanes.some((l) => l.paused)) return "paused";
  return "preparing";
}

/** What to say about lanes at the cap: which, in plain words, and a lane
 * with room this machine can run, or that mining resumes by itself.
 * Empty when no lane is capped. */
export function capLines(info: MinerInfo, advanced: boolean): string[] {
  const t = messages().earn.mine;
  const cpuCapped = info.cpu && info.capped;
  const gpuCapped = info.gpu?.capped === true;
  if (!info.running || (!cpuCapped && !gpuCapped)) return [];
  const lines: string[] = [];
  if (cpuCapped) lines.push(t.atCap(t.laneCpu));
  if (gpuCapped) lines.push(t.atCap(t.laneGpu));
  const room = info.lane_room;
  if (cpuCapped && !gpuCapped) {
    if (info.gpu) lines.push(info.gpu.paused ? t.capWait : t.capOtherOn(t.laneGpu));
    else if (info.gpus.length > 0 && room?.gpu) lines.push(advanced ? t.capTryGpu : t.capTryGpuSimple);
    else lines.push(t.capWait);
  } else if (gpuCapped && !cpuCapped) {
    if (info.cpu) lines.push(info.paused ? t.capWait : t.capOtherOn(t.laneCpu));
    else if (room?.cpu) lines.push(advanced ? t.capTryCpu : t.capTryCpuSimple);
    else lines.push(t.capWait);
  } else {
    lines.push(t.capWait);
  }
  return lines;
}

/** The graphics card's state in plain words, one line. */
export function gpuStateText(gpu: GpuLaneInfo): string {
  const s = messages().earn.mine.gpuStates;
  if (gpu.paused === "hot") return s.hot;
  if (gpu.paused === "battery") return s.battery;
  if (gpu.paused) return s.paused;
  if (gpu.capped) return s.capped;
  if (gpu.preparing) return s.dag;
  if (gpu.problem) return s.problem;
  if (gpu.tries_per_second === 0) return s.waiting;
  return s.mining;
}

/** A figure a pool didn't give: a dash, never a sample. */
const NO_FIGURE = "–";

/** Whether a lane's problem is only the node waiting for the launch
 * beacon, which Simple mode words as the launch note instead; any other
 * problem still shows. */
function isBeaconWait(problem: string): boolean {
  return problem.startsWith("waiting for the launch beacon");
}

/** Simple mode's words while mining waits for launch (ADR 0126): before
 * the launch time, when it starts (UTC and local); after it, that the
 * launch signal is arriving. `null` when not waiting, or in Advanced
 * mode, which keeps the technical status. */
export function launchNote(
  info: Pick<MinerInfo, "running" | "waiting_for_launch">,
  advanced: boolean,
  t: { launchWaiting: (date: string, time: string, local: string) => string; launchArriving: string },
  locale: string,
  nowSecs: number = Date.now() / 1000,
): string | null {
  const at = info.waiting_for_launch;
  if (advanced || !info.running || at === null || at === undefined) return null;
  if (nowSecs >= at) return t.launchArriving;
  const when = new Date(at * 1000);
  // English as written in the announcement: "24 December".
  const lang = locale === "en" ? "en-GB" : locale;
  const date = new Intl.DateTimeFormat(lang, { day: "numeric", month: "long", timeZone: "UTC" }).format(when);
  const time = new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" }).format(when);
  const local = new Intl.DateTimeFormat(lang, {
    weekday: "short",
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
  }).format(when);
  return t.launchWaiting(date, time, local);
}

export function Mine({ advanced, light = false, testNetwork = false }: {
  advanced: boolean;
  light?: boolean;
  /** Regtest or testnet: test coins; the official pool also pays BTC and
   * LTC there. Whether pools are open comes from the backend's pool list:
   * mainnet has its official pool from genesis (ADR 0105's addendum). */
  testNetwork?: boolean;
}) {
  const m = useMessages();
  const [locale] = useLocale();
  const t = m.earn.mine;
  const [info, setInfo] = useState<MinerInfo | null>(null);
  const [threads, setThreads] = useState("");
  const [intensity, setIntensity] = useState<GpuIntensity>("medium");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [exported, setExported] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  // How to mine (prototype: "Join a pool" / "Mine solo"). "Join a pool"
  // mines for the chosen pool; on a network with no pool (the backend lists
  // none) it says so plainly and Start mines solo.
  const [mode, setMode] = useState<MineMode>("solo");
  // Only the backend's list, never sample pools: an invented figure would
  // mislead. `null` until it first answers.
  const [livePools, setLivePools] = useState<MiningPool[] | null>(null);
  const pools = livePools ?? [];
  const poolsOpen = pools.length > 0;
  // Said only once the backend has answered that there is none.
  const noPools = livePools !== null && !poolsOpen;
  const [poolId, setPoolId] = useState<string | null>(null);
  const pool: MiningPool | undefined = pools.find((p) => p.id === poolId) ?? pools[0];
  const forPool = poolsOpen && mode === "pool";
  // Advanced: each lane's pool address, starting from the chosen pool's.
  const [cpuUrl, setCpuUrl] = useState<string | null>(null);
  const [gpuUrl, setGpuUrl] = useState<string | null>(null);

  function pickPool(id: string) {
    setPoolId(id);
    setCpuUrl(null);
    setGpuUrl(null);
  }

  async function exportConfig() {
    setError(null);
    setCopied(false);
    try {
      const chosen = Number.parseInt(threads, 10);
      setExported(await api.minerConfig(chosen > 0 ? chosen : null));
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function copyConfig() {
    if (!exported) return;
    try {
      await navigator.clipboard.writeText(exported);
      setCopied(true);
    } catch {
      setError(messages().earn.mine.copyFailed);
    }
  }

  // One call at a time: a status that takes longer than the second
  // between polls is never asked again beside itself.
  const rounds = useOneAtATime(() => api.minerStatus().then(setInfo, () => undefined));
  const refresh = rounds.now;

  // The real pool list: once on opening (whether there is a pool at all),
  // and every half minute while "Join a pool" is open.
  useEffect(() => {
    if (light) return;
    // One round at a time: never a second call beside a slow one.
    const load = oneAtATime(() => api.miningPools().then(setLivePools, () => undefined));
    load();
    if (mode !== "pool") return;
    const timer = setInterval(load, 30_000);
    return () => clearInterval(timer);
  }, [light, mode]);

  /** The chosen pool's address for each lane (Advanced: as typed). */
  function poolUrls(): { cpu: string; gpu: string } | null {
    if (!forPool) return null;
    return { cpu: cpuUrl ?? pool?.cpuUrl ?? "", gpu: gpuUrl ?? pool?.gpuUrl ?? "" };
  }

  useEffect(() => {
    // Light mode has no miner to ask about.
    if (light) return;
    rounds.poll();
    const timer = setInterval(rounds.poll, 1000);
    return () => clearInterval(timer);
  }, [rounds, light]);

  // Advanced mode: the processor on its own, apart from the graphics card.
  async function toggleCpu() {
    if (!info) return;
    setBusy(true);
    setError(null);
    try {
      if (info.cpu) {
        await api.minerStopCpu();
        refresh();
      } else {
        const chosen = Number.parseInt(threads, 10);
        setInfo(await api.minerStart(chosen > 0 ? chosen : null, false, poolUrls()));
      }
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function toggleGpu(index: number) {
    if (!info) return;
    setBusy(true);
    setError(null);
    try {
      if (info.gpu) {
        await api.minerStopGpu();
        refresh();
      } else {
        setInfo(await api.minerStartGpu(index, intensity, poolUrls()?.gpu ?? null));
      }
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function toggle() {
    if (!info) return;
    setBusy(true);
    setError(null);
    try {
      if (info.running) {
        await api.minerStop();
        refresh();
      } else {
        const chosen = Number.parseInt(threads, 10);
        // Simple mode's one button runs every lane this computer can run
        // safely (ADR 0067); Advanced mode switches the graphics card itself.
        setInfo(await api.minerStart(advanced && chosen > 0 ? chosen : null, !advanced, poolUrls()));
      }
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  if (light) {
    return (
      <section className="page">
        <h1>{t.earnByMining}</h1>
        <div className="card narrow">
        <p className="note note-warn" role="note">
          {t.needsFullNode}
        </p>
        </div>
      </section>
    );
  }

  if (!info) {
    return (
      <section className="page">
        <h1>{t.earnByMining}</h1>
        <div className="card narrow">
        <p className="note">{t.checking}</p>
        </div>
      </section>
    );
  }

  const pct = (bp: number | null) => (bp === null ? NO_FIGURE : `${(bp / 100).toFixed(bp % 100 === 0 ? 0 : 1)}%`);
  const held = heldHeadline(info);
  const capped = capLines(info, advanced);
  const launch = launchNote(info, advanced, t, locale);
  const suggestion = info.suggested_threads === null ? null : t.threadsSuggestion(info.suggested_threads);
  return (
    <section className="page mine">
      <h1>{t.title}</h1>
      {/* The prototype's one big round button, the state under it. */}
      <div className="card mine-hero">
        <button
          className={info.running ? "mine-orb mine-orb-on" : "mine-orb"}
          aria-label={info.running ? t.stopMining : t.startMining}
          onClick={toggle}
          disabled={busy}
        >
          {info.running ? t.stop : t.start}
        </button>
        <p className={info.running && !held ? "state state-on" : "state"} role="status">
          {held === "cap"
            ? t.pausedCap
            : held === "paused"
              ? t.pausedHeadline
              : held === "preparing"
                ? t.preparingHeadline
                : info.running
                  ? t.miningOn
                  : t.miningOff}
        </p>
        {info.running && info.lanes.length > 0 && <p className="lanes">{info.lanes.join(" · ")}</p>}
        <p className="mine-intro">
          {info.auto_gpu !== null || info.gpu
            ? t.usesBoth
            : t.usesCpu}
        </p>

        {launch && (
          <p className="note" role="status">
            {launch}
          </p>
        )}
        {info.running && info.preparing && (
          <p className="note" role="status">
            {t.preparing}
          </p>
        )}
        {capped.length > 0 && (
          <p className="note note-warn" role="status">
            {capped.join(" ")}
          </p>
        )}
        {info.running && info.low_memory && (
          <p className="note note-warn" role="note">
            {info.memory_to_free_tenths !== null
              ? t.lowMemoryFree(gbText(info.memory_to_free_tenths))
              : t.lowMemoryNeeds(gbText(info.fast_mode_needs_tenths))}
            {suggestion && ` ${suggestion}`}
          </p>
        )}
        {info.running && info.paused && (
          <p className="note note-warn" role="alert">
            {pauseText(info.paused)}
          </p>
        )}
        {info.running && info.gpu?.paused === "hot" && (
          <p className="note note-warn" role="alert">
            {t.gpuHot}
          </p>
        )}
        {info.running && info.gpu?.paused === "battery" && (
          <p className="note note-warn" role="alert">
            {t.gpuBattery}
          </p>
        )}
        {info.running && info.problem && !(launch && isBeaconWait(info.problem)) && (
          <ErrorNote message={t.problem(info.problem)} />
        )}
        {info.gpu?.problem && !(launch && isBeaconWait(info.gpu.problem)) && (
          <ErrorNote message={t.gpuProblem(info.gpu.problem)} />
        )}
        {!advanced && info.gpus.length > 0 && info.auto_gpu === null && !info.gpu && (
          <p className="note" role="note">
            {t.gpuNoTempSimple}
          </p>
        )}
        {!advanced && !info.running && info.auto_gpu !== null && (
          <p className="note" role="note">
            {t.usesBothNote}
          </p>
        )}
        <ErrorNote message={error} />
        <p className="muted mine-fine">{t.whereCoinsAppear}</p>
      </div>

      {(info.cpu || (info.running && info.gpu)) && (
        <div className="mine-stats" aria-label={t.miningNow}>
          {info.cpu && (
            <ul className="plain">
              <li>{t.usingThreads(info.threads, info.max_threads)}</li>
              <li>
                {t.speed(plainNumber(info.tries_per_second))}
                <span className="muted">{t.eachTry}</span>
              </li>
              {info.shares && <li className="muted mine-shares">{sharesText(info.shares)}</li>}
              <li>{t.blocksFound(info.blocks_found)}</li>
              {info.temperature !== null && (
                <li>
                  {t.cpuTemperature(info.temperature.toFixed(0))}
                  <span className="muted">{t.pausesAbove85}</span>
                </li>
              )}
            </ul>
          )}
          {info.running && info.gpu && (
            <ul className="plain">
              <li>{gpuStateText(info.gpu)}</li>
              <li>{t.gpuSpeed(plainNumber(info.gpu.tries_per_second))}</li>
              {info.gpu.shares && <li className="muted mine-shares">{sharesText(info.gpu.shares)}</li>}
              <li>{t.gpuBlocksFound(info.gpu.blocks_found)}</li>
            </ul>
          )}
        </div>
      )}

      {/* How to mine (prototype): two choices; the pool list shows with
          "Join a pool": the backend's real pools (the official pool on
          mainnet too, from genesis); on a network with none, one plain note
          instead, with no invented pools or figures. */}
      <section className="card mine-how" aria-labelledby="mine-how-heading">
        <h2 id="mine-how-heading">{t.howToMine}</h2>
        <div className="mine-ways" role="group" aria-label={t.howToMine}>
          <button
            type="button"
            className={mode === "pool" ? "mine-way mine-way-on" : "mine-way"}
            aria-pressed={mode === "pool"}
            onClick={() => setMode("pool")}
          >
            <strong>
              {fill(t.joinPool, {
                soon: noPools && <span className="soon">{m.earn.comingSoon}</span>,
              })}
            </strong>
            <span>{t.joinPoolText}</span>
          </button>
          <button
            type="button"
            className={mode === "solo" ? "mine-way mine-way-on" : "mine-way"}
            aria-pressed={mode === "solo"}
            onClick={() => setMode("solo")}
          >
            <strong>{t.mineSolo}</strong>
            <span>{t.mineSoloText}</span>
          </button>
        </div>
        {mode === "pool" && !poolsOpen ? (
          noPools && (
            <p className="note" role="note">
              {t.poolsNotOpen}
            </p>
          )
        ) : mode === "pool" ? (
          <div className="mine-pools" aria-label={t.pools}>
            <div className="mine-pool mine-pool-head" aria-hidden="true">
              <span>{t.colPool}</span>
              <span>{t.colPower}</span>
              <span>{t.colFee}</span>
              <span>{t.colShare}</span>
              <span>{t.colMiners}</span>
              <span>{t.colMinPayout}</span>
            </div>
            <ul className="plain" aria-label={t.poolsYouCanJoin}>
              {pools.map((p) => (
                <li key={p.id}>
                  <button
                    type="button"
                    className={p.id === pool?.id ? "mine-pool mine-pool-on" : "mine-pool"}
                    aria-pressed={p.id === pool?.id}
                    onClick={() => pickPool(p.id)}
                  >
                    <span>
                      <strong>{p.name}</strong>
                      <span className="muted">{p.note}</span>
                    </span>
                    <span className="mono">
                      CPU {p.cpuRate}
                      <br />
                      GPU {p.gpuRate}
                    </span>
                    <span>{pct(p.feeBp)}</span>
                    <span className={p.shareBp !== null && p.shareBp >= LARGE_POOL_BP ? "mine-big" : "mine-share"}>
                      {pct(p.shareBp)}
                    </span>
                    <span>{p.miners === null ? NO_FIGURE : p.miners.toLocaleString("en-US")}</span>
                    <span>{p.minPayout}</span>
                  </button>
                </li>
              ))}
            </ul>
            {pool && pool.shareBp !== null && pool.shareBp >= LARGE_POOL_BP && (
              <p className="note note-warn" role="note">
                {t.largePool}
              </p>
            )}
            <p className="muted mine-fine">{t.poolFees}</p>
            <p className="muted mine-fine">{testNetwork ? t.poolPays : t.poolPaysMainnet}</p>
          </div>
        ) : (
          <p className="note note-warn" role="note">
            {poolsOpen ? t.soloLuck : t.soloLuckNoPools}
          </p>
        )}
      </section>
      {/* Mining machines connect to the pool themselves (test networks). */}
      {forPool && pool && <MineAsic pool={pool} advanced={advanced} testNetwork={testNetwork} />}
      {/* What the official pool holds for this wallet, as it says. */}
      {forPool && pool?.official && <PoolHeld />}
      {advanced && (
        <div className="card advanced mine-advanced">
          <h2>{t.details}</h2>
          {!info.cpu && (
            <Field
              label={t.threadsLabel}
              hint={
                suggestion
                  ? `${t.threadsHint(info.max_threads, info.threads)} ${suggestion}`
                  : t.threadsHint(info.max_threads, info.threads)
              }
            >
              <input
                inputMode="numeric"
                value={threads}
                onChange={(e) => setThreads(e.target.value.replace(/\D/g, ""))}
              />
            </Field>
          )}
          {info.gpus.length > 0 && (
            <button onClick={toggleCpu} disabled={busy}>
              {info.cpu ? t.stopCpu : t.mineCpu}
            </button>
          )}
          {info.gpus.length > 0 && !info.gpu && (
            <Field
              label={t.intensityLabel}
              hint={t.intensityHint}
            >
              <select
                value={intensity}
                onChange={(e) => setIntensity(e.target.value as GpuIntensity)}
              >
                <option value="low">{t.intensityLow}</option>
                <option value="medium">{t.intensityMedium}</option>
                <option value="high">{t.intensityHigh}</option>
              </select>
            </Field>
          )}
          {info.gpus.length > 0 && (
            <>
              <h2>{t.graphicsCard}</h2>
              <p>
                {t.gpuIntro}
                {info.auto_gpu === null && t.gpuNoTemp}
              </p>
              {info.gpus.map((name, index) => {
                // One card mines at a time: only its own button stops it.
                const mining = info.gpu?.index === index;
                const other = info.gpu !== null && !mining;
                return (
                  <button
                    key={name + index}
                    onClick={() => toggleGpu(index)}
                    disabled={busy || other}
                  >
                    {mining
                      ? t.stopOn(name)
                      : other
                        ? t.mineOnStopOther(name)
                        : t.mineOn(name)}
                  </button>
                );
              })}
              {info.gpu && (
                <ul className="plain mono">
                  <li>{t.intensityIs(info.gpu.intensity)}</li>
                  <li>
                    {fill(t.gpuTemperature, {
                      value:
                        info.gpu.temperature === null
                          ? t.notReportedByDriver
                          : `${info.gpu.temperature.toFixed(0)} °C`,
                    })}
                  </li>
                </ul>
              )}
            </>
          )}
          {mode === "pool" && pool ? (
            <>
              <Field
                label={t.cpuPoolLabel}
                hint={t.poolHint(pool.name)}
              >
                <input className="mono" value={cpuUrl ?? pool.cpuUrl} onChange={(e) => setCpuUrl(e.target.value)} spellCheck={false} />
              </Field>
              <Field
                label={t.gpuPoolLabel}
                hint={t.poolHint(pool.name)}
              >
                <input className="mono" value={gpuUrl ?? pool.gpuUrl} onChange={(e) => setGpuUrl(e.target.value)} spellCheck={false} />
              </Field>
            </>
          ) : (
            <p className="mono">{t.againstNode}</p>
          )}
          <ul className="plain mono">
            <li>{t.algorithm(info.algorithm)}</li>
            {info.fast_mode !== null && (
              <li>{info.fast_mode ? t.modeFast : t.modeLowMemory}</li>
            )}
            <li>
              {fill(t.cpuTemperatureIs, {
                value:
                  info.temperature === null
                    ? t.notReportedByComputer
                    : `${info.temperature.toFixed(0)} °C`,
              })}
            </li>
            <li>{t.pausesOn}</li>
          </ul>
          <h2>{t.otherComputer}</h2>
          <p>
            {fill(t.otherComputerText, {
              miner: <code>kstd-miner</code>,
              file: <code>kstd-miner.toml</code>,
              node: <code>kstd-node</code>,
            })}
          </p>
          <button onClick={exportConfig}>{t.exportSettings}</button>
          {exported && (
            <>
              <Field label="kstd-miner.toml">
                <textarea className="mono" rows={12} readOnly value={exported} />
              </Field>
              <button onClick={copyConfig}>{copied ? t.copied : t.copySettings}</button>
            </>
          )}
        </div>
      )}
    </section>
  );
}
