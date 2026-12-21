// The self-custody swap's screens on a mocked backend: the board read from
// the viewer's side, posting, review → start → progress for a taker, the
// maker's confirm, and progress shown honestly (status and deadline as Rust
// words them, keep-open while open, "Needs attention" when lost).
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MyOffer, SwapBoardView, SwapItem, SwapOfferItem } from "../../api";
import { SelfSwap } from "./SelfSwap";
import { SwapProgress } from "./SwapProgress";
import { parseUnits, rateText } from "./amounts";

const api = vi.hoisted(() => ({
  swapBoard: vi.fn(),
  swaps: vi.fn(),
  swapHold: vi.fn(),
  swapDetail: vi.fn(),
  postSwapOffer: vi.fn(),
  withdrawSwapOffer: vi.fn(),
  acceptSwapOffer: vi.fn(),
  confirmSwapAccept: vi.fn(),
}));
vi.mock("../../api", () => ({ api, errorText: (e: unknown) => String(e) }));

const offer = (o: Partial<SwapOfferItem>): SwapOfferItem => ({
  id: "a1",
  coin: "BTC",
  maker_gives_kstd: true,
  you_get: "KSTD",
  you_get_amount: "100.00000000",
  you_pay: "BTC",
  you_pay_amount: "0.00214000",
  rate: "1 KSTD = 0.00002140 BTC",
  expires: "in 22 hours",
  expires_at: 1_800_000_000,
  maker: "9fa1b2c3d4e5",
  online: true,
  mine: false,
  can_accept: true,
  why_not: null,
  ...o,
});

const OFFLINE = "Its maker's wallet isn't online, so the swap couldn't start. Try again later.";

const OFFERS = [
  offer({}),
  offer({ id: "a2", maker: "5c1d2e3f4a5b", you_get_amount: "1000.00000000", online: false, can_accept: false, why_not: OFFLINE }),
  offer({
    id: "b1",
    coin: "LTC",
    maker_gives_kstd: false,
    you_get: "LTC",
    you_get_amount: "10.50000000",
    you_pay: "KSTD",
    you_pay_amount: "500.00000000",
    rate: "1 KSTD = 0.02100000 LTC",
    maker: "2b7c8d9e0f1a",
  }),
];

const board = (b: Partial<SwapBoardView> = {}): SwapBoardView => ({
  available: true,
  note: null,
  problem: null,
  fee: "0.01",
  offers: OFFERS,
  mine: null,
  ...b,
});

const swap = (s: Partial<SwapItem> = {}): SwapItem => ({
  counter: 7,
  role: "taker",
  give: "BTC",
  give_amount: "0.00214000",
  get: "KSTD",
  get_amount: "100.00000000",
  state: "open",
  status: "Waiting for the other person to lock their KSTD",
  deadline: "Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)",
  act_by: null,
  restored: false,
  problem: null,
  created: 1_790_000_000,
  ...s,
});

beforeEach(() => {
  for (const f of Object.values(api)) f.mockReset();
  api.swapBoard.mockResolvedValue(board());
  api.swaps.mockResolvedValue([]);
  api.swapHold.mockResolvedValue(null);
  api.swapDetail.mockImplementation((counter: number) => Promise.resolve(swap({ counter })));
});

afterEach(() => {
  vi.useRealTimers();
});

const offersList = () => within(screen.getByRole("list", { name: "Offers" }));

