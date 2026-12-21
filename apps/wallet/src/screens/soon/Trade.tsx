// Trade (wallet-prototype.dc.html, Trade): the Keystead market's full view,
// the order book: every market, candles, live trades, waiting orders, an
// order panel and the user's orders and history. One view, in both of the
// app's modes. The quick swap box (Trade's old Simple view) is Swap's
// "Market swap" method (MarketSwap below, shown by Swap.tsx), so it lives in
// one place and no mode or view can hide it.
//
// Both are the custodial market (Open Decision #5, ADR 0010; fees ADR 0065),
// so both carry the Custodial badge, and both are "Coming soon" until the
// market opens (Status.market_open, ADR 0103). Picking coins and markets and
// typing an amount work on sample figures; nothing can be traded, placed or
// cancelled. On test networks (ADR 0123) the figures come from
// the test market in Rust instead (Trade.live.ts); its buttons stay disabled
// all the same.
//
// Every figure arrives as a decimal string and is only formatted here
// (WIRING.md, Trade); a missing one shows as "–".
import { useState } from "react";
import { fill, useMessages } from "../../i18n";
import { Chips, CustodyBadge, LineChart, PreviewNote, Row, SoonButton, SoonTitle, Tabs } from "./common";
import {
  DASH,
  SAMPLE_TRADE,
  TIMEFRAMES,
  amountText,
  compareDec,
  fmtPrice,
  fractionText,
  impactText,
  money,
  moneyText,
  pctText,
  percentText,
  plainText,
  priceText,
  signOf,
  usdText,
  type Candle,
  type Coin,
  type Market,
  type SwapQuote,
  type Timeframe,
  type TradeData,
} from "./Trade.data";
import { useSwapQuote, useTestMarket } from "./Trade.live";
import "./trade.css";

/** Coins received from someone else wait this deep before they can be spent,
 * a trade included (keystead_btc::confirmations_needed). The words are in
 * the catalog (soon.trade.waitToTrade), per coin. */
function waitToTrade(words: Partial<Record<Coin, string>>, coin: Coin): string | undefined {
  return words[coin];
}

/** What a first swap starts at, per coin (the prototype's defaults). */
const START_AMOUNT: Record<Coin, string> = { KSTD: "1000", BTC: "0.01", ETH: "0.1", XMR: "1", LTC: "1", DOGE: "1000", USDC: "100" };


const key = (m: Market) => `${m.base}/${m.quote}`;
const label = (m: Market) => `${m.base} / ${m.quote}`;

/** A market with no figures, until (or unless) the list arrives. */
const blank = (base: Coin, quote: Coin): Market => ({
  base,
  quote,
  price: null,
  change24h: null,
  volume24hUsd: null,
  depthUsd: null,
  favorite: false,
  driftVsExchanges: null,
  impact1kPct: null,
  impact10kPct: null,
});

/** The amount a first swap starts at. On a test network, no more than the
 * test balance (rounded down), so the first quote can be had. */
function startAmount(data: TradeData, testMarket: boolean, from: Coin): string {
  const have = data.coins.find((c) => c.coin === from)?.balance ?? null;
  if (testMarket && have !== null && compareDec(have, START_AMOUNT[from]) < 0) return amountText(have, true);
  return amountText(START_AMOUNT[from]);
}

/** The fee: in dollars, or else each hop's fee in the coin paid in. */
function feeText(q: SwapQuote): string {
  if (q.feeUsd !== null) return usdText(q.feeUsd);
  if (q.fees && q.fees.length > 0) return q.fees.map((f) => `${amountText(f.amount)} ${f.coin}`).join(" + ");
  return DASH;
}

/** Dollars with their sign: +$184.20, −$3.10. */
function signedUsd(text: string | null): string {
  if (text === null) return DASH;
  return signOf(text) < 0 ? usdText(text) : `+${usdText(text)}`;
}

/** Deepest first; a pool whose depth isn't known goes last. */
function byDepth(a: Market, b: Market): number {
  if (a.depthUsd === null || b.depthUsd === null) return (a.depthUsd === null ? 1 : 0) - (b.depthUsd === null ? 1 : 0);
  return compareDec(b.depthUsd, a.depthUsd);
}

