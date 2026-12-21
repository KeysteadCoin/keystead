// Spend, Predict and Taxes and reports: each says it is coming
// soon and a preview, and nothing on it can move money, place a bet, take a
// payment or download a file. What only changes the view works. Explorer is
// wired: it shows what Rust gives it, and searches through Rust.
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ExplorerBlock, ExplorerLookup } from "../../api";

// The Explorer's calls, as Rust answers them (app-core's explorer.rs).
const chain = vi.hoisted(() => ({
  light: false,
  lookups: [] as string[],
  // "Full history (CSV)": what Rust says it saved (null: dialog closed).
  saved: null as null | { file: string; rows: number; complete_from: string | null; left_out: string[] },
  exports: 0,
  // The Network panel's answer: null while nothing is published.
  network: null as null | Record<string, unknown>,
}));
vi.mock("../../api", () => {
  const block = (height: number, extra: Partial<ExplorerBlock> = {}): ExplorerBlock => ({
    height,
    hash: height.toString(16).padStart(64, "0"),
    lane: "RandomX",
    source: chain.light ? null : "Native CPU",
    votes: null,
    status: "Confirming",
    ...extra,
  });
  return {
    errorText: (e: unknown) => String(e),
    api: {
      networkStats: () => Promise.resolve(chain.network),
      exportHistoryCsv: () => {
        chain.exports += 1;
        return Promise.resolve(chain.saved);
      },
      explorerSummary: () =>
        Promise.resolve({
          light: chain.light,
          final_height: 0,
          issued: chain.light ? null : "2883.12345678",
          cap: "21000000",
          dev_fund: chain.light ? "14.4" : "14.41",
          figures: chain.light ? "nodes" : "verified",
          next_halving_height: 2102400,
          next_halving_about: "about 4.0 years",
          lane_share: [
            { lane: "SHA-256", percent: 0 },
            { lane: "Scrypt", percent: 0 },
            { lane: "RandomX", percent: 69 },
            { lane: "KawPow", percent: 31 },
          ],
        }),
      explorerBlocks: () =>
        Promise.resolve({
          light: chain.light,
          blocks: [
            block(824),
            block(823, { lane: "KawPow", source: chain.light ? null : "Native" }),
            block(822, {
              source: chain.light ? null : "Merged with Monero",
              votes: chain.light ? null : { approve: 4, of: 5 },
              status: "Final",
            }),
          ],
        }),
      explorerLookup: (query: string): Promise<ExplorerLookup> => {
        chain.lookups.push(query);
        if (query === "#823") return Promise.resolve({ light: chain.light, block: block(823, { lane: "KawPow" }), message: null });
        return Promise.resolve({
          light: chain.light,
          block: null,
          message: "Transaction and address search come with the address index.",
        });
      },
    },
  };
});
import { Explorer } from "./Explorer";
import { Games } from "./Games";
import { Predict } from "./Predict";
import { Reports } from "./Reports";
import { Spend } from "./Spend";

const go = () => undefined;

function looksLikePreview() {
  expect(screen.getByText("Coming soon")).toBeVisible();
  expect(screen.getByRole("note")).toHaveTextContent(/^Preview\./);
}

