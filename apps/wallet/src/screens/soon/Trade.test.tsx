// The Trade preview: both modes say it isn't open, every trade and order
// action is disabled, and choosing coins and markets works locally.
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MarketBook, MarketInfo, MarketOrder, MarketRow, OpeningWindow, TradePreview } from "../../api";
import { MarketSwap, Trade } from "./Trade";

// The test market's commands (api.ts, trade.rs), with plausible replies.
const market = vi.hoisted(() => ({
  marketInfo: vi.fn(),
  markets: vi.fn(),
  marketBalances: vi.fn(),
  previewTrade: vi.fn(),
  marketBook: vi.fn(),
  marketOpening: vi.fn(),
  myOrders: vi.fn(),
  // Never called from the screen: its buttons stay disabled.
  confirmTrade: vi.fn(),
  previewOrder: vi.fn(),
  confirmOrder: vi.fn(),
  cancelOrder: vi.fn(),
}));
vi.mock("../../api", () => ({ api: market }));

const INFO: MarketInfo = { fee_rate: "0.004", pool_fee_rate: "0.003", protocol_fee_rate: "0.001", test_market: true };
const ROWS: MarketRow[] = [
  { base: "KSTD", quote: "BTC", trading: true, price: "0.0000007896", reserve_base: "110000", reserve_quote: "0.0868", depth_usd: "11000.00" },
  { base: "KSTD", quote: "USDC", trading: true, price: "0.05", reserve_base: "110000", reserve_quote: "5500", depth_usd: "11000.00" },
  { base: "KSTD", quote: "XMR", trading: false, price: null, reserve_base: "0", reserve_quote: "0", depth_usd: "0.00" },
];
const PREVIEW = (from: string, to: string, amount: string): TradePreview => ({
  id: 1,
  route: [from, to],
  pay: amount,
  pay_coin: from,
  receive: "7600.12345678",
  receive_coin: to,
  minimum: "7524.12",
  rate: "1266666.6",
  fees: [{ pool: "KSTD/BTC", fee: "0.000024", coin: from }],
  price_impact_pct: "4.20",
  impact_warning: true,
  sentence: "You pay …",
});
const BOOK: MarketBook = {
  asks: [{ price: "0.00000081", total: "500" }],
  bids: [{ price: "0.00000075", total: "1200" }],
};
const OPENING: OpeningWindow[] = [
  {
    market: "KSTD/XMR",
    open_height: 2016,
    kstd: "30000",
    other: "5.55",
    other_coin: "XMR",
    price: "0.000185",
    depositors_kstd: 3,
    depositors_other: 3,
    depositors_needed: 10,
  },
];
const ORDERS: MarketOrder[] = [];

beforeEach(() => {
  for (const f of Object.values(market)) f.mockReset();
  market.marketInfo.mockResolvedValue(INFO);
  market.markets.mockResolvedValue(ROWS);
  market.marketBalances.mockResolvedValue([
    { coin: "KSTD", balance: "10000", usd: "0.05" },
    { coin: "BTC", balance: "0.00600154", usd: "63317.00" },
    { coin: "ETH", balance: "0", usd: "3351.00" },
    { coin: "XMR", balance: "0", usd: "162.00" },
    { coin: "LTC", balance: "0", usd: "68.00" },
    { coin: "DOGE", balance: "0", usd: "0.11" },
    { coin: "USDC", balance: "100", usd: "1.00" },
  ]);
  market.previewTrade.mockImplementation((from: string, to: string, amount: string) => Promise.resolve(PREVIEW(from, to, amount)));
  market.marketBook.mockResolvedValue(BOOK);
  market.marketOpening.mockResolvedValue(OPENING);
  market.myOrders.mockResolvedValue(ORDERS);
});

const neverActs = () => {
  for (const f of [market.confirmTrade, market.previewOrder, market.confirmOrder, market.cancelOrder]) {
    expect(f).not.toHaveBeenCalled();
  }
};

