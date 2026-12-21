// Explorer (wallet-prototype.dc.html, Explorer; EXPLORER.md): the chain as
// this wallet sees it, without trusting a website. Read-only by design: it
// never signs or holds keys. Everything comes from Rust (app-core's
// explorer.rs): this computer's own node, or in light mode the headers the
// light client checked, with what it can't check said so.
import { useEffect, useState } from "react";
import { api, errorText, type ExplorerBlock, type ExplorerLookup, type ExplorerSummary, type NetworkStats } from "../../api";
import { ErrorNote, formatAmount } from "../../components";
import { fill, useLocale, useMessages } from "../../i18n";
import { oneAtATime } from "../../oneAtATime";
import { SoonTitle, Stat, num } from "./common";
import { figuresHint, sourceText, votesText } from "./Explorer.data";
import "./explorer.css";

/** Rows on the screen; Rust caps a call at 50. */
const LATEST = 20;
const REFRESH_MS = 10_000;
/** The Network panel's counts change once a day: asked every 5 minutes. */
const NETWORK_REFRESH_MS = 5 * 60_000;
/** Countries named in the panel; the rest are in "other". */
const TOP_COUNTRIES = 6;

/** A country's name in the reader's language, or its code. */
function countryName(code: string, locale: string): string {
  if (code === "other") return code;
  try {
    return new Intl.DisplayNames([locale], { type: "region" }).of(code) ?? code;
  } catch {
    return code;
  }
}

/**
 * The network's size from the public API (Advanced mode;
 * docs/design/network-stats.md): node counts the seed servers share, which
 * nothing here can check, so they're labelled as the server's word. Asked
 * in Rust, only while this panel is open.
 */
