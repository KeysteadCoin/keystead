// Meme Markets (wallet-prototype.dc.html, Meme Markets; ADR 0062):
// anyone can create a token on Keystead with fixed, chain-enforced launch
// rules. Built ahead of the market (a custodial AMM, ADR 0010) on sample data from
// MemeMarkets.data.ts; WIRING.md says what each part needs.
//
// What works here: the tabs, search, filters and sort, opening a token, the
// buy/sell form's estimate, and every step of Create with its checks and a
// live preview. What doesn't: creating, buying, selling or paying any fee.
// Those buttons are shown, disabled, and say why.
import { useState } from "react";
import { fill, messages, useMessages } from "../../i18n";
import { Chips, PreviewNote, Row, SoonButton, SoonTitle, Tabs } from "./common";
import {
  KINDS,
  LOCKS,
  MAIN_TICKERS,
  NEW_DRAFT,
  PICTURE_COLORS,
  SAMPLE_MEME_MARKETS,
  SUPPLIES,
  type MemeMarketsData,
  type MemeToken,
  type TokenDraft,
  type TokenStage,
} from "./MemeMarkets.data";
import "./meme.css";

type Tab = "explore" | "create" | "mine";
type Filter = "all" | TokenStage;
type Sort = "holders" | "depth" | "new";

const fmt = (n: number, d = 0) => n.toLocaleString("en-US", { maximumFractionDigits: d });


/** "Oct 26, 2027": the launch date plus some months. */
function after(launch: string, months: number): string {
  const [y, m, d] = launch.split("-").map(Number);
  const date = new Date(y, m - 1 + months, d);
  return date.toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" });
}

function bigN(n: number): string {
  const w = messages().soon.meme;
  if (n >= 1e12) return w.trillion(fmt(n / 1e12, 2));
  if (n >= 1e9) return w.billion(fmt(n / 1e9, 2));
  if (n >= 1e6) return w.million(fmt(n / 1e6, 2));
  return fmt(n);
}

const years = (n: number) => messages().soon.meme.years(n);

function lockShort(t: MemeToken, launch: string): string {
  const w = messages().soon.meme;
  return t.lockMonths ? w.creatorLockedUntil(after(launch, t.lockMonths)) : w.creatorCanSell;
}

function progressLabel(t: MemeToken, grad: number): string {
  const w = messages().soon.meme;
  if (t.stage === "grad") return w.progressGrad;
  if (t.stage === "batch") return w.progressBatch(fmt(t.raisedKstd), t.batchMinutes ?? 10);
  return w.progressCurve(fmt(t.raisedKstd), fmt(grad));
}

/** The letter tile standing in for a token's picture. */
function Tile({ name, color, size = "normal" }: { name: string; color: string; size?: "normal" | "large" }) {
  return (
    <span className={`meme-tile meme-tile-${size}`} style={{ background: color }} aria-hidden="true">
      {(name || "?")[0].toUpperCase()}
    </span>
  );
}

function StageTag({ stage }: { stage: TokenStage }) {
  const w = useMessages().soon.meme;
  return <span className={`meme-stage meme-stage-${stage}`}>{w.stage[stage]}</span>;
}

function Progress({ value, label }: { value: number; label: string }) {
  return (
    <span
      className="meme-bar"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(value * 100)}
    >
      <span style={{ width: `${Math.round(value * 100)}%` }} />
    </span>
  );
}

export function MemeMarkets({
  advanced,
  data = SAMPLE_MEME_MARKETS,
}: {
  advanced: boolean;
  go?: (to: string) => void;
  data?: MemeMarketsData;
}) {
  const w = useMessages().soon.meme;
  const [tab, setTab] = useState<Tab>("explore");
  const [selected, setSelected] = useState<string | null>(null);

  const token = selected ? data.tokens.find((t) => t.id === selected) ?? null : null;
  function open(id: string) {
    setTab("explore");
    setSelected(id);
  }

  return (
    <section className="soon-page meme" aria-labelledby="meme-title">
      <SoonTitle title={w.title} />
      <p className="meme-risk" role="note">
        {fill(w.risk, { warning: <strong>{w.riskStrong}</strong> })}
      </p>
      <Tabs
        label={w.title}
        options={[
          ["explore", w.explore],
          ["create", w.createToken],
          ["mine", w.myTokens],
        ]}
        value={tab}
        onChange={(next) => {
          setTab(next);
          setSelected(null);
        }}
      />
      {tab === "explore" && !token && <Explore data={data} onOpen={open} />}
      {tab === "explore" && token && (
        <Detail key={token.id} token={token} data={data} onBack={() => setSelected(null)} />
      )}
      {tab === "create" && <Create data={data} advanced={advanced} />}
      {tab === "mine" && <Mine data={data} onOpen={open} onCreate={() => setTab("create")} />}
      <PreviewNote>{w.previewNote(fmt(data.creationFeeKstd), fmt(data.graduateAtKstd))}</PreviewNote>
    </section>
  );
}