/** One market's figures: price, 24-hour change and volume, pool depth. */
function MarketBox({ market }: { market: Market }) {
  const tx = useMessages().soon.trade;
  const change = market.change24h;
  return (
    <dl className="market-box" aria-label={tx.market}>
      <div>
        <dt>{label(market)}</dt>
        <dd className="market-price">
          {priceText(market.price)} {market.quote}
        </dd>
      </div>
      <div>
        <dt>{tx.change24h}</dt>
        <dd className={change === null ? undefined : signOf(change) >= 0 ? "stat-pos" : "stat-neg"}>{pctText(change)}</dd>
      </div>
      <div>
        <dt>{tx.volume24h}</dt>
        <dd>{moneyText(market.volume24hUsd)}</dd>
      </div>
      <div>
        <dt>{tx.poolDepth}</dt>
        <dd>{moneyText(market.depthUsd)}</dd>
      </div>
    </dl>
  );
}

/** What the figures are, while the market isn't open: the test market's, or
 * samples. Nothing once it opens. */
function MarketNote({ open, testMarket }: { open: boolean; testMarket: boolean }) {
  const tx = useMessages().soon.trade;
  if (open) return null;
  return <PreviewNote>{testMarket ? tx.previewTest : tx.previewSample}</PreviewNote>;
}

export function Trade({ data: sample = SAMPLE_TRADE, testMarket = false, open = false }: {
  data?: TradeData;
  /** Test networks (ADR 0123): the figures come from the test market's
   * made-up pools and test coins, so the screen says so. */
  testMarket?: boolean;
  /** The custodial market is open (Status.market_open, ADR 0103). */
  open?: boolean;
}) {
  const tx = useMessages().soon.trade;
  const [marketKey, setMarketKey] = useState("KSTD/BTC");
  const [tf, setTf] = useState<Timeframe>("1D");
  // Test networks: the test market's figures, with the chosen market's book.
  const live = useTestMarket(testMarket, marketKey);
  const data = live ?? sample;
  const market = data.markets.find((m) => key(m) === marketKey) ?? data.markets[0] ?? blank("KSTD", "BTC");

  return (
    <section className="soon-page trade-page" aria-label={tx.title}>
      <SoonTitle
        title={tx.title}
        soon={!open}
        tag={testMarket ? tx.testMarket : undefined}
        sub={tx.sub(data.markets.length, fractionText(data.feeRate))}
      >
        <MarketBox market={market} />
      </SoonTitle>
      <CustodyBadge kind="custodial" explain={tx.custodyExplain} />
      <MarketNote open={open} testMarket={testMarket} />
      <AdvancedTrade data={data} testMarket={testMarket} market={market} price={market.price} tf={tf} onTf={setTf} onMarket={setMarketKey} />
    </section>
  );
}

/** Swap's "Market swap" method (Swap.tsx): one coin for another against the
 * Keystead market's pools, beside the price and the deepest pools. */