describe("the offers board", () => {
  it("reads each offer from the viewer's side, and Accept is off for an offline maker with Rust's reason", async () => {
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Browse offers" }));
    expect(screen.getByRole("heading", { name: "Swap offers" })).toBeVisible();
    // Buy KSTD first: the offers whose maker gives KSTD.
    const rows = offersList().getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    const [first, offline] = rows;
    expect(first).toHaveTextContent("Get 100.00000000 KSTD");
    expect(first).toHaveTextContent("You pay 0.00214000 BTC");
    expect(first).toHaveTextContent("1 KSTD = 0.00002140 BTC");
    expect(first).toHaveTextContent("ends in 22 hours");
    expect(first).toHaveTextContent("Offer key 9fa1b2c3d4e5");
    // Online or offline in words, not by colour alone.
    expect(within(first).getByText("Online")).toBeVisible();
    expect(within(offline).getByText("Offline")).toBeVisible();
    expect(within(first).getByRole("button", { name: "Accept: get 100.00000000 KSTD" })).toBeEnabled();
    const off = within(offline).getByRole("button", { name: "Accept: get 1000.00000000 KSTD" });
    expect(off).toBeDisabled();
    expect(off).toHaveAccessibleDescription(OFFLINE);
    expect(within(offline).getByText(OFFLINE)).toBeVisible();
  });

  it("switches to Sell KSTD and filters by coin", async () => {
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Browse offers" }));
    await user.click(within(screen.getByRole("group", { name: "What do you want to do?" })).getByRole("button", { name: "Sell KSTD" }));
    const rows = offersList().getAllByRole("listitem");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveTextContent("Get 10.50000000 LTC");
    expect(rows[0]).toHaveTextContent("You pay 500.00000000 KSTD");
    await user.click(within(screen.getByRole("group", { name: "Swap with" })).getByRole("button", { name: "BTC" }));
    expect(screen.getByText(/No offers like this right now/)).toBeVisible();
  });

  it("shows the board's note where it can't be used, and its problem", async () => {
    api.swapBoard.mockResolvedValue(
      board({ available: false, note: "Swaps need Bitcoin turned on.", problem: "The relays couldn't be reached.", offers: [] }),
    );
    render(<SelfSwap />);
    expect(await screen.findByText("Swaps need Bitcoin turned on.")).toBeVisible();
    expect(screen.getByText("The relays couldn't be reached.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Browse offers" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Post an offer" })).toBeDisabled();
  });

  it("asks for the board again every 5 seconds, and stops once it's gone", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: false });
    const { unmount } = render(<SelfSwap />);
    await act(async () => {});
    const first = api.swapBoard.mock.calls.length;
    expect(first).toBe(1);
    await act(async () => {
      vi.advanceTimersByTime(5_000);
    });
    expect(api.swapBoard.mock.calls.length).toBe(2);
    unmount();
    await act(async () => {
      vi.advanceTimersByTime(30_000);
    });
    expect(api.swapBoard.mock.calls.length).toBe(2);
  });
});

describe("posting an offer", () => {
  it("sends the draft as typed, shows the fee and rate, and shows Rust's error as it is", async () => {
    api.postSwapOffer.mockRejectedValue("Litecoin swaps come in a later update of Keystead.");
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Post an offer" }));
    expect(screen.getByText("Posting costs 0.01 KSTD, paid to the Keystead dev fund. It isn't refunded.")).toBeVisible();
    expect(screen.getByText(/One offer per wallet at a time/)).toBeVisible();
    // Never XMR.
    expect(screen.queryByRole("button", { name: "XMR" })).toBeNull();
    await user.click(within(screen.getByRole("group", { name: "I want to" })).getByRole("button", { name: "Buy KSTD" }));
    await user.click(within(screen.getByRole("group", { name: "Coin" })).getByRole("button", { name: "LTC" }));
    await user.type(screen.getByLabelText(/KSTD amount/), "500");
    await user.type(screen.getByLabelText(/LTC amount/), "10.5");
    expect(screen.getByText("Rate: 1 KSTD = 0.02100000 LTC")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "3 days" }));
    expect(screen.getByLabelText(/Hours/)).toHaveValue("72");
    await user.click(screen.getByRole("button", { name: "Post the offer · pay 0.01 KSTD" }));
    expect(api.postSwapOffer).toHaveBeenCalledWith({
      sell_kstd: false,
      coin: "ltc",
      kstd_amount: "500",
      coin_amount: "10.5",
      hours: 72,
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("Litecoin swaps come in a later update of Keystead.");
  });

  it("checks the amounts and hours before asking Rust", async () => {
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Post an offer" }));
    await user.type(screen.getByLabelText(/KSTD amount/), "abc");
    await user.type(screen.getByLabelText(/BTC amount/), "0.001");
    await user.click(screen.getByRole("button", { name: "Post the offer · pay 0.01 KSTD" }));
    expect(screen.getByRole("alert")).toHaveTextContent(/Enter both amounts/);
    await user.clear(screen.getByLabelText(/KSTD amount/));
    await user.type(screen.getByLabelText(/KSTD amount/), "100");
    await user.clear(screen.getByLabelText(/Hours/));
    await user.type(screen.getByLabelText(/Hours/), "200");
    await user.click(screen.getByRole("button", { name: "Post the offer · pay 0.01 KSTD" }));
    expect(screen.getByRole("alert")).toHaveTextContent(/1 hour to 168 hours/);
    expect(api.postSwapOffer).not.toHaveBeenCalled();
  });

  it("allows one live offer: Post is off while the user's offer is up", async () => {
    const mine: MyOffer = { state: "paying", status: "Paying the posting fee.", offer: null, accepts: [], problem: null };
    api.swapBoard.mockResolvedValue(board({ mine }));
    render(<SelfSwap />);
    expect(await screen.findByText("Paying the posting fee.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Post an offer" })).toBeDisabled();
    expect(screen.getByText(/one offer at a time/)).toBeVisible();
  });
});