/** Explore: search, filter by stage, sort, the list. */
function Explore({ data, onOpen }: { data: MemeMarketsData; onOpen: (id: string) => void }) {
  const w = useMessages().soon.meme;
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [sort, setSort] = useState<Sort>("holders");
  const q = query.trim().toLowerCase();
  const depth = (t: MemeToken) => (t.stage === "grad" ? t.poolKstd ?? 0 : t.raisedKstd);
  const list = data.tokens
    .filter((t) => filter === "all" || t.stage === filter)
    .filter((t) => !q || t.name.toLowerCase().includes(q) || t.ticker.toLowerCase().includes(q))
    .sort((a, b) => (sort === "depth" ? depth(b) - depth(a) : sort === "new" ? a.ageDays - b.ageDays : b.holders - a.holders));
  return (
    <>
      <div className="meme-find">
        <label className="meme-search">
          <span className="sr-only">{w.searchTokens}</span>
          <input
            type="search"
            value={query}
            placeholder={w.searchPlaceholder}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <Chips
          label={w.show}
          options={[
            ["all", w.all],
            ["batch", w.filterLaunching],
            ["curve", w.filterCurve],
            ["grad", w.filterGraduated],
          ]}
          value={filter}
          onChange={setFilter}
        />
      </div>
      <div className="meme-sort" role="group" aria-label={w.sortBy}>
        <span className="muted">{w.sortBy}</span>
        {(
          [
            ["holders", w.sortHolders],
            ["depth", w.sortDepth],
            ["new", w.sortNew],
          ] as const
        ).map(([id, label]) => (
          <button key={id} type="button" className="meme-sort-btn" aria-pressed={sort === id} onClick={() => setSort(id)}>
            {label}
          </button>
        ))}
        <span className="muted meme-sort-why">{w.sortWhy}</span>
      </div>
      <div className="meme-list">
        {list.map((t) => (
          <button key={t.id} type="button" className="meme-row" onClick={() => onOpen(t.id)}>
            <Tile name={t.name} color={t.color} />
            <span className="meme-row-name">
              <span className="meme-name">
                {t.name} <span className="meme-tick">{t.ticker}</span>
              </span>
              <span className="meme-meta">
                {w.kinds[t.kind].label} · <span className="mono">{w.id(t.idShort)}</span> · {t.ageText}
              </span>
            </span>
            <span className="meme-row-stage">
              <StageTag stage={t.stage} />
              <span className="meme-meta">{w.holdersCount(t.holders, fmt(t.holders))}</span>
            </span>
            <span className="meme-row-prog">
              <span className="meme-meta">{progressLabel(t, data.graduateAtKstd)}</span>
              <Progress value={Math.min(1, t.raisedKstd / data.graduateAtKstd)} label={w.progressOf(t.name)} />
              <span className={t.lockMonths ? "meme-lock-ok" : "meme-lock-no"}>{lockShort(t, data.launchDate)}</span>
            </span>
          </button>
        ))}
        {list.length === 0 && <p className="soon-card muted">{w.noMatch}</p>}
      </div>
    </>
  );
}

/** A token's page: what it is, its fixed settings, the creator's lock, and
 * the buy/sell form (estimate only until the market opens). */
