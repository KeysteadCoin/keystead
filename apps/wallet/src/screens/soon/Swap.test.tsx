// Swap: two methods, each with its custody badge and line, each on its own
// switch. The self-custody method's own screens are tested in
// screens/swap/SelfSwap.test.tsx.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { Swap, swapLive } from "./Swap";

// The market method on a test network asks the market; the self-custody
// method, where hash locks are on, asks for the board, swaps and hold.
const api = vi.hoisted(() => ({
  swapBoard: vi.fn(),
  swaps: vi.fn(),
  swapHold: vi.fn(),
  swapDetail: vi.fn(),
  postSwapOffer: vi.fn(),
  withdrawSwapOffer: vi.fn(),
  acceptSwapOffer: vi.fn(),
  confirmSwapAccept: vi.fn(),
  marketInfo: vi.fn(),
  markets: vi.fn(),
  marketBalances: vi.fn(),
  previewTrade: vi.fn(),
  marketBook: vi.fn(),
  marketOpening: vi.fn(),
  myOrders: vi.fn(),
  confirmTrade: vi.fn(),
}));
vi.mock("../../api", () => ({ api, errorText: (e: unknown) => String(e) }));

const SELF = ["swapBoard", "swaps", "swapHold"] as const;

beforeEach(() => {
  for (const f of Object.values(api)) f.mockReset();
  api.swapBoard.mockResolvedValue({ available: true, note: null, problem: null, fee: "0.01", offers: [], mine: null });
  api.swaps.mockResolvedValue([]);
  api.swapHold.mockResolvedValue(null);
});

const methods = () => within(screen.getByRole("group", { name: "How to swap" }));

describe("Swap", () => {
  it("offers both methods, each badged, with self-custody chosen first", () => {
    render(<Swap swapsLive marketOpen={false} go={() => undefined} />);
    const self = methods().getByRole("button", { name: /Self-custody swap/ });
    const market = methods().getByRole("button", { name: /Market swap/ });
    expect(self).toHaveAttribute("aria-pressed", "true");
    expect(market).toHaveAttribute("aria-pressed", "false");
    expect(self).toHaveTextContent("Self-custody");
    expect(self).toHaveTextContent("Keystead never holds your coins.");
    expect(market).toHaveTextContent("Custodial");
    expect(market).toHaveTextContent("Keystead holds your coins in the market until you withdraw them.");
    expect(screen.getByText("Instantly convert one coin for another.")).toBeVisible();
  });

  it("self-custody, where hash locks are on, is the real flow: offers and the user's swaps; not Coming soon", async () => {
    render(<Swap swapsLive marketOpen={false} go={() => undefined} />);
    expect(await screen.findByRole("button", { name: "Browse offers" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Post an offer" })).toBeVisible();
    expect(await screen.findByText(/No swaps yet/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Review trade" })).toBeNull();
    expect(screen.queryByText("Coming soon")).toBeNull();
    for (const f of SELF) expect(api[f]).toHaveBeenCalled();
  });

  it("self-custody where hash locks are off (mainnet) says it isn't on here yet, and asks nothing", () => {
    render(<Swap swapsLive={false} marketOpen={false} go={() => undefined} />);
    expect(screen.getByRole("note")).toHaveTextContent(/aren't switched on for this network yet/);
    expect(screen.getByText("Coming soon")).toBeVisible();
    for (const f of Object.values(api)) expect(f).not.toHaveBeenCalled();
  });

  it("the market method is the swap box, on the market's switch, never the hash locks'", async () => {
    const user = userEvent.setup();
    // Hash locks off, market closed: still the market's preview, not hidden.
    render(<Swap swapsLive={false} marketOpen={false} go={() => undefined} />);
    await user.click(methods().getByRole("button", { name: /Market swap/ }));
    expect(screen.getByRole("note")).toHaveTextContent(/Preview\..*nothing can be traded/);
    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
    for (const f of Object.values(api)) expect(f).not.toHaveBeenCalled();
  });

  it("is live in the sidebar once a method is", () => {
    expect(swapLive(true, false)).toBe(true);
    expect(swapLive(false, false)).toBe(false);
    expect(swapLive(false, true)).toBe(true);
  });
});