export function MarketSwap({ go, data: sample = SAMPLE_TRADE, testMarket = false, open = false }: {
  go: (to: string) => void;
  data?: TradeData;
  /** Test networks (ADR 0123): the test market's figures. */
  testMarket?: boolean;
  /** The custodial market is open (Status.market_open, ADR 0103). */
  open?: boolean;
}) {
  const tx = useMessages().soon.trade;
  const [from, setFrom] = useState<Coin>("BTC");
  const [to, setTo] = useState<Coin>("KSTD");
  const [tf, setTf] = useState<Timeframe>("1D");
  // No order book here: only the markets and quotes.
  const live = useTestMarket(testMarket, null);
  const data = live ?? sample;
  const market =
    data.markets.find((m) => (m.base === from && m.quote === to) || (m.base === to && m.quote === from)) ??
    data.markets[0] ??
    blank(to, from);

  return (
    <>
      <div className="market-swap-head">
        <p className="soon-sub">{tx.sub(data.markets.length, fractionText(data.feeRate))}</p>
        <MarketBox market={market} />
      </div>
      <MarketNote open={open} testMarket={testMarket} />
      <div className="trade-simple">
        <SimpleSwap
          testMarket={testMarket}
          data={data}
          market={market}
          from={from}
          to={to}
          onFrom={(c) => {
            if (c === to) setTo(from);
            setFrom(c);
          }}
          onTo={(c) => {
            if (c === from) setFrom(to);
            setTo(c);
          }}
          onFlip={() => {
            setFrom(to);
            setTo(from);
          }}
        />
        <div className="trade-side">
          <PriceCard data={data} market={market} price={market.price} tf={tf} onTf={setTf} />
          <div className="soon-card">
            <div className="trade-card-head">
              <h2>{tx.earnHeading}</h2>
              <button type="button" className="small" onClick={() => go("pools")}>
                {tx.openPools}
              </button>
            </div>
            <ul className="plain top-pools">
              {[...data.markets]
                .sort(byDepth)
                .slice(0, 5)
                .map((m) => (
                  <li key={key(m)}>
                    <span>{label(m)}</span>
                    <span>{tx.deep(moneyText(m.depthUsd))}</span>
                  </li>
                ))}
            </ul>
            <p className="trade-warn">{tx.ilWarning}</p>
          </div>
        </div>
      </div>
    </>
  );
}

function SimpleSwap({ data, market, from, to, onFrom, onTo, onFlip, testMarket = false }: {
  testMarket?: boolean;
  data: TradeData;
  market: Market;
  from: Coin;
  to: Coin;
  onFrom: (c: Coin) => void;
  onTo: (c: Coin) => void;
  onFlip: () => void;
}) {
  const tx = useMessages().soon.trade;
  const [amounts, setAmounts] = useState<Partial<Record<Coin, string>>>({});
  const text = amounts[from] ?? startAmount(data, testMarket, from);
  // 1% slippage limit (100 bps).
  const q = useSwapQuote(data, testMarket, market, from, to, plainText(text), 100);
  const have = data.coins.find((c) => c.coin === from)?.balance ?? null;
  const coins = data.coins.map((c) => c.coin);
  return (
    <div className="soon-card swap">
      <p className="swap-label" id="swap-from">
        {tx.from}
      </p>
      <div className="trade-coins">
        <Chips label={tx.payWith} options={coins} value={from} onChange={onFrom} />
      </div>
      <label className="swap-box">
        <span className="swap-box-label">{tx.youPay}</span>
        <span className="swap-box-row">
          <input
            className="swap-input"
            inputMode="decimal"
            value={text}
            onChange={(e) => setAmounts({ ...amounts, [from]: e.target.value })}
          />
          <span className="swap-coin">{from}</span>
        </span>
        <span className="swap-box-hint">
          {testMarket
            ? tx.payHintTest(usdText(q.payUsd), amountText(have, testMarket), from)
            : tx.payHintHave(usdText(q.payUsd), amountText(have, testMarket), from)}
        </span>
      </label>
      <div className="swap-flip">
        <button type="button" className="flip-button" aria-label={tx.swapDirection} onClick={onFlip}>
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M7 4v16M3 8l4-4 4 4M17 20V4M13 16l4 4 4-4" />
          </svg>
        </button>
      </div>
      <p className="swap-label">{tx.to}</p>
      <div className="trade-coins">
        <Chips label={tx.get} options={coins} value={to} onChange={onTo} />
      </div>
      <div className="swap-box">
        <span className="swap-box-label">{tx.youGetAbout}</span>
        <span className="swap-box-row">
          <span className="swap-out" aria-label={tx.youGetAboutAria(amountText(q.get), to)}>
            {amountText(q.get)}
          </span>
          <span className="swap-coin">{to}</span>
        </span>
      </div>
      <div className="swap-rows">
        <Row label={tx.rate}>{tx.rateValue(from, priceText(q.rate), to)}</Row>
        <Row label={tx.fee}>
          {fractionText(data.feeRate)} ({feeText(q)})
        </Row>
        <Row label={tx.priceImpact} tone={q.impactWarning ? "neg" : undefined}>
          {percentText(q.impactPct)}
        </Row>
        <Row label={tx.atLeast}>
          {amountText(q.min, testMarket)} {to}
        </Row>
      </div>
      <SoonButton primary wide why={tx.why}>
        {tx.reviewTrade}
      </SoonButton>
      {waitToTrade(tx.waitToTrade, from) && <p className="soon-fine">{waitToTrade(tx.waitToTrade, from)}</p>}
      <p className="soon-fine">{tx.custodyNote}</p>
    </div>
  );
}

