import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { I18nProvider, LanguagePicker, messages, useMessages } from ".";
import { ru } from "./ru";

function Probe() {
  return <p data-testid="probe">{useMessages().common.connectionTitle}</p>;
}

function app() {
  return render(
    <I18nProvider>
      <LanguagePicker />
      <Probe />
    </I18nProvider>,
  );
}

describe("switching language", () => {
  afterEach(() => localStorage.clear());

  it("changes the text at once, marks a draft, and is remembered", async () => {
    const first = app();
    expect(screen.getByTestId("probe").textContent).toBe("How this app connects");
    await act(() => userEvent.selectOptions(screen.getByLabelText("Language"), "ru"));
    expect(screen.getByTestId("probe").textContent).toBe(ru.common.connectionTitle);
    expect(messages()).toBe(ru);
    expect(document.documentElement.lang).toBe("ru");
    expect(screen.getByText(ru.common.draftTranslation)).toBeTruthy();
    first.unmount();
    // Opened again: still Russian.
    app();
    expect(screen.getByTestId("probe").textContent).toBe(ru.common.connectionTitle);
  });

  it("falls back to the computer's language when nothing is saved", () => {
    localStorage.setItem("keystead.language", "xx");
    app();
    expect(screen.getByTestId("probe").textContent).toBe("How this app connects");
  });
});