describe("Trade on a test network (the test market)", () => {
  it("quotes from previewTrade, shows the test balance and the opening window, and can't trade", async () => {
    const user = userEvent.setup();
    render(<MarketSwap go={() => undefined} testMarket />);
    // The first amount is capped at the test balance, rounded down.
    expect(await screen.findByText(/test balance 0\.006001 BTC/)).toBeVisible();
    expect(await screen.findByLabelText("You get about 7,600 KSTD")).toBeVisible();
    expect(market.previewTrade).toHaveBeenLastCalledWith("BTC", "KSTD", "0.006001", 100);
    expect(screen.getByText("1 BTC = 1,266,666.6 KSTD")).toBeVisible();
    expect(screen.getByText("0.40% (0.000024 BTC)")).toBeVisible();
    expect(screen.getByText("4.20%")).toHaveClass("stat-neg");
    // The minimum is never rounded up.
    expect(screen.getByText("7,524 KSTD")).toBeVisible();
    // No dollar value of the trade from the test market: a dash, not the sample.
    expect(screen.getByText(/^– · test balance/)).toBeVisible();
    expect(screen.getByText("3 markets · fees 0.40% per pool hop")).toBeVisible();
    const box = screen.getByLabelText("Market");
    expect(box).toHaveTextContent("KSTD / BTC");
    expect(box).toHaveTextContent("0.0000007896 BTC");
    expect(box).toHaveTextContent("Pool depth$11,000");
    expect(box).toHaveTextContent("24h change–");
    expect(box).toHaveTextContent("24h volume–");

    // KSTD/XMR is still in its opening window: its price is the window's.
    await user.click(within(screen.getByRole("group", { name: "Pay with" })).getByRole("button", { name: "XMR" }));
    expect(box).toHaveTextContent("KSTD / XMR");
    expect(box).toHaveTextContent("0.0001850 XMR");
    expect(market.marketOpening).toHaveBeenCalled();

    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
    neverActs();
  });

  it("asks for a quote only once typing settles, and drops a failed one to dashes", async () => {
    const user = userEvent.setup();
    render(<MarketSwap go={() => undefined} testMarket />);
    await screen.findByLabelText("You get about 7,600 KSTD");
    const input = screen.getByRole("textbox");
    await user.clear(input);
    await user.type(input, "0.0025");
    await waitFor(() => expect(market.previewTrade).toHaveBeenLastCalledWith("BTC", "KSTD", "0.0025", 100));
    const asked = market.previewTrade.mock.calls.map((c) => c[2]);
    expect(asked).not.toContain("0.002");

    market.previewTrade.mockRejectedValue("You don't have enough BTC in the test market.");
    await user.clear(input);
    await user.type(input, "5");
    await waitFor(() => expect(market.previewTrade).toHaveBeenLastCalledWith("BTC", "KSTD", "5", 100));
    expect(await screen.findByLabelText("You get about – KSTD")).toBeVisible();
    expect(screen.getByText("1 BTC = – KSTD")).toBeVisible();
    neverActs();
  });

  it("Trade shows the book from marketBook, and no order can be placed", async () => {
    render(<Trade testMarket />);
    expect(await screen.findByText("0.0000008100")).toBeVisible();
    expect(market.marketBook).toHaveBeenCalledWith("KSTD/BTC");
    expect(screen.getByText("500.00")).toBeVisible();
    expect(screen.getByText("0.0000007500")).toBeVisible();
    // No trades or candles in the test market: dashes, never the sample.
    expect(screen.getByText("Buyers –")).toBeVisible();
    expect(screen.getByText(/Low – · High –/)).toBeVisible();
    expect(screen.getByRole("tab", { name: "Open orders (0)" })).toBeVisible();
    const markets = within(screen.getByRole("group", { name: "Markets" }));
    expect(markets.getAllByRole("button")).toHaveLength(3);
    expect(screen.getAllByRole("button", { name: "Buy KSTD" }).filter((b) => b.hasAttribute("disabled"))).toHaveLength(1);
    neverActs();
  });

  it("shows dashes, not the sample, when the test market can't be reached", async () => {
    for (const f of Object.values(market)) f.mockRejectedValue("The test market runs on test networks only.");
    render(<MarketSwap go={() => undefined} testMarket />);
    await waitFor(() => expect(market.marketBalances).toHaveBeenCalled());
    expect(await screen.findByText(/test balance – BTC/)).toBeVisible();
    expect(screen.getByText("0 markets · fees – per pool hop")).toBeVisible();
    expect(screen.queryByText(/63,317|0\.038100/)).toBeNull();
    neverActs();
  });
});

