// Meme Markets preview: it says it's a preview, nothing that moves money
// or creates a token can be used, and the local parts work.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { MemeMarkets } from "./MemeMarkets";

const go = () => undefined;

describe("Meme Markets (coming soon)", () => {
  it("says it's coming soon and a preview, with the risk warning first", () => {
    render(<MemeMarkets advanced={false} go={go} />);
    expect(screen.getByRole("heading", { level: 1, name: "Meme Markets" })).toBeVisible();
    expect(screen.getByText("Coming soon")).toBeVisible();
    expect(screen.getByText(/Keystead doesn't review them/)).toBeVisible();
    expect(screen.getByText(/nothing can be created, bought or sold yet/)).toBeVisible();
  });

  it("filters by stage and searches, and never offers to sort by volume", async () => {
    const user = userEvent.setup();
    render(<MemeMarkets advanced={false} go={go} />);
    const sorts = within(screen.getByRole("group", { name: "Sort by" }));
    expect(sorts.getAllByRole("button").map((b) => b.textContent)).toEqual(["Most holders", "Deepest pool", "Newest"]);
    await user.click(screen.getByRole("button", { name: "Graduated" }));
    expect(screen.getByRole("button", { name: /Moon Box/ })).toBeVisible();
    expect(screen.queryByRole("button", { name: /Tip Jar/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "All" }));
    await user.type(screen.getByLabelText("Search tokens"), "grow");
    expect(screen.getByRole("button", { name: /Garden Points/ })).toBeVisible();
    expect(screen.queryByRole("button", { name: /Frog Key/ })).toBeNull();
  });

  it("opens a token's page, but buying and selling can't be used yet", async () => {
    const user = userEvent.setup();
    render(<MemeMarkets advanced={false} go={go} />);
    await user.click(screen.getByRole("button", { name: /Tip Jar/ }));
    expect(screen.getByText("Locked until Apr 26, 2027")).toBeVisible();
    expect(screen.getByRole("button", { name: "Review buy" })).toBeDisabled();
    await user.click(screen.getByRole("tab", { name: "Sell" }));
    expect(screen.getByRole("button", { name: "Review sell" })).toBeDisabled();
    await user.type(screen.getByLabelText(/^Sell \(TIPJAR\)/), "99999999");
    expect(screen.getByRole("alert")).toHaveTextContent("You only have 820,000 TIPJAR.");
  });

  it("checks each step of Create, previews the token, and can't create it yet", async () => {
    const user = userEvent.setup();
    render(<MemeMarkets advanced={false} go={go} />);
    await user.click(screen.getByRole("tab", { name: "Create a token" }));
    await user.click(screen.getByRole("button", { name: "Next" }));
    expect(screen.getByRole("alert")).toHaveTextContent("at least 2 characters");
    await user.type(screen.getByLabelText("Name"), "Corner Cafe");
    await user.type(screen.getByLabelText("Ticker"), "bean!");
    expect(screen.getByLabelText("Ticker")).toHaveValue("BEAN");
    await user.type(screen.getByLabelText(/^What can people do with it\?/), "Get BEAN with every coffee");
    const preview = within(screen.getByRole("complementary", { name: "How buyers will see it" }));
    expect(preview.getByText(/Corner Cafe/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Next" }));
    // Simple mode: no custom supply and no advanced features.
    expect(screen.queryByRole("button", { name: "Custom" })).toBeNull();
    expect(screen.queryByText("Advanced features")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Next" }));
    expect(screen.getByText("1,000,000,000, fixed forever")).toBeVisible();
    expect(screen.getByRole("button", { name: /^Create BEAN for 10 KSTD$/ })).toBeDisabled();
  });

  it("shows the advanced token features in Advanced mode", async () => {
    const user = userEvent.setup();
    render(<MemeMarkets advanced go={go} />);
    await user.click(screen.getByRole("tab", { name: "Create a token" }));
    expect(screen.getByText("Need something these settings don't cover?")).toBeVisible();
    await user.type(screen.getByLabelText("Name"), "Dungeon Gold");
    await user.type(screen.getByLabelText("Ticker"), "DGOLD");
    await user.type(screen.getByLabelText(/^What can people do with it\?/), "Gold for our server's shop");
    await user.click(screen.getByRole("button", { name: "Next" }));
    expect(screen.getByRole("button", { name: "Custom" })).toBeVisible();
    await user.click(screen.getByLabelText("Treasury: release extra tokens on a public schedule"));
    expect(screen.getByText(/Maximum supply becomes 1,100,000,000/)).toBeVisible();
  });
});