function PriceCard({ data, market, price, tf, onTf }: {
  data: TradeData;
  market: Market;
  price: string | null;
  tf: Timeframe;
  onTf: (tf: Timeframe) => void;
}) {
  const tx = useMessages().soon.trade;
  const candles = data.history(key(market), tf);
  const closes = candles.map((c) => c.close);
  return (
    <div className="soon-card">
      <div className="trade-card-head">
        <h2>{tx.priceTitle(label(market))}</h2>
        <Chips label={tx.timeRange} options={TIMEFRAMES} value={tf} onChange={onTf} size="small" />
      </div>
      <LineChart points={closes} label={tx.priceOver(label(market), tx.tfSpan[tf])} />
      <ChartFoot candles={candles} tf={tf} price={price} />
    </div>
  );
}

function ChartFoot({ candles, tf }: { candles: Candle[]; tf: Timeframe; price: string | null }) {
  const tx = useMessages().soon.trade;
  // No history (the test market keeps none): no low or high to give.
  const lo = candles.length === 0 ? DASH : fmtPrice(Math.min(...candles.map((c) => c.low)));
  const hi = candles.length === 0 ? DASH : fmtPrice(Math.max(...candles.map((c) => c.high)));
  return (
    <div className="chart-foot">
      <span>{tx.tfStart[tf]}</span>
      <span>{tx.lowHigh(lo, hi)}</span>
      <span>{tx.now}</span>
    </div>
  );
}

function Candles({ candles, label: name }: { candles: Candle[]; label: string }) {
  const lo = Math.min(...candles.map((c) => c.low));
  const hi = Math.max(...candles.map((c) => c.high));
  const y = (p: number) => 10 + ((hi - p) / (hi - lo || 1)) * 150;
  const w = 600 / candles.length;
  return (
    <svg className="candles" viewBox="0 0 600 220" preserveAspectRatio="none" role="img" aria-label={name}>
      {[47, 85, 122, 165].map((g) => (
        <line key={g} x1="0" y1={g} x2="600" y2={g} className="soon-grid" vectorEffect="non-scaling-stroke" />
      ))}
      {candles.map((c, i) => {
        const cx = i * w + w / 2;
        const up = c.close >= c.open;
        const top = y(Math.max(c.open, c.close));
        const h = Math.max(1.5, y(Math.min(c.open, c.close)) - top);
        const vh = c.volume * 46;
        return (
          <g key={i} className={up ? "candle-up" : "candle-down"}>
            <line x1={cx} y1={y(c.high)} x2={cx} y2={y(c.low)} className="wick" vectorEffect="non-scaling-stroke" />
            <rect x={cx - 5} y={top} width="10" height={h} />
            <rect x={cx - 5} y={218 - vh} width="10" height={vh} className="vol" />
          </g>
        );
      })}
    </svg>
  );
}

const FILTERS = ["all", "KSTD", "BTC", "ETH", "XMR", "LTC", "DOGE", "USDC", "fav"] as const;
type Filter = (typeof FILTERS)[number];

