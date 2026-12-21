// KeyPay: the till adds up and prices nothing itself (Rust does), offers
// only the coins it can take, shows the sale's own code, and says Paid
// only when Rust does.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { KeypaySale } from "../../api";
import { KeyPay } from "./KeyPay";

const till = vi.hoisted(() => ({
  totals: [] as string[][],
  charged: [] as [string, string][],
  cancelled: [] as number[],
  ltcOn: false,
  chargeError: null as string | null,
  state: "waiting" as KeypaySale["state"],
  /** A sale whose state differs from the rest (one replaced earlier). */
  paidId: null as number | null,
  saleError: null as string | null,
  polled: 0,
}));

vi.mock("../../api", () => {
  const sale = (id: number, coin: "BTC" | "LTC"): KeypaySale => ({
    id,
    coin,
    coin_name: coin === "BTC" ? "Bitcoin" : "Litecoin",
    address: "bcrt1qsale",
    uri: "bitcoin:bcrt1qsale?amount=0.00016417",
    qr: [[true, false], [false, true]],
    amount: "0.00016417",
    usd: "9.85",
    price_usd: "60000.00",
    hold_left: 598,
    state: till.state,
    state_words: till.state === "paid" ? "Paid · in 1 block" : "Waiting for payment…",
    received: "0",
    spend_words: till.state === "paid" ? "It can be spent from this wallet after 2 more blocks, about 20 minutes." : "",
  });
  return {
    errorText: (e: unknown) => String(e),
    api: {
      // Rust adds up; the mock only records what it was asked.
      keypayTotal: (lines: string[]) => {
        till.totals.push(lines);
        return Promise.resolve(lines.length === 0 ? "0.00" : lines.length === 1 ? lines[0] : "9.85");
      },
      keypayCharge: (total: string, coin: "BTC" | "LTC") => {
        till.charged.push([total, coin]);
        return till.chargeError ? Promise.reject(till.chargeError) : Promise.resolve(sale(till.charged.length, coin));
      },
      keypaySale: (id: number) => {
        till.polled += 1;
        if (till.saleError) return Promise.reject(till.saleError);
        if (id === till.paidId) return Promise.resolve({ ...sale(id, "BTC"), state: "paid", state_words: "Paid · in 1 block" });
        return Promise.resolve(sale(id, "BTC"));
      },
      keypayCancel: (id: number) => {
        till.cancelled.push(id);
        return Promise.resolve({ ...sale(id, "BTC"), state: "cancelled" });
      },
      btcStatus: () => Promise.resolve({ running: true }),
      ltcStatus: () => Promise.resolve({ running: till.ltcOn }),
    },
  };
});

beforeEach(() => {
  Object.assign(till, {
    totals: [],
    charged: [],
    cancelled: [],
    ltcOn: false,
    chargeError: null,
    state: "waiting",
    paidId: null,
    saleError: null,
    polled: 0,
  });
});

