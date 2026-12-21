// Settings panels never blank (owner report on 0.2.2: Spending safety and
// other panels stayed empty for 30-45 s while the wallet was busy). Each
// backend call here answers, fails or hangs exactly when a test says so.
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Preferences, SafetyInfo } from "../api";
import { STILL_LOADING_MS } from "../components";
import { en } from "../i18n/en";
import { Settings } from "./Settings";

type Waiter = { resolve: (v: unknown) => void; reject: (e: unknown) => void };

const h = vi.hoisted(() => ({
  waiting: new Map<string, Waiter[]>(),
  calls: [] as string[],
  args: new Map<string, unknown[]>(),
}));

// Every `api.x()` waits until the test answers or fails it.
vi.mock("../api", async (original) => {
  const actual = await original<typeof import("../api")>();
  const api = new Proxy(
    {},
    {
      get: (_target, name) => {
        if (typeof name !== "string" || name === "then") return undefined;
        return (...args: unknown[]) => {
          h.calls.push(name);
          h.args.set(name, args);
          return new Promise((resolve, reject) => {
            const list = h.waiting.get(name) ?? [];
            list.push({ resolve, reject });
            h.waiting.set(name, list);
          });
        };
      },
    },
  );
  return { ...actual, api };
});

/** Answers every call to `name` made so far. */
async function answer(name: string, value: unknown) {
  const list = h.waiting.get(name) ?? [];
  h.waiting.delete(name);
  await act(async () => {
    for (const w of list) w.resolve(value);
  });
}

async function fail(name: string, reason: string) {
  const list = h.waiting.get(name) ?? [];
  h.waiting.delete(name);
  await act(async () => {
    for (const w of list) w.reject(reason);
  });
}

const preferences: Preferences = {
  advanced: true,
  text_size: "normal",
  notify_received: true,
  notify_rewards: true,
  notify_amounts: false,
  notify_chat: true,
  high_contrast: false,
  theme: "system",
  chosen: true,
};

const safety: SafetyInfo = {
  daily_limit: "1000",
  large_send: "100",
  left_today: "1000",
  pending: null,
  usd: {
    daily_limit: "1000",
    large_send: "200",
    left_today: "1000",
    left_today_busy: false,
    pending: null,
    price_feed: true,
    price_feed_off_at: null,
  },
  paused: false,
  paused_until: null,
  phrase_checked_at: null,
} as SafetyInfo;

function show() {
  render(
    <Settings
      preferences={preferences}
      onPreferences={() => undefined}
      onClose={() => undefined}
      familyAvailable={true}
      mode="full"
    />,
  );
}

function open(section: string) {
  fireEvent.click(screen.getByRole("tab", { name: section }));
}

function card(heading: string): HTMLElement {
  const h2 = screen.getByRole("heading", { name: heading, level: 2 });
  return h2.closest("section") as HTMLElement;
}

const s = en.settings;

beforeEach(() => {
  h.waiting.clear();
  h.calls.length = 0;
});
afterEach(() => {
  vi.useRealTimers();
});

describe("Settings while the wallet is slow to answer", () => {
  it("every panel says it is loading, none is blank", () => {
    show();
    open(s.sections.security);
    expect(within(card(s.security.title)).getByText(en.common.loading)).toBeInTheDocument();
    // Not "never" before the answer is in.
    expect(
      within(card(s.security.title)).queryByText(s.security.lastChecked(s.security.never)),
    ).toBeNull();
    expect(within(card(en.setup.family.title)).getByText(en.common.loading)).toBeInTheDocument();
    expect(within(card(en.setup.family.title)).queryByRole("button", { name: en.setup.family.setUp })).toBeNull();
    open(s.sections.spending);
    expect(within(card(s.spending.title)).getByText(en.common.loading)).toBeInTheDocument();
    open(s.sections.chat);
    expect(within(card(s.chat.title)).getByText(en.common.loading)).toBeInTheDocument();
    open(s.sections.coins);
    for (const title of [
      s.bitcoin.title,
      s.litecoin.title,
      s.solana.title,
      s.ethereum.title,
      s.monero.title,
    ]) {
      expect(within(card(title)).getByText(en.common.loading)).toBeInTheDocument();
    }
  });

  it("says the wallet is busy when loading takes a while", async () => {
    vi.useFakeTimers();
    show();
    open(s.sections.spending);
    expect(within(card(s.spending.title)).getByText(en.common.loading)).toBeInTheDocument();
    await act(async () => {
      vi.advanceTimersByTime(STILL_LOADING_MS);
    });
    expect(within(card(s.spending.title)).getByText(en.common.stillLoading)).toBeInTheDocument();
  });

  it("shows the limits once the answer comes, however late", async () => {
    show();
    open(s.sections.spending);
    await answer("safetyInfo", safety);
    const panel = card(s.spending.title);
    expect(within(panel).queryByText(en.common.loading)).toBeNull();
    expect(within(panel).getAllByText(s.limits.sendingLimitLabel).length).toBe(2);
  });
});

