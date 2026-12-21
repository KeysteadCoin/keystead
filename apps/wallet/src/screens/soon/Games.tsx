// Games (owner, 2026-10-29): card games and quick games played for fun with
// free chips. Chips have no value: they can't be bought, sold, sent, or
// changed into coins, and nothing links a table to a payment. Real-value
// play is deferred behind a legal review (like prediction markets, ADR 0014).
import "@fontsource/im-fell-english-sc/400.css";
import { useMessages } from "../../i18n";
import { SoonButton, SoonTitle } from "./common";

/** The game's own name, in every language (prototype: the Keybound card). */
const KEYBOUND = "Keybound: Balance of the Ledger";
/** Its three Houses' colours, one per feature tile and background card. */
const HOUSES = ["#c09a5b", "#5fb0ad", "#d9693a"] as const;

// Names and descriptions are in the catalog (soon.games.list), by id.
const GAMES = ["holdem", "blackjack", "crash", "quick"] as const;

export function Games({ go }: { advanced?: boolean; go: (to: string) => void }) {
  const m = useMessages();
  const t = m.soon.games;
  return (
    <section className="soon-page" aria-labelledby="games-title">
      <SoonTitle title={t.title} />
      <Keybound />
      <div className="soon-card games-intro">
        <h2 id="games-title">{t.playForFun}</h2>
        <p>{t.intro}</p>
        <p className="soon-fine">{t.chipsNote}</p>
      </div>
      <ul className="plain games-grid" aria-label={t.title}>
        {GAMES.map((id) => (
          <li key={id} className="soon-card games-tile">
            <h3>{t.list[id].name}</h3>
            <p className="muted">{t.list[id].about}</p>
            <SoonButton why={t.opensLater}>{t.playForFun}</SoonButton>
          </li>
        ))}
      </ul>
      <div className="games-foot">
        <button type="button" onClick={() => go("chat")}>
          {t.suggest}
        </button>
      </div>
    </section>
  );
}

/** Keybound, the trading card game (prototype, 2026-11-30): in its own
 *  palette and display face (IM Fell English SC, bundled), whatever the
 *  wallet's theme. */
function Keybound() {
  const m = useMessages();
  const k = m.soon.games.keybound;
  const features = [
    [k.setTitle, k.setText],
    [k.tradeTitle, k.tradeText],
    [k.playTitle, k.playText],
  ] as const;
  return (
    <section className="keybound" aria-labelledby="keybound-title">
      <div className="keybound-cards" aria-hidden="true">
        {HOUSES.map((colour) => (
          <div key={colour} className="keybound-card" style={{ borderTopColor: colour }} />
        ))}
      </div>
      <div className="keybound-body">
        <div className="keybound-head">
          <svg
            width="26"
            height="26"
            viewBox="0 0 24 24"
            fill="none"
            stroke={HOUSES[0]}
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <rect x="3" y="5" width="11" height="15" rx="2" transform="rotate(-8 8.5 12.5)" />
            <rect x="10" y="4" width="11" height="15" rx="2" transform="rotate(8 15.5 11.5)" />
          </svg>
          <h2 id="keybound-title">{KEYBOUND}</h2>
          <span className="keybound-soon">{m.soon.common.comingSoon}</span>
        </div>
        <p className="keybound-intro">{k.intro}</p>
        <ul className="plain keybound-features">
          {features.map(([title, text], i) => (
            <li key={title} style={{ borderTopColor: HOUSES[i] }}>
              <strong>{title}</strong>
              <span>{text}</span>
            </li>
          ))}
        </ul>
        <p className="keybound-fine">{k.fine}</p>
      </div>
    </section>
  );
}
