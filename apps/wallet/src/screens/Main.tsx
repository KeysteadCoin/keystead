// The unlocked wallet: the sidebar, Home, Send and receive, and the sections.
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import {
  api,
  errorText,
  type AddressCheck,
  type BtcHistoryItem,
  type EthHistory,
  type EthHistoryItem,
  type SolHistory,
  type SolHistoryItem,
  type XmrHistoryItem,
  type BtcStatus,
  type SolStatus,
  type EthStatus,
  type XmrStatus,
  type ChatPayment,
  type HistoryItem,
  type LinkRequest,
  type MinerInfo,
  type NetworkStrip,
  type Overview,
  type ReceiveInfo,
  type ScheduledItem,
  type SendPreview,
} from "../api";
import {
  ErrorNote,
  Field,
  formatAmount,
  KstdCoin,
  Money,
  QrCode,
  shorten,
} from "../components";
import { fill, messages, useMessages } from "../i18n";
import { ContactChips, MyAddresses, SaveContact, useAddressBook } from "./AddressBook";
import {
  Bitcoin,
  BitcoinLine,
  BitcoinReceive,
  BitcoinSend,
  BITCOIN,
  LITECOIN,
} from "./Bitcoin";
import { coinNet } from "../coinNet";
import { useLanes, useOneAtATime } from "../oneAtATime";
import { Solana, SolanaLine, SolanaReceive, SolanaSend, solNotes } from "./Solana";
import { Ethereum, EthereumLine, EthereumReceive, EthereumSend, ethNotes } from "./Ethereum";
import { Monero, MoneroLine, MoneroReceive, MoneroSend } from "./Monero";
import { Chat } from "./Chat";
import { Details } from "./Details";
import { StillHereBanner } from "./Inheritance";
import { Mine } from "./Mine";
import { Node } from "./Node";
import { ScanQr } from "./ScanQr";
import { NO_CHOICES, SendChoices, feeRate, type Choices } from "./SendChoices";
import { SignMessage } from "./SignMessage";
import { Stake } from "./Stake";
import { Explorer } from "./soon/Explorer";
import { Games } from "./soon/Games";
import { KeyPay } from "./soon/KeyPay";
import { MemeMarkets } from "./soon/MemeMarkets";
import { Pools } from "./soon/Pools";
import { Predict } from "./soon/Predict";
import { Reports } from "./soon/Reports";
import { Spend } from "./soon/Spend";
import { Swap, swapLive } from "./soon/Swap";
import { Trade } from "./soon/Trade";
import { CriticalNotice, openUpdates, UpdateBanners } from "./Updates";

type Tab =
  | "home"
  | "send"
  | "spend"
  | "bitcoin"
  | "litecoin"
  | "solana"
  | "ethereum"
  | "monero"
  | "mine"
  | "stake"
  | "swap"
  | "trade"
  | "chat"
  | "node"
  | "pools"
  | "explorer"
  | "predict"
  | "meme"
  | "keypay"
  | "games"
  | "reports";

/** A sidebar entry: section, label, "Coming soon" tag, purpose line. */
type NavEntry = [Tab, string, string?, string?];

function connectionText(o: Overview): string {
  const t = messages().main.sync;
  switch (o.connection) {
    case "offline":
      return o.mode === "light" ? t.offlineLight : t.offline;
    case "stuck":
      return t.stuck(when(o.last_block_time));
    case "syncing":
      // Ahead of the chain: after switching modes, the chain view (this
      // computer's node, or the headers from your nodes) is catching up.
      if (o.wallet_height > o.chain_height) {
        return o.mode === "light"
          ? t.headersCatchingUp(o.chain_height, o.wallet_height)
          : t.nodeCatchingUp(o.chain_height, o.wallet_height);
      }
      return t.catchingUp(o.wallet_height, o.chain_height);
    default:
      return t.upToDate(o.chain_height);
  }
}

/** What light mode checked itself (header-v4 §4), in a few words. */
function checkedText(o: Overview): string | null {
  const check = o.stake_check;
  if (!check) return null;
  const t = messages().main.sync;
  return check.label === "work_only" ? t.workOnlySince(check.work_only_from) : t.votesChecked;
}

export function syncText(o: Overview): string {
  if (o.mode !== "light") return connectionText(o);
  const checked = checkedText(o);
  const t = messages().main.sync;
  return `${t.lightMode} · ${t.nodes(o.peers)}${
    checked ? ` · ${checked}` : ""
  } · ${connectionText(o)}`;
}

/**
 * A warning in one line, the rest behind "More" (ADR 0094, step 2). An
 * alert, which tells the user not to do something, always shows in full.
 */
function Banner({
  alert = false,
  action,
  children,
}: {
  alert?: boolean;
  /** One action beside the words (ux-guide §3), like the offline banner's Try again. */
  action?: { label: string; run: () => Promise<unknown> };
  children: ReactNode;
}) {
  const m = useMessages();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  if (alert) {
    return (
      <p className="note note-warn" role="alert">
        {children}
      </p>
    );
  }
  return (
    <div className="note note-warn banner" role="status">
      <span className={open ? "banner-text" : "banner-text banner-short"}>{children}</span>
      {action && (
        <button
          type="button"
          className="banner-action"
          disabled={busy}
          onClick={() => {
            setBusy(true);
            void action.run().finally(() => setBusy(false));
          }}
        >
          {busy ? m.main.banner.trying : action.label}
        </button>
      )}
      <button
        type="button"
        className="banner-more"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        {open ? m.main.banner.less : m.main.banner.more}
      </button>
    </div>
  );
}

/**
 * Light mode's own checks that need the user (header-v4 §4.1, §4.4,
 * §4.5). A heavier branch still being checked needs nothing at first; if
 * the wallet gets stuck behind it, the stuck banner says to update.
 */
function CheckBanners({ overview, advanced }: { overview: Overview; advanced: boolean }) {
  const t = useMessages().main.banner;
  const check = overview.stake_check;
  if (!check) return null;
  return (
    <>
      {check.approval && (
        <Banner alert>
          {t.split(
            check.approval.reason === "too_deep"
              ? t.splitTooDeep(check.approval.blocks)
              : t.splitApart(check.approval.blocks),
            advanced ? t.splitNextAdvanced : t.splitNextSimple,
          )}
        </Banner>
      )}
      {check.upgrade_from !== null && <Banner>{t.upgrade(check.upgrade_from)}</Banner>}
      {check.checkpoint_outdated && <Banner>{t.checkpointOutdated}</Banner>}
      {check.label === "work_only" && <Banner>{t.workOnly(check.work_only_from)}</Banner>}
    </>
  );
}

/**
 * Plain-words warnings that must not be missed. Status warnings show one
 * at a time (ux-guide §3), the rest one click away; alerts always show.
 */
function Banners({
  overview,
  advanced,
  onTryAgain,
}: {
  overview: Overview | null;
  advanced: boolean;
  onTryAgain: () => Promise<unknown>;
}) {
  const t = useMessages().main.banner;
  const [all, setAll] = useState(false);
  if (!overview) return null;
  const check = overview.stake_check;
  // The status (not alert) banners below, to say how many are waiting.
  const statuses = [
    check !== null && check.upgrade_from !== null,
    check?.checkpoint_outdated,
    check?.label === "work_only",
    overview.connection === "offline",
    overview.connection === "stuck",
    overview.key_changed_nodes > 0,
    overview.safety_problem,
    overview.clock_lag_minutes !== null,
  ].filter(Boolean).length;
  return (
    <div className={all ? "banners banners-all" : "banners"}>
      <CheckBanners overview={overview} advanced={advanced} />
      {overview.connection === "offline" && (
        <Banner action={{ label: t.tryAgain, run: onTryAgain }}>
          {t.offline(when(overview.last_block_time))}
          {overview.mode === "light" && ` ${t.offlineLight}`}
        </Banner>
      )}
      {overview.connection === "stuck" && (
        <Banner>
          {t.stuck(when(overview.last_block_time), overview.chain_height)}
          {overview.stake_check?.branch === "heavier_pending" && ` ${t.stuckHeavier}`}
        </Banner>
      )}
      {overview.key_changed_nodes > 0 && (
        <Banner>{t.keyChanged}</Banner>
      )}
      {overview.safety_problem && (
        <Banner>{t.safetyProblem}</Banner>
      )}
      {overview.finality_conflict && (
        <Banner alert>
          {t.finalityConflict}
          {advanced && ` ${t.finalityConflictAdvanced}`}
        </Banner>
      )}
      {overview.offline_too_long && (
        <Banner alert>{t.offlineTooLong}</Banner>
      )}
      {overview.clock_lag_minutes !== null && (
        <Banner>{t.clockLag(overview.clock_lag_minutes)}</Banner>
      )}
      {statuses > 1 && (
        <button type="button" className="banner-more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? t.showOne : t.moreWarnings(statuses - 1)}
        </button>
      )}
    </div>
  );
}

const NO_LANES: ReadonlySet<string> = new Set();

/** "Updating: showing the last figures received", under figures whose call
 * is slow or failed (useLanes). Always in the page, filled when on, so a
 * screen reader announces the change (a live region added already filled
 * often isn't read). */
function UpdatingNote({ on }: { on: boolean }) {
  const t = useMessages().main.strip;
  return (
    <p className="muted strip-updating" role="status">
      {on ? t.updating : ""}
    </p>
  );
}

/** Always on screen: balance, earning status, sync status, pool total.
 * `updating`: the overview call is out longer than FIGURE_TIMEOUT_MS, so
 * these are the last figures received, said quietly under them. */
function StatusStrip({ overview, updating = false }: { overview: Overview | null; updating?: boolean }) {
  const m = useMessages();
  const t = m.main.strip;
  return (
    <>
      <dl className="strip" aria-label={t.label}>
        <div>
          <dt>{t.youCanSpend}</dt>
          <dd>
            {overview ? <Money kstd={overview.spendable} short /> : "…"}
            {overview && overview.not_spendable_yet !== "0" && (
              <span className="muted">{t.plusNotSpendable(formatAmount(overview.not_spendable_yet, "short"))}</span>
            )}
          </dd>
        </div>
        <div>
          <dt>{t.staking}</dt>
          <dd>
            {!overview ? "…" : overview.staked === "0" ? t.notStaking : t.staked(formatAmount(overview.staked, "short"))}
            {overview && (
              <span className="muted">
                {overview.mode === "light"
                  ? t.stakingNeedsFullNode
                  : overview.staking_apr === null
                    ? t.rateUnavailable
                    : overview.staking_apr === "0.00"
                      ? t.rewardsStart
                      : overview.figures === "nodes"
                        ? t.paysByNodes(overview.staking_apr)
                        : t.pays(overview.staking_apr)}
              </span>
            )}
          </dd>
        </div>
        <div>
          <dt>{t.network}</dt>
          <dd
            className={
              overview && (overview.connection === "offline" || overview.connection === "stuck")
                ? "status-bad"
                : undefined
            }
          >
            {overview ? syncText(overview) : m.common.starting}
          </dd>
        </div>
        <div>
          <dt>{t.liquidityPool}</dt>
          <dd>
            {!overview ? (
              "…"
            ) : overview.liquidity_pool_total === null ? (
              t.notAvailable
            ) : (
              <>
                <Money kstd={overview.liquidity_pool_total} short />
                {overview.figures === "nodes" && (
                  <span className="muted">{t.shownByNodes}</span>
                )}
              </>
            )}
          </dd>
        </div>
      </dl>
      <UpdatingNote on={updating && overview !== null} />
    </>
  );
}

/** A payment's state in one badge. Never "Confirmed" for money that can't
 * be spent yet (a reward maturing, coins unlocking after unstaking) or that
 * the stakers may have cancelled: the "Possibly cancelled" badge says that
 * alone (ux-guide.md §1; ADR 0034). */
function StatusBadge({ item }: { item: HistoryItem }) {
  const t = useMessages().main.badge;
  if (item.confirmations === 0) {
    return <span className="badge badge-wait">{t.waiting}</span>;
  }
  if (item.blocks_until_spendable > 0) {
    return (
      <span className="badge badge-wait">
        {t.notSpendableBlocks(item.blocks_until_spendable)}
      </span>
    );
  }
  if (item.possibly_cancelled) {
    return null;
  }
  if (item.staking === "staked") {
    return <span className="badge">{t.done}</span>;
  }
  if (item.final) {
    return <span className="badge">{t.final}</span>;
  }
  return <span className="badge">{item.mined ? t.spendable : t.confirmed}</span>;
}

function when(time: number): string {
  return new Date(time * 1000).toLocaleString();
}