function Detail({ token: t, data, onBack }: { token: MemeToken; data: MemeMarketsData; onBack: () => void }) {
  const w = useMessages().soon.meme;
  const batch = t.stage === "batch";
  const grad = t.stage === "grad";
  const [side, setSide] = useState<"buy" | "sell">("buy");
  const [amount, setAmount] = useState("100");
  const [slip, setSlip] = useState<"2" | "5" | "10">("5");
  const held = data.held.find((h) => h.id === t.id)?.balance ?? 0;
  const sideNow = batch ? "buy" : side;
  const n = parseFloat(amount.replace(/,/g, "")) || 0;
  const fee = grad ? 0.004 : 0.01;
  const estPrice = batch ? (0.00003 * 1e9) / t.supply : t.priceKstd;
  const cap = t.supply * 0.01;
  const tokens = sideNow === "buy" && estPrice > 0 ? (n * (1 - fee)) / estPrice : 0;
  const kstdOut = sideNow === "sell" ? n * t.priceKstd * (1 - fee) : 0;
  const est = sideNow === "buy" ? `${fmt(batch ? Math.min(tokens, cap) : tokens)} ${t.ticker}` : `${fmt(kstdOut, 2)} KSTD`;
  const locked = t.lockMonths > 0 || t.vestMonths > 0;
  const kstdUsd = data.kstdUsd;

  const rows: [string, string, string?, boolean?][] = [
    [
      w.price,
      batch ? w.priceAtSettle : `${fmt(t.priceKstd, 6)} KSTD`,
      batch || kstdUsd === null ? undefined : w.aboutUsd((t.priceKstd * kstdUsd).toFixed(8)),
    ],
    [
      w.supply,
      t.treasuryPct ? w.supplyAtLaunch(fmt(t.supply)) : w.supplyFixed(fmt(t.supply)),
      t.treasuryPct ? w.supplyTreasuryNote : w.supplyNoMore,
    ],
    [w.smallestUnit, t.decimals === 0 ? w.wholeTokensOnly : w.decimalPlaces(t.decimals)],
    [
      w.holderRewards,
      t.rewardPct ? w.rewardsValue(t.rewardPct, years(t.rewardYears)) : w.none,
      t.rewardPct ? w.stakedNow(t.stakedPct ?? 0) : undefined,
    ],
    [w.burning, t.burnable ? w.burnOwn : w.notAllowed],
    [
      w.treasuryRelease,
      t.treasuryPct ? w.treasuryOver(t.treasuryPct, years(t.treasuryYears)) : w.none,
      t.treasuryPct ? w.maxSupplyMonthly(fmt(t.supply * (1 + t.treasuryPct / 100))) : undefined,
      !!t.treasuryPct,
    ],
    [w.keys, t.multisig ? w.twoOfThreeKeys : w.oneWallet, t.multisig ? w.twoSignatures : undefined],
    [w.holders, fmt(t.holders)],
    [w.top10, batch ? w.knownAtSettle : w.ofSupply(t.top10Pct), undefined, t.top10Pct >= 40],
    [w.uniqueTraders, fmt(t.traders24h)],
    [
      w.volume24h,
      `${fmt(t.volume24hKstd - t.selfTrades24hKstd)} KSTD`,
      t.selfTrades24hKstd
        ? w.selfTradesLeftOut(fmt(t.volume24hKstd), fmt(t.selfTrades24hKstd))
        : undefined,
    ],
    [w.sniperFee, batch ? w.sniperFeeBatch : w.sniperFeeNone, undefined, batch],
    [w.pool, grad ? w.poolLocked(fmt(t.poolKstd ?? 0)) : batch ? w.poolNotOpen : w.poolOnCurve],
  ];
  if (t.site) rows.push([w.link, t.site, w.linkUnchecked]);

  const lockBig = t.lockMonths
    ? t.vestMonths
      ? w.lockedUntilThenMonthly(after(data.launchDate, t.lockMonths), after(data.launchDate, t.lockMonths + t.vestMonths))
      : w.lockedUntil(after(data.launchDate, t.lockMonths))
    : t.vestMonths
      ? w.releasedMonthlyUntil(after(data.launchDate, t.vestMonths))
      : w.notLockedBig;

  return (
    <>
      <button type="button" className="link-button meme-back" onClick={onBack}>
        {w.allTokens}
      </button>
      <div className="meme-detail">
        <div className="meme-col">
          <div className="soon-card meme-about">
            <div className="meme-head">
              <Tile name={t.name} color={t.color} size="large" />
              <div>
                <h2 className="meme-big-name">
                  {t.name} <span className="meme-tick">{t.ticker}</span>
                </h2>
                <p className="meme-meta">
                  {w.kinds[t.kind].label} · <span className="mono">{w.id(t.idLong)}</span> · {t.ageText}
                </p>
              </div>
            </div>
            <p className="meme-desc untrusted">{t.description}</p>
            <p className="meme-stage-line">
              <StageTag stage={t.stage} />
              <span className="meme-meta">
                {batch
                  ? w.stageBatchNote(t.batchMinutes ?? 10)
                  : grad
                    ? w.stageGradNote(t.ticker)
                    : w.stageCurveNote(fmt(data.graduateAtKstd))}
              </span>
            </p>
            <div className="meme-prog-head">
              <span>{progressLabel(t, data.graduateAtKstd)}</span>
              <span>{Math.round(Math.min(1, t.raisedKstd / data.graduateAtKstd) * 100)}%</span>
            </div>
            <Progress value={Math.min(1, t.raisedKstd / data.graduateAtKstd)} label={w.progressToGrad} />
            <p className="soon-fine">{w.notReviewedCheckId}</p>
          </div>
          <dl className="soon-card meme-facts">
            {rows.map(([k, v, note, warn]) => (
              <div key={k}>
                <dt>{k}</dt>
                <dd>
                  <span className={warn ? "meme-warn-text" : undefined}>{v}</span>
                  {note && <span className="meme-note">{note}</span>}
                </dd>
              </div>
            ))}
          </dl>
        </div>
        <div className="meme-col">
          <div className={locked ? "soon-card meme-lock" : "soon-card meme-lock meme-lock-open"}>
            <p className="meme-meta">{w.creatorHoldsSupply(fmt(t.creatorPct, 1))}</p>
            <p className={locked ? "meme-lock-big meme-lock-ok" : "meme-lock-big meme-lock-no"}>{lockBig}</p>
            <p className="meme-meta">
              {locked ? w.lockEnforced : w.lockNothingStops}
            </p>
          </div>
          <form className="soon-card meme-trade" onSubmit={(e) => e.preventDefault()}>
            {batch ? (
              <Tabs label={w.order} options={[["buy", w.order]]} value="buy" onChange={() => undefined} />
            ) : (
              <Tabs
                label={w.buyOrSell}
                options={[
                  ["buy", w.buy],
                  ["sell", w.sell],
                ]}
                value={side}
                onChange={(next) => {
                  setSide(next);
                  setAmount(next === "buy" ? "100" : "");
                }}
              />
            )}
            <label className="field">
              <span className="field-label">
                {sideNow === "buy" ? w.spendKstd : w.sellHave(t.ticker, fmt(held))}
              </span>
              <input inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} />
            </label>
            <div className="meme-quick">
              {sideNow === "buy"
                ? [50, 100, 500, 1000].map((v) => (
                    <button key={v} type="button" className="small" onClick={() => setAmount(String(v))}>
                      {fmt(v)} KSTD
                    </button>
                  ))
                : (
                    [
                      ["25%", 0.25],
                      ["50%", 0.5],
                      [w.all, 1],
                    ] as const
                  ).map(([label, share]) => (
                    <button key={label} type="button" className="small" onClick={() => setAmount(String(Math.floor(held * share)))}>
                      {label}
                    </button>
                  ))}
            </div>
            <div className="meme-est">
              <Row label={batch ? w.youGetAboutBatch : w.youGetAbout}>
                <strong>{est}</strong>
              </Row>
              <Row label={w.fees}>
                <strong>
                  {grad ? w.feeSwap : batch ? w.feeCurveBatch : w.feeCurve}
                </strong>
              </Row>
              <div className="soon-row meme-slip">
                <span className="muted">{w.worstPrice}</span>
                <Chips
                  label={w.worstPrice}
                  size="small"
                  options={[
                    ["2", "2%"],
                    ["5", "5%"],
                    ["10", "10%"],
                  ]}
                  value={slip}
                  onChange={setSlip}
                />
              </div>
            </div>
            <p className="soon-fine">
              {batch
                ? w.batchOrderNote(fmt(cap), t.ticker)
                : w.sameBlockNote}
            </p>
            {sideNow === "sell" && n > held && (
              <p className="note note-error" role="alert">
                {w.onlyHave(fmt(held), t.ticker)}
              </p>
            )}
            <SoonButton primary wide why={w.why}>
              {batch ? w.reviewOrder : sideNow === "buy" ? w.reviewBuy : w.reviewSell}
            </SoonButton>
          </form>
        </div>
      </div>
    </>
  );
}

