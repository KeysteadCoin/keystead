import { useEffect, useState, type ReactNode } from "react";
import kstdCoin from "./assets/kstd-coin.png";
import kstdCoinLarge from "./assets/kstd-coin-256.png";
import type { Preferences, TextSize } from "./api";
import { messages, useMessages } from "./i18n";

// Body 18 px, big text by default (ux-guide §2); Large and
// Larger scale everything, every size being in rem.
const TEXT_PX: Record<TextSize, string> = { normal: "18px", large: "21px", larger: "24px" };

/** Scales the whole interface: every size in the stylesheet is in rem. */
export function applyTextSize(size: TextSize) {
  document.documentElement.style.fontSize = TEXT_PX[size];
}

/** Applies the display preferences to the whole page. */
export function applyPreferences(p: Preferences) {
  applyTextSize(p.text_size);
  if (p.high_contrast) document.documentElement.dataset.contrast = "high";
  else delete document.documentElement.dataset.contrast;
  // Unset: as the computer is set (the stylesheet's media query).
  if (p.theme === "light" || p.theme === "dark") document.documentElement.dataset.theme = p.theme;
  else delete document.documentElement.dataset.theme;
}

/**
 * An amount as the app shows it. Display only: the string from Rust stays
 * the exact figure, and nothing here is used for arithmetic.
 *
 * - "exact": every digit, with thousands separators (1,834.3535956).
 * - "short": for headlines and summaries. Amounts of 1 or more keep two
 *   decimals, cut rather than rounded, so a balance is never shown higher
 *   than it is (1,834.35, 2,184.30, 10); smaller amounts keep their digits
 *   (0.00013268).
 */
export function formatAmount(text: string, mode: "exact" | "short" = "exact"): string {
  const m = /^([+−-]?)(\d+)(?:\.(\d+))?$/.exec(text.trim());
  if (!m) return text;
  const [, sign, whole, frac = ""] = m;
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  let decimals = frac;
  // Short: two decimals whenever there is a fraction (2,184.30), none for a
  // whole amount (10).
  if (mode === "short" && whole !== "0") decimals = /[1-9]/.test(frac) ? frac.slice(0, 2).padEnd(2, "0") : "";
  return `${sign}${grouped}${decimals ? `.${decimals}` : ""}`;
}

/** A coin amount. Its fiat value goes beside it once a price source exists
 * (the market, phase 9); until then common.priceNote says so once. A shortened
 * amount keeps the exact one as its tooltip. */
export function Money({
  kstd,
  size = "normal",
  short = false,
}: {
  kstd: string;
  size?: "normal" | "large";
  short?: boolean;
}) {
  const shown = formatAmount(kstd, short ? "short" : "exact");
  const exact = formatAmount(kstd);
  return (
    <span className={`money money-${size}`}>
      <span className="money-kstd" title={shown !== exact ? `${exact} KSTD` : undefined}>
        {shown} KSTD
      </span>
    </span>
  );
}

/** The KSTD coin (docs/brand/): Keystead's logo beside its name (the
 * sidebar, the setup and unlock header), large on the welcome and unlock
 * screens, and KSTD's icon among coins. Decorative: the name beside it says
 * what it is. The 128 px image up to 64 px, the 256 px one above, so it
 * stays sharp on high-density screens. Never below 32 px (docs/brand). */
export function KstdCoin({ size = 40 }: { size?: number }) {
  return (
    <img
      className="kstd-coin"
      src={size > 64 ? kstdCoinLarge : kstdCoin}
      width={size}
      height={size}
      alt=""
      aria-hidden="true"
    />
  );
}

/** Keystead's key mark, beside the name (wallet-prototype.dc.html). */
export function KeyMark() {
  return (
    <svg
      className="key-mark"
      width="28"
      height="28"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="8" cy="15" r="4" />
      <path d="M10.8 12.2 20 3" />
      <path d="M17 6l3 3" />
      <path d="M15 8l2 2" />
    </svg>
  );
}

export function ErrorNote({ message }: { message: string | null }) {
  if (!message) return null;
  return (
    <p className="note note-error" role="alert">
      {message}
    </p>
  );
}

/** How long a panel waits before saying it is still loading. */
export const STILL_LOADING_MS = 8000;

/**
 * What a panel shows until its data arrives: "Loading…", then, after
 * [`STILL_LOADING_MS`], that the wallet is busy; or, if loading failed, why,
 * with a button to try again. Never a blank panel (owner report on 0.2.2:
 * Settings panels stayed empty for 30-45 s while the wallet was busy).
 */
export function LoadNote({
  error,
  onRetry,
}: {
  error: string | null;
  onRetry: () => void;
}) {
  const m = useMessages();
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    if (error !== null) return;
    const timer = setTimeout(() => setSlow(true), STILL_LOADING_MS);
    return () => clearTimeout(timer);
  }, [error]);
  if (error !== null) {
    return (
      <div className="note note-error" role="alert">
        <p>{m.common.couldNotLoad(error)}</p>
        <button type="button" onClick={onRetry}>
          {m.common.retry}
        </button>
      </div>
    );
  }
  return (
    <p className="muted" role="status">
      {slow ? m.common.stillLoading : m.common.loading}
    </p>
  );
}

export function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <label className="field">
      <span className="field-label">{label}</span>
      {children}
      {hint && <span className="field-hint">{hint}</span>}
    </label>
  );
}

/** Middle of a long address or id replaced by an ellipsis, ends kept. */
export function shorten(text: string, keep = 10): string {
  return text.length <= keep * 2 + 1 ? text : `${text.slice(0, keep)}…${text.slice(-keep)}`;
}

export function passwordProblem(password: string, repeat: string): string | null {
  if (password.length < 8) return messages().common.passwordTooShort;
  if (password !== repeat) return messages().common.passwordsDiffer;
  return null;
}

/** A QR code drawn as plain squares: no image data, nothing injected. */
export function QrCode({
  modules,
  label,
}: {
  modules: boolean[][];
  label?: string;
}) {
  const m = useMessages();
  const size = modules.length;
  const quiet = 4;
  return (
    <svg
      className="qr"
      viewBox={`0 0 ${size + quiet * 2} ${size + quiet * 2}`}
      role="img"
      aria-label={label ?? m.common.qrOfAddress}
    >
      <rect width="100%" height="100%" fill="#fff" />
      {modules.flatMap((row, y) =>
        row.map((dark, x) =>
          dark ? <rect key={`${x}-${y}`} x={x + quiet} y={y + quiet} width="1" height="1" /> : null,
        ),
      )}
    </svg>
  );
}