function NetworkPanel() {
  const m = useMessages();
  const t = m.soon.explorer;
  const [locale] = useLocale();
  const [stats, setStats] = useState<NetworkStats | null | undefined>(undefined);
  useEffect(() => {
    let live = true;
    const refresh = oneAtATime(() =>
      api.networkStats().then(
        (s) => live && setStats(s),
        () => live && setStats(null),
      ),
    );
    refresh();
    const timer = setInterval(refresh, NETWORK_REFRESH_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);
  const named = stats ? stats.countries.filter((c) => c.code !== "other") : [];
  const other =
    (stats?.countries.find((c) => c.code === "other")?.count ?? 0) +
    named.slice(TOP_COUNTRIES).reduce((sum, c) => sum + c.count, 0);
  return (
    <div className="soon-card explorer-network" aria-label={t.networkTitle}>
      <h3>{t.networkTitle}</h3>
      {stats === undefined && <p className="soon-fine">{m.common.loading}</p>}
      {stats === null && <p className="soon-fine">{t.networkNone}</p>}
      {stats && (
        <>
          <div className="stat-grid">
            <Stat
              label={t.networkNodes}
              value={t.networkNodesValue(num(stats.nodes), num(stats.founder))}
              hint={t.networkNodesHint(stats.day, stats.seeds)}
            />
            <Stat label={t.networkCountries} value={num(named.length)} hint={t.networkCountriesHint} />
            <Stat
              label={t.networkActive}
              value={
                stats.active_addresses !== null && stats.unspent_stakes !== null
                  ? num(stats.active_addresses + stats.unspent_stakes)
                  : "—"
              }
              hint={t.networkActiveHint}
            />
          </div>
          {named.length > 0 && (
            <p className="soon-fine">
              {t.networkMost}{" "}
              {named
                .slice(0, TOP_COUNTRIES)
                .map((c) => `${countryName(c.code, locale)} ${num(c.count)}`)
                .concat(other > 0 ? [`${t.networkOther} ${num(other)}`] : [])
                .join(" · ")}
            </p>
          )}
          {stats.versions.length > 0 && (
            <p className="soon-fine">
              {t.networkReleases}{" "}
              {stats.versions
                .map((v) => `${v.version === "other" ? t.networkOther : v.version} ${(v.share_bp / 100).toFixed(0)}%`)
                .join(" · ")}
            </p>
          )}
          <p className="soon-fine">{t.networkShownByServer}</p>
        </>
      )}
      <p className="soon-fine">{t.networkAsks}</p>
    </div>
  );
}

export function Explorer({ advanced = false }: { advanced?: boolean; go?: (to: string) => void }) {
  const m = useMessages();
  const t = m.soon.explorer;
  const [summary, setSummary] = useState<ExplorerSummary | null>(null);
  const [latest, setLatest] = useState<ExplorerBlock[]>([]);
  const [light, setLight] = useState(false);
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<ExplorerLookup | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    // One round at a time: never a second call beside a slow one.
    const refresh = oneAtATime(() =>
      Promise.all([api.explorerSummary(), api.explorerBlocks(null, LATEST)]).then(
        ([s, b]) => {
          if (!live) return;
          setSummary(s);
          setLatest(b.blocks);
          setLight(b.light);
          setError(null);
        },
        (e) => live && setError(errorText(e)),
      ),
    );
    refresh();
    const timer = setInterval(refresh, REFRESH_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, []);

  // Search is read in Rust; the page only waits for the typing to settle.
  useEffect(() => {
    const q = query.trim();
    if (q === "") {
      setFound(null);
      return;
    }
    let live = true;
    const timer = setTimeout(() => {
      api.explorerLookup(q).then(
        (r) => live && setFound(r),
        (e) => live && setFound({ light, block: null, message: errorText(e) }),
      );
    }, 250);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [query, light]);

  const searching = query.trim() !== "";
  const shown = searching ? (found?.block ? [found.block] : []) : latest;

  return (
    <section className="soon-page explorer" aria-label={t.title}>
      <SoonTitle title={t.title} soon={false} />
      <ErrorNote message={error} />
      <label className="explorer-search">
        <span className="sr-only">{t.search}</span>
        <input
          type="search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={t.searchPlaceholder}
          autoComplete="off"
          spellCheck={false}
          maxLength={100}
        />
      </label>
      {summary && (
        <div className="stat-grid">
          <Stat
            label={t.finalized}
            value={summary.final_height > 0 ? `#${num(summary.final_height)}` : t.notYet}
            hint={t.finalCheckpoint}
          />
          <Stat
            label={t.issued}
            value={summary.issued !== null ? `${formatAmount(summary.issued, "short")} KSTD` : "—"}
            hint={t.ofCap(formatAmount(summary.cap, "short"))}
          />
          <Stat
            label={t.devFund}
            value={summary.dev_fund !== null ? `${formatAmount(summary.dev_fund, "short")} KSTD` : "—"}
            hint={figuresHint(summary.figures)}
          />
          <Stat
            label={t.nextHalving}
            value={`#${num(summary.next_halving_height)}`}
            hint={summary.next_halving_about}
          />
        </div>
      )}
      <div className="soon-card explorer-blocks">
        <table>
          <caption className="sr-only">{t.latestBlocks}</caption>
          <thead>
            <tr>
              <th scope="col">{t.colBlock}</th>
              <th scope="col">{t.colLane}</th>
              <th scope="col">{t.colSource}</th>
              <th scope="col">{t.colVotes}</th>
              <th scope="col">{t.colStatus}</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((b) => (
              <tr key={b.hash}>
                <td title={b.hash}>#{num(b.height)}</td>
                <td>{b.lane}</td>
                <td>{sourceText(b, light)}</td>
                <td>{votesText(b, light)}</td>
                <td className={b.status === "Final" ? "explorer-final" : b.status === "Confirming" ? "explorer-wait" : "explorer-bad"}>
                  {b.status}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {searching && found && !found.block && (
          <p className="explorer-none" role="status">
            {found.message ?? t.nothingFound}
          </p>
        )}
      </div>
      {advanced && <NetworkPanel />}
      {summary && summary.lane_share.length > 0 && (
        <p className="soon-fine">
          {fill(t.laneShare, {
            shares: summary.lane_share.map((l) => `${l.lane} ${l.percent}%`).join(" · "),
          })}
        </p>
      )}
    </section>
  );
}