function AdvancedTrade({ data, testMarket, market, price, tf, onTf, onMarket }: {
  data: TradeData;
  testMarket: boolean;
  market: Market;
  price: string | null;
  tf: Timeframe;
  onTf: (tf: Timeframe) => void;
  onMarket: (key: string) => void;
}) {
  const tx = useMessages().soon.trade;
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [chart, setChart] = useState<"candles" | "line">("candles");
  const [paused, setPaused] = useState(false);
  const rows = data.markets.filter((m) => {
    if (filter === "fav" && !m.favorite) return false;
    if (filter !== "all" && filter !== "fav" && m.base !== filter && m.quote !== filter) return false;
    const s = search.trim().toUpperCase();
    return s === "" || key(m).includes(s);
  });
  const candles = data.history(key(market), tf);
  const live = data.liveTrades(key(market));
  // The buyers' share and the bars below are drawing proportions only, so
  // reading the strings as numbers here moves no money.
  const buyUsd = live.filter((t) => t.side === "buy").reduce((a, t) => a + Number(t.usd), 0);
  const allUsd = live.reduce((a, t) => a + Number(t.usd), 0) || 1;
  const buyPct = live.length === 0 ? null : Math.round((buyUsd / allUsd) * 100);
  const book = data.book(key(market));
  const maxLv = Math.max(...book.asks.concat(book.bids).map((l) => Number(l.total))) || 1;
  const bar = (total: string) => `${Math.round((Number(total) / maxLv) * 100)}%`;

  return (
    <div className="trade-adv">
      <div className="soon-card market-list">
        <label className="sr-label">
          <span className="sr-only">{tx.searchMarkets}</span>
          <input type="search" placeholder={tx.searchMarkets} value={search} onChange={(e) => setSearch(e.target.value)} />
        </label>
        <Chips
          label={tx.showMarketsWith}
          options={FILTERS.map((f) => [f, f === "all" ? tx.filterAll : f === "fav" ? tx.filterFavorites : f] as const)}
          value={filter}
          onChange={setFilter}
          size="small"
        />
        <div className="market-rows" role="group" aria-label={tx.markets}>
          <div className="market-row market-row-head" aria-hidden="true">
            <span>{tx.market}</span>
            <span>{tx.price}</span>
            <span>{tx.h24}</span>
          </div>
          {rows.map((m) => {
            const c = signOf(m.change24h);
            return (
              <button
                key={key(m)}
                type="button"
                className="market-row"
                aria-pressed={key(m) === key(market)}
                onClick={() => onMarket(key(m))}
              >
                <span>
                  <span aria-label={m.favorite ? tx.favorite : undefined}>{m.favorite ? "★" : "☆"}</span> {key(m)}
                </span>
                <span className="mono">{priceText(m.price)}</span>
                <span className={c > 0 ? "stat-pos" : c < 0 ? "stat-neg" : "muted"}>{pctText(m.change24h)}</span>
              </button>
            );
          })}
          {rows.length === 0 && <p className="soon-fine">{tx.noMatch}</p>}
        </div>
      </div>

      <div className="soon-card trade-chart">
          <div className="trade-card-head">
            <Chips label={tx.chart} options={[["candles", tx.candles], ["line", tx.line]] as const} value={chart} onChange={setChart} size="small" />
            <Chips label={tx.timeRange} options={TIMEFRAMES} value={tf} onChange={onTf} size="small" />
          </div>
          {chart === "candles" ? (
            <Candles candles={candles} label={tx.candlesLabel(label(market))} />
          ) : (
            <LineChart points={candles.map((c) => c.close)} label={tx.lineLabel(label(market))} />
          )}
          <ChartFoot candles={candles} tf={tf} price={price} />

          <div className="market-depth">
            <div className="live">
              <div className="trade-card-head">
                <h3>
                  <span className={paused ? "live-dot live-dot-off" : "live-dot"} aria-hidden="true" />
                  {tx.liveTrades}
                </h3>
                <button type="button" className="small" onClick={() => setPaused(!paused)}>
                  {paused ? tx.resume : tx.pause}
                </button>
              </div>
              <div className="buy-sell-bar" aria-hidden="true">
                <span style={{ width: `${buyPct ?? 0}%` }} />
              </div>
              <div className="buy-sell-legend">
                <span>{tx.buyers(buyPct === null ? DASH : `${buyPct}%`)}</span>
                <span>{tx.lastTrades(live.length)}</span>
                <span>{tx.sellers(buyPct === null ? DASH : `${100 - buyPct}%`)}</span>
              </div>
              <div className="soon-table live-table">
                <div className="soon-table-head">
                  <span>{tx.side}</span>
                  <span>{tx.amount}</span>
                  <span>{tx.priceIn(market.quote)}</span>
                  <span>{tx.value}</span>
                  <span>{tx.time}</span>
                </div>
                {live.map((t, i) => (
                  <div key={i} className={`live-row${i === 0 && !paused ? " live-new" : Number(t.usd) >= 2000 ? " live-big" : ""}`}>
                    <span className={t.side === "buy" ? "stat-pos" : "stat-neg"}>{t.side === "buy" ? tx.buy : tx.sell}</span>
                    <span>{amountText(t.amount)}</span>
                    <span>{priceText(t.price)}</span>
                    <span>{usdText(t.usd)}</span>
                    <span className="muted">{t.ago}</span>
                  </div>
                ))}
              </div>
              <p className="soon-fine">{tx.liveNote}</p>
            </div>
            <div className="book">
              <h3>{tx.waitingOrders}</h3>
              <div className="book-row book-head">
                <span>{tx.priceIn(market.quote)}</span>
                <span>{tx.totalIn(market.base)}</span>
              </div>
              {[...book.asks].reverse().map((l, i) => (
                <div key={`a${i}`} className="book-row book-ask">
                  <span className="book-bar" style={{ width: bar(l.total) }} aria-hidden="true" />
                  <span>{priceText(l.price)}</span>
                  <span>{amountText(l.total)}</span>
                </div>
              ))}
              <div className="book-now">
                <span className="mono">{priceText(price)}</span>
                <span className="muted">{tx.poolPriceNow}</span>
              </div>
              {book.bids.map((l, i) => (
                <div key={`b${i}`} className="book-row book-bid">
                  <span className="book-bar" style={{ width: bar(l.total) }} aria-hidden="true" />
                  <span>{priceText(l.price)}</span>
                  <span>{amountText(l.total)}</span>
                </div>
              ))}
              <p className="soon-fine">{tx.bookNote}</p>
              <p className="book-depth">
                {tx.depthLine(money(1000), impactText(market.impact1kPct), money(10000), impactText(market.impact10kPct))}
              </p>
            </div>
          </div>
      </div>

      <OrderPanel data={data} testMarket={testMarket} market={market} />
      <TradeTabs data={data} market={market} />
    </div>
  );
}