describe("review and start (taker)", () => {
  it("shows the terms, both refund waits and keep-open; Confirm starts the swap and opens its progress", async () => {
    api.acceptSwapOffer.mockResolvedValue(swap());
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Browse offers" }));
    await user.click(screen.getByRole("button", { name: "Accept: get 100.00000000 KSTD" }));
    expect(screen.getByRole("heading", { name: "Review and start" })).toBeVisible();
    expect(screen.getByText(/taking the offer from 9fa1b2c3d4e5/)).toBeVisible();
    expect(screen.getByText("0.00214000 BTC")).toBeVisible();
    expect(screen.getByText("100.00000000 KSTD")).toBeVisible();
    // The taker locks second: theirs refunds after 11 hours, the maker's 24.
    expect(screen.getByText("If it doesn't finish, yours comes back").nextSibling).toHaveTextContent("about 11 hours");
    expect(screen.getByText("Theirs goes back to them").nextSibling).toHaveTextContent("about 24 hours");
    expect(screen.getByText(/comes back to you automatically/)).toBeVisible();
    expect(screen.getByText(/Keep Keystead open until the swap says Done/)).toBeVisible();
    expect(screen.getByRole("heading", { name: "What happens next" })).toBeVisible();
    expect(api.acceptSwapOffer).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Confirm and start swap" }));
    expect(api.acceptSwapOffer).toHaveBeenCalledWith("a1");
    expect(await screen.findByRole("heading", { name: "Swapping your BTC for KSTD" })).toBeVisible();
    expect(api.swapDetail).toHaveBeenCalledWith(7);
  });

  it("stays on the review with Rust's words when it isn't started", async () => {
    api.acceptSwapOffer.mockRejectedValue("You didn't approve it, so the swap wasn't started.");
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Browse offers" }));
    await user.click(screen.getByRole("button", { name: "Accept: get 100.00000000 KSTD" }));
    await user.click(screen.getByRole("button", { name: "Confirm and start swap" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("You didn't approve it, so the swap wasn't started.");
    expect(screen.getByRole("heading", { name: "Review and start" })).toBeVisible();
  });
});

describe("the user's own offer (maker)", () => {
  const BAD = "This accept's lock times don't match the offer. It can't be confirmed.";
  const posted: MyOffer = {
    state: "posted",
    status: "On the board. It ends in 2 days. Keep Keystead open so people can take it.",
    offer: offer({ mine: true, can_accept: false, why_not: "This is your own offer." }),
    accepts: [
      { id: "c1", at: 1, lapses: "in 8 minutes", ok: true, why_not: null },
      { id: "c2", at: 2, lapses: "in 3 minutes", ok: false, why_not: BAD },
    ],
    problem: null,
  };

  it("shows its status as Rust words it, its accepts, and confirming one locks the maker's coins", async () => {
    api.swapBoard.mockResolvedValue(board({ mine: posted }));
    const started = swap({ role: "maker", give: "KSTD", give_amount: "100.00000000", get: "BTC", get_amount: "0.00214000" });
    api.confirmSwapAccept.mockResolvedValue(started);
    api.swapDetail.mockResolvedValue(started);
    const user = userEvent.setup();
    render(<SelfSwap />);
    expect(await screen.findByText(posted.status)).toBeVisible();
    // From the maker's side: they give what a taker would get.
    expect(screen.getByText("You give 100.00000000 KSTD and get 0.00214000 BTC")).toBeVisible();
    expect(screen.getByRole("button", { name: "Take it off the board" })).toBeVisible();
    const accepts = within(screen.getByRole("list", { name: "People who accepted it" })).getAllByRole("listitem");
    expect(accepts).toHaveLength(2);
    expect(within(accepts[1]).getByText(BAD)).toBeVisible();
    expect(within(accepts[1]).queryByRole("button")).toBeNull();

    await user.click(within(accepts[0]).getByRole("button", { name: "Confirm" }));
    expect(screen.getByRole("heading", { name: "Someone accepted. Lock your KSTD" })).toBeVisible();
    expect(screen.getByText("If it doesn't finish, yours comes back").nextSibling).toHaveTextContent("about 24 hours");
    expect(api.confirmSwapAccept).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Confirm and lock 100.00000000 KSTD" }));
    expect(api.confirmSwapAccept).toHaveBeenCalledWith("c1");
    expect(await screen.findByRole("heading", { name: "Swapping your KSTD for BTC" })).toBeVisible();
  });

  it("takes the offer off the board only after a second yes", async () => {
    api.swapBoard.mockResolvedValue(board({ mine: posted }));
    api.withdrawSwapOffer.mockResolvedValue(undefined);
    const user = userEvent.setup();
    render(<SelfSwap />);
    await user.click(await screen.findByRole("button", { name: "Take it off the board" }));
    expect(screen.getByText(/The posting fee isn't refunded/)).toBeVisible();
    expect(api.withdrawSwapOffer).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Yes, take it off" }));
    expect(api.withdrawSwapOffer).toHaveBeenCalledTimes(1);
  });

  it("has no Withdraw once the offer is no longer up", async () => {
    api.swapBoard.mockResolvedValue(
      board({ mine: { ...posted, state: "started", status: "Someone took it and the swap has started.", accepts: [] } }),
    );
    render(<SelfSwap />);
    expect(await screen.findByText("Someone took it and the swap has started.")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Take it off the board" })).toBeNull();
    expect(screen.queryByRole("list", { name: "People who accepted it" })).toBeNull();
  });
});

describe("the user's swaps", () => {
  it("shows the keep-open hold while a swap is open, and a swap opens its progress", async () => {
    api.swapHold.mockResolvedValue({ open: 1, until: "about 9:40 pm tomorrow (in 26 hours)" });
    api.swaps.mockResolvedValue([swap(), swap({ counter: 3, state: "swapped", status: "Done. You received 100 KSTD." })]);
    const user = userEvent.setup();
    render(<SelfSwap />);
    expect(
      await screen.findByText("A swap is in progress. Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)."),
    ).toBeVisible();
    const open = within(screen.getByRole("list", { name: "In progress" }));
    const past = within(screen.getByRole("list", { name: "Finished" }));
    expect(past.getByText("Done. You received 100 KSTD.")).toBeVisible();
    await user.click(open.getByRole("button", { name: /0\.00214000 BTC for 100\.00000000 KSTD/ }));
    expect(await screen.findByRole("heading", { name: "Swapping your BTC for KSTD" })).toBeVisible();
  });

  it("says 'until it finishes' plainly", async () => {
    api.swapHold.mockResolvedValue({ open: 2, until: "until it finishes" });
    render(<SelfSwap />);
    expect(await screen.findByText("2 swaps are in progress. Keep Keystead open until they finish.")).toBeVisible();
  });
});

describe("swap progress", () => {
  const ladder = () =>
    within(screen.getByRole("list", { name: "Steps of the swap" }))
      .getAllByRole("listitem")
      .map((li) => li.textContent ?? "");

  it("shows status and deadline as Rust words them, with the keep-open banner while open", async () => {
    render(<SwapProgress swap={swap()} onBack={() => undefined} />);
    expect(screen.getByText("Waiting for the other person to lock their KSTD")).toBeVisible();
    expect(screen.getByText("Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)")).toBeVisible();
    // Rust's deadline leads; under it only the risk, so it isn't said twice.
    expect(screen.getByText(/If Keystead is closed past that time, you can lose the coins you locked/)).toBeVisible();
    expect(screen.queryByText(/until the swap says Done/)).toBeNull();
    await act(async () => {});
  });

  it("orders the ladder by role: the maker locks first, the taker second", async () => {
    const { unmount } = render(<SwapProgress swap={swap()} onBack={() => undefined} />);
    await act(async () => {});
    const taker = ladder();
    expect(taker[0]).toMatch(/^.?Terms agreed/);
    expect(taker[1]).toMatch(/They locked their 100\.00000000 KSTD/);
    expect(taker[2]).toMatch(/You locked your 0\.00214000 BTC/);
    expect(taker[3]).toMatch(/Swapped/);
    // Only what `state` proves is marked done.
    expect(taker[0]).toMatch(/\(done\)/);
    expect(taker[1]).toMatch(/not yet, or under way/);
    unmount();

    const maker = swap({ role: "maker", give: "KSTD", give_amount: "100", get: "BTC", get_amount: "0.00214" });
    api.swapDetail.mockResolvedValue(maker);
    render(<SwapProgress swap={maker} onBack={() => undefined} />);
    await act(async () => {});
    const steps = ladder();
    expect(steps[1]).toMatch(/You locked your 100 KSTD/);
    expect(steps[2]).toMatch(/They locked their 0\.00214 BTC/);
  });

  it("marks every step done once swapped, without the keep-open banner", async () => {
    const done = swap({ state: "swapped", status: "Done. You received 100.00000000 KSTD.", deadline: null });
    api.swapDetail.mockResolvedValue(done);
    render(<SwapProgress swap={done} onBack={() => undefined} />);
    await act(async () => {});
    expect(ladder().every((s) => s.includes("(done)"))).toBe(true);
    expect(screen.queryByText(/Keep Keystead open until the swap says Done/)).toBeNull();
    expect(screen.getByText(/You can close Keystead/)).toBeVisible();
  });

  it("shows a lost swap honestly as Needs attention, with next steps and its problem", async () => {
    const lost = swap({
      state: "lost",
      status: "Ended without your BTC coming back.",
      deadline: null,
      problem: "The refund wasn't sent before the deadline.",
    });
    api.swapDetail.mockResolvedValue(lost);
    render(<SwapProgress swap={lost} onBack={() => undefined} />);
    await act(async () => {});
    expect(screen.getByText("Needs attention")).toBeVisible();
    expect(screen.getByText("This swap couldn't be completed safely")).toBeVisible();
    expect(screen.getByText(/keep Keystead open whenever a swap is in progress/)).toBeVisible();
    expect(screen.getByText(/same recovery words on another computer/)).toBeVisible();
    expect(screen.getByText(/Contact Keystead support/)).toBeVisible();
    expect(screen.getByText("The refund wasn't sent before the deadline.")).toBeVisible();
    expect(screen.getByText("Ended without your BTC coming back.")).toBeVisible();
    // The ladder never claims steps an ended swap may not have reached.
    expect(screen.queryByRole("list", { name: "Steps of the swap" })).toBeNull();
  });

  it("renders Rust's text as text, never as markup", async () => {
    const odd = swap({ status: "<b>bold</b>" });
    api.swapDetail.mockResolvedValue(odd);
    const { container } = render(<SwapProgress swap={odd} onBack={() => undefined} />);
    await act(async () => {});
    expect(screen.getByText("<b>bold</b>")).toBeVisible();
    expect(container.querySelector("b")).toBeNull();
  });
});

describe("amounts", () => {
  it("parses plain decimals to base units and works out the rate in integers", () => {
    expect(parseUnits("0.00214")).toBe(214_000n);
    expect(parseUnits("1")).toBe(100_000_000n);
    expect(parseUnits(".5")).toBe(50_000_000n);
    expect(parseUnits("0")).toBeNull();
    expect(parseUnits("1.123456789")).toBeNull();
    expect(parseUnits("1e5")).toBeNull();
    expect(parseUnits("-1")).toBeNull();
    expect(rateText("100", "0.00214", "BTC")).toBe("1 KSTD = 0.00002140 BTC");
    expect(rateText("", "0.00214", "BTC")).toBeNull();
  });
});