/** A history row's time as the prototype writes it: "Today 2:14 PM",
 * "Yesterday 6:00 AM", then "Oct 11" (the year once it isn't this one). */
function rowWhen(time: number): string {
  const d = new Date(time * 1000);
  const now = new Date();
  const day = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const clock = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  const diff = Math.round((day(now) - day(d)) / 86400000);
  if (diff === 0) return messages().main.when.today(clock);
  if (diff === 1) return messages().main.when.yesterday(clock);
  return d.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    ...(d.getFullYear() !== now.getFullYear() ? { year: "numeric" } : {}),
  });
}

/** History's filters (wallet-safety.md, the Activity list); trades and
 * pools join them with the market. */
const FILTERS = ["all", "received", "sent", "mining", "staking"] as const;
type Filter = (typeof FILTERS)[number];

function shows(filter: Filter, item: HistoryItem): boolean {
  const staking = item.staking !== null || item.staking_reward;
  switch (filter) {
    case "received":
      return !item.outgoing && !item.mined && !staking;
    case "sent":
      return item.outgoing && !staking;
    case "mining":
      return item.mined && !item.staking_reward;
    case "staking":
      return staking;
    default:
      return true;
  }
}

const RANGES = [
  ["1W", 7 * 86400],
  ["1M", 30 * 86400],
  ["3M", 91 * 86400],
  ["1Y", 365 * 86400],
  ["All", Infinity],
] as const;

/**
 * Home's chart (wallet-prototype.dc.html, "Your money over time"): all the
 * KSTD in this wallet, spendable or not, walked back from today through the
 * payment list. A picture only; it is labelled as including money that can't
 * be spent yet, and no figure on it is used for anything else.
 */
function MoneyOverTime({ items, total }: { items: HistoryItem[]; total: string }) {
  const t = useMessages().main.chart;
  const [range, setRange] = useState<(typeof RANGES)[number][0]>("1W");
  const now = Date.now() / 1000;
  const current = Number(total);
  // Newest first: each step back undoes one payment.
  const sorted = [...items].filter((i) => i.amount !== null).sort((a, b) => b.time - a.time);
  const points: [number, number][] = [[now, current]];
  let balance = current;
  for (const item of sorted) {
    const amount = Number(item.amount);
    const fee = Number(item.fee ?? "0");
    const delta = item.staking ? -fee : item.to_self ? -fee : item.outgoing ? -(amount + fee) : amount;
    points.push([item.time, balance]);
    balance -= delta;
    points.push([item.time - 1, balance]);
  }
  if (sorted.length === 0) return null;
  const span = RANGES.find((r) => r[0] === range)![1];
  const oldest = points[points.length - 1][0];
  const start = Number.isFinite(span) ? now - span : oldest;
  const shown = points.filter(([t]) => t >= start).reverse();
  const before = points.find(([t]) => t < start);
  if (before) shown.unshift([start, before[1]]);
  else if (shown.length && shown[0][0] > start) shown.unshift([start, shown[0][1]]);
  if (shown.length < 2) shown.unshift([start, shown[0]?.[1] ?? current]);
  const values = shown.map(([, v]) => v);
  const lo = Math.min(...values);
  const hi = Math.max(...values);
  const x = (t: number) => ((t - start) / Math.max(1, now - start)) * 600;
  const y = (v: number) => 130 - (hi === lo ? 0.5 : (v - lo) / (hi - lo)) * 120;
  const line = shown.map(([t, v]) => `${x(t).toFixed(1)},${y(v).toFixed(1)}`).join(" ");
  const area = `M0,140 L${line.split(" ").join(" L")} L600,140 Z`;
  const change = current - shown[0][1];
  const up = change >= 0;
  const label = t.rangeInSentence[range];
  return (
    <section className="panel chart" aria-labelledby="chart-heading">
      <div className="chart-head">
        <div>
          <h2 id="chart-heading" className="chart-title">
            {t.title}
          </h2>
          <p className={up ? "chart-change up" : "chart-change down"}>
            {Math.abs(change) < 0.000000005 ? (
              <span className="muted">{t.noChange(label)}</span>
            ) : (
              <>
                {fill(t.change, {
                  sign: up ? "+" : "−",
                  amount: formatAmount(Math.abs(change).toFixed(8).replace(/\.?0+$/, ""), "short"),
                  range: <span className="muted">{label}</span>,
                })}
              </>
            )}
          </p>
        </div>
        <div className="chart-ranges" role="group" aria-label={t.timeRange}>
          {RANGES.map(([key]) => (
            <button
              key={key}
              type="button"
              aria-pressed={range === key}
              onClick={() => setRange(key)}
            >
              {t.rangeButton[key]}
            </button>
          ))}
        </div>
      </div>
      <svg className="chart-svg" viewBox="0 0 600 140" preserveAspectRatio="none" aria-hidden="true">
        <path d={area} className={up ? "chart-area up" : "chart-area down"} />
        <polyline points={line} className={up ? "chart-line up" : "chart-line down"} />
      </svg>
      <p className="muted chart-note">{t.note}</p>
    </section>
  );
}

/** "3100000000000000000" -> "3.10 EH/s": attempts per second, as text so
 * SHA-256 figures past a JavaScript number's range read right. */