describe("Trade preview", () => {
  it("on mainnet keeps the sample and asks the backend for nothing", () => {
    render(<MarketSwap go={() => undefined} />);
    expect(screen.getByText(/you have 0\.038100 BTC/)).toBeVisible();
    expect(screen.getByText("21 markets · fees 0.40% per pool hop")).toBeVisible();
    expect(screen.getByText("1 BTC = 527,641.67 KSTD")).toBeVisible();
    for (const f of Object.values(market)) expect(f).not.toHaveBeenCalled();
  });

  it("the market swap is a swap that can't be sent, with a link to Pools", async () => {
    const go = vi.fn();
    const user = userEvent.setup();
    render(<MarketSwap go={go} />);
    expect(screen.getByRole("note")).toHaveTextContent(/Preview\..*nothing can be traded/);
    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Open Pools" }));
    expect(go).toHaveBeenCalledWith("pools");
  });

  it("on test networks says the figures are a test market's, with test balances", () => {
    render(<MarketSwap go={() => undefined} testMarket />);
    expect(screen.getByRole("note")).toHaveTextContent(/made-up pools and test coins, not your wallet's coins/);
    expect(screen.getByText(/test balance/)).toBeVisible();
    expect(screen.queryByText(/you have/)).toBeNull();
    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
  });

  it("flips the direction of a swap", async () => {
    const user = userEvent.setup();
    render(<MarketSwap go={() => undefined} />);
    const pay = within(screen.getByRole("group", { name: "Pay with" }));
    const get = within(screen.getByRole("group", { name: "Get" }));
    expect(pay.getByRole("button", { name: "BTC" })).toHaveAttribute("aria-pressed", "true");
    expect(get.getByRole("button", { name: "KSTD" })).toHaveAttribute("aria-pressed", "true");
    expect(
      screen.getByText("Bitcoin you've just received can go into a trade once it has 3 confirmations, about 30 minutes."),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Swap direction" }));
    expect(pay.getByRole("button", { name: "KSTD" })).toHaveAttribute("aria-pressed", "true");
    expect(get.getByRole("button", { name: "BTC" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText(/^1 KSTD = /)).toBeVisible();
    // Only coins that wait for confirmations say so.
    expect(screen.queryByText(/can go into a trade once/)).toBeNull();
    // Picking the coin already on the other side swaps them.
    await user.click(pay.getByRole("button", { name: "BTC" }));
    expect(get.getByRole("button", { name: "KSTD" })).toHaveAttribute("aria-pressed", "true");
  });

  it("Trade is the order book only, marked custodial and coming soon; nothing can be placed or cancelled", async () => {
    const user = userEvent.setup();
    render(<Trade />);
    expect(screen.getByText("Coming soon")).toBeVisible();
    expect(screen.getByText("Custodial")).toBeVisible();
    expect(screen.getByText(/Keystead holds your coins there until you withdraw them/)).toBeVisible();
    // No swap box here any more: that is Swap's.
    expect(screen.queryByRole("button", { name: "Review trade" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Swap direction" })).toBeNull();
    expect(screen.getByRole("note")).toHaveTextContent("Preview.");
    expect(screen.getByRole("button", { name: "Buy KSTD", pressed: true })).toBeVisible();
    // The order panel's own action, whatever the order type.
    const actions = () => screen.getAllByRole("button").filter((b) => b.hasAttribute("disabled"));
    expect(actions().map((b) => b.textContent)).toContain("Buy KSTD");
    await user.click(screen.getByRole("tab", { name: "Limit" }));
    expect(screen.getByRole("button", { name: "Place limit order" })).toBeDisabled();
    await user.click(screen.getByRole("tab", { name: "Stop-loss" }));
    expect(screen.getByRole("button", { name: "Place stop-loss" })).toBeDisabled();
    await user.click(screen.getByRole("tab", { name: "Open orders (2)" }));
    for (const b of screen.getAllByRole("button", { name: "Cancel" })) expect(b).toBeDisabled();
    await user.click(screen.getByRole("tab", { name: "Your history" }));
    expect(screen.getByRole("button", { name: "Export for taxes (CSV)" })).toBeDisabled();
    await user.click(screen.getByRole("tab", { name: "Your pools" }));
    expect(screen.getByRole("button", { name: "Withdraw" })).toBeDisabled();
  });

  it("switches markets from the list and filters it", async () => {
    const user = userEvent.setup();
    render(<Trade />);
    const markets = within(screen.getByRole("group", { name: "Markets" }));
    await user.click(markets.getByRole("button", { name: /XMR\/USDC/ }));
    expect(within(screen.getByRole("group", { name: "Buy or sell" })).getByRole("button", { name: "Buy XMR" })).toBeVisible();
    expect(screen.getByLabelText("Market").textContent).toMatch(/XMR \/ USDC/);
    await user.click(within(screen.getByRole("group", { name: "Show markets with" })).getByRole("button", { name: "DOGE" }));
    expect(markets.queryByRole("button", { name: /KSTD\/BTC/ })).toBeNull();
    expect(markets.getByRole("button", { name: /DOGE\/USDC/ })).toBeVisible();
  });
});