/** Ticks drawn as real checkboxes, styled like the prototype's. */
function Tick({ checked, onChange, children }: { checked: boolean; onChange: (on: boolean) => void; children: string }) {
  return (
    <label className="meme-tick-row">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span>{children}</span>
    </label>
  );
}

/** Create a token: three steps, each checked before the next, with a live
 * view of how buyers will see it. The last button can't be used yet. */
function Create({ data, advanced }: { data: MemeMarketsData; advanced: boolean }) {
  const m = useMessages();
  const w = m.soon.meme;
  const [f, setF] = useState<TokenDraft>(NEW_DRAFT);
  const [step, setStep] = useState<1 | 2 | 3>(1);
  const [agree, setAgree] = useState(false);
  const [error, setError] = useState("");
  const [kip, setKip] = useState(false);
  const upd = (o: Partial<TokenDraft>) => {
    setF({ ...f, ...o });
    setError("");
  };
  const kind = KINDS.find((k) => k.id === f.kind) ?? KINDS[0];
  const tk = f.ticker;
  const clash = data.tokens.find((t) => t.ticker === tk);
  const supChoice = SUPPLIES.find(([id]) => id === f.supply) ?? SUPPLIES[2];
  const supNum = f.supply === "custom" ? Math.floor(parseFloat(f.customSupply.replace(/,/g, "")) || 0) : supChoice[1];
  const supOk = supNum >= 1000 && supNum <= 1e12;
  const sup = supOk ? supNum : 1e9;
  // Advanced-only features count only in Advanced mode, so turning it off
  // never leaves a hidden setting switched on.
  const vest = advanced && f.vest;
  const multisig = advanced && f.multisig;
  const treasury = advanced && f.treasury;
  const lockMonths = (LOCKS.find(([id]) => id === f.lock) ?? LOCKS[0])[1];
  const rewardTok = f.rewards ? (sup * f.rewardPct) / 100 : 0;
  const trTok = treasury ? (sup * f.treasuryPct) / 100 : 0;
  const firstN = parseFloat(f.firstBuy.replace(/,/g, "")) || 0;
  const firstTok = Math.min(sup * 0.01, (firstN * 0.99) / ((0.00003 * 1e9) / sup));
  const firstPct = (firstTok / sup) * 100;
  const total = data.creationFeeKstd + firstN;
  const usd = (k: number) =>
    data.kstdUsd === null ? "" : ` · ${w.aboutUsd((k * data.kstdUsd).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 }))}`;
  const tkShow = tk || w.tokensWord;
  const launch = data.launchDate;

  function next() {
    if (step === 1) {
      if (f.name.trim().length < 2) return setError(w.errName);
      if (tk.length < 2) return setError(w.errTicker);
      if (f.description.trim().length < 10) return setError(w.errDescription);
      setError("");
      return setStep(2);
    }
    if (!supOk) return setError(w.errSupply);
    if (f.firstBuy.trim() && !(parseFloat(f.firstBuy.replace(/,/g, "")) >= 0)) {
      return setError(w.errFirstBuy);
    }
    setError("");
    setStep(3);
  }

  const lockPreview = lockMonths
    ? vest
      ? w.previewLockedThenMonthly(after(launch, lockMonths), after(launch, lockMonths + f.vestMonths))
      : w.previewLocked(after(launch, lockMonths))
    : vest
      ? w.previewMonthly(after(launch, f.vestMonths))
      : w.previewNoLock;

  const summary: [string, string, ("warn" | "neg")?][] = [
    [w.token, `${f.name || "—"} · ${tk || "—"}`],
    [w.kind, w.kinds[kind.id].label],
    [w.supply, treasury ? w.supplyAtMost(fmt(sup), fmt(sup + trTok)) : w.supplyFixedForever(fmt(sup))],
    [w.smallestUnit, f.decimals === 0 ? w.wholeTokensOnly : w.decimalPlaces(f.decimals)],
    [w.holderRewards, f.rewards ? w.rewardsValue(f.rewardPct, years(f.rewardYears)) : w.none],
    [w.burning, f.burnable ? w.burnOwn : w.notAllowed],
    [w.treasuryRelease, treasury ? w.treasuryMonthly(f.treasuryPct, fmt(trTok), years(f.treasuryYears)) : w.none, treasury ? "warn" : undefined],
    [w.keys, multisig ? w.keysMultisig : w.keysAlone],
    [w.yourFirstBuy, firstN > 0 ? w.firstBuyValue(fmt(firstN, 2), fmt(firstPct, 2)) : w.none],
    [
      w.yourLock,
      firstN > 0
        ? lockMonths
          ? vest
            ? w.untilThenMonthly(after(launch, lockMonths), after(launch, lockMonths + f.vestMonths))
            : w.until(after(launch, lockMonths))
          : vest
            ? w.monthlyUntil(after(launch, f.vestMonths))
            : w.noneShownRed
        : w.nothingToLock,
      firstN > 0 && !lockMonths ? "neg" : undefined,
    ],
    [w.creationFee, w.creationFeeValue(fmt(data.creationFeeKstd))],
    [w.totalNow, `${fmt(total, 2)} KSTD${usd(total)}`],
  ];

  return (
    <div className="meme-create">
      <form className="soon-card meme-form" onSubmit={(e) => { e.preventDefault(); if (step < 3) next(); }}>
        <ol className="meme-steps" aria-label={w.steps}>
          {[w.stepAbout, w.stepToken, w.stepReview].map((label, i) => (
            <li key={i} aria-current={step === i + 1 ? "step" : undefined}>
              {i + 1} · {label}
            </li>
          ))}
        </ol>

        {step === 1 && (
          <>
            <p className="meme-q">{w.whatFor}</p>
            <div className="meme-kinds" role="group" aria-label={w.whatFor}>
              {KINDS.map((k) => (
                <button key={k.id} type="button" className="meme-kind" aria-pressed={f.kind === k.id} onClick={() => upd({ kind: k.id })}>
                  <span className="meme-kind-label">{w.kinds[k.id].label}</span>
                  <span className="meme-kind-hint">{w.kinds[k.id].hint}</span>
                </button>
              ))}
            </div>
            <div className="meme-name-row">
              <label className="field">
                <span className="field-label">{w.name}</span>
                <input maxLength={32} value={f.name} placeholder={w.like(kind.name)} onChange={(e) => upd({ name: e.target.value })} />
              </label>
              <label className="field meme-ticker">
                <span className="field-label">{w.ticker}</span>
                <input
                  maxLength={8}
                  value={f.ticker}
                  placeholder={kind.ticker}
                  onChange={(e) => upd({ ticker: e.target.value.toUpperCase().replace(/[^A-Z0-9]/g, "") })}
                />
              </label>
            </div>
            {tk && (MAIN_TICKERS.includes(tk) || clash) && (
              <p className="note note-warn" role="status">
                {MAIN_TICKERS.includes(tk)
                  ? w.mainTicker(tk)
                  : w.tickerClash(`${clash?.ticker}`, `${clash?.name}`, `${clash?.idShort}`)}
              </p>
            )}
            <label className="field">
              <span className="field-label">{w.whatCanDo}</span>
              <input
                maxLength={280}
                value={f.description}
                placeholder={w.like(w.kinds[kind.id].description)}
                onChange={(e) => upd({ description: e.target.value })}
              />
              <span className="field-hint">{w.whatCanDoHint}</span>
            </label>
            <div>
              <p className="meme-q">{w.picture}</p>
              <div className="meme-colors" role="group" aria-label={w.pictureColour}>
                {PICTURE_COLORS.map(([id, hex], i) => (
                  <button
                    key={id}
                    type="button"
                    className="meme-color"
                    style={{ background: hex }}
                    aria-label={w.colors[id]}
                    aria-pressed={f.color === i}
                    onClick={() => upd({ color: i })}
                  />
                ))}
              </div>
              <p className="soon-fine">{w.orUpload}</p>
            </div>
            {advanced && (
              <>
                <label className="field">
                  <span className="field-label">{w.website}</span>
                  <input value={f.site} placeholder="https://" onChange={(e) => upd({ site: e.target.value })} />
                  <span className="field-hint">{w.websiteHint}</span>
                </label>
                <div className="meme-box">
                  <p className="meme-box-title">{w.kipTitle}</p>
                  <p>{w.kipText}</p>
                  <button type="button" className="small" aria-expanded={kip} onClick={() => setKip(!kip)}>
                    {kip ? w.kipHide : w.kipShow}
                  </button>
                  {kip && (
                    <ol className="meme-kip">
                      <li>{w.kipStep1}</li>
                      <li>{w.kipStep2}</li>
                      <li>{w.kipStep3}</li>
                      <li>{w.kipStep4}</li>
                    </ol>
                  )}
                </div>
              </>
            )}
          </>
        )}

        {step === 2 && (
          <>
            <h3 className="meme-h">{w.theToken}</h3>
            <div>
              <p className="meme-q">{w.totalSupply}</p>
              <Chips
                label={w.totalSupply}
                options={SUPPLIES.filter(([id]) => id !== "custom" || advanced).map(([id]) => [id, w.supplies[id]] as const)}
                value={f.supply}
                onChange={(supply) => upd({ supply })}
              />
            </div>
            {f.supply === "custom" && advanced && (
              <label className="field">
                <span className="field-label">{w.exactSupply}</span>
                <input inputMode="numeric" value={f.customSupply} placeholder="21000000" onChange={(e) => upd({ customSupply: e.target.value })} />
              </label>
            )}
            <p className="soon-fine">{supOk ? w.supplyNoteOk(fmt(sup), tkShow) : w.supplyNoteBad}</p>
            <div>
              <p className="meme-q">{w.smallestUnit}</p>
              <Chips
                label={w.smallestUnit}
                options={[
                  ["0", w.wholeTokens],
                  ["2", "0.01"],
                  ["8", "0.00000001"],
                ]}
                value={String(f.decimals) as "0" | "2" | "8"}
                onChange={(d) => upd({ decimals: Number(d) as 0 | 2 | 8 })}
              />
              <p className="soon-fine">
                {f.decimals === 0
                  ? w.decimals0
                  : f.decimals === 2
                    ? w.decimals2
                    : w.decimals8}
              </p>
            </div>
            <div className="meme-box">
              <Tick checked={f.rewards} onChange={(rewards) => upd({ rewards })}>
                {w.rewardsTick}
              </Tick>
              <p className="soon-fine">{w.rewardsText}</p>
              {f.rewards && (
                <>
                  <p className="meme-q">{w.setAside}</p>
                  <Chips
                    label={w.setAside}
                    options={(["5", "10", "20", "30"] as const).map((p) => [p, `${p}%`] as const)}
                    value={String(f.rewardPct) as "5" | "10" | "20" | "30"}
                    onChange={(p) => upd({ rewardPct: Number(p) as TokenDraft["rewardPct"] })}
                  />
                  <p className="meme-q">{w.paidOutOver}</p>
                  <Chips
                    label={w.paidOutOver}
                    options={(["1", "2", "4", "8"] as const).map((y) => [y, years(Number(y))] as const)}
                    value={String(f.rewardYears) as "1" | "2" | "4" | "8"}
                    onChange={(y) => upd({ rewardYears: Number(y) as TokenDraft["rewardYears"] })}
                  />
                  <p className="meme-small">{w.rewardsNote(fmt(rewardTok), tkShow, fmt(rewardTok / (f.rewardYears * 365)))}</p>
                  {advanced && (
                    <>
                      <p className="meme-q">{w.rewardSchedule}</p>
                      <Chips
                        label={w.rewardSchedule}
                        options={[
                          ["flat", w.scheduleFlat],
                          ["front", w.scheduleFront],
                        ]}
                        value={f.rewardCurve}
                        onChange={(rewardCurve) => upd({ rewardCurve })}
                      />
                      <p className="soon-fine">
                        {f.rewardCurve === "front"
                          ? w.scheduleFrontNote
                          : w.scheduleFlatNote}
                      </p>
                    </>
                  )}
                </>
              )}
            </div>
            <div>
              <Tick checked={f.burnable} onChange={(burnable) => upd({ burnable })}>
                {w.burnTick}
              </Tick>
              <p className="soon-fine">{w.burnText}</p>
            </div>
            <p className="meme-split">
              {f.rewards
                ? w.splitWithRewards(80 - f.rewardPct, f.rewardPct)
                : w.splitNoRewards(80)}
            </p>

            <h3 className="meme-h">{w.yourLaunch}</h3>
            <label className="field">
              <span className="field-label">{w.firstBuyLabel}</span>
              <input inputMode="decimal" value={f.firstBuy} placeholder="0" onChange={(e) => upd({ firstBuy: e.target.value })} />
              <span className="field-hint">{w.firstBuyHint}</span>
            </label>
            {firstN > 0 && (
              <p className="soon-fine">{w.firstBuyNote(fmt(firstTok), tkShow, fmt(firstPct, 2))}</p>
            )}
            <div>
              <p className="meme-q">{w.lockWhat}</p>
              <Chips label={w.lockWhat} options={LOCKS.map(([id]) => [id, w.locks[id]] as const)} value={f.lock} onChange={(lock) => upd({ lock })} />
            </div>
            <p className={lockMonths || vest ? "meme-lock-preview" : "meme-lock-preview meme-lock-preview-no"}>{lockPreview}</p>
            <p className="soon-fine">{w.lockNote}</p>
            {advanced && (
              <div className="meme-adv">
                <h3 className="meme-h">{w.advancedFeatures}</h3>
                <p className="soon-fine">{w.advancedText}</p>
                <Tick checked={f.vest} onChange={(on) => upd({ vest: on })}>
                  {w.vestTick}
                </Tick>
                {f.vest && (
                  <div className="meme-sub">
                    <Chips
                      label={w.releaseOver}
                      options={(["6", "12", "24"] as const).map((n) => [n, w.overMonths(Number(n))] as const)}
                      value={String(f.vestMonths) as "6" | "12" | "24"}
                      onChange={(m) => upd({ vestMonths: Number(m) as TokenDraft["vestMonths"] })}
                    />
                    <p className="soon-fine">
                      {lockMonths
                        ? w.vestAfterLock(after(launch, lockMonths), after(launch, lockMonths + f.vestMonths))
                        : w.vestFromLaunch(after(launch, f.vestMonths))}
                    </p>
                  </div>
                )}
                <Tick checked={f.multisig} onChange={(on) => upd({ multisig: on })}>
                  {w.multisigTick}
                </Tick>
                {f.multisig && (
                  <p className="soon-fine meme-sub">{w.multisigText}</p>
                )}
                <Tick checked={f.treasury} onChange={(on) => upd({ treasury: on })}>
                  {w.treasuryTick}
                </Tick>
                {f.treasury && (
                  <div className="meme-sub">
                    <p className="meme-q">{w.extraOnTop}</p>
                    <Chips
                      label={w.extraOnTop}
                      options={(["5", "10", "20"] as const).map((p) => [p, `+${p}%`] as const)}
                      value={String(f.treasuryPct) as "5" | "10" | "20"}
                      onChange={(p) => upd({ treasuryPct: Number(p) as TokenDraft["treasuryPct"] })}
                    />
                    <p className="meme-q">{w.releasedMonthlyOver}</p>
                    <Chips
                      label={w.releasedMonthlyOver}
                      options={(["1", "2", "4"] as const).map((y) => [y, years(Number(y))] as const)}
                      value={String(f.treasuryYears) as "1" | "2" | "4"}
                      onChange={(y) => upd({ treasuryYears: Number(y) as TokenDraft["treasuryYears"] })}
                    />
                    <p className="soon-fine">
                      {w.treasuryNote(fmt(sup + trTok), fmt(trTok / (f.treasuryYears * 12)), tkShow, years(f.treasuryYears))}
                    </p>
                  </div>
                )}
              </div>
            )}
            {advanced && (
              <p className="meme-split">{w.launchRules(fmt(data.graduateAtKstd))}</p>
            )}
          </>
        )}

        {step === 3 && (
          <>
            <p>{w.checkEverything}</p>
            <dl className="meme-summary">
              {summary.map(([k, v, tone]) => (
                <div key={k}>
                  <dt>{k}</dt>
                  <dd className={tone === "warn" ? "meme-warn-text" : tone === "neg" ? "meme-lock-no" : undefined}>{v}</dd>
                </div>
              ))}
            </dl>
            <Tick checked={agree} onChange={setAgree}>
              {w.agreeTick}
            </Tick>
          </>
        )}

        {error && (
          <p className="note note-error" role="alert">
            {error}
          </p>
        )}
        <div className="meme-nav">
          {step > 1 && (
            <button type="button" onClick={() => { setError(""); setStep((step - 1) as 1 | 2); }}>
              {m.common.back}
            </button>
          )}
          {step < 3 ? (
            <button type="submit" className="primary">
              {w.next}
            </button>
          ) : (
            <SoonButton primary why={w.why}>
              {w.createFor(tk || w.tokenWord, fmt(total, 2))}
            </SoonButton>
          )}
        </div>
      </form>

      <aside className="meme-aside" aria-label={w.howBuyersSee}>
        <p className="muted meme-aside-label">{w.howBuyersSee}</p>
        <div className="soon-card meme-preview">
          <div className="meme-head">
            <Tile name={f.name || kind.name} color={PICTURE_COLORS[f.color][1]} size="large" />
            <div>
              <p className="meme-big-name meme-preview-name">
                {f.name || kind.name} <span className="meme-tick">{tk || kind.ticker}</span>
              </p>
              <p className="meme-meta">{w.kindIdLater(w.kinds[kind.id].label)}</p>
            </div>
          </div>
          <p className="meme-small">{f.description || w.kinds[kind.id].description}</p>
          <p className="meme-small">
            {w.supplyOf(bigN(sup))}
            {f.rewards ? ` · ${w.previewRewards(f.rewardPct, years(f.rewardYears))}` : ""}
            {f.burnable ? ` · ${w.burnable}` : ""}
            {treasury ? ` · ${w.previewTreasury(f.treasuryPct, f.treasuryYears)}` : ""}
            {multisig ? ` · ${w.twoOfThreeShort}` : ""}
          </p>
          <p className={firstN > 0 && !lockMonths ? "meme-lock-no meme-strong" : "meme-lock-ok meme-strong"}>
            {firstN > 0
              ? lockMonths
                ? w.creatorAboutLocked(fmt(firstPct, 2), after(launch, lockMonths))
                : w.creatorAboutCanSell(fmt(firstPct, 2))
              : w.creatorNothing}
          </p>
          <p className="soon-fine">{w.notReviewed}</p>
        </div>
        <div className="soon-card meme-fair">
          <p className="meme-box-title">{w.fairTitle}</p>
          <ul className="plain">
            <li>{w.fair1}</li>
            <li>{w.fair2}</li>
            <li>{w.fair3}</li>
            <li>{w.fair4}</li>
            <li>{w.fair5}</li>
          </ul>
        </div>
      </aside>
    </div>
  );
}

