// Run a helper node (owner, 2026-12-09): the form starts with no commission
// filled in, warns before registering a helper this computer can't serve,
// waits on mainnet until helpers open, and keeps the chain's verified
// figures apart from what this computer's node reports.
import { act, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { HelperSetup, MyHelper } from "../api";
import { en } from "../i18n/en";
import { HelperRun } from "./HelperRun";

const h = vi.hoisted(() => ({ setup: null as unknown, calls: [] as string[] }));

vi.mock("../api", async (original) => {
  const actual = await original<typeof import("../api")>();
  return {
    ...actual,
    api: {
      helperSetup: () => {
        h.calls.push("helperSetup");
        return Promise.resolve(h.setup);
      },
      helperPayoutAddress: () => Promise.resolve("tkstd1qexamplepayout"),
      helperServerSteps: () => Promise.resolve(null),
    },
  };
});

const t = en.earn.helperRun;

function setup(over: Partial<HelperSetup> = {}): HelperSetup {
  return {
    available: true,
    reason: null,
    opens_at: null,
    opens_in_secs: null,
    min_self_stake: "100",
    cap: "4200",
    active_helpers: 2,
    spendable: "350",
    reachability: { accepting: true, reachable: true, port: 29333, firewall_rule: null },
    mine: null,
    ...over,
  };
}

const registered: MyHelper = {
  key: "02".padEnd(66, "a"),
  runs_on: "this_computer",
  stage: "working",
  registered: true,
  name: "bitstead.node",
  commission_percent: "5.00",
  pending_commission_percent: null,
  pending_commission_from: null,
  self_stake: "150",
  delegations: 6,
  delegated: "4120",
  seats: 40,
  carried: 33,
  claimed: "4270",
  cap: "4600",
  commission_earned: "8.4",
  running_here: true,
  uptime_secs: 4 * 86_400,
  had_peer_percent: 99,
  votes_signed: 33,
  reachable: true,
  next_seq: 2,
};

async function show(s: HelperSetup) {
  h.setup = s;
  render(<HelperRun />);
  await act(async () => undefined);
}

beforeEach(() => {
  h.calls.length = 0;
});

describe("Run a helper node", () => {
  it("states the always-on expectation and leaves the commission for the operator", async () => {
    await show(setup());
    expect(screen.getByText(t.alwaysOn("100"))).toBeInTheDocument();
    const commission = screen.getByLabelText(t.commissionLabel, { exact: false }) as HTMLInputElement;
    expect(commission.value).toBe("");
    expect(screen.getByText(t.commissionHint)).toBeInTheDocument();
    expect(screen.getByText(t.noFee)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t.step1 })).toBeInTheDocument();
  });

  it("warns before step 1 when other nodes can't reach this computer", async () => {
    await show(setup({ reachability: { accepting: true, reachable: false, port: 29333, firewall_rule: false } }));
    expect(screen.getByRole("alert")).toHaveTextContent(t.unreachable);
  });

  it("on mainnet before helpers open, says when and offers nothing to register", async () => {
    await show(
      setup({
        available: false,
        reason: "Helper nodes open at block 20160.",
        opens_at: 20_160,
        opens_in_secs: 3 * 86_400,
      }),
    );
    expect(screen.getByRole("status")).toHaveTextContent("20160");
    expect(screen.queryByRole("button", { name: t.step1 })).toBeNull();
    expect(screen.queryByLabelText(t.commissionLabel, { exact: false })).toBeNull();
  });

  it("shows the dashboard with verified figures apart from reported ones", async () => {
    await show(setup({ mine: registered }));
    const tile = (label: string) => screen.getByText(label).closest(".stat") as HTMLElement;
    expect(within(tile(t.delegations)).getByText(t.verified)).toBeInTheDocument();
    expect(within(tile(t.votes)).getByText(t.votesValue(33, 40))).toBeInTheDocument();
    expect(within(tile(t.earned)).getByText("8.4 KSTD")).toBeInTheDocument();
    expect(within(tile(t.uptime)).getByText(t.reported)).toBeInTheDocument();
    expect(within(tile(t.hadPeer)).getByText(t.reported)).toBeInTheDocument();
    expect(screen.getByText(t.runningHere)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t.retire })).toBeInTheDocument();
    expect(screen.getByText(t.commissionRule)).toBeInTheDocument();
  });

  it("never shows anything but the public key", async () => {
    await show(setup({ mine: registered }));
    // The page's data has no field a secret could ride in.
    expect(Object.keys(registered)).not.toContain("secret");
    expect(document.body.textContent).not.toMatch(/[0-9a-f]{64}(?![0-9a-f])/);
  });
});