describe("Settings when loading fails", () => {
  it("Spending safety says why, and Try again loads it", async () => {
    show();
    open(s.sections.spending);
    await fail("safetyInfo", "The wallet is locked. Enter your password to open it.");
    const panel = card(s.spending.title);
    expect(within(panel).getByRole("alert")).toHaveTextContent(
      en.common.couldNotLoad("The wallet is locked. Enter your password to open it."),
    );
    const before = h.calls.filter((c) => c === "safetyInfo").length;
    fireEvent.click(within(panel).getByRole("button", { name: en.common.retry }));
    expect(h.calls.filter((c) => c === "safetyInfo").length).toBe(before + 1);
    expect(within(panel).getByText(en.common.loading)).toBeInTheDocument();
    await answer("safetyInfo", safety);
    expect(within(panel).getAllByText(s.limits.sendingLimitLabel).length).toBe(2);
  });

  it("Chat says it couldn't load, not that chat isn't set up", async () => {
    show();
    open(s.sections.chat);
    await fail("chatStatus", "busy");
    const panel = card(s.chat.title);
    expect(within(panel).getByRole("alert")).toHaveTextContent(en.common.couldNotLoad("busy"));
    expect(within(panel).queryByText(s.chat.notSetUp)).toBeNull();
    expect(within(panel).getByRole("button", { name: en.common.retry })).toBeInTheDocument();
  });

  it("Security's last check-up retries after a failure", async () => {
    show();
    open(s.sections.security);
    await fail("safetyInfo", "busy");
    const panel = card(s.security.title);
    fireEvent.click(within(panel).getByRole("button", { name: en.common.retry }));
    await answer("safetyInfo", { ...safety, phrase_checked_at: null });
    expect(within(panel).getByText(s.security.lastChecked(s.security.never))).toBeInTheDocument();
  });

  it("a coin's card says why its settings didn't load, with a retry", async () => {
    show();
    open(s.sections.coins);
    await fail("ltcStatus", "busy");
    const panel = card(s.litecoin.title);
    expect(within(panel).getByRole("alert")).toHaveTextContent(en.common.couldNotLoad("busy"));
    fireEvent.click(within(panel).getByRole("button", { name: en.common.retry }));
    await answer("ltcStatus", { available: true });
    await answer("ltcSettings", { enabled: true });
    expect(within(panel).getByLabelText(s.litecoin.use)).toBeChecked();
  });

  it("a coin this network doesn't offer is still hidden", async () => {
    show();
    open(s.sections.coins);
    await answer("solStatus", { available: false });
    expect(screen.queryByRole("heading", { name: s.solana.title, level: 2 })).toBeNull();
  });
});

describe("Settings: counting this node in network stats", () => {
  // docs/design/network-stats.md: on by default, Advanced mode's Connection
  // settings turn it off.
  it("is on by default and is saved off when unticked", async () => {
    show();
    open(s.sections.connection);
    await answer("connectionSettings", {
      mode: "full",
      nodes: [],
      accept_connections: true,
      upnp_off: false,
    });
    const box = screen.getByRole("checkbox", { name: en.tools.connection.countStats });
    expect(box).toBeChecked();
    fireEvent.click(box);
    fireEvent.click(screen.getByRole("button", { name: en.tools.connection.save }));
    expect(h.args.get("setConnectionSettings")?.[0]).toMatchObject({ count_in_stats: false });
  });
});

describe("Settings: when other nodes can't reach this computer", () => {
  // Owner, 2026-12-09: one calm note, the opt-in firewall button, the
  // Private-network and router steps.
  it("says so once, with the firewall button, and confirms the rule", async () => {
    show();
    open(s.sections.connection);
    await answer("reachability", { accepting: true, reachable: false, port: 29333, firewall_rule: false });
    const note = screen.getByRole("note", { name: en.tools.connection.reachTitle });
    expect(note).toHaveTextContent(en.tools.connection.privateHow);
    expect(note).toHaveTextContent(en.tools.connection.routerHow(29333));
    expect(note).toHaveTextContent(en.tools.connection.manualHow);
    fireEvent.click(within(note).getByRole("button", { name: en.tools.connection.firewallAllow }));
    expect(h.calls).toContain("allowThroughFirewall");
    await answer("allowThroughFirewall", true);
    await answer("reachability", { accepting: true, reachable: false, port: 29333, firewall_rule: true });
    expect(within(note).getByText(en.tools.connection.firewallDone)).toBeInTheDocument();
    expect(within(note).queryByRole("button", { name: en.tools.connection.firewallAllow })).toBeNull();
  });

  it("says nothing when the node is reachable or it isn't known", async () => {
    show();
    open(s.sections.connection);
    await answer("reachability", { accepting: true, reachable: true, port: 29333, firewall_rule: true });
    expect(screen.queryByRole("note", { name: en.tools.connection.reachTitle })).toBeNull();
  });

  it("on other systems gives the firewall and router steps, no button", async () => {
    show();
    open(s.sections.connection);
    await answer("reachability", { accepting: true, reachable: false, port: 29333, firewall_rule: null });
    const note = screen.getByRole("note", { name: en.tools.connection.reachTitle });
    expect(note).toHaveTextContent(en.tools.connection.otherSystemsHow(29333));
    expect(within(note).queryByRole("button")).toBeNull();
  });
});