/** My tokens: what this wallet holds and what it created. */
function Mine({ data, onOpen, onCreate }: { data: MemeMarketsData; onOpen: (id: string) => void; onCreate: () => void }) {
  const held = data.held
    .map((h) => ({ h, t: data.tokens.find((t) => t.id === h.id) }))
    .filter((x): x is { h: (typeof data.held)[number]; t: MemeToken } => !!x.t && x.h.balance > 0)
    // Sorted like the prototype: most recently active first.
    .sort((a, b) => a.t.ageDays - b.t.ageDays);
  const made = data.tokens.filter((t) => data.createdIds.includes(t.id));
  const w = useMessages().soon.meme;
  return (
    <div className="meme-mine">
      <h2 className="meme-section">{w.tokensYouHold}</h2>
      {held.map(({ h, t }) => (
        <button key={t.id} type="button" className="meme-row meme-held" onClick={() => onOpen(t.id)}>
          <Tile name={t.name} color={t.color} />
          <span className="meme-row-name">
            <span className="meme-name">
              {t.name} <span className="meme-tick">{t.ticker}</span>
            </span>
            <span className="meme-meta">
              {t.stage === "grad"
                ? w.heldGrad
                : t.stage === "batch"
                  ? w.heldBatch
                  : w.heldCurve}
            </span>
          </span>
          <span className="meme-held-bal">
            <span className="meme-name">
              {fmt(h.balance)} {t.ticker}
            </span>
            <span className="meme-meta">
              {t.stage === "batch"
                ? w.valueAtSettle
                : `${fmt(h.balance * t.priceKstd, 2)} KSTD${
                    data.kstdUsd === null
                      ? ""
                      : ` · $${(h.balance * t.priceKstd * data.kstdUsd).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`
                  }`}
            </span>
          </span>
        </button>
      ))}
      {held.length === 0 && <p className="soon-card muted">{w.noneHeld}</p>}
      <h2 className="meme-section">{w.tokensYouCreated}</h2>
      {made.map((t) => (
        <button key={t.id} type="button" className="meme-row meme-held" onClick={() => onOpen(t.id)}>
          <Tile name={t.name} color={t.color} />
          <span className="meme-row-name">
            <span className="meme-name">
              {t.name} <span className="meme-tick">{t.ticker}</span>
            </span>
            <span className="meme-meta">
              {w.stage[t.stage]} · {w.holdersCount(t.holders, fmt(t.holders))}
            </span>
          </span>
          <span className={t.lockMonths ? "meme-lock-ok" : "meme-lock-no"}>{lockShort(t, data.launchDate)}</span>
        </button>
      ))}
      {made.length === 0 && (
        <div className="soon-card meme-none">
          <span className="muted">{w.noneCreated}</span>
          <button type="button" className="primary" onClick={onCreate}>
            {w.createToken}
          </button>
        </div>
      )}
      <p className="soon-fine">{w.mineNote}</p>
    </div>
  );
}