function OrderPanel({ data, testMarket, market }: { data: TradeData; testMarket: boolean; market: Market }) {
  const tx = useMessages().soon.trade;
  const [side, setSide] = useState<"buy" | "sell">("buy");
  const [kind, setKind] = useState<"market" | "limit" | "stop">("market");
  const [slip, setSlip] = useState<"0.5" | "1" | "2">("1");
  const [payText, setPayText] = useState<string | null>(null);
  const from = side === "buy" ? market.quote : market.base;
  const to = side === "buy" ? market.base : market.quote;
  const text = payText ?? startAmount(data, testMarket, from);
  // "0.5" / "1" / "2" percent as basis points.
  const q = useSwapQuote(data, testMarket, market, from, to, plainText(text), { "0.5": 50, "1": 100, "2": 200 }[slip]);
  const trigger = priceText(data.orderPrice(market, kind === "stop" ? "stop" : "limit", side));
  const action = kind === "limit" ? tx.placeLimit : kind === "stop" ? tx.placeStop : side === "buy" ? tx.buyCoin(market.base) : tx.sellCoin(market.base);
  const note =
    kind === "limit"
      ? tx.noteLimit
      : kind === "stop"
        ? tx.noteStop
        : tx.noteMarket;
  return (
    <div className="soon-card order-panel">
      <div className="order-sides" role="group" aria-label={tx.buyOrSell}>
        {(["buy", "sell"] as const).map((s) => (
          <button
            key={s}
            type="button"
            className={`order-side order-${s}`}
            aria-pressed={side === s}
            onClick={() => {
              setSide(s);
              setPayText(null);
            }}
          >
            {s === "buy" ? tx.buyCoin(market.base) : tx.sellCoin(market.base)}
          </button>
        ))}
      </div>
      <div className="order-kinds" role="tablist" aria-label={tx.orderType}>
        {(
          [
            ["market", tx.market],
            ["limit", tx.limit],
            ["stop", tx.stopLoss],
          ] as const
        ).map(([id, text]) => (
          <button key={id} type="button" role="tab" aria-selected={kind === id} onClick={() => setKind(id)}>
            {text}
          </button>
        ))}
      </div>
      {kind !== "market" && (
        <label className="field">
          <span className="field-label">
            {kind === "stop" ? tx.stopPrice(market.quote) : tx.limitPrice(market.quote)}
          </span>
          <input className="mono" defaultValue={trigger} key={`${kind}-${side}-${key(market)}`} />
        </label>
      )}
      <label className="field">
        <span className="field-label">{tx.youPayIn(from)}</span>
        <input className="mono" inputMode="decimal" value={text} onChange={(e) => setPayText(e.target.value)} />
      </label>
      <label className="field">
        <span className="field-label">{tx.youGetIn(to)}</span>
        <input className="mono" value={amountText(q.get)} readOnly />
      </label>
      {kind === "market" ? (
        <div>
          <p className="order-sub">{tx.maxSlippage}</p>
          <Chips
            label={tx.maxSlippage}
            options={[["0.5", "0.5%"], ["1", "1%"], ["2", "2%"]] as const}
            value={slip}
            onChange={setSlip}
            size="small"
          />
        </div>
      ) : (
        <label className="field">
          <span className="field-label">{tx.expires}</span>
          <select defaultValue={tx.days(7)}>
            <option>{tx.days(7)}</option>
            <option>{tx.days(1)}</option>
            <option>{tx.days(30)}</option>
            <option>{tx.days(90)}</option>
          </select>
        </label>
      )}
      <dl className="order-summary">
        <div>
          <dt>{tx.route}</dt>
          <dd>{q.route && q.route.length > 2 ? q.route.join(" → ") : tx.routeDirect(from, to)}</dd>
        </div>
        <div>
          <dt>{tx.fee}</dt>
          <dd>
            {fractionText(data.feeRate)} · {feeText(q)}
            <br />
            <span className="muted">{tx.feeSplit(fractionText(data.poolFeeRate), fractionText(data.protocolFeeRate))}</span>
          </dd>
        </div>
        <div>
          <dt>{tx.priceImpact}</dt>
          <dd className={q.impactWarning ? "stat-neg" : undefined}>{percentText(q.impactPct)}</dd>
        </div>
        <div>
          <dt>{tx.minimumOut}</dt>
          <dd>
            {amountText(q.min, testMarket)} {to}
          </dd>
        </div>
        <div>
          <dt>{tx.vsExchanges}</dt>
          <dd>{market.driftVsExchanges ?? DASH}</dd>
        </div>
      </dl>
      <SoonButton primary wide why={tx.why}>
        {action}
      </SoonButton>
      <p className="soon-fine">{note}</p>
    </div>
  );
}

