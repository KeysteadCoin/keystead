// Swap: one coin for another. Its own sidebar entry beside Trade, in both of
// the app's modes, so no mode can hide it (a tester in Advanced mode looked
// for it inside Trade and couldn't find it). The one place the swap box
// lives.
//
// Two methods, picked at the top, each with its custody badge and one line
// on what it means (ADR 0088's two lanes):
// - "Self-custody swap" (the default): an atomic swap with another person
//   through hash-locked payments; Keystead holds nothing. Gated on the
//   network's hash-lock height (Status.swaps_live; ADR 0088).
//   Where they're on, its screens (screens/swap, 0.1.8): the offers board,
//   posting an offer, review and start, and each swap's progress; where
//   they're off, a note saying so.
// - "Market swap": the custodial market's quick swap (Trade.MarketSwap).
//   Gated on the market being open (Status.market_open, ADR 0103), never on
//   the hash-lock height; until then the "Coming soon" preview, with the
//   test market's figures on test networks (ADR 0123).
import { useState } from "react";
import { useMessages } from "../../i18n";
import { SelfSwap } from "../swap/SelfSwap";
import { CustodyBadge, PreviewNote, SoonTitle } from "./common";
import { MarketSwap } from "./Trade";
import "./trade.css";

type Method = "self" | "market";

/** Self-custody swap's screens are built (0.1.8). */
const SELF_CUSTODY_BUILT = true;

/** Whether Swap does anything yet here: the sidebar's "Coming soon" goes
 * once either method is live. */
export function swapLive(swapsLive: boolean, marketOpen: boolean): boolean {
  return (SELF_CUSTODY_BUILT && swapsLive) || marketOpen;
}

export function Swap({ swapsLive, marketOpen, testMarket = false, go }: {
  /** Hash locks are active on this network (Status.swaps_live). */
  swapsLive: boolean;
  /** The custodial market is open (Status.market_open). */
  marketOpen: boolean;
  /** Test networks: the market method shows the test market's figures. */
  testMarket?: boolean;
  go: (to: string) => void;
}) {
  const m = useMessages().soon;
  const t = m.swap;
  const [method, setMethod] = useState<Method>("self");
  const methods: { id: Method; name: string; kind: "self" | "custodial"; explain: string }[] = [
    { id: "self", name: t.selfName, kind: "self", explain: t.selfExplain },
    { id: "market", name: t.marketName, kind: "custodial", explain: t.marketExplain },
  ];
  return (
    <section className="soon-page trade-page" aria-label={t.title}>
      <SoonTitle
        title={t.title}
        soon={!swapLive(swapsLive, marketOpen)}
        tag={testMarket && method === "market" ? m.trade.testMarket : undefined}
        sub={t.purpose}
      />
      <div className="swap-methods" role="group" aria-label={t.methodLabel}>
        {methods.map((x) => (
          <button
            key={x.id}
            type="button"
            aria-pressed={method === x.id}
            className="swap-method"
            onClick={() => setMethod(x.id)}
          >
            <span className="swap-method-name">{x.name}</span>
            <CustodyBadge kind={x.kind} explain={x.explain} />
          </button>
        ))}
      </div>
      {method === "self" ? (
        swapsLive ? (
          <SelfSwap />
        ) : (
          <PreviewNote>{t.selfOff}</PreviewNote>
        )
      ) : (
        <MarketSwap go={go} testMarket={testMarket} open={marketOpen} />
      )}
    </section>
  );
}
