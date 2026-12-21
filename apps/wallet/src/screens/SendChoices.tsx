// Advanced mode's fee and coin control for a payment (ADR 0030). Only
// shown in Advanced mode; the wallet checks every choice in Rust, and the
// spending-safety rules apply the same whatever is chosen here.
import { useEffect, useState } from "react";
import { api, errorText, type CoinItem } from "../api";
import { ErrorNote } from "../components";
import { fill, messages, useMessages } from "../i18n";

export type FeeChoice = "low" | "normal" | "high" | "custom";

export type Choices = {
  fee: FeeChoice;
  /** Typed rate for "custom", base units per byte. */
  custom: string;
  /** IDs of coins chosen by hand; empty means automatic. */
  coins: string[];
};

export const NO_CHOICES: Choices = { fee: "normal", custom: "", coins: [] };

/** Base units per byte for each preset. Normal is the wallet's default. */
const RATES: Record<Exclude<FeeChoice, "custom">, number> = { low: 1, normal: 2, high: 5 };
const MAX_RATE = 1000;

/**
 * The fee rate to ask for: null for the default. Throws a plain message
 * for a custom rate that is not a whole number in range (Rust checks too).
 */
export function feeRate(choices: Choices): number | null {
  if (choices.fee === "normal") return null;
  if (choices.fee !== "custom") return RATES[choices.fee];
  const text = choices.custom.trim();
  const rate = /^\d{1,4}$/.test(text) ? Number(text) : NaN;
  if (!(rate >= 1 && rate <= MAX_RATE)) {
    throw new Error(messages().tools.sendChoices.customRateError(MAX_RATE));
  }
  return rate;
}

/** "3.461" (as Rust writes amounts) to base units, exactly: no floats. */
function toUnits(kstd: string): bigint {
  const [whole, fraction = ""] = kstd.split(".");
  return BigInt(whole) * 100_000_000n + BigInt(fraction.padEnd(8, "0").slice(0, 8));
}

function fromUnits(units: bigint): string {
  const whole = units / 100_000_000n;
  const fraction = (units % 100_000_000n).toString().padStart(8, "0").replace(/0+$/, "");
  return fraction === "" ? whole.toString() : `${whole}.${fraction}`;
}

export function SendChoices({
  choices,
  onChange,
}: {
  choices: Choices;
  onChange: (choices: Choices) => void;
}) {
  const t = useMessages().tools.sendChoices;
  const [coins, setCoins] = useState<CoinItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [picking, setPicking] = useState(choices.coins.length > 0);

  useEffect(() => {
    if (!picking) return;
    let live = true;
    api.coins().then(
      (list) => {
        if (!live) return;
        setCoins(list);
        // A coin spent or gone since it was chosen is dropped from the choice.
        const still = choices.coins.filter((id) =>
          list.some((c) => c.id === id && c.status === "spendable"),
        );
        if (still.length !== choices.coins.length) onChange({ ...choices, coins: still });
      },
      (err) => {
        if (live) setError(errorText(err));
      },
    );
    return () => {
      live = false;
    };
    // Loaded when the list is opened, not on every change of the choice.
  }, [picking]);

  function toggle(id: string) {
    const chosen = choices.coins.includes(id)
      ? choices.coins.filter((c) => c !== id)
      : [...choices.coins, id];
    onChange({ ...choices, coins: chosen });
  }

  const chosenTotal = (coins ?? [])
    .filter((c) => choices.coins.includes(c.id))
    .reduce((sum, c) => sum + toUnits(c.amount), 0n);

  return (
    <fieldset className="choice">
      <legend>{t.legend}</legend>
      <div role="radiogroup" aria-label={t.networkFee}>
        {(
          [
            ["low", t.low, t.lowHint],
            ["normal", t.normal, t.normalHint],
            ["high", t.high, t.highHint],
            ["custom", t.custom, t.customHint(MAX_RATE)],
          ] as [FeeChoice, string, string][]
        ).map(([value, label, hint]) => (
          <label key={value} className="option-row">
            <input
              type="radio"
              name="fee"
              checked={choices.fee === value}
              onChange={() => onChange({ ...choices, fee: value })}
            />
            <span>
              <strong>{label}</strong> <span className="muted">{hint}</span>
            </span>
          </label>
        ))}
        {choices.fee === "custom" && (
          <label className="field">
            <span className="field-label">{t.feeRate}</span>
            <input
              inputMode="numeric"
              value={choices.custom}
              onChange={(e) => onChange({ ...choices, custom: e.target.value })}
            />
          </label>
        )}
      </div>

      <label className="option-row">
        <input
          type="checkbox"
          checked={picking}
          onChange={(e) => {
            setPicking(e.target.checked);
            if (!e.target.checked) onChange({ ...choices, coins: [] });
          }}
        />
        <span>
          <strong>{t.chooseCoins}</strong>{" "}
          <span className="muted">{t.chooseCoinsHint}</span>
        </span>
      </label>
      {picking && (
        <div aria-label={t.yourCoins}>
          <p className="note">
            {t.privacyNote}
          </p>
          <ErrorNote message={error} />
          {coins === null && !error && <p className="muted">{t.loadingCoins}</p>}
          {coins !== null && coins.length === 0 && <p className="note">{t.noCoins}</p>}
          <ul className="plain coin-list">
            {(coins ?? []).map((coin) => (
              <li key={coin.id}>
                <label className="option-row">
                  <input
                    type="checkbox"
                    checked={choices.coins.includes(coin.id)}
                    disabled={coin.status !== "spendable"}
                    onChange={() => toggle(coin.id)}
                  />
                  <span>
                    <strong>{coin.amount} KSTD</strong>{" "}
                    <span className="mono wrap muted">{coin.address}</span>
                    <br />
                    <span className="muted">
                      {coin.status === "spendable"
                        ? t.confirmations(coin.confirmations)
                        : coin.status === "maturing"
                          ? t.maturing(coin.blocks_until_spendable)
                          : t.unlocking(coin.blocks_until_spendable)}
                    </span>
                  </span>
                </label>
              </li>
            ))}
          </ul>
          {choices.coins.length > 0 && (
            <p role="status">
              {fill(t.coinsChosen(choices.coins.length), {
                total: <strong>{fromUnits(chosenTotal)} KSTD</strong>,
              })}
            </p>
          )}
        </div>
      )}
    </fieldset>
  );
}
