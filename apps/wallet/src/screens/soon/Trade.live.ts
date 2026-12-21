// Trade on test networks (ADR 0123): the figures come from the
// test market in Rust (app-core trade.rs: crates/market in process, made-up
// pools and test balances). Read-only: quotes, balances, markets, the book,
// waiting orders and the opening window. Nothing here confirms, places or
// cancels anything; those buttons stay disabled on the screen.
//
// Whatever the test market doesn't have (candles, trades, history, pool
// positions, dollar values of a trade) is null or empty and shows as "–",
// never the sample.
import { useEffect, useMemo, useState } from "react";
import {
  api,
  type MarketBalance,
  type MarketBook,
  type MarketInfo,
  type MarketOrder,
  type MarketRow,
  type OpeningWindow,
  type TradePreview,
} from "../../api";
import { COINS, NO_QUOTE, isCoin, type Coin, type Market, type SwapQuote, type TradeData } from "./Trade.data";

/** How long typing settles before a quote is asked for. */
export const QUOTE_DEBOUNCE_MS = 300;

type Loaded = {
  info: MarketInfo | null;
  markets: MarketRow[] | null;
  balances: MarketBalance[] | null;
  opening: OpeningWindow[] | null;
  orders: MarketOrder[] | null;
};

const NOTHING: Loaded = { info: null, markets: null, balances: null, opening: null, orders: null };

const EMPTY_BOOK = { asks: [], bids: [] };

/** The screen's figures from the test market, or null when `on` is false
 * (mainnet: no call is made). `bookMarket` is the market whose waiting
 * orders are shown ("KSTD/BTC"), or null when the book isn't on screen. */
export function useTestMarket(on: boolean, bookMarket: string | null): TradeData | null {
  const [loaded, setLoaded] = useState<Loaded>(NOTHING);
  const [book, setBook] = useState<{ market: string; book: MarketBook } | null>(null);

  useEffect(() => {
    if (!on) return;
    let gone = false;
    // Each figure on its own: one failing leaves the others.
    const take = <K extends keyof Loaded>(k: K, p: Promise<Loaded[K]>) =>
      p.then(
        (v) => !gone && setLoaded((l) => ({ ...l, [k]: v })),
        () => undefined,
      );
    take("info", api.marketInfo());
    take("markets", api.markets());
    take("balances", api.marketBalances());
    take("opening", api.marketOpening());
    take("orders", api.myOrders());
    return () => {
      gone = true;
    };
  }, [on]);

  useEffect(() => {
    if (!on || bookMarket === null) return;
    let gone = false;
    api.marketBook(bookMarket).then(
      (b) => !gone && setBook({ market: bookMarket, book: b }),
      () => !gone && setBook(null),
    );
    return () => {
      gone = true;
    };
  }, [on, bookMarket]);

  return useMemo(() => (on ? toTradeData(loaded, book) : null), [on, loaded, book]);
}

function toTradeData(l: Loaded, book: { market: string; book: MarketBook } | null): TradeData {
  const openingPrice = (key: string) => l.opening?.find((w) => w.market === key)?.price ?? null;
  const markets: Market[] = (l.markets ?? []).flatMap((r) => {
    if (!isCoin(r.base) || !isCoin(r.quote)) return [];
    const key = `${r.base}/${r.quote}`;
    return [
      {
        base: r.base,
        quote: r.quote,
        // Before a pool trades, the price its opening window would open at.
        price: r.price ?? (r.trading ? null : openingPrice(key)),
        change24h: null,
        volume24hUsd: null,
        depthUsd: r.depth_usd,
        favorite: false,
        driftVsExchanges: null,
        impact1kPct: null,
        impact10kPct: null,
      },
    ];
  });
  return {
    feeRate: l.info?.fee_rate ?? null,
    poolFeeRate: l.info?.pool_fee_rate ?? null,
    protocolFeeRate: l.info?.protocol_fee_rate ?? null,
    coins: COINS.map((coin) => {
      const b = l.balances?.find((x) => x.coin === coin);
      return { coin, usd: b?.usd ?? null, change24h: null, balance: b?.balance ?? null };
    }),
    markets,
    history: () => [],
    liveTrades: () => [],
    recentTrades: () => [],
    book: (market) => (book && book.market === market ? book.book : EMPTY_BOOK),
    openOrders: (l.orders ?? []).map((o) => ({
      id: o.id,
      kind: o.kind,
      market: o.market,
      amount: o.amount,
      triggerPrice: o.trigger_price,
      expires: o.expires,
    })),
    pastTrades: [],
    realizedProfitUsd: null,
    myPools: [],
    myPoolsNetUsd: null,
    quote: () => NO_QUOTE,
    // The pool price as it is: any offset from it would be the page's sum.
    orderPrice: (market) => market.price,
  };
}

export function quoteOf(p: TradePreview): SwapQuote {
  return {
    payUsd: null,
    get: p.receive,
    min: p.minimum,
    rate: p.rate,
    feeUsd: null,
    fees: p.fees.map((f) => ({ amount: f.fee, coin: f.coin })),
    impactPct: p.price_impact_pct,
    impactWarning: p.impact_warning,
    route: p.route,
  };
}

/** The quote for paying `amount` (a decimal string) of `from` for `to`:
 * the sample's own estimate when `live` is false, else the test market's
 * `previewTrade`, asked for once typing settles. A reply for anything but
 * the latest input is dropped; until it arrives, and if it fails, every
 * figure is "–". */
export function useSwapQuote(
  data: TradeData,
  live: boolean,
  market: Market,
  from: Coin,
  to: Coin,
  amount: string,
  slippageBps: number,
): SwapQuote {
  const sample = useMemo(
    () => (live ? NO_QUOTE : data.quote(market, from, to, amount, slippageBps)),
    [live, data, market, from, to, amount, slippageBps],
  );
  const ask = `${from}|${to}|${amount}|${slippageBps}`;
  const [got, setGot] = useState<{ ask: string; quote: SwapQuote } | null>(null);
  useEffect(() => {
    if (!live) return;
    if (!/^\d*\.?\d+$|^\d+\.$/.test(amount) || /^[0.]*$/.test(amount)) return;
    let stale = false;
    const timer = setTimeout(() => {
      api.previewTrade(from, to, amount, slippageBps).then(
        (p) => !stale && setGot({ ask, quote: quoteOf(p) }),
        () => !stale && setGot({ ask, quote: NO_QUOTE }),
      );
    }, QUOTE_DEBOUNCE_MS);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [live, from, to, amount, slippageBps, ask]);
  if (!live) return sample;
  return got && got.ask === ask ? got.quote : NO_QUOTE;
}