async function orderOf985(user: ReturnType<typeof userEvent.setup>, fresh = true) {
  if (fresh) render(<KeyPay advanced />);
  expect(screen.queryByText("Coming soon")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Open the till" }));
  for (const k of ["5", "1", "0"]) await user.click(screen.getByRole("button", { name: k }));
  expect(screen.getByText("$5.10")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Add $5.10 to the order" }));
  for (const k of ["4", "7", "5"]) await user.click(screen.getByRole("button", { name: k }));
  await user.click(screen.getByRole("button", { name: "Add $4.75 to the order" }));
  expect(till.totals.at(-1)).toEqual(["5.10", "4.75"]);
  await user.click(await screen.findByRole("button", { name: "Charge $9.85" }));
}

describe("KeyPay", () => {
  it("prices the sale in the coin the customer picks, and says Paid only when Rust does", async () => {
    const user = userEvent.setup();
    render(<KeyPay advanced />);
    expect(screen.getByText(/one till per recovery phrase/)).toBeVisible();
    await orderOf985(user, false);
    expect(screen.getByText("Amount due")).toBeVisible();
    const coins = within(screen.getByRole("group", { name: "Pay with" }));
    // No dollar price for KSTD yet; SOL can't tell sales apart; LTC is off.
    expect(coins.getByRole("button", { name: /Keystead · once it has a price/ })).toBeDisabled();
    expect(coins.getByRole("button", { name: /Solana · later/ })).toBeDisabled();
    expect(coins.getByRole("button", { name: /Litecoin · off in Settings/ })).toBeDisabled();
    await user.click(coins.getByRole("button", { name: /Bitcoin/ }));
    expect(till.charged).toEqual([["9.85", "BTC"]]);
    expect(await screen.findByText("0.00016417 BTC")).toBeVisible();
    expect(screen.getByRole("img", { name: "Payment code to scan with any Bitcoin wallet" })).toBeVisible();
    expect(screen.getByText("9:58")).toBeVisible();
    expect(screen.getByRole("status")).toHaveTextContent("Waiting for payment…");
    expect(screen.queryByText("Thank you!")).toBeNull();

    till.state = "paid";
    expect(await screen.findByText("Thank you!", {}, { timeout: 5000 })).toBeVisible();
    expect(screen.getByText("Paid $9.85 in Bitcoin")).toBeVisible();
    // One block can still be undone: the till says how deep.
    expect(screen.getByRole("status")).toHaveTextContent("Paid · in 1 block");
    expect(screen.getByText(/after 2 more blocks/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "New sale" }));
    expect(await screen.findByText("Type an amount to start a sale.")).toBeVisible();
    expect(till.cancelled).toEqual([]);
  });

  it("cancels a sale it leaves, and says why a coin can't be priced", async () => {
    const user = userEvent.setup();
    till.ltcOn = true;
    await orderOf985(user);
    const coins = within(screen.getByRole("group", { name: "Pay with" }));
    await user.click(coins.getByRole("button", { name: /Bitcoin/ }));
    await screen.findByText("0.00016417 BTC");
    // Switching coin: the Bitcoin sale is cancelled, a Litecoin one made.
    await user.click(coins.getByRole("button", { name: /Litecoin/ }));
    expect(till.cancelled).toEqual([1]);
    expect(till.charged.at(-1)).toEqual(["9.85", "LTC"]);
    await user.click(screen.getByRole("button", { name: "Cancel sale" }));
    expect(till.cancelled).toEqual([1, 2]);
    expect(await screen.findByRole("button", { name: "Charge $9.85" })).toBeVisible();

    till.chargeError = "There's no current Bitcoin price, so this sale can't be priced.";
    await user.click(screen.getByRole("button", { name: "Charge $9.85" }));
    await user.click(within(screen.getByRole("group", { name: "Pay with" })).getByRole("button", { name: /Bitcoin/ }));
    expect(await screen.findByText(/no current Bitcoin price/)).toBeVisible();
    expect(screen.queryByRole("img", { name: /Payment code/ })).toBeNull();
  });

  it("still watches a sale it replaced, and shows Paid if that one is paid", async () => {
    const user = userEvent.setup();
    till.ltcOn = true;
    await orderOf985(user);
    const coins = within(screen.getByRole("group", { name: "Pay with" }));
    await user.click(coins.getByRole("button", { name: /Bitcoin/ }));
    await screen.findByText("0.00016417 BTC");
    await user.click(coins.getByRole("button", { name: /Litecoin/ }));
    expect(till.cancelled).toEqual([1]);
    // The customer had already paid the Bitcoin sale; its block comes now.
    till.paidId = 1;
    expect(await screen.findByText("Thank you!", {}, { timeout: 5000 })).toBeVisible();
    expect(screen.getByText("Paid $9.85 in Bitcoin")).toBeVisible();
  });

  it("stops asking when a sale can't be read", async () => {
    const user = userEvent.setup();
    await orderOf985(user);
    await user.click(within(screen.getByRole("group", { name: "Pay with" })).getByRole("button", { name: /Bitcoin/ }));
    await screen.findByText("0.00016417 BTC");
    till.saleError = "That sale isn't kept any more.";
    expect(await screen.findByText("That sale isn't kept any more.", {}, { timeout: 5000 })).toBeVisible();
    const after = till.polled;
    await new Promise((r) => setTimeout(r, 3500));
    expect(till.polled).toBe(after);
  }, 15000);
});