export function formatRate(text: string): string {
  const digits = text.replace(/^0+/, "");
  if (!/^\d+$/.test(text) || digits === "") return "0 H/s";
  const units = ["H/s", "kH/s", "MH/s", "GH/s", "TH/s", "PH/s", "EH/s", "ZH/s", "YH/s"];
  const group = Math.min(Math.floor((digits.length - 1) / 3), units.length - 1);
  const lead = digits.length - group * 3;
  const value = Number(`${digits.slice(0, lead)}.${digits.slice(lead, lead + 3) || "0"}`);
  return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[group]}`;
}

/** Each lane's algorithm name, then who mines it, in the language showing. */
function lanes(): Record<string, [string, string]> {
  const who = messages().main.network.lanes;
  return {
    sha256d: ["SHA-256", who.sha256d],
    scrypt: ["Scrypt", who.scrypt],
    randomx: ["RandomX", who.randomx],
    kawpow: ["KawPow", who.kawpow],
  };
}

/**
 * Home's network strip (wallet-prototype.dc.html, the line under the chart;
 * ADR 0096): each kind of miner's power on one line, in its own units and
 * never added up, then how much of the supply is staked. Simple mode says
 * in plain words what each lane is (ux-guide.md §7: jargon explained inline);
 * Advanced adds block counts, voting stake and where the figures come from.
 */
function NetworkPanel({ strip, advanced }: { strip: NetworkStrip; advanced: boolean }) {
  const t = useMessages().main.network;
  const LANES = lanes();
  const pct = (bp: number) => `${(bp / 100).toFixed(1)}%`;
  const reported = strip.shares_from === "nodes";
  // Within 4 blocks of the cap. Only a warning while the cap is in force: on
  // a young chain with fewer lanes mined it isn't, and one lane may make
  // most blocks (ADR 0056).
  const nearCap = (lane: NetworkStrip["lanes"][number]) => lane.blocks_of_last_100 >= strip.cap_limit - 4;
  const crowded = strip.cap_in_force ? strip.lanes.filter(nearCap) : [];
  const busiest = strip.lanes.reduce<NetworkStrip["lanes"][number] | null>(
    (top, lane) => (top === null || lane.blocks_of_last_100 > top.blocks_of_last_100 ? lane : top),
    null,
  );
  const capOff = !strip.cap_in_force && busiest !== null && nearCap(busiest) ? busiest : null;
  return (
    <section className="network" aria-labelledby="network-heading">
      <div className="net-line">
        <h2 id="network-heading" className="net-title">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z" />
          </svg>
          {t.title}
        </h2>
        <ul className="net-lanes">
          {strip.lanes.map((lane) => {
            const [name, who] = LANES[lane.algo] ?? [lane.algo, ""];
            const idle = lane.hashes_per_second.replace(/^0+/, "") === "";
            const near = strip.cap_in_force && nearCap(lane);
            return (
              <li key={lane.algo} className={near ? "net-lane net-warn" : "net-lane"} title={who}>
                <span className="net-name">{name}</span>{" "}
                {idle ? (
                  <span className="net-idle">{t.nobodyMining}</span>
                ) : (
                  <span className="net-rate">{formatRate(lane.hashes_per_second)}</span>
                )}
                {!idle && lane.sample_blocks < 10 && <span className="net-est"> {t.estimate}</span>}
                {advanced && (
                  <span className="net-blocks"> · {t.ofLast100(lane.blocks_of_last_100)}</span>
                )}
              </li>
            );
          })}
          {strip.staked_share_bp !== null && (
            <li className="net-lane">
              <span className="net-name">{t.staked}</span>{" "}
              <span className="net-rate">{pct(strip.staked_share_bp)}</span>
              {advanced && strip.voting_share_bp !== null && (
                <span className="net-blocks"> · {t.voting(pct(strip.voting_share_bp))}</span>
              )}
            </li>
          )}
        </ul>
      </div>
      {crowded.map((lane) => (
        <p key={lane.algo} className="net-note net-warn">
          {t.nearCap(LANES[lane.algo]?.[0] ?? lane.algo, lane.blocks_of_last_100, strip.cap_limit)}
        </p>
      ))}
      {capOff && (
        <p className="net-note">
          {t.capOff(
            LANES[capOff.algo]?.[0] ?? capOff.algo,
            capOff.blocks_of_last_100,
            strip.cap_limit,
            strip.cap_active_algos,
            strip.cap_active_blocks,
          )}
        </p>
      )}
      <p className="net-note">
        {advanced
          ? t.noteAdvanced
          : (reported ? t.noteSimpleReported : t.noteSimple)(
              strip.lanes
                .map((lane) => {
                  const [name, who] = LANES[lane.algo] ?? [lane.algo, ""];
                  return t.laneIs(name, who);
                })
                .join(", "),
            )}
      </p>
    </section>
  );
}

/** A small round mark for a history row: what kind of payment it is. */
function RowIcon({ item }: { item: HistoryItem }) {
  const kind = item.staking
    ? "stake"
    : item.outgoing
      ? "out"
      : item.staking_reward
        ? "reward"
        : item.mined
          ? "mined"
          : "in";
  return (
    <span className={`row-icon row-icon-${kind}`} aria-hidden="true">
      <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
        {kind === "out" && <path d="M12 19V5M6 11l6-6 6 6" />}
        {kind === "in" && <path d="M12 5v14M6 13l6 6 6-6" />}
        {kind === "mined" && <path d="M14 4c3 0 5.5 1.5 7 4-2.5-1-5-1.3-7.5-1M14 4 3 15l2 2L16 6M10 4C7 4 4.5 5.5 3 8" />}
        {kind === "reward" && <path d="M19 5 5 19M7.5 9a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3zM16.5 18a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z" />}
        {kind === "stake" && <path d="M7 11V8a5 5 0 0 1 10 0v3M6 11h12v9H6z" />}
      </svg>
    </span>
  );
}

/** Home shows the latest payments; the rest are one click away. */
const RECENT = 10;

/** Another coin's payment in Activity: each coin's own history
 * (btc_history, ltc_history, sol_history, eth_history, xmr_history), shown
 * beside KSTD's with its coin named. */
export type CoinActivity =
  | { coin: "BTC" | "LTC"; item: BtcHistoryItem }
  | { coin: "SOL"; item: SolHistoryItem }
  | { coin: "ETH" | "USDC"; item: EthHistoryItem }
  | { coin: "XMR"; item: XmrHistoryItem };

/** Each other coin's rows for Activity, as last read (one lane each). */
type CoinRows = {
  btc: CoinActivity[];
  ltc: CoinActivity[];
  sol: SolHistory | null;
  eth: EthHistory | null;
  xmr: CoinActivity[];
};

const NO_COIN_ROWS: CoinRows = { btc: [], ltc: [], sol: null, eth: null, xmr: [] };

type OtherCoin = CoinActivity["coin"];

const COIN_NAMES: Record<OtherCoin, string> = {
  BTC: "Bitcoin",
  LTC: "Litecoin",
  SOL: "Solana",
  ETH: "Ethereum",
  USDC: "USD Coin",
  XMR: "Monero",
};

/** SOL has 9 decimals; Bitcoin and Litecoin 8. */
function coinDecimals(coin: "BTC" | "LTC" | "SOL"): number {
  return coin === "SOL" ? 9 : 8;
}

/** One coin row as Activity shows it, whatever its coin's history looks like. */
type CoinView = {
  id: string;
  out: boolean;
  /** Coin text in `unit`; null when nothing moved (a payment that didn't go through). */
  amount: string | null;
  unit: string;
  label: string;
  /** Unix seconds to sort and show by; null when unknown. */
  time: number | null;
  /** `time` is an estimate: said "about". */
  about: boolean;
  /** Not in a block yet: on top, "Just now". */
  pending: boolean;
  /** What to say when there's no time: its block. */
  noTime: string;
  badge: { text: string; wait: boolean };
  /** Advanced mode's line. */
  detail: string;
};

function coinView(row: CoinActivity): CoinView {
  const t = messages().main;
  const WAITING = { text: t.badge.waiting, wait: true };
  const CONFIRMING = { text: t.badge.confirming, wait: true };
  const CONFIRMED = { text: t.badge.confirmed, wait: false };
  switch (row.coin) {
    case "XMR": {
      const i = row.item;
      return {
        id: i.txid,
        out: i.outgoing,
        amount: i.amount,
        unit: "XMR",
        label: i.miner ? t.row.miningReward : i.outgoing ? t.row.sent : t.row.received,
        time: i.about_time,
        about: true,
        pending: i.state === "pending",
        noTime: i.height === null ? t.when.justNow : t.row.moneroBlock(i.height.toLocaleString("en-US")),
        badge:
          i.state === "pending"
            ? WAITING
            : i.state === "confirming"
              ? CONFIRMING
              : i.state === "locked"
                ? { text: t.badge.notSpendableYet, wait: true }
                : CONFIRMED,
        detail: `${t.row.xmrBlocks(i.confirmations, i.needed)} · ${shorten(i.txid, 8)}${i.fee ? ` · ${t.row.fee(i.fee, "XMR")}` : ""}`,
      };
    }
    case "ETH":
    case "USDC": {
      const i = row.item;
      const notThrough = i.status === "failed" || i.status === "cancelled" || i.status === "dropped";
      return {
        id: i.id,
        out: i.direction === "sent",
        // Only the fee left the wallet, in ETH, when one didn't go through.
        amount: notThrough ? i.fee : i.amount,
        unit: notThrough ? "ETH" : i.asset,
        label:
          i.status === "failed"
            ? t.row.failedPayment
            : i.status === "cancelled"
              ? t.row.cancelledPayment
              : i.status === "dropped"
                ? t.row.didntGoThrough
                : i.direction === "sent"
                  ? t.row.sent
                  : t.row.received,
        time: i.time,
        about: i.time_estimated,
        pending: i.status === "waiting",
        noTime: i.block === null ? t.when.justNow : t.row.ethereumBlock(i.block.toLocaleString("en-US")),
        badge:
          i.status === "waiting"
            ? WAITING
            : i.status === "confirming"
              ? CONFIRMING
              : notThrough
                ? { text: t.badge.notSent, wait: false }
                : CONFIRMED,
        detail: i.derived
          ? t.row.derived
          : `${shorten(i.id, 8)}${i.fee ? ` · ${(i.fee_is_max ? t.row.feeUpTo : t.row.fee)(i.fee, "ETH")}` : ""}`,
      };
    }
    default: {
      const { item, coin } = row;
      const { out, amount } = coinNet(item, coinDecimals(coin));
      const sol = row.coin === "SOL" ? row.item : null;
      return {
        id: item.txid,
        out,
        amount,
        unit: coin,
        label: sol?.failed
          ? t.row.failedSolana
          : sol?.other
            ? t.row.otherSolana
            : out
              ? t.row.sent
              : t.row.received,
        time: item.time,
        about: false,
        pending: item.time === null,
        noTime: t.when.justNow,
        badge: item.confirmations === 0 ? WAITING : item.confirming ? CONFIRMING : CONFIRMED,
        detail: `${t.row.confirmations(item.confirmations)} · ${shorten(item.txid, 8)}${item.fee ? ` · ${t.row.fee(item.fee, coin)}` : ""}`,
      };
    }
  }
}

type ActivityRow = { kind: "kstd"; item: HistoryItem } | ({ kind: "coin" } & CoinActivity);

export { coinNet };

function coinShows(filter: Filter, row: CoinActivity): boolean {
  if (filter === "all") return true;
  const { out } = coinView(row);
  if (filter === "received") return !out;
  if (filter === "sent") return out;
  return false;
}

/** Newest first; a payment not in a block yet at the top, one with no
 * time known at the bottom. */
function rowTime(row: ActivityRow): number {
  if (row.kind === "kstd") return row.item.time;
  const view = coinView(row);
  return view.time ?? (view.pending ? Number.MAX_SAFE_INTEGER : 0);
}

function FilteredHistory({
  items,
  coinItems = [],
  coinNotes = [],
  advanced,
  onOpen,
  onOpenCoin = () => undefined,
}: {
  items: HistoryItem[];
  /** The other coins' payments, when those coins are on. */
  coinItems?: CoinActivity[];
  /** Lines about those coins' histories (SOL's or Ethereum's servers disagreeing). */
  coinNotes?: string[];
  advanced: boolean;
  onOpen: (txid: string) => void;
  /** Opens that coin's own page, where its payments can be sped up. */
  onOpenCoin?: (coin: OtherCoin) => void;
}) {
  const m = useMessages();
  const [filter, setFilter] = useState<Filter>("all");
  const [all, setAll] = useState(false);
  const matching: ActivityRow[] = [
    ...items.filter((item) => shows(filter, item)).map((item) => ({ kind: "kstd" as const, item })),
    ...coinItems.filter((row) => coinShows(filter, row)).map((row) => ({ kind: "coin" as const, ...row })),
  ].sort((x, y) => rowTime(y) - rowTime(x));
  const shown = all ? matching : matching.slice(0, RECENT);
  return (
    <>
      <div className="row filters" role="group" aria-label={m.main.filters.label}>
        {FILTERS.map((key) => (
          <button
            key={key}
            type="button"
            aria-pressed={filter === key}
            className="filter-chip"
            onClick={() => setFilter(key)}
          >
            {m.main.filters[key]}
          </button>
        ))}
      </div>
      {coinNotes.map((line) => (
        <p key={line} className="note">
          {line}
        </p>
      ))}
      <HistoryList rows={shown} advanced={advanced} onOpen={onOpen} onOpenCoin={onOpenCoin} />
      {matching.length > RECENT && (
        <button type="button" className="show-all" onClick={() => setAll(!all)}>
          {all ? m.main.row.showFewer : m.main.row.showAll(matching.length)}
        </button>
      )}
    </>
  );
}

function HistoryList({
  rows,
  advanced,
  onOpen,
  onOpenCoin,
}: {
  rows: ActivityRow[];
  advanced: boolean;
  onOpen: (txid: string) => void;
  onOpenCoin: (coin: OtherCoin) => void;
}) {
  const m = useMessages();
  if (rows.length === 0) return <p className="note">{m.main.row.nothingYet}</p>;
  const doubtful = rows.some((row) => row.kind === "kstd" && row.item.possibly_cancelled);
  return (
    <>
      {doubtful && <DoubtNote />}
      <ul className="history">
        {rows.map((row) =>
          row.kind === "kstd" ? (
            <KstdRow key={row.item.txid} item={row.item} advanced={advanced} onOpen={onOpen} />
          ) : (
            <CoinRow key={`${row.coin}-${coinView(row).id}`} row={row} advanced={advanced} onOpen={onOpenCoin} />
          ),
        )}
      </ul>
    </>
  );
}

/** Another coin's payment in Activity. Opening it goes to that coin's page,
 * which holds its details and "Speed up". Every SOL transaction keeps its
 * amount; only its label says what it was. */
function CoinRow({
  row,
  advanced,
  onOpen,
}: {
  row: CoinActivity;
  advanced: boolean;
  onOpen: (coin: OtherCoin) => void;
}) {
  const m = useMessages();
  const { coin } = row;
  const view = coinView(row);
  const { out, amount, label } = view;
  const name = COIN_NAMES[coin];
  return (
    <li>
      <button
        type="button"
        className={out ? "row-open row-out" : "row-open row-in"}
        data-coin-txid={view.id}
        onClick={() => onOpen(coin)}
      >
        <span className={`row-icon row-icon-${out ? "out" : "in"}`} aria-hidden="true">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
            {out ? <path d="M12 19V5M6 11l6-6 6 6" /> : <path d="M12 5v14M6 13l6 6 6-6" />}
          </svg>
        </span>
        <span className="row-text">
          <strong>
            {label} <span className={`coin-tag coin-tag-${coin.toLowerCase()}`}>{coin}</span>
          </strong>
          <span className="row-sub">
            <span>
              {view.time === null
                ? view.noTime
                : view.about
                  ? m.main.when.about(rowWhen(view.time))
                  : rowWhen(view.time)}
            </span>
            <span className={view.badge.wait ? "badge badge-wait" : "badge"}>{view.badge.text}</span>
          </span>
          {advanced && <span className="muted mono">{view.detail}</span>}
        </span>
        <span className="money">
          {amount !== null && (
            <span className="money-kstd" aria-label={(out ? m.main.row.minus : m.main.row.plus)(amount, view.unit, name)}>
              {out ? "−" : "+"}
              {formatAmount(amount)} {view.unit}
            </span>
          )}
        </span>
      </button>
    </li>
  );
}

function KstdRow({
  item,
  advanced,
  onOpen,
}: {
  item: HistoryItem;
  advanced: boolean;
  onOpen: (txid: string) => void;
}) {
  const m = useMessages();
  const t = m.main.row;
  return (
        <li>
          <button
            type="button"
            className={
              item.staking || item.to_self || item.amount === null
                ? "row-open"
                : item.outgoing
                  ? "row-open row-out"
                  : "row-open row-in"
            }
            data-txid={item.txid}
            onClick={() => onOpen(item.txid)}
          >
            <RowIcon item={item} />
            <span className="row-text">
              <strong>
                {item.inheritance
                  ? t.inheritance
                  : item.staking === "staked"
                  ? t.staked
                  : item.staking === "unstaked"
                    ? t.unstaked
                    : item.to_self
                      ? t.sentToSelf
                      : item.outgoing
                      ? t.sent
                      : item.staking_reward
                        ? t.stakingReward
                        : item.mined
                          ? t.mined
                          : t.received}
              </strong>
              <span className="row-sub">
                <span>{rowWhen(item.time)}</span>
                <StatusBadge item={item} />
                {item.possibly_cancelled && (
                  <span className="badge badge-wait">{m.main.badge.possiblyCancelled}</span>
                )}
                {/* A block you mined: how the stakers voted on it. */}
                {item.mined && !item.staking_reward && item.votes && (
                  <span className="muted">{t.votes(item.votes.approve, item.votes.of)}</span>
                )}
              </span>
              {advanced && (
                <span className="muted mono">
                  {t.confirmations(item.confirmations)} ·{" "}
                  {shorten(item.txid, 8)}
                  {item.fee ? ` · ${t.fee(item.fee, "KSTD")}` : ""}
                </span>
              )}
            </span>
            {item.amount === null ? (
              // A payment to yourself taken back out of its block.
              <span className="muted">{t.amountLater}</span>
            ) : (
              <Money
                kstd={
                  // Staking moves and payments to yourself stay yours: no sign.
                  item.staking || item.to_self
                    ? item.amount
                    : `${item.outgoing ? "−" : "+"}${item.amount}`
                }
              />
            )}
          </button>
        </li>
  );
}

/** Said above any list holding a payment the stakers may have cancelled. */
function DoubtNote() {
  const m = useMessages();
  return (
    <p className="note note-warn" role="status">
      {m.main.row.doubt}
    </p>
  );
}

/** Home (wallet-prototype.dc.html, wallet-safety.md Part 5): the money,
 * the five things to do, what is earning, the coins, and the activity. */
function Home({
  overview,
  items,
  coinItems,
  coinNotes,
  waiting,
  onCancelWaiting,
  btc,
  ltc,
  sol,
  eth,
  xmr,
  advanced,
  light,
  network,
  go,
  refresh,
  open,
  updating = NO_LANES,
}: {
  overview: Overview | null;
  /** The top-level refresh's lanes showing their last figures (useLanes). */
  updating?: ReadonlySet<string>;
  light: boolean;
  items: HistoryItem[];
  coinItems: CoinActivity[];
  coinNotes: string[];
  waiting: ScheduledItem[];
  onCancelWaiting: (id: number) => void;
  btc: BtcStatus | null;
  ltc: BtcStatus | null;
  sol: SolStatus | null;
  eth: EthStatus | null;
  xmr: XmrStatus | null;
  advanced: boolean;
  network: string;
  go: (tab: Tab | "receive") => void;
  refresh: () => void;
  open: (txid: string) => void;
}) {
  const m = useMessages();
  const t = m.main.home;
  const [error, setError] = useState<string | null>(null);
  const [mining, setMining] = useState(false);
  const [miner, setMiner] = useState<MinerInfo | null>(null);

  // Answers after leaving the screen are dropped.
  const live = useRef(true);
  const minerRound = useOneAtATime(() =>
    api.minerStatus().then(
      (info) => live.current && setMiner(info),
      () => undefined,
    ),
  );
  useEffect(() => {
    if (light) return;
    live.current = true;
    minerRound.poll();
    const timer = setInterval(minerRound.poll, 5000);
    return () => {
      live.current = false;
      clearInterval(timer);
    };
  }, [light, minerRound]);

  async function mine() {
    setMining(true);
    setError(null);
    try {
      await api.devMine(10);
      refresh();
    } catch (err) {
      setError(errorText(err));
    }
    setMining(false);
  }

  const empty = !!overview && overview.balance === "0" && items.length === 0;
  const notYet = !!overview && overview.not_spendable_yet !== "0";
  return (
    <section className="page home">
      <StillHereBanner height={overview?.wallet_height ?? null} />
      <h1 tabIndex={-1} className="sr-only">{t.title}</h1>
      {/* The prototype's top row: what can be spent, then (dashed) what
          can't yet, then how the balance was checked. Spendable and not-yet
          stay apart, never one blended total (ux-guide.md §1). */}
      <div className="hero hero-row">
        <div className="hero-main">
          <h2 className="balance-label">{t.canSpendNow}</h2>
          <p className="balance">
            {overview ? <Money kstd={overview.spendable} size="large" short /> : "…"}
          </p>
          {/* Rolling 24 hours and 7 days, summed by the wallet over every
              reward it holds (not the page of history listed below). */}
          {overview && overview.earned_24h !== "0" && (
            <p className="earned">{t.earnedToday(formatAmount(overview.earned_24h, "short"))}</p>
          )}
          {overview && overview.earned_7d !== "0" && (
            <p className="earned">{t.earnedThisWeek(formatAmount(overview.earned_7d, "short"))}</p>
          )}
          {overview && (
            <p className="money-lines">
              <span className="money-line">
                <span className="swatch swatch-wallet" aria-hidden="true" />
                {fill(t.walletLine, {
                  amount: <strong>{formatAmount(overview.spendable, "short")} KSTD</strong>,
                })}
                {notYet && (
                  <>
                    {" "}
                    ·{" "}
                    {fill(t.walletLineNotYet, {
                      amount: <strong>{formatAmount(overview.not_spendable_yet, "short")} KSTD</strong>,
                    })}
                  </>
                )}
                <span className="money-why"> · {t.onlyYourKeys}</span>
              </span>
              <span className="money-line">
                <span className="swatch swatch-market" aria-hidden="true" />
                {fill(t.marketLine, { amount: <strong>{t.nothing}</strong> })}
                <span className="money-why"> · {t.marketNotOpen}</span>
              </span>
            </p>
          )}
        </div>
        {overview && notYet && (
          <div className="pending" aria-label={t.notSpendableYet}>
            <h2 className="pending-title">{t.notSpendableYet}</h2>
            <p className="pending-figure">+{formatAmount(overview.not_spendable_yet, "short")} KSTD</p>
            <ul className="plain pending-list">
              {overview.incoming !== "0" && (
                <li>
                  <Money kstd={overview.incoming} short />
                  <span>{t.pendingIncoming}</span>
                </li>
              )}
              {overview.staked !== "0" && (
                <li>
                  <Money kstd={overview.staked} short />
                  <span>{t.pendingStaked}</span>
                </li>
              )}
              {overview.unlocking !== "0" && (
                <li>
                  <Money kstd={overview.unlocking} short />
                  <span>{t.pendingUnlocking}</span>
                </li>
              )}
              {overview.maturing !== "0" && (
                <li>
                  <Money kstd={overview.maturing} short />
                  <span>{t.pendingMaturing}</span>
                </li>
              )}
              {overview.pending_change !== "0" && (
                <li>
                  <Money kstd={overview.pending_change} short />
                  <span>{t.pendingChange}</span>
                </li>
              )}
            </ul>
          </div>
        )}
        {/* How the balance itself was checked, from the backend's balance_check:
            never the pool figures' source, and never "not checked" for a balance
            light mode did check (ADR 0034: checked, not "verified"). */}
        {overview?.balance_check && (
          <p
            className={
              overview.balance_check === "light_work_only" ? "checked checked-nodes" : "checked"
            }
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z" />
              {overview.balance_check !== "light_work_only" && <path d="M9 12l2 2 4-4" />}
            </svg>
            {overview.balance_check === "own_node"
              ? t.checkedOwnNode
              : overview.balance_check === "light_checked"
                ? t.checkedLight
                : t.checkedWorkOnly}
          </p>
        )}
      </div>

      {overview && !empty && <MoneyOverTime items={items} total={overview.balance} />}
      {overview?.network && <NetworkPanel strip={overview.network} advanced={advanced} />}

      <div className="actions" role="group" aria-label={t.actions}>
        <button className="action primary" onClick={() => go("send")}>
          {t.send}
        </button>
        <button className="action" onClick={() => go("receive")}>
          {t.receive}
        </button>
        <button className="action" onClick={() => go("swap")}>
          {t.swap}
        </button>
        <button className="action" onClick={() => go("stake")}>
          {t.stake}
        </button>
        <button className="action" onClick={() => go("mine")}>
          {t.mine}
        </button>
      </div>

      {empty && overview && (
        <div className="panel" aria-label={t.gettingStarted}>
          <p className="panel-title">{t.emptyTitle}</p>
          {overview.phrase_checked && <p>{t.phraseChecked}</p>}
          <div className="starts">
            <button className="start" aria-label={t.receiveCoins} onClick={() => go("receive")}>
              <strong>{t.receiveCoins}</strong>
              <span className="muted">{t.receiveCoinsHint}</span>
            </button>
            {!light && (
              <button className="start" aria-label={t.startMining} onClick={() => go("mine")}>
                <strong>{t.startMining}</strong>
                <span className="muted">{t.startMiningHint}</span>
              </button>
            )}
          </div>
        </div>
      )}

      {!empty && overview && (
        <div className="cards">
          <button className="panel summary" onClick={() => go("stake")}>
            <span className="muted">{t.staking}</span>
            <span className="summary-figure">
              {overview.staked === "0" ? t.notStaking : `${formatAmount(overview.staked, "short")} KSTD`}
            </span>
            <span>
              {light
                ? t.needsFullNode
                : overview.staking_apr === null || overview.staking_apr === "0.00"
                  ? t.rewardsStart
                  : t.pays(overview.staking_apr)}
            </span>
          </button>
          <button className="panel summary" onClick={() => go("mine")}>
            <span className="muted">{t.mining}</span>
            <span className="summary-figure">{miner?.running ? t.on : t.off}</span>
            <span>
              {miner?.running
                ? miner.lanes.join(" · ")
                : light
                  ? t.needsFullNode
                  : t.oneButton}
            </span>
          </button>
          <button className="panel summary" onClick={() => go("trade")}>
            <span className="muted">{t.pools}</span>
            <span className="summary-figure">{t.notOpenYet}</span>
            <span>{t.marketLater}</span>
          </button>
        </div>
      )}

      <div className="panel coins" aria-label={t.yourCoins}>
        <p className="coins-title">{t.coinsTitle}</p>
        <div className="coin-row">
          <span className="coin-name">
            <span className="coin-icon coin-kstd-img" aria-hidden="true">
              <KstdCoin size={48} />
            </span>
            <span className="coin-label">
              <strong>Keystead</strong>
              <span className="muted">KSTD</span>
            </span>
          </span>
          {overview ? (
            <span className="coin-amount">
              <Money kstd={overview.spendable} short />
              {overview.not_spendable_yet !== "0" && (
                <span className="muted">
                  {t.plusNotSpendable(formatAmount(overview.not_spendable_yet, "short"))}
                </span>
              )}
            </span>
          ) : (
            "…"
          )}
        </div>
        {btc?.enabled && <BitcoinLine status={btc} onOpen={() => go("bitcoin")} />}
        {ltc?.enabled && (
          <BitcoinLine status={ltc} coin={LITECOIN} onOpen={() => go("litecoin")} />
        )}
        {sol?.enabled && <SolanaLine status={sol} onOpen={() => go("solana")} />}
        {eth?.enabled && <EthereumLine status={eth} asset="ETH" onOpen={() => go("ethereum")} />}
        {eth?.enabled && <EthereumLine status={eth} asset="USDC" onOpen={() => go("ethereum")} />}
        {xmr?.enabled && <MoneroLine status={xmr} onOpen={() => go("monero")} />}
        {/* KSTD's figures (overview) are marked in the strip, always on
            screen; here only the other coins' lines. */}
        <UpdatingNote on={["btc", "ltc", "sol", "eth", "xmr"].some((k) => updating.has(k))} />
      </div>

      <section className="panel activity" aria-labelledby="activity-heading">
        <h2 id="activity-heading">{t.activity}</h2>
        <button type="button" className="small tax-button" onClick={() => go("reports")}>
          {t.taxReport}
        </button>
        {/* After the button: the panel's grid puts the heading and the
            button on one row, and anything between them would split it. */}
        <UpdatingNote
          on={["history", "scheduled", "btcRows", "ltcRows", "solRows", "ethRows", "xmrRows"].some((k) =>
            updating.has(k),
          )}
        />
        {waiting.length > 0 && (
          <ul className="plain" aria-label={t.scheduledPayments}>
            {waiting.map((s) => (
              <li key={s.id}>
                <strong>{t.sending(s.amount)}</strong>{" "}
                <span className="mono wrap">{shorten(s.address)}</span>
                <br />
                <span className="badge badge-wait">
                  {s.ready ? t.readyToSend : t.waiting24}
                </span>{" "}
                <button type="button" onClick={() => onCancelWaiting(s.id)}>
                  {t.cancel}
                </button>
              </li>
            ))}
          </ul>
        )}
        <FilteredHistory
          items={items}
          coinItems={coinItems}
          coinNotes={coinNotes}
          advanced={advanced}
          onOpen={open}
          onOpenCoin={(coin) =>
            go(
              coin === "BTC"
                ? "bitcoin"
                : coin === "LTC"
                  ? "litecoin"
                  : coin === "SOL"
                    ? "solana"
                    : coin === "XMR"
                      ? "monero"
                      : "ethereum",
            )
          }
        />
      </section>

      {advanced && overview && (
        <div className="panel advanced">
          <h2>{t.details}</h2>
          <ul className="plain mono">
            <li>{t.walletScanned(overview.wallet_height)}</li>
            <li>{t.nodeAt(overview.chain_height)}</li>
            <li>{t.peers(overview.peers)}</li>
            <li>
              {t.devFund(
                overview.dev_fund_total === null
                  ? t.devFundUnavailable
                  : overview.figures === "nodes"
                    ? t.devFundAmountByNodes(overview.dev_fund_total)
                    : t.devFundAmount(overview.dev_fund_total),
              )}
            </li>
          </ul>
          {/* Test blocks are made by this computer's own node. */}
          {network === "regtest" && overview.mode !== "light" && (
            <>
              <button onClick={mine} disabled={mining}>
                {mining ? t.creating : t.createTestBlocks}
              </button>
              <p className="note">{t.testBlocksNote}</p>
            </>
          )}
          <ErrorNote message={error} />
        </div>
      )}

      <p className="note-warn safety-line">
        <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <circle cx="12" cy="12" r="9" />
          <path d="M12 8v5" />
          <path d="M12 16h.01" />
        </svg>
        {t.neverAsks}
      </p>
    </section>
  );
}

/** An amount in KSTD as base units, or null when it doesn't read as one. */
function baseUnits(text: string): bigint | null {
  const m = /^(\d+)(?:\.(\d{1,8}))?$/.exec(text.trim());
  return m ? BigInt(m[1]) * 100_000_000n + BigInt((m[2] ?? "").padEnd(8, "0")) : null;
}

/**
 * Whether paying `preview` tells them in chat: to the address they asked to
 * be paid at, for at least what they asked. Rust checks the payment again
 * before telling them.
 */
function tellsChat(
  chat: ChatPayment | null,
  preview: SendPreview | null,
  initial: LinkRequest | null,
): boolean {
  if (!chat || !preview || !initial || initial.amount === null) return false;
  const asked = baseUnits(initial.amount);
  const paying = baseUnits(preview.amount);
  return (
    preview.address.trim().toLowerCase() === initial.address.trim().toLowerCase() &&
    asked !== null &&
    paying !== null &&
    paying >= asked
  );
}

function Send({
  onDone,
  spendable,
  advanced,
  combineSuggested = false,
  initial = null,
  initialFrom,
  chat: chatGiven = null,
}: {
  onDone: () => void;
  spendable: string | null;
  advanced: boolean;
  /** The money is spread over more coins than one payment can hold. */
  combineSuggested?: boolean;
  /** A request to pay (from chat), filling the form as a payment link does. */
  initial?: LinkRequest | null;
  /** Where `initial` came from, e.g. "Sam's request in chat". */
  initialFrom?: string;
  /** `initial` is a request in chat: they are told once it is paid. */
  chat?: ChatPayment | null;
}) {
  const m = useMessages();
  const t = m.main.send;
  const [choices, setChoices] = useState<Choices>(NO_CHOICES);
  const [contacts, reloadContacts] = useAddressBook();
  const [address, setAddress] = useState(initial?.address ?? "");
  const [amount, setAmount] = useState(initial?.amount ?? "");
  const [check, setCheck] = useState<AddressCheck | null>(null);
  const [preview, setPreview] = useState<SendPreview | null>(null);
  const [sent, setSent] = useState(false);
  // The chat request being paid: dropped once another payment (a scheduled
  // one) is reviewed instead, which may be for something else.
  const [chat, setChat] = useState<ChatPayment | null>(chatGiven);
  /** What telling them in chat came to: null (not asked), "" (told), or why not. */
  const [told, setTold] = useState<string | null>(null);
  const [scheduledNow, setScheduledNow] = useState<ScheduledItem | null>(null);
  const [waiting, setWaiting] = useState<ScheduledItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The daily limit left, said under the amount (display only; Rust enforces it).
  const [limitLeft, setLimitLeft] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // While a coin is busy syncing the figure can't be counted: asked
    // again a few times rather than shown as no limit (review L2).
    const load = (triesLeft: number) =>
      api.safetyInfo().then(
        (info) => {
          if (!live) return;
          setLimitLeft(info.usd.left_today);
          if (info.usd.left_today_busy && triesLeft > 0) {
            timer = setTimeout(() => load(triesLeft - 1), 2000);
          }
        },
        () => undefined,
      );
    void load(15);
    return () => {
      live = false;
      if (timer) clearTimeout(timer);
    };
  }, []);

  // Payments waiting out their 24-hour safety wait.
  const loadWaiting = () =>
    api
      .scheduled()
      .then(setWaiting)
      .catch(() => setWaiting([]));
  useEffect(() => {
    void loadWaiting();
  }, []);

  async function schedule() {
    setBusy(true);
    setError(null);
    try {
      setScheduledNow(await api.scheduleSend(address, amount));
      setPreview(null);
      void loadWaiting();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function reviewScheduled(id: number) {
    setBusy(true);
    setError(null);
    try {
      setChat(null);
      setPreview(await api.prepareScheduled(id));
    } catch (err) {
      setError(errorText(err));
      void loadWaiting();
    }
    setBusy(false);
  }

  async function cancelScheduled(id: number) {
    setError(null);
    try {
      await api.cancelScheduled(id);
    } catch (err) {
      setError(errorText(err));
    }
    void loadWaiting();
  }

  // A pasted payment link fills in the form; it never skips the review.
  // The note belongs to the link's address: it is shown only for a payment
  // to that address, never next to a different one.
  const [link, setLink] = useState<{
    address: string;
    note: string | null;
    warning: string | null;
    from?: string;
  } | null>(
    initial
      ? {
          address: initial.address,
          note: initial.message,
          warning: initial.warning,
          from: initialFrom ?? t.aPaymentLink,
        }
      : null,
  );

  const [scanning, setScanning] = useState(false);

  /** Fills the form from a scanned code: an address, or a payment link. */
  function scanned(request: LinkRequest) {
    setScanning(false);
    setError(null);
    setAddress(request.address);
    if (request.amount !== null || request.message !== null) {
      setAmount(request.amount ?? "");
      setLink({ address: request.address, note: request.message, warning: request.warning });
    } else {
      // Nothing from an earlier link may linger next to a new address.
      if (link) setAmount("");
      setLink(null);
    }
  }

  async function changeAddress(text: string) {
    if (/^\s*keystead:/i.test(text)) {
      setError(null);
      // Nothing from an earlier link may linger.
      if (link) setAmount("");
      setLink(null);
      try {
        const request = await api.readPaymentLink(text);
        setAddress(request.address);
        setAmount(request.amount ?? "");
        setLink({ address: request.address, note: request.message, warning: request.warning });
      } catch (err) {
        setAddress(text);
        setError(errorText(err));
      }
      return;
    }
    setAddress(text);
    setLink(null);
  }

  const note = link && link.address === address.trim() ? link.note : null;
  const noteWarning = link && link.address === address.trim() ? link.warning : null;

  // Verify the address checksum as it is typed or pasted.
  useEffect(() => {
    const text = address.trim();
    if (text === "") return setCheck(null);
    let current = true;
    api.checkAddress(text).then((result) => {
      if (current) setCheck(result);
    });
    return () => {
      current = false;
    };
  }, [address]);

  async function review(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      // Choices count only while they are shown: never a hidden setting
      // left over from Advanced mode.
      setPreview(
        advanced
          ? await api.prepareSend(address, amount, feeRate(choices), choices.coins)
          : await api.prepareSend(address, amount),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : errorText(err));
    }
    setBusy(false);
  }

  async function combine() {
    setBusy(true);
    setError(null);
    try {
      setPreview(await api.prepareCombine());
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      const txid = await api.confirmSend();
      setSent(true);
      // Only for a payment to the address they asked to be paid at, for at
      // least what they asked; Rust checks it again before telling them.
      if (chat && tellsChat(chat, preview, initial)) {
        try {
          await api.chatTellPaid(chat.contact, chat.message, txid);
          setTold("");
        } catch (err) {
          setTold(errorText(err));
        }
      }
    } catch (err) {
      setError(errorText(err));
      // A failed send gives back what it held; show the list as it is now.
      void loadWaiting();
    }
    setBusy(false);
  }

  if (sent && preview && preview.combines > 0) {
    return (
      <section className="card narrow">
        <h1>{t.combined}</h1>
        <p className="lead">{t.combinedLead(preview.combines)}</p>
        <button className="primary" onClick={onDone}>
          {t.done}
        </button>
      </section>
    );
  }

  if (sent && preview) {
    return (
      <section className="card narrow done-card">
        <span className="done-icon" aria-hidden="true">
          <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round">
            <path d="M5 12.5l4.5 4.5L19 7.5" />
          </svg>
        </span>
        <h1>{t.sent}</h1>
        <p className="lead">{t.sentLead(preview.amount)}</p>
        {chat && told === "" && (
          <p className="note" role="status">
            {t.toldInChat(chat.name)}
          </p>
        )}
        {chat && told !== null && told !== "" && (
          <p className="note note-warn" role="status">
            {t.notToldInChat(chat.name, told)}
          </p>
        )}
        <button className="primary" onClick={onDone}>
          {t.done}
        </button>
      </section>
    );
  }

  if (scheduledNow) {
    return (
      <section className="card narrow">
        <h1>{t.scheduled}</h1>
        <p className="lead">
          {fill(t.scheduledLead, {
            amount: scheduledNow.amount,
            address: <span className="mono wrap">{scheduledNow.address}</span>,
            time: new Date(scheduledNow.ready_at * 1000).toLocaleString(),
          })}
        </p>
        <button className="primary" onClick={onDone}>
          {t.done}
        </button>
      </section>
    );
  }

  if (preview?.needs_wait) {
    return (
      <section className="card narrow">
        <h1>{t.safetyWaitTitle}</h1>
        <p className="balance">
          <Money kstd={preview.amount} size="large" />
        </p>
        <p>{t.safetyWait}</p>
        {preview.choices_dropped && (
          <p className="note" role="status">
            {t.choicesDropped}
          </p>
        )}
        <ErrorNote message={error} />
        <div className="row">
          <button onClick={() => setPreview(null)} disabled={busy}>
            {t.goBack}
          </button>
          <button className="primary" onClick={schedule} disabled={busy}>
            {busy ? t.scheduling : t.schedule}
          </button>
        </div>
      </section>
    );
  }

  if (preview && preview.combines > 0) {
    return (
      <section className="card narrow">
        <h1>{t.combineTitle}</h1>
        <p className="balance">
          <Money kstd={preview.amount} size="large" />
        </p>
        <p>
          {fill(t.combineText, {
            count: preview.combines,
            stays: <strong>{t.moneyStays}</strong>,
          })}
        </p>
        <p className="lead">{fill(t.feeSpent, { fee: <Money kstd={preview.fee} /> })}</p>
        {preview.high_fee && (
          <p className="note note-warn" role="alert">
            {t.combineHighFee}
          </p>
        )}
        {preview.cancels_dropped && (
          <p className="note" role="status">
            {t.combineCancelsDropped}
          </p>
        )}
        <p className="muted">{m.common.approveHint}</p>
        <ErrorNote message={error} />
        <div className="row">
          <button
            onClick={() => {
              void api.cancelSend();
              setPreview(null);
            }}
            disabled={busy}
          >
            {t.goBack}
          </button>
          <button className="primary" onClick={confirm} disabled={busy}>
            {busy ? t.approving : t.combineNow}
          </button>
        </div>
      </section>
    );
  }

  if (preview) {
    return (
      // The pattern for every irreversible action (ux-guide §4): the
      // amount large, one sentence, the rows, the warnings, then confirm.
      <section className="card narrow review">
        <h1 className="review-title">{t.reviewTitle}</h1>
        <p className="balance">
          <Money kstd={preview.amount} size="large" />
        </p>
        <p className="review-sentence">{t.reviewSentence(preview.amount)}</p>
        <dl className="review-rows">
          <div>
            <dt>{t.to}</dt>
            <dd>
              {preview.to_name && (
                <>
                  <strong>{preview.to_name}</strong>
                  <br />
                </>
              )}
              <span className="mono wrap">{preview.address}</span>
            </dd>
          </div>
          <div>
            <dt>{t.networkFee}</dt>
            <dd>{preview.fee} KSTD</dd>
          </div>
          <div>
            <dt>{t.total}</dt>
            <dd>
              <strong>{preview.total} KSTD</strong>
            </dd>
          </div>
          <div>
            <dt>{t.arrives}</dt>
            <dd>{t.arrivesText}</dd>
          </div>
        </dl>
        {chat && tellsChat(chat, preview, initial) && (
          <p className="note" role="status">
            {t.tellOnSend(chat.name)}
          </p>
        )}
        {preview.high_fee && (
          <div className="note note-warn" role="alert">
            <p className="lead">
              {fill(t.highFee, { fee: <strong>{t.highFeeIs(preview.fee)}</strong> })}
            </p>
            <p>{t.lowerFee}</p>
          </div>
        )}
        {preview.cancels_dropped && (
          <p className="note" role="status">
            {t.cancelsDropped}
          </p>
        )}
        {advanced && (
          <ul className="plain muted" aria-label={t.feeAndCoins}>
            <li>{t.feeRate(preview.fee_per_byte)}</li>
            <li>
              {t.coins(
                preview.coins_chosen > 0 ? t.coinsChosen(preview.coins_chosen) : t.coinsByWallet,
              )}
            </li>
          </ul>
        )}
        {link?.note && link.address === preview.address && (
          <p>
            {fill(t.theirNoteFrom, {
              from: link.from ?? t.thePaymentLink,
              note: <q className="wrap untrusted">{link.note}</q>,
            })}
          </p>
        )}
        {link?.warning && link.address === preview.address && (
          <p className="note note-warn" role="alert">
            {link.warning}
          </p>
        )}
        {preview.lookalike_of && (
          <p className="note note-warn" role="alert">
            {fill(t.lookalike, {
              address: <span className="mono wrap">{preview.lookalike_of}</span>,
            })}
          </p>
        )}
        {preview.new_recipient && (
          <p className="note note-warn" role="alert">
            {t.newRecipient}
          </p>
        )}
        <p className="muted">{m.common.approveHint}</p>
        <ErrorNote message={error} />
        <div className="row">
          <button className="primary big" onClick={confirm} disabled={busy}>
            {busy ? t.approving : t.sendAmount(preview.amount)}
          </button>
          <button
            onClick={() => {
              void api.cancelSend();
              setPreview(null);
            }}
            disabled={busy}
          >
            {t.goBackChange}
          </button>
        </div>
        <p className="muted">{t.cantUndo}</p>
      </section>
    );
  }

  const payee = contacts.find((c) => c.address === address.trim()) ?? null;
  return (
    // The prototype's order (wallet-prototype.dc.html, Send): who, how much,
    // then one button. The coin choice above it is part of the same card.
    <form className="card narrow send-form" onSubmit={review}>
      <h2 className="sr-only">{t.title}</h2>
      {scanning && <ScanQr onResult={scanned} onClose={() => setScanning(false)} />}
      <ContactChips
        contacts={contacts}
        address={address}
        onPick={(picked) => void changeAddress(picked)}
        onNew={() => void changeAddress("")}
        onChange={reloadContacts}
      />
      {payee ? (
        <p className="payee-chosen">
          {fill(t.payeeChosen, { name: <strong>{payee.name}</strong> })}
        </p>
      ) : (
        <>
          <Field
            label={t.addressLabel}
            hint={t.addressHint}
          >
            <span className="address-field">
              <input
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                className="mono"
                value={address}
                onChange={(e) => void changeAddress(e.target.value)}
              />
            </span>
          </Field>
          {!scanning && (
            <button type="button" className="small scan-button" onClick={() => setScanning(true)}>
              {t.scanQr}
            </button>
          )}
          {link && link.address === address.trim() && (
            <div className="note" role="status">
              <p>{t.filledFrom(link.from ?? t.aPaymentLink)}</p>
              {note && (
                <p>
                  {fill(t.theirNote, { note: <q className="wrap untrusted">{note}</q> })}
                </p>
              )}
              {noteWarning && (
                <p className="note note-warn" role="alert">
                  {noteWarning}
                </p>
              )}
            </div>
          )}
          {check && (
            <p className={check.valid ? "field-ok" : "note note-error"} role="status">
              {check.valid ? t.validAddress : check.problem}
            </p>
          )}
          {check?.valid && <SaveContact address={address.trim()} onSaved={reloadContacts} />}
        </>
      )}
      <Field
        label={t.amount}
        hint={
          spendable === null
            ? t.amountExample
            : limitLeft === null
              ? t.youHave(formatAmount(spendable, "short"))
              : t.youHaveLimit(formatAmount(spendable, "short"), formatAmount(limitLeft, "short"))
        }
      >
        <span className="amount-field">
          <input
            className="amount-input"
            inputMode="decimal"
            placeholder="0"
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
          />
          <span className="amount-unit" aria-hidden="true">
            KSTD
          </span>
        </span>
      </Field>
      {combineSuggested && (
        <div className="note combine-note" role="note">
          <p>{t.combineSuggested}</p>
          <button type="button" className="small" onClick={combine} disabled={busy}>
            {t.combineTitle}
          </button>
        </div>
      )}
      {advanced && <SendChoices choices={choices} onChange={setChoices} />}
      <ErrorNote message={error} />
      <button
        className="primary wide"
        type="submit"
        disabled={busy || !check?.valid || amount === ""}
      >
        {t.reviewSend}
      </button>
      {waiting.length > 0 && (
        <section aria-label={t.scheduledPayments}>
          <h2>{t.scheduledPayments}</h2>
          <ul className="plain">
            {waiting.map((s) => (
              <li key={s.id}>
                {fill(t.scheduledTo, {
                  amount: <strong>{t.scheduledAmount(s.amount)}</strong>,
                  address: <span className="mono wrap">{s.address}</span>,
                })}
                <br />
                {s.ready
                  ? t.readyCheck
                  : Date.now() >= s.ready_at * 1000
                    ? t.waitOver
                    : t.waitingUntil(new Date(s.ready_at * 1000).toLocaleString())}
                <div className="row">
                  <button type="button" onClick={() => cancelScheduled(s.id)} disabled={busy}>
                    {t.cancel}
                  </button>
                  {s.ready && (
                    <button
                      type="button"
                      className="primary"
                      onClick={() => reviewScheduled(s.id)}
                      disabled={busy}
                    >
                      {t.reviewAndSend}
                    </button>
                  )}
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
    </form>
  );
}

/** Payments from other people: the ones arriving now, then recent ones. */
function IncomingPayments({ items }: { items: HistoryItem[] }) {
  const fromOthers = items.filter((item) => !item.outgoing && !item.mined);
  const arriving = fromOthers.filter((item) => item.confirmations === 0);
  const recent = fromOthers.filter((item) => item.confirmations > 0).slice(0, 5);
  const m = useMessages();
  const t = m.main.incoming;
  return (
    <section className="card narrow incoming" aria-label={t.label}>
      <h2>{t.arrivingNow}</h2>
      {arriving.length === 0 ? (
        <p className="note">{t.nothingArriving}</p>
      ) : (
        <>
          <ul className="history">
            {arriving.map((item) => (
              <li key={item.txid} className="arriving">
                <div>
                  <strong>{t.onItsWay}</strong>
                  <span className="muted">{t.seen(when(item.time))}</span>
                  <span className="badge badge-wait">{m.main.badge.waiting}</span>
                </div>
                <Money kstd={`+${item.amount}`} />
              </li>
            ))}
          </ul>
          <p className="note" role="status">
            {t.cantSpendYet}
          </p>
        </>
      )}
      <h2>{t.recentlyReceived}</h2>
      {recent.length === 0 ? (
        <p className="note">{t.noneYet}</p>
      ) : (
        <>
        {recent.some((item) => item.possibly_cancelled) && <DoubtNote />}
        <ul className="history">
          {recent.map((item) => (
            <li key={item.txid}>
              <div>
                <strong>{t.received}</strong>
                <span className="muted">{when(item.time)}</span>
                <StatusBadge item={item} />
                {item.possibly_cancelled && (
                  <span className="badge badge-wait">{m.main.badge.possiblyCancelled}</span>
                )}
              </div>
              <Money kstd={`+${item.amount}`} />
            </li>
          ))}
        </ul>
        </>
      )}
    </section>
  );
}

/** Builds a payment link with an amount and a note, plus its QR code. */
function AskToBePaid() {
  const t = useMessages().main.receive;
  const [amount, setAmount] = useState("");
  const [note, setNote] = useState("");
  const [made, setMade] = useState<ReceiveInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  async function make(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setCopied(false);
    try {
      setMade(await api.paymentLink(amount === "" ? null : amount, note === "" ? null : note));
    } catch (err) {
      setMade(null);
      setError(errorText(err));
    }
  }

  async function copy() {
    if (!made) return;
    try {
      await navigator.clipboard.writeText(made.address);
      setCopied(true);
    } catch {
      setError(t.copyLinkFailed);
    }
  }

  return (
    <div className="inset" role="group" aria-label={t.askAmount}>
      <form onSubmit={make}>
        <Field label={t.amountOptional}>
          <input inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} />
        </Field>
        <Field
          label={t.noteOptional}
          hint={t.noteHint([...note].length)}
        >
          <input value={note} onChange={(e) => setNote(e.target.value)} />
        </Field>
        <p className="note">{t.noteTravels}</p>
        <ErrorNote message={error} />
        <button className="primary" type="submit">
          {t.makeLink}
        </button>
      </form>
      {made && (
        <>
          <QrCode modules={made.qr} />
          <p className="mono wrap address" aria-label={t.paymentLink}>
            {made.address}
          </p>
          <button onClick={copy}>{copied ? t.copied : t.copyLink}</button>
        </>
      )}
    </div>
  );
}

/** Receive (ux-guide §4, the prototype): the code, the address and Copy,
 * then the extras, each closed until asked for. */
function Receive({ items }: { items: HistoryItem[] }) {
  const t = useMessages().main.receive;
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [asking, setAsking] = useState(false);
  const [signing, setSigning] = useState(false);
  const [managing, setManaging] = useState(false);
  /** An address chosen in "Manage my addresses", shown in place of Receive's own. */
  const [chosen, setChosen] = useState<ReceiveInfo | null>(null);
  const shown = chosen ?? info;

  useEffect(() => {
    api.receive().then(setInfo, (e) => setError(errorText(e)));
  }, []);

  async function copy() {
    if (!shown) return;
    try {
      await navigator.clipboard.writeText(shown.address);
      setCopied(true);
    } catch {
      setError(t.copyAddressFailed);
    }
  }

  return (
    <>
      <section className="card narrow receive" aria-labelledby="receive-heading">
        <h2 id="receive-heading" className="sr-only">{t.title}</h2>
        <p>{t.intro}</p>
        <ErrorNote message={error} />
        {chosen && chosen.address !== info?.address && (
          <p className="note" role="status">
            {t.showingChosen}{" "}
            <button type="button" className="small" onClick={() => setChosen(null)}>
              {t.showNewest}
            </button>
          </p>
        )}
        {shown && (
          <div className="receive-code">
            <QrCode modules={shown.qr} />
            <div className="receive-address">
              <p className="mono wrap address" aria-label={t.yourAddress}>
                {shown.address}
              </p>
              <button onClick={copy}>{copied ? t.copied : t.copyAddress}</button>
              <p className="muted">{t.freshAddress}</p>
            </div>
          </div>
        )}
        <button
          type="button"
          className="check-button"
          aria-pressed={asking}
          onClick={() => setAsking(!asking)}
        >
          <span className="check-box" aria-hidden="true">
            {asking ? "\u2713" : ""}
          </span>
          {t.askAmount}
        </button>
        {asking && <AskToBePaid />}
        <div className="card-foot">
          <button
            type="button"
            className="small"
            aria-expanded={managing}
            onClick={() => setManaging(!managing)}
          >
            {managing ? t.hideAddresses : t.manageAddresses}
          </button>
          <button
            type="button"
            className="small"
            aria-expanded={signing}
            onClick={() => setSigning(!signing)}
          >
            {signing ? t.hideSign : t.signOrVerify}
          </button>
        </div>
        {managing && <MyAddresses onShow={setChosen} />}
        {signing && <SignMessage address={shown?.address ?? ""} />}
      </section>
      <IncomingPayments items={items} />
    </>
  );
}

type Page = "wallet" | "settings" | "notices";

/** The left column (wallet-prototype.dc.html): sections, then notifications,
 * settings, the mode switch, and the figures that are always on screen. */
function Sidebar({
  overviewUpdating = false,
  tabs,
  tab,
  page,
  network,
  overview,
  unreadNotices,
  advanced,
  dark,
  onTab,
  onPage,
  onAdvanced,
  onTheme,
  onLock,
}: {
  /** Section, label, "Coming soon" tag (if not working yet), purpose line. */
  tabs: NavEntry[];
  tab: Tab;
  page: Page;
  network: string;
  overview: Overview | null;
  /** The overview call is out past its timeout: the strip says "updating". */
  overviewUpdating?: boolean;
  unreadNotices: number;
  advanced: boolean;
  /** The dark theme is showing (chosen, or the computer's setting). */
  dark: boolean;
  onTab: (tab: Tab) => void;
  onPage: (page: Page) => void;
  onAdvanced: (advanced: boolean) => void;
  onTheme: () => void;
  onLock: () => void;
}) {
  const m = useMessages();
  const t = m.main.sidebar;
  return (
    <aside className="sidebar">
      <div className="side-top">
        <div className="brand">
          <KstdCoin size={40} />
          Keystead
        </div>
        {network !== "mainnet" && (
          <span className="badge badge-wait">{m.common.testNetworkBadge}</span>
        )}
        <nav aria-label={t.sections}>
          {tabs.map(([id, label, soon, purpose]) => {
            const current = page === "wallet" && tab === id;
            return (
              <button
                key={id}
                className={current ? "side-item side-current" : "side-item"}
                aria-current={current ? "page" : undefined}
                aria-label={soon ? t.withSoon(label, soon.toLowerCase()) : undefined}
                aria-description={purpose}
                onClick={() => onTab(id)}
              >
                {purpose ? (
                  <span className="side-label">
                    <span>{label}</span>
                    <span className="side-purpose" aria-hidden="true">
                      {purpose}
                    </span>
                  </span>
                ) : (
                  <span>{label}</span>
                )}
                {soon && <span className="soon">{soon}</span>}
              </button>
            );
          })}
        </nav>
      </div>
      {/* Pinned to the bottom (wallet-prototype.dc.html): notifications,
          settings, the theme and mode buttons, then the figures always
          kept on screen (ux-guide.md §3). */}
      <div className="side-bottom">
        <button
          className={page === "notices" ? "side-item side-current" : "side-item"}
          aria-pressed={page === "notices"}
          aria-label={unreadNotices > 0 ? t.notificationsCount(unreadNotices) : t.notifications}
          onClick={() => onPage(page === "notices" ? "wallet" : "notices")}
        >
          <span>{t.notifications}</span>
          {unreadNotices > 0 && <span className="count">{unreadNotices}</span>}
        </button>
        <button
          className={page === "settings" ? "side-item side-current" : "side-item"}
          aria-pressed={page === "settings"}
          onClick={() => onPage(page === "settings" ? "wallet" : "settings")}
        >
          <span>{t.settings}</span>
        </button>
        <button className="side-tool" onClick={onTheme}>
          {dark ? <SunIcon /> : <MoonIcon />}
          {dark ? t.lightMode : t.darkMode}
        </button>
        {/* A checkbox under the button look, so the mode stays one
            control with a state a screen reader announces. */}
        <label className="side-tool mode-button">
          <input
            type="checkbox"
            className="sr-only"
            aria-label={t.advanced}
            checked={advanced}
            onChange={(e) => onAdvanced(e.target.checked)}
          />
          <span className="mode-name">{advanced ? t.advancedMode : t.simpleMode}</span>
          <span className="mode-hint">{advanced ? t.switchToSimple : t.switchToAdvanced}</span>
        </label>
        <StatusStrip overview={overview} updating={overviewUpdating} />
        <p className="muted price-note">{m.common.priceNote}</p>
        <button className="side-item side-lock" onClick={onLock}>
          <span>{t.lock}</span>
        </button>
      </div>
    </aside>
  );
}

function MoonIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z" />
    </svg>
  );
}

function SunIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </svg>
  );
}

export function Main({
  network,
  advanced,
  swapsLive = false,
  marketOpen = false,
  light = false,
  openChat = 0,
  page = "wallet",
  onPage = () => undefined,
  pageContent = null,
  unreadNotices = 0,
  onAdvanced = () => undefined,
  dark = false,
  onTheme = () => undefined,
  onLock = () => undefined,
  error = null,
}: {
  network: string;
  advanced: boolean;
  /** Hash locks are active on this network (Status.swaps_live): Swap is
   * self-custody method can be live; otherwise it says it isn't on yet. */
  swapsLive?: boolean;
  /** The custodial market is open (Status.market_open, ADR 0103): Swap's
   * market method and Trade are live, not "Coming soon". */
  marketOpen?: boolean;
  /** The app runs in light mode (known at startup, before any overview). */
  light?: boolean;
  /** Raised to open the Chat tab (from a chat notification). */
  openChat?: number;
  /** Settings or notifications open in place of a section. */
  page?: Page;
  onPage?: (page: Page) => void;
  pageContent?: ReactNode;
  unreadNotices?: number;
  onAdvanced?: (advanced: boolean) => void;
  /** The dark theme is showing; the sidebar button switches it. */
  dark?: boolean;
  onTheme?: () => void;
  onLock?: () => void;
  error?: string | null;
}) {
  const m = useMessages();
  const [tab, setTab] = useState<Tab>("home");
  /** A request from chat being paid: fills the Send form. */
  const [paying, setPaying] = useState<{ request: LinkRequest; chat: ChatPayment } | null>(null);
  const [unread, setUnread] = useState(0);
  const [overview, setOverview] = useState<Overview | null>(null);
  const [items, setItems] = useState<HistoryItem[]>([]);
  /** The other coins' payments for Home's Activity, when those coins are
   * on, each coin's kept apart so one slow coin never holds up the rest. */
  const [coinRows, setCoinRows] = useState<CoinRows>(NO_COIN_ROWS);
  const [waiting, setWaiting] = useState<ScheduledItem[]>([]);
  /** Bitcoin, when turned on (ADR 0090): its own section and a line on Home. */
  const [btc, setBtc] = useState<BtcStatus | null>(null);
  /** Litecoin, when turned on (phase 8 L4), the same way. */
  const [ltc, setLtc] = useState<BtcStatus | null>(null);
  /** SOL, when turned on (phase 8 S2): balance and receiving. */
  const [sol, setSol] = useState<SolStatus | null>(null);
  /** ETH and USDC, when turned on (ADR 0098). */
  const [eth, setEth] = useState<EthStatus | null>(null);
  const [xmr, setXmr] = useState<XmrStatus | null>(null);
  /** The transaction whose Details view is open, if any. */
  const [opened, setOpened] = useState<string | null>(null);
  /** The row to put focus back on when Details closes. */
  const returnTo = useRef<string | null>(null);
  /** Send and receive's open tab, one at a time (ux-guide §4). */
  const [side, setSide] = useState<"send" | "receive">("send");
  /** Its coin, once there is a choice (Bitcoin turned on; ADR 0094, step 5). */
  const [coin, setCoin] = useState<"KSTD" | "BTC" | "LTC" | "SOL" | "ETH" | "USDC" | "XMR">("KSTD");

  const closeDetails = useCallback(() => setOpened(null), []);
  function openDetails(txid: string) {
    returnTo.current = txid;
    setOpened(txid);
  }
  function switchTab(next: Tab | "receive") {
    returnTo.current = null;
    setOpened(null);
    setPaying(null);
    if (next === "receive" || next === "send") setSide(next);
    setTab(next === "receive" ? "send" : next);
    onPage("wallet");
  }

  /** A link from a coming-soon screen (e.g. Trade's "Open Pools"). Pools
   * and the other Advanced sections open Advanced mode's screens only. */
  const SECTIONS: Tab[] = ["home", "send", "stake", "mine", "swap", "trade", "chat", "spend", "pools", "explorer", "predict", "meme", "keypay", "games", "reports", "node"];
  function goSoon(to: string) {
    const next = (to === "earn" ? "stake" : to) as Tab;
    if (SECTIONS.includes(next)) switchTab(next);
  }

  useEffect(() => {
    if (openChat > 0) {
      returnTo.current = null;
      setOpened(null);
      setTab("chat");
    }
  }, [openChat]);

  // New chat messages, flagged on the tab. One call at a time: a chat
  // round can hold chat for a few seconds.
  useEffect(() => {
    let live = true;
    let busy = false;
    const load = () => {
      if (busy) return;
      busy = true;
      Promise.all([api.chatContacts(), api.chatGroups().catch(() => [])])
        .then(
          ([list, groups]) =>
            live &&
            setUnread(
              list.reduce((sum, c) => sum + c.unread, 0) +
                groups.reduce((sum, g) => sum + g.unread, 0),
            ),
          () => live && setUnread(0),
        )
        .finally(() => {
          busy = false;
        });
    };
    load();
    const timer = setInterval(load, 3000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);

  // Back from Details lands on the row it was opened from.
  useEffect(() => {
    if (opened !== null || returnTo.current === null) return;
    const txid = returnTo.current;
    returnTo.current = null;
    const row = [...document.querySelectorAll<HTMLButtonElement>("button[data-txid]")].find(
      (button) => button.dataset.txid === txid,
    );
    // The row may have gone from the list meanwhile: then the page
    // heading, never nowhere.
    (row ?? document.querySelector<HTMLElement>(".page h1, section.card h1"))?.focus();
  }, [opened]);

  // The top-level refresh, one lane per figure (useLanes): each call is
  // asked again only once answered, and one slow call never holds up the
  // others. A figure whose call is out longer than FIGURE_TIMEOUT_MS, or
  // failed, keeps its last value and shows "updating" (the strip, Home's
  // coin lines, Activity) until a call of it succeeds. Each coin's own
  // history is read only while that coin is on.
  // The coins' latest statuses, for their history lanes: a coin's rows are
  // read only while it is on, without asking its status a second time.
  const statusRef = useRef<{
    btc: BtcStatus | null;
    ltc: BtcStatus | null;
    sol: SolStatus | null;
    eth: EthStatus | null;
    xmr: XmrStatus | null;
  }>({ btc: null, ltc: null, sol: null, eth: null, xmr: null });
  /** A coin's rows lane: nothing until its status is known, none while it
   * is off, else its history (a failure rejects, so the lane is marked). */
  function rowsLane<T>(
    status: () => { enabled: boolean } | null,
    read: () => Promise<T>,
    off: T,
    store: (rows: T) => void,
  ): () => Promise<unknown> {
    return () => {
      const st = status();
      if (st === null) return Promise.resolve();
      if (!st.enabled) {
        store(off);
        return Promise.resolve();
      }
      return read().then(store);
    };
  }
  // A coin turned on or off (or first heard of): its rows are read at
  // once, not a poll later.
  const kickRef = useRef<(lane: "btcRows" | "ltcRows" | "solRows" | "ethRows" | "xmrRows") => void>(() => undefined);
  function rowsOnChange(
    lane: "btcRows" | "ltcRows" | "solRows" | "ethRows" | "xmrRows",
    before: { enabled: boolean } | null,
    now: { enabled: boolean },
  ) {
    if (before?.enabled !== now.enabled) kickRef.current(lane);
  }
  const lanes = useLanes({
    overview: () => api.overview().then(setOverview),
    history: () => api.history(100).then(setItems),
    scheduled: () => api.scheduled().then(setWaiting),
    btc: () =>
      api.btcStatus().then((st) => {
        rowsOnChange("btcRows", statusRef.current.btc, st);
        statusRef.current.btc = st;
        setBtc(st);
      }),
    ltc: () =>
      api.ltcStatus().then((st) => {
        rowsOnChange("ltcRows", statusRef.current.ltc, st);
        statusRef.current.ltc = st;
        setLtc(st);
      }),
    sol: () =>
      api.solStatus().then((st) => {
        rowsOnChange("solRows", statusRef.current.sol, st);
        statusRef.current.sol = st;
        setSol(st);
      }),
    eth: () =>
      api.ethStatus().then((st) => {
        rowsOnChange("ethRows", statusRef.current.eth, st);
        statusRef.current.eth = st;
        setEth(st);
      }),
    xmr: () =>
      api.xmrStatus().then((st) => {
        rowsOnChange("xmrRows", statusRef.current.xmr, st);
        statusRef.current.xmr = st;
        setXmr(st);
      }),
    btcRows: rowsLane(
      () => statusRef.current.btc,
      () => api.btcHistory(100).then((list) => list.map((item): CoinActivity => ({ coin: "BTC", item }))),
      [],
      (btc) => setCoinRows((prev) => ({ ...prev, btc })),
    ),
    ltcRows: rowsLane(
      () => statusRef.current.ltc,
      () => api.ltcHistory(100).then((list) => list.map((item): CoinActivity => ({ coin: "LTC", item }))),
      [],
      (ltc) => setCoinRows((prev) => ({ ...prev, ltc })),
    ),
    // SOL's, Ethereum's and Monero's kept histories: read locally, never
    // asking servers.
    solRows: rowsLane(
      () => statusRef.current.sol,
      () => api.solHistory(100),
      null,
      (sol) => setCoinRows((prev) => ({ ...prev, sol })),
    ),
    ethRows: rowsLane(
      () => statusRef.current.eth,
      () => api.ethHistory(100),
      null,
      (eth) => setCoinRows((prev) => ({ ...prev, eth })),
    ),
    xmrRows: rowsLane(
      () => statusRef.current.xmr,
      () => api.xmrHistory(100).then((list) => list.map((item): CoinActivity => ({ coin: "XMR", item }))),
      [],
      (xmr) => setCoinRows((prev) => ({ ...prev, xmr })),
    ),
  });
  kickRef.current = lanes.kick;
  const coinItems = useMemo<CoinActivity[]>(
    () => [
      ...coinRows.btc,
      ...coinRows.ltc,
      ...(coinRows.sol ? coinRows.sol.items.map((item) => ({ coin: "SOL" as const, item })) : []),
      ...(coinRows.eth ? coinRows.eth.items.map((item) => ({ coin: item.asset, item })) : []),
      ...coinRows.xmr,
    ],
    [coinRows],
  );
  const coinNotes = useMemo(
    () => [...(coinRows.sol ? solNotes(coinRows.sol) : []), ...(coinRows.eth ? ethNotes(coinRows.eth) : [])],
    [coinRows],
  );
  // After an action: fresh figures now, or right after each call that is
  // out (never a second call beside it).
  const refresh = lanes.now;
  const poll = lanes.poll;

  async function cancelWaiting(id: number) {
    await api.cancelScheduled(id).catch(() => undefined);
    refresh();
  }

  useEffect(() => {
    poll();
    const timer = setInterval(poll, 2000);
    return () => clearInterval(timer);
  }, [poll]);

  // Back from Settings or notifications: fresh figures at once (Bitcoin may
  // have been turned on or off there).
  useEffect(() => {
    if (page === "wallet") refresh();
  }, [page, refresh]);

  // Flagged in the sidebar itself, so an arriving payment is noticed from
  // anywhere in the app.
  const arrivingCount = items.filter(
    (item) => !item.outgoing && !item.mined && item.confirmations === 0,
  ).length;
  // The prototype's sections: Simple mode the main ones; Advanced adds
  // Spend, Pools, Explorer, Node and the later features (ux-guide §3).
  // Everything not working yet says so in the sidebar itself.
  const T = m.main.tabs;
  const SOON = T.comingSoon;
  // Swap and Trade sit side by side in both modes, each with a line on
  // what it is for: no mode hides either (a tester in Advanced mode looked
  // for Swap inside Trade and couldn't find it). Trade's Simple/Advanced
  // view went: Trade is the order book, the swap box is Swap's.
  const tabs: NavEntry[] = [
    ["home", T.home],
    [
      "send",
      arrivingCount > 0 ? T.sendReceiveArriving(arrivingCount) : T.sendReceive,
    ],
    ...(advanced ? ([["spend", T.spend, SOON]] as NavEntry[]) : []),
    ["stake", T.earn],
    ["mine", T.mine],
    // Each on its own switch: self-custody swaps on the hash-lock height,
    // the market (Swap's market method and Trade) on the market opening.
    ["swap", T.swap, swapLive(swapsLive, marketOpen) ? undefined : SOON, T.swapPurpose],
    ["trade", T.trade, marketOpen ? undefined : SOON, T.tradePurpose],
    ...(advanced ? ([["pools", T.pools, SOON]] as NavEntry[]) : []),
    ["chat", unread > 0 ? T.chatNew(unread) : T.chat],
    ...(advanced
      ? ([
          ["explorer", T.explorer],
          ["node", T.node],
          ["predict", T.predict, SOON],
          ["meme", T.meme, SOON],
          ["keypay", "KeyPay"],
          ["games", T.games, SOON],
        ] as NavEntry[])
      : []),
  ];

  // Leaving Advanced mode while on the Node tab goes back home; so does
  // Bitcoin being turned off while its tab is open.
  useEffect(() => {
    const advancedOnly: Tab[] = ["node", "spend", "pools", "explorer", "predict", "meme", "keypay", "games"];
    if (!advanced && advancedOnly.includes(tab)) setTab("home");
    if (btc && !btc.enabled && tab === "bitcoin") setTab("home");
    if (btc && !btc.enabled && coin === "BTC") setCoin("KSTD");
    if (ltc && !ltc.enabled && tab === "litecoin") setTab("home");
    if (ltc && !ltc.enabled && coin === "LTC") setCoin("KSTD");
    if (sol && !sol.enabled && tab === "solana") setTab("home");
    if (sol && !sol.enabled && coin === "SOL") setCoin("KSTD");
    if (eth && !eth.enabled && tab === "ethereum") setTab("home");
    if (eth && !eth.enabled && (coin === "ETH" || coin === "USDC")) setCoin("KSTD");
    if (xmr && !xmr.enabled && tab === "monero") setTab("home");
    if (xmr && !xmr.enabled && coin === "XMR") setCoin("KSTD");
  }, [advanced, tab, btc, ltc, sol, eth, xmr, coin]);

  return (
    <div className="shell">
      <Sidebar
        tabs={tabs}
        tab={tab}
        page={page}
        network={network}
        overview={overview}
        overviewUpdating={lanes.stale.has("overview")}
        unreadNotices={unreadNotices}
        advanced={advanced}
        // With a payment arriving, the sidebar opens where it shows.
        onTab={(next) => switchTab(next === "send" && arrivingCount > 0 ? "receive" : next)}
        onPage={onPage}
        onAdvanced={onAdvanced}
        dark={dark}
        onTheme={onTheme}
        onLock={onLock}
      />
      <main className="content">
        <ErrorNote message={error} />
        <Banners
          overview={overview}
          advanced={advanced}
          onTryAgain={async () => {
            await api.tryAgain().catch(() => false);
            // A moment for the first answers, then fresh figures.
            await new Promise((done) => setTimeout(done, 1500));
            refresh();
          }}
        />
        <UpdateBanners
          home={page === "wallet" && opened === null && tab === "home"}
          onUpdate={() => openUpdates(onPage)}
        />
        <CriticalNotice onUpdate={() => openUpdates(onPage)} />
        {page !== "wallet" && pageContent}
        {page === "wallet" && (
          <>
            {opened !== null && (
              <Details key={opened} txid={opened} advanced={advanced} onBack={closeDetails} />
            )}
            {opened === null && tab === "home" && (
              <Home
                overview={overview}
                items={items}
                coinItems={coinItems}
                coinNotes={coinNotes}
                waiting={waiting}
                onCancelWaiting={cancelWaiting}
                btc={btc}
                ltc={ltc}
                sol={sol}
                eth={eth}
                xmr={xmr}
                advanced={advanced}
                light={light}
                network={network}
                go={switchTab}
                refresh={refresh}
                open={openDetails}
                updating={lanes.stale}
              />
            )}
            {opened === null && tab === "bitcoin" && (
              <div className="page">
                <Bitcoin
                  status={btc}
                  advanced={advanced}
                  onSend={() => {
                    setCoin("BTC");
                    switchTab("send");
                  }}
                  onReceive={() => {
                    setCoin("BTC");
                    switchTab("receive");
                  }}
                />
              </div>
            )}
            {opened === null && tab === "litecoin" && (
              <div className="page">
                <Bitcoin
                  status={ltc}
                  coin={LITECOIN}
                  advanced={advanced}
                  onSend={() => {
                    setCoin("LTC");
                    switchTab("send");
                  }}
                  onReceive={() => {
                    setCoin("LTC");
                    switchTab("receive");
                  }}
                />
              </div>
            )}
            {opened === null && tab === "solana" && (
              <div className="page">
                <Solana
                  status={sol}
                  onSend={() => {
                    setCoin("SOL");
                    switchTab("send");
                  }}
                  onReceive={() => {
                    setCoin("SOL");
                    switchTab("receive");
                  }}
                />
              </div>
            )}
            {opened === null && tab === "ethereum" && (
              <div className="page">
                <Ethereum
                  status={eth}
                  onSend={(asset) => {
                    setCoin(asset);
                    switchTab("send");
                  }}
                  onReceive={(asset) => {
                    setCoin(asset);
                    switchTab("receive");
                  }}
                />
              </div>
            )}
            {opened === null && tab === "monero" && (
              <div className="page">
                <Monero
                  status={xmr}
                  onSend={() => {
                    setCoin("XMR");
                    switchTab("send");
                  }}
                  onReceive={() => {
                    setCoin("XMR");
                    switchTab("receive");
                  }}
                />
              </div>
            )}
            {opened === null && tab === "send" && (
              <section className="page">
                <h1 tabIndex={-1}>{m.main.sendReceive.title}</h1>
                <div className="tabs" role="tablist" aria-label={m.main.sendReceive.tabs}>
                  {(["send", "receive"] as const).map((which) => (
                    <button
                      key={which}
                      type="button"
                      role="tab"
                      aria-selected={side === which}
                      onClick={() => setSide(which)}
                    >
                      {which === "send" ? m.main.sendReceive.send : m.main.sendReceive.receive}
                    </button>
                  ))}
                </div>
                {/* Send: the coin choice and the form are one card (ux-guide §4). */}
                <div className="flow">
                {(btc?.enabled || ltc?.enabled || sol?.enabled || eth?.enabled || xmr?.enabled) && (
                  <>
                  <p className="flow-label">
                    {side === "send" ? m.main.sendReceive.whichSending : m.main.sendReceive.whichReceiving}
                  </p>
                  <div className="coin-chips" role="group" aria-label={m.main.sendReceive.whichCoin}>
                    {(
                      [
                        "KSTD",
                        ...(btc?.enabled ? (["BTC"] as const) : []),
                        ...(ltc?.enabled ? (["LTC"] as const) : []),
                        ...(sol?.enabled ? (["SOL"] as const) : []),
                        ...(eth?.enabled ? (["ETH", "USDC"] as const) : []),
                        ...(xmr?.enabled ? (["XMR"] as const) : []),
                      ] as const
                    ).map((c) => (
                      <button
                        key={c}
                        type="button"
                        className="chip"
                        aria-pressed={coin === c}
                        onClick={() => setCoin(c)}
                      >
                        {c}
                      </button>
                    ))}
                  </div>
                  </>
                )}
                {coin === "BTC" && btc?.enabled ? (
                  side === "send" ? (
                    <BitcoinSend status={btc} advanced={advanced} coin={BITCOIN} />
                  ) : (
                    <BitcoinReceive coin={BITCOIN} />
                  )
                ) : (coin === "ETH" || coin === "USDC") && eth?.enabled ? (
                  side === "send" ? (
                    <EthereumSend key={coin} status={eth} asset={coin} advanced={advanced} />
                  ) : (
                    <EthereumReceive key={coin} asset={coin} />
                  )
                ) : coin === "XMR" && xmr?.enabled ? (
                  side === "send" ? (
                    <MoneroSend status={xmr} advanced={advanced} />
                  ) : (
                    <MoneroReceive advanced={advanced} />
                  )
                ) : coin === "SOL" && sol?.enabled ? (
                  side === "send" ? (
                    <SolanaSend status={sol} />
                  ) : (
                    <SolanaReceive />
                  )
                ) : coin === "LTC" && ltc?.enabled ? (
                  side === "send" ? (
                    <BitcoinSend status={ltc} advanced={advanced} coin={LITECOIN} />
                  ) : (
                    <BitcoinReceive coin={LITECOIN} />
                  )
                ) : side === "send" ? (
                    <Send
                      key={paying ? `pay-${paying.chat.contact}-${paying.chat.message}` : "send"}
                      initial={paying?.request ?? null}
                      initialFrom={paying ? m.main.send.requestInChat(paying.chat.name) : undefined}
                      chat={paying?.chat ?? null}
                      advanced={advanced}
                      spendable={overview?.spendable ?? null}
                      combineSuggested={overview?.combine_suggested ?? false}
                      onDone={() => {
                        refresh();
                        setPaying(null);
                        setTab("home");
                      }}
                    />
                ) : (
                  <Receive items={items} />
                )}
                </div>
              </section>
            )}
            {opened === null && tab === "chat" && (
              <div className="page">
              <Chat
                onPay={(request, chat) => {
                  setPaying({ request, chat });
                  setSide("send");
                  setTab("send");
                }}
              />
              </div>
            )}
            {opened === null && tab === "mine" && (
              <div className="page">
                <Mine advanced={advanced} light={light} testNetwork={network !== "mainnet"} />
              </div>
            )}
            {opened === null && tab === "stake" && (
              <div className="page">
                <Stake advanced={advanced} light={light} go={(to) => switchTab(to)} />
              </div>
            )}
            {opened === null && tab === "swap" && (
              <div className="page">
                <Swap
                  swapsLive={swapsLive}
                  marketOpen={marketOpen}
                  testMarket={network === "regtest" || network === "testnet"}
                  go={goSoon}
                />
              </div>
            )}
            {opened === null && tab === "trade" && (
              <div className="page">
                {/* ADR 0123: the test market on test networks. */}
                <Trade open={marketOpen} testMarket={network === "regtest" || network === "testnet"} />
              </div>
            )}
            {opened === null && tab === "spend" && advanced && (
              <div className="page">
                <Spend advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "pools" && advanced && (
              <div className="page">
                <Pools
                  advanced={advanced}
                  go={goSoon}
                  lpFund={
                    overview
                      ? { total: overview.liquidity_pool_total, figures: overview.figures }
                      : undefined
                  }
                />
              </div>
            )}
            {opened === null && tab === "explorer" && advanced && (
              <div className="page">
                <Explorer advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "predict" && advanced && (
              <div className="page">
                <Predict advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "meme" && advanced && (
              <div className="page">
                <MemeMarkets advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "keypay" && advanced && (
              <div className="page">
                <KeyPay advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "games" && advanced && (
              <div className="page">
                <Games advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "reports" && (
              <div className="page">
                <Reports advanced={advanced} go={goSoon} />
              </div>
            )}
            {opened === null && tab === "node" && advanced && (
              <div className="page">
                <Node light={light} />
              </div>
            )}
          </>
        )}
      </main>
    </div>
  );
}