function TradeTabs({ data, market }: { data: TradeData; market: Market }) {
  const tx = useMessages().soon.trade;
  const [tab, setTab] = useState<"trades" | "orders" | "history" | "pools">("trades");
  const recent = data.recentTrades(key(market));
  return (
    <div className="soon-card trade-tabs">
      <div className="underline-tabs">
        <Tabs
          label={tx.yourTrading}
          options={
            [
              ["trades", tx.recentTrades],
              ["orders", tx.openOrdersCount(data.openOrders.length)],
              ["history", tx.yourHistory],
              ["pools", tx.yourPools],
            ] as const
          }
          value={tab}
          onChange={setTab}
        />
      </div>
      {tab === "trades" && (
        <div className="soon-table cols-4" role="table" aria-label={tx.recentTrades}>
          <div className="soon-table-head" role="row">
            <span role="columnheader">{tx.side}</span>
            <span role="columnheader">{tx.amount}</span>
            <span role="columnheader">{tx.priceIn(market.quote)}</span>
            <span role="columnheader">{tx.time}</span>
          </div>
          {recent.map((t, i) => (
            <div key={i} className="soon-table-row mono" role="row">
              <span role="cell" className={t.side === "buy" ? "stat-pos" : "stat-neg"}>
                {t.side === "buy" ? tx.buy : tx.sell}
              </span>
              <span role="cell">
                {amountText(t.amount)} {market.base}
              </span>
              <span role="cell">{priceText(t.price)}</span>
              <span role="cell" className="muted">
                {t.ago}
              </span>
            </div>
          ))}
        </div>
      )}
      {tab === "orders" && (
        <div className="soon-table cols-orders" role="table" aria-label={tx.openOrders}>
          <div className="soon-table-head" role="row">
            <span role="columnheader">{tx.type}</span>
            <span role="columnheader">{tx.market}</span>
            <span role="columnheader">{tx.amount}</span>
            <span role="columnheader">{tx.triggerPrice}</span>
            <span role="columnheader">{tx.expires}</span>
            <span role="columnheader">
              <span className="sr-only">{tx.cancel}</span>
            </span>
          </div>
          {data.openOrders.map((o) => (
            <div key={o.id} className="soon-table-row" role="row">
              <span role="cell" className={o.kind === "stop-loss" ? "stat-neg" : "stat-pos"}>
                {o.kind === "limit-buy" ? tx.limitBuy : o.kind === "limit-sell" ? tx.limitSell : tx.stopLoss}
              </span>
              <span role="cell">{o.market}</span>
              <span role="cell" className="mono">
                {o.amount}
              </span>
              <span role="cell" className="mono">
                {o.triggerPrice}
              </span>
              <span role="cell">{o.expires}</span>
              <span role="cell">
                <SoonButton why={tx.why}>{tx.cancel}</SoonButton>
              </span>
            </div>
          ))}
        </div>
      )}
      {tab === "history" && (
        <>
          <div className="soon-table cols-5" role="table" aria-label={tx.yourHistory}>
            <div className="soon-table-head" role="row">
              <span role="columnheader">{tx.date}</span>
              <span role="columnheader">{tx.trade}</span>
              <span role="columnheader">{tx.paid}</span>
              <span role="columnheader">{tx.received}</span>
              <span role="columnheader">{tx.fee}</span>
            </div>
            {data.pastTrades.map((h, i) => (
              <div key={i} className="soon-table-row" role="row">
                <span role="cell" className="muted">
                  {h.date}
                </span>
                <span role="cell">{h.trade}</span>
                <span role="cell" className="mono">
                  {h.paid}
                </span>
                <span role="cell" className="mono">
                  {h.received}
                </span>
                <span role="cell" className="mono">
                  {h.feeUsd}
                </span>
              </div>
            ))}
          </div>
          <div className="trade-card-head history-foot">
            <p>
              {fill(tx.realizedProfit, {
                amount: <strong className="stat-pos">{signedUsd(data.realizedProfitUsd)}</strong>,
              })}
            </p>
            <SoonButton why={tx.why}>{tx.exportTaxes}</SoonButton>
          </div>
        </>
      )}
      {tab === "pools" && (
        <>
          <div className="soon-table cols-pools" role="table" aria-label={tx.yourPools}>
            <div className="soon-table-head" role="row">
              <span role="columnheader">{tx.pool}</span>
              <span role="columnheader">{tx.valueNow}</span>
              <span role="columnheader">{tx.ifHeld}</span>
              <span role="columnheader">{tx.feesEarned}</span>
              <span role="columnheader">{tx.commitment}</span>
              <span role="columnheader">
                <span className="sr-only">{tx.withdraw}</span>
              </span>
            </div>
            {data.myPools.map((p) => (
              <div key={p.pool} className="soon-table-row" role="row">
                <span role="cell">
                  <strong>{p.pool}</strong>
                </span>
                <span role="cell">{usdText(p.valueUsd)}</span>
                <span role="cell">{usdText(p.heldUsd)}</span>
                <span role="cell" className="stat-pos">
                  +{usdText(p.feesUsd)}
                </span>
                <span role="cell">{p.commitment}</span>
                <span role="cell">
                  <SoonButton why={tx.why}>{tx.withdraw}</SoonButton>
                </span>
              </div>
            ))}
          </div>
          <p className="soon-fine">{tx.poolsNet(signedUsd(data.myPoolsNetUsd))}</p>
        </>
      )}
    </div>
  );
}