describe("Spend (coming soon)", () => {
  it("picks a store, then an amount and coin, but can't buy", async () => {
    const user = userEvent.setup();
    render(<Spend advanced go={go} />);
    looksLikePreview();
    expect(screen.getByText("1 · Pick a store")).toBeVisible();
    await user.click(screen.getByRole("button", { name: /Walmart/ }));
    expect(screen.getByRole("heading", { name: "Walmart gift card" })).toBeVisible();
    expect(screen.queryByText("1 · Pick a store")).toBeNull();

    await user.click(within(screen.getByRole("group", { name: "Card value" })).getByRole("button", { name: "$100" }));
    await user.click(within(screen.getByRole("group", { name: "Pay with" })).getByRole("button", { name: "USDC" }));
    expect(screen.getByText("100.00 USDC")).toBeVisible();
    expect(screen.getByText(/Paid straight from your wallet/)).toBeVisible();
    // KSTD isn't taken directly: swapped first, the fee said.
    await user.click(screen.getByRole("button", { name: "KSTD" }));
    expect(screen.getByText(/Swapped from KSTD to USDC.*0\.40% fee included/)).toBeVisible();

    expect(screen.getByRole("button", { name: "Buy $100 Walmart gift card" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Change store" }));
    expect(screen.getByText("1 · Pick a store")).toBeVisible();
  });
});

describe("Explorer (wired)", () => {
  beforeEach(() => {
    chain.light = false;
    chain.lookups = [];
    chain.network = null;
  });

  // docs/design/network-stats.md: the seed servers' counts, as the server's
  // word, in Advanced mode only.
  it("shows the network's size as the server's word, in Advanced mode", async () => {
    chain.network = {
      day: "2026-12-08",
      nodes: 57,
      founder: 3,
      seeds: 2,
      countries: [
        { code: "US", count: 21 },
        { code: "DE", count: 9 },
        { code: "other", count: 12 },
      ],
      versions: [
        { version: "0.2.4", share_bp: 6100 },
        { version: "other", share_bp: 3900 },
      ],
      active_addresses: 412,
      unspent_stakes: 34,
    };
    render(<Explorer advanced go={go} />);
    const panel = await screen.findByLabelText("Network");
    await waitFor(() => expect(within(panel).getByText("57 community, 3 founder-run")).toBeVisible());
    expect(within(panel).getByText("Seen on 2026-12-08 (UTC) by 2 seed servers")).toBeVisible();
    expect(within(panel).getByText("446")).toBeVisible();
    expect(within(panel).getByText(/Most nodes: .* 21 · .* 9 · Other 12/)).toBeVisible();
    expect(within(panel).getByText("Releases: 0.2.4 61% · Other 39%")).toBeVisible();
    expect(within(panel).getByText("Shown by server, not verified")).toBeVisible();
  });

  it("says when nothing is published, and shows no panel outside Advanced mode", async () => {
    const { unmount } = render(<Explorer advanced go={go} />);
    const panel = await screen.findByLabelText("Network");
    expect(await within(panel).findByText(/Not published yet/)).toBeVisible();
    unmount();
    render(<Explorer go={go} />);
    await screen.findByRole("table", { name: "Latest blocks" });
    expect(screen.queryByLabelText("Network")).toBeNull();
  });

  it("shows this node's figures and blocks, and searches through Rust", async () => {
    const user = userEvent.setup();
    render(<Explorer advanced go={go} />);
    const table = await screen.findByRole("table", { name: "Latest blocks" });
    await waitFor(() => expect(within(table).getAllByRole("row")).toHaveLength(4));
    // No preview left.
    expect(screen.queryByText("Coming soon")).toBeNull();
    expect(screen.queryByRole("note")).toBeNull();
    expect(screen.getByText("Not yet", { selector: ".stat-value" })).toBeVisible();
    expect(screen.getByText("final checkpoint")).toBeVisible();
    expect(screen.getByText("2,883.12 KSTD")).toBeVisible();
    expect(screen.getByText("on chain, checked here")).toBeVisible();
    expect(screen.getByText("about 4.0 years")).toBeVisible();
    // Each block's proof, its votes, or "—" while none were carried.
    expect(within(table).getByText("Merged with Monero")).toBeVisible();
    expect(within(table).getByText("4 / 5 approve")).toBeVisible();
    expect(within(table).getAllByText("—")).toHaveLength(2);
    expect(screen.getByText(/RandomX 69% · KawPow 31%/)).toBeVisible();

    const search = screen.getByRole("searchbox", { name: "Search" });
    await user.type(search, "#823");
    await waitFor(() => expect(within(table).getAllByRole("row")).toHaveLength(2));
    expect(within(table).getByText("KawPow")).toBeVisible();
    expect(chain.lookups).toContain("#823");

    await user.clear(search);
    await user.type(search, "<img src=x onerror=alert(1)>");
    expect(await screen.findByRole("status")).toHaveTextContent("come with the address index");
    expect(document.querySelector("img")).toBeNull();
  });

  it("in light mode says what it didn't check itself", async () => {
    chain.light = true;
    render(<Explorer advanced go={go} />);
    const table = await screen.findByRole("table", { name: "Latest blocks" });
    await waitFor(() => expect(within(table).getAllByRole("row")).toHaveLength(4));
    expect(within(table).getAllByText("Not checked in light mode")).toHaveLength(6);
    expect(within(table).getByText("Final")).toBeVisible();
    expect(screen.getByText("reported by nodes")).toBeVisible();
    expect(screen.getByText("—", { selector: ".stat-value" })).toBeVisible();
  });
});

describe("Games (coming soon)", () => {
  it("shows the Keybound card above the for-fun games, and nothing can be played yet", async () => {
    const go = vi.fn();
    render(<Games go={go} />);
    const card = screen.getByRole("region", { name: "Keybound: Balance of the Ledger" });
    expect(within(card).getByText("Coming soon")).toBeInTheDocument();
    expect(within(card).getByText("260-card launch set")).toBeInTheDocument();
    expect(within(card).getByText(/no money in and no gambling/)).toBeInTheDocument();
    // Players trade cards with each other; the card names no coin and no
    // marketplace (ADR 0097: games never touch the wallet's money).
    expect(
      within(card).getByText("Collect cards, build decks, and trade with other players."),
    ).toBeInTheDocument();
    expect(card).not.toHaveTextContent(/KSTD|market/i);
    // Its title is set in the game's own bundled face.
    expect(within(card).getByRole("heading", { level: 2 })).toHaveAttribute("id", "keybound-title");
    // Nothing on the card is a control: it only describes what's coming.
    expect(within(card).queryAllByRole("button")).toHaveLength(0);
    expect(within(card).queryAllByRole("link")).toHaveLength(0);
    // The for-fun games stay, closed until a later version.
    for (const play of screen.getAllByRole("button", { name: "Play for fun" })) {
      expect(play).toBeDisabled();
    }
    await userEvent.click(screen.getByRole("button", { name: "Suggest a game in Chat" }));
    expect(go).toHaveBeenCalledWith("chat");
  });
});

describe("Predict (coming soon)", () => {
  it("shows sample questions with how people picked, and nobody can take part", () => {
    render(<Predict advanced go={go} />);
    looksLikePreview();
    const list = screen.getByRole("list", { name: "Sample questions" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(4);
    expect(within(list).getByText("Yes 62% · No 38%")).toBeVisible();
    for (const b of within(list).getAllByRole("button")) expect(b).toBeDisabled();
    expect(screen.getByText(/can't be undone once made/)).toBeVisible();
    // Prediction words, never betting ones (owner, 2026-11-01).
    expect(document.body.textContent ?? "").not.toMatch(/\bbets?\b|\bwinnings\b|\bpot\b|\bodds\b/i);
  });
});

describe("Taxes and reports (full history wired)", () => {
  beforeEach(() => {
    chain.saved = null;
    chain.exports = 0;
  });

  it("totals stay a preview; the full history is saved here, with what isn't in it said", async () => {
    const user = userEvent.setup();
    render(<Reports advanced go={go} />);
    looksLikePreview();
    expect(screen.getByRole("note")).toHaveTextContent("Your full history can be saved now.");
    expect(screen.getByRole("button", { name: "2026" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("$412.30")).toBeVisible();
    expect(screen.getByRole("button", { name: "Tax report for 2026 (CSV)" })).toBeDisabled();

    // Closing the save dialog says nothing.
    const full = screen.getByRole("button", { name: "Full history (CSV)" });
    expect(full).toBeEnabled();
    await user.click(full);
    await waitFor(() => expect(chain.exports).toBe(1));
    expect(screen.queryByRole("status")).toBeNull();

    chain.saved = {
      file: "keystead-history.csv",
      rows: 1234,
      complete_from: null,
      left_out: ["Bitcoin: Bitcoin is off.", "Solana: Some Solana payments couldn't be checked because servers disagree."],
    };
    await user.click(full);
    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent("Saved keystead-history.csv (1,234 rows).");
    expect(status).toHaveTextContent("Not included: Bitcoin: Bitcoin is off.");
    expect(status).toHaveTextContent("Not included: Solana:");

    // Past the row bound: how far back, never a silent cut.
    chain.saved = { file: "h.csv", rows: 30000, complete_from: "2026-10-01", left_out: [] };
    await user.click(full);
    expect(await screen.findByText(/30,000 rows saved to h\.csv; older payments beyond 2026-10-01 not included\./)).toBeVisible();

    // A year with no totals still offers the full history.
    await user.click(screen.getByRole("button", { name: "2025" }));
    expect(screen.getByText(/No activity in 2025/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Full history (CSV)" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Tax report for 2025 (CSV)" })).toBeDisabled();
  });
});
