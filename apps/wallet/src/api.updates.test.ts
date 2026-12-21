// The update and announcement calls reach the Rust commands by the names
// and arguments src-tauri registers (src-tauri/src/updates.rs).
import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn((..._args: unknown[]) => Promise.resolve(null)));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { api } from "./api";
import type { Announcement, AppVersion, UpdateStatus } from "./api";

describe("update and announcement calls", () => {
  beforeEach(() => invoke.mockClear());

  it("names each command and its arguments", async () => {
    await api.appVersion();
    await api.updateStatus();
    await api.updateCheck();
    await api.updateInstall();
    await api.setUpdateAutoCheck(false);
    await api.announcements();
    await api.dismissAnnouncement(7);
    await api.networkVersionWarning();
    expect(invoke.mock.calls).toEqual([
      ["app_version"],
      ["update_status"],
      ["update_check"],
      ["update_install"],
      ["set_update_auto_check", { on: false }],
      ["announcements"],
      ["dismiss_announcement", { id: 7 }],
      ["network_version_warning"],
    ]);
  });

  it("has the shapes the Rust side sends", () => {
    const status: UpdateStatus = {
      current_version: "0.1.0",
      configured: false,
      off_reason: "Updates are off in this build: its release key isn't set yet.",
      auto_check: true,
      checking: false,
      last_checked: null,
      available: { version: "0.2.0", notes: null },
      downloaded: false,
      problem: null,
      install_note: "Mining and staking votes pause for about a minute while Keystead restarts.",
    };
    const shown: Announcement = {
      id: 1,
      level: "critical",
      text: "Update now.",
      issued: 1,
      expires: 2,
      dismissable: false,
      can_update_now: true,
    };
    const version: AppVersion = { version: "0.1.0", network: "testnet" };
    expect(version.network).toBe("testnet");
    expect(status.available?.version).toBe("0.2.0");
    expect(shown.level).toBe("critical");
  });
});
