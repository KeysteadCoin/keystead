// The Pools preview: marked coming soon, nothing can be added, withdrawn or
// checked, and the add-to-a-pool steps can be walked through on samples.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { Pools } from "./Pools";

describe("Pools preview", () => {
  for (const advanced of [false, true]) {
    it(`says it is coming soon and disables every money action (${advanced ? "Advanced" : "Simple"})`, () => {
      render(<Pools advanced={advanced} go={() => undefined} />);
      expect(screen.getByRole("heading", { level: 1, name: "Liquidity pools" })).toBeVisible();
      expect(screen.getByText("Coming soon")).toBeVisible();
      expect(screen.getByRole("note")).toHaveTextContent(/Preview\..*nothing can be added or withdrawn/);
      expect(screen.getByRole("button", { name: "Withdraw" })).toBeDisabled();
      expect(screen.getByRole("button", { name: "Verify my balance" })).toBeDisabled();
    });
  }

  it("walks through adding to a pool, and the last step can't add anything", async () => {
    const user = userEvent.setup();
    render(<Pools advanced go={() => undefined} />);
    await user.click(screen.getByRole("button", { name: "Add to ETH / BTC" }));
    const steps = within(screen.getByRole("group", { name: "Add to a pool" }));
    expect(steps.getByRole("button", { name: "ETH / BTC" })).toHaveAttribute("aria-pressed", "true");
    await user.click(steps.getByRole("button", { name: "Next" }));
    // An amount is needed, and no more than the wallet holds.
    await user.click(steps.getByRole("button", { name: "Next" }));
    expect(steps.getByRole("alert")).toHaveTextContent("Enter an amount first.");
    await user.type(steps.getByLabelText("Amount of ETH"), "5");
    await user.click(steps.getByRole("button", { name: "Next" }));
    expect(steps.getByRole("alert")).toHaveTextContent("You only have 0.185000 ETH.");
    await user.clear(steps.getByLabelText("Amount of ETH"));
    await user.type(steps.getByLabelText("Amount of ETH"), "0.1");
    await user.click(steps.getByRole("button", { name: /90 days/ }));
    await user.click(steps.getByRole("button", { name: "Next" }));
    expect(steps.getByRole("heading", { name: "Review" })).toBeVisible();
    expect(steps.getByText("90 days (1.5× share)")).toBeVisible();
    expect(steps.getByRole("button", { name: "Add to pool" })).toBeDisabled();
    await user.click(steps.getByRole("button", { name: "Back" }));
    expect(steps.getByRole("heading", { name: "How much, and for how long?" })).toBeVisible();
  });

  it("shows the top 8 pools, or all of them", async () => {
    const user = userEvent.setup();
    render(<Pools advanced go={() => undefined} />);
    const table = screen.getByRole("table", { name: "All pools" });
    expect(within(table).getAllByRole("row")).toHaveLength(9);
    await user.click(screen.getByRole("button", { name: "Show all 21 pools" }));
    expect(within(table).getAllByRole("row")).toHaveLength(22);
  });
});

describe("the LP fund tile (wired)", () => {
  it("shows the fund's KSTD on chain and where the figure came from", () => {
    const { unmount } = render(
      <Pools advanced go={() => undefined} lpFund={{ total: "1234.56789", figures: "verified" }} />,
    );
    expect(screen.getByRole("note")).toHaveTextContent("except the LP fund, which is read from the chain");
    expect(screen.getByText("LP fund (on chain)")).toBeVisible();
    expect(screen.getByText("1,234.56 KSTD")).toBeVisible();
    expect(screen.getByText("on chain, checked here")).toBeVisible();
    unmount();

    // Light mode: the nodes' word, said so.
    const light = render(
      <Pools advanced go={() => undefined} lpFund={{ total: "14.4", figures: "nodes" }} />,
    );
    expect(screen.getByText("14.40 KSTD")).toBeVisible();
    expect(screen.getByText("reported by nodes")).toBeVisible();
    light.unmount();

    // Nothing agreed yet: no figure, and no sample in its place.
    render(<Pools advanced go={() => undefined} lpFund={{ total: null, figures: "unavailable" }} />);
    const tile = screen.getByText("LP fund (on chain)").parentElement as HTMLElement;
    expect(within(tile).getByText("—")).toBeVisible();
    expect(within(tile).getByText("not available yet")).toBeVisible();
  });
});
