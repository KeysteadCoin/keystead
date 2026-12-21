// Shared pieces for the screens that are built but not open yet (Trade,
// Pools, Spend, Explorer, Predict, Meme Markets, KeyPay, Games, Taxes and
// reports). Each screen is drawn from wallet-prototype.dc.html and filled
// with clearly labelled sample data from its own `*.data.ts`; wiring a
// feature means replacing that sample with real data (WIRING.md).
//
// The rule for every one of them: nothing on a preview can move money,
// post anything, or look like it did. Choices that only change what is
// shown (tabs, filters, picking a market) work; actions are disabled and
// say why.
import type { ReactNode } from "react";
import type { Figures } from "../../api";
import { messages, useMessages } from "../../i18n";
import "./soon.css";

/** The page title with its "Coming soon" tag (prototype: title + tag). */
export function SoonTitle({ title, sub, soon = true, tag, children }: {
  title: string;
  /** One line under the title, e.g. "21 markets · fees 0.40% per pool hop". */
  sub?: string;
  /** False once the feature is wired: the tag and banner go. */
  soon?: boolean;
  /** Another tag beside the title, e.g. "Test market" on test networks. */
  tag?: string;
  /** Something on the right of the title row (a figure, a button). */
  children?: ReactNode;
}) {
  const m = useMessages();
  return (
    <div className="soon-head">
      <div>
        <div className="soon-title-row">
          <h1 tabIndex={-1}>{title}</h1>
          {soon && <span className="soon">{m.soon.common.comingSoon}</span>}
          {tag && <span className="soon soon-test">{tag}</span>}
        </div>
        {sub && <p className="soon-sub">{sub}</p>}
      </div>
      {children}
    </div>
  );
}

/** Said once at the top of a preview: the figures are samples. */
export function PreviewNote({ children }: { children?: ReactNode }) {
  const m = useMessages();
  return (
    <p className="preview-note" role="note">
      <strong>{m.soon.common.preview}</strong>{" "}
      {children ?? m.soon.common.previewDefault}
    </p>
  );
}

/** A figure in a tile: label, value, an optional line under it. */
export function Stat({ label, value, hint, tone }: {
  label: string;
  value: ReactNode;
  hint?: ReactNode;
  /** "pos" colours the value as a gain, "neg" as a loss. */
  tone?: "pos" | "neg";
}) {
  return (
    <div className="stat">
      <p className="stat-label">{label}</p>
      <p className={tone ? `stat-value stat-${tone}` : "stat-value"}>{value}</p>
      {hint && <p className="stat-hint">{hint}</p>}
    </div>
  );
}

/** A row of choices, one picked (pill chips; the picked one dark). */
export function Chips<T extends string>({ label, options, value, onChange, size = "normal" }: {
  label: string;
  options: readonly (T | readonly [T, string])[];
  value: T;
  onChange: (value: T) => void;
  size?: "normal" | "small";
}) {
  return (
    <div className={`soon-chips soon-chips-${size}`} role="group" aria-label={label}>
      {options.map((o) => {
        const [id, text] = typeof o === "string" ? [o, o] : o;
        return (
          <button key={id} type="button" className="chip" aria-pressed={value === id} onClick={() => onChange(id)}>
            {text}
          </button>
        );
      })}
    </div>
  );
}

/** Tabs, one showing at a time (the same dark-pill tabs as Send/Receive). */
export function Tabs<T extends string>({ label, options, value, onChange }: {
  label: string;
  options: readonly (readonly [T, string])[];
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <div className="tabs" role="tablist" aria-label={label}>
      {options.map(([id, text]) => (
        <button key={id} type="button" role="tab" aria-selected={value === id} onClick={() => onChange(id)}>
          {text}
        </button>
      ))}
    </div>
  );
}

/** Who holds the coins, on every swap and trade surface: a badge that is
 * always there, and one line saying what it means. "custodial": Keystead
 * holds them in the market until withdrawn; "self": they stay under the
 * user's own keys. The symbol is decoration; the words carry the meaning. */
export function CustodyBadge({ kind, explain }: { kind: "self" | "custodial"; explain: string }) {
  const m = useMessages().soon.common;
  return (
    <span className={`custody custody-${kind}`}>
      <span className="custody-badge">
        <span aria-hidden="true">{kind === "self" ? "\u{1F512}" : "\u26A0"}</span>{" "}
        {kind === "self" ? m.selfCustody : m.custodial}
      </span>{" "}
      <span className="custody-explain">{explain}</span>
    </span>
  );
}

/** An action that will work once the feature opens: shown, disabled, and
 * saying so, so nobody thinks it failed. */
export function SoonButton({ children, primary = false, wide = false, why }: {
  children: ReactNode;
  primary?: boolean;
  wide?: boolean;
  why?: string;
}) {
  const m = useMessages();
  const reason = why ?? m.soon.common.opensLater;
  const cls = [primary ? "primary" : "", wide ? "wide" : ""].filter(Boolean).join(" ") || undefined;
  return (
    <button type="button" className={cls} disabled title={reason} aria-description={reason}>
      {children}
    </button>
  );
}

/** Label and value on one line, value on the right (review rows). */
export function Row({ label, children, tone }: { label: string; children: ReactNode; tone?: "pos" | "neg" }) {
  return (
    <div className="soon-row">
      <span className="muted">{label}</span>
      <span className={tone ? `stat-${tone}` : undefined}>{children}</span>
    </div>
  );
}

/** A plain line chart of numbers (no axes; the caller labels it). */
export function LineChart({ points, label, height = 180 }: { points: number[]; label: string; height?: number }) {
  if (points.length < 2) return null;
  const lo = Math.min(...points);
  const hi = Math.max(...points);
  const span = hi - lo || 1;
  const xy = points.map((p, i) => [(i / (points.length - 1)) * 600, height - 8 - ((p - lo) / span) * (height - 16)]);
  const line = xy.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  return (
    <svg className="soon-chart" viewBox={`0 0 600 ${height}`} preserveAspectRatio="none" role="img" aria-label={label}>
      <line x1="0" y1={height / 3} x2="600" y2={height / 3} className="soon-grid" vectorEffect="non-scaling-stroke" />
      <line x1="0" y1={(height * 2) / 3} x2="600" y2={(height * 2) / 3} className="soon-grid" vectorEffect="non-scaling-stroke" />
      <polygon points={`0,${height} ${line} 600,${height}`} className="soon-area" />
      <polyline points={line} className="soon-line" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

/** Dollars for sample figures: $1,254.00. */
export function usd(n: number, decimals = 2): string {
  const sign = n < 0 ? "−" : "";
  return `${sign}$${Math.abs(n).toLocaleString("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals })}`;
}

/** A sample amount with thousands separators: 10,450 or 0.038100. */
export function num(n: number, decimals = 0): string {
  return n.toLocaleString("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals });
}

/** Where a chain-wide figure came from (the overview's `figures`), as a
 * tile's hint says it: Explorer's dev fund, Pools' LP fund. */
export function figuresHint(from: Figures): string {
  const m = messages().soon.common;
  if (from === "verified") return m.figuresVerified;
  if (from === "nodes") return m.figuresNodes;
  return m.figuresNone;
}
