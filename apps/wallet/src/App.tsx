import { useCallback, useEffect, useState } from "react";
import { api, errorText, type Notice, type Preferences, type Status } from "./api";
import { applyPreferences, ErrorNote, KstdCoin } from "./components";
import { Main } from "./screens/Main";
import {
  Backup,
  CreateWallet,
  PreferencesStep,
  RestoreWallet,
  Unlock,
  Welcome,
} from "./screens/Onboarding";
import { RecoverWithPeople } from "./screens/Family";
import { Notices } from "./screens/Notices";
import { Settings } from "./screens/Settings";
import { ConnectionChoice } from "./screens/Connection";
import { openUpdates } from "./screens/Updates";
import { useMessages } from "./i18n";
import { oneAtATime } from "./oneAtATime";
import { setShownNetwork } from "./testCoins";

type Setup = "welcome" | "create" | "restore" | "people" | "connection";
type Page = "wallet" | "settings" | "notices";

export function App() {
  const m = useMessages();
  const [status, setStatus] = useState<Status | null>(null);
  const [setup, setSetup] = useState<Setup>("welcome");
  // Words rebuilt from family pieces, handed to the restore screen.
  const [rebuilt, setRebuilt] = useState<string[] | undefined>(undefined);
  const [page, setPage] = useState<Page>("wallet");
  const [notices, setNotices] = useState<Notice[]>([]);
  /** Raised to send Main to the Chat tab. */
  const [openChat, setOpenChat] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(() => {
    api.status().then(
      (s) => {
        // Before any screen renders amounts: test coins show no dollars.
        setShownNetwork(s.network);
        setStatus(s);
      },
      (e) => setError(errorText(e)),
    );
  }, []);
  useEffect(reload, [reload]);

  const open = !!(status?.unlocked && status.backup_confirmed && status.preferences.chosen);

  // The list the background sync fills (desktop notifications come from
  // Rust; this is the in-app copy).
  useEffect(() => {
    if (!open) return setNotices([]);
    // One round at a time: never a second call beside a slow one.
    const load = oneAtATime(() => api.notices().then(setNotices, () => undefined));
    load();
    const timer = setInterval(load, 3000);
    return () => clearInterval(timer);
  }, [open]);

  // Saved preferences apply whenever they are (re)loaded.
  useEffect(() => {
    if (status) applyPreferences(status.preferences);
  }, [status]);

  // Saved as they change. Best effort: if saving fails, the change still
  // applies until the app is closed.
  function changePreferences(preferences: Preferences) {
    if (!status) return;
    setStatus({ ...status, preferences });
    api.setPreferences(preferences).catch(() => {});
  }

  const openConnection = useCallback(() => setSetup("connection"), []);

  async function lock() {
    await api.lock();
    setPage("wallet");
    reload();
  }

  let screen;
  if (!status) {
    screen = <p className="note">{m.common.starting}</p>;
  } else if (!status.wallet_exists) {
    screen =
      setup === "create" ? (
        <CreateWallet onDone={reload} onBack={() => setSetup("welcome")} />
      ) : setup === "restore" ? (
        <RestoreWallet
          initial={rebuilt}
          onDone={() => {
            setRebuilt(undefined);
            reload();
          }}
          onBack={() => {
            setRebuilt(undefined);
            setSetup("welcome");
          }}
        />
      ) : setup === "people" ? (
        <RecoverWithPeople
          onWords={(words) => {
            setRebuilt(words);
            setSetup("restore");
          }}
          onBack={() => setSetup("welcome")}
        />
      ) : setup === "connection" ? (
        <section className="card narrow">
          <h1>{m.common.connectionTitle}</h1>
          <p>{m.common.connectionIntro}</p>
          <ConnectionChoice running={status.mode} walletExists={false} />
          <button type="button" onClick={() => setSetup("welcome")}>
            {m.common.back}
          </button>
        </section>
      ) : (
        <Welcome
          onCreate={() => setSetup("create")}
          onRestore={() => setSetup("restore")}
          onPeople={status.family_available ? () => setSetup("people") : undefined}
          mode={status.mode}
          onConnection={openConnection}
          testnetWalletHere={status.testnet_wallet_here}
        />
      );
  } else if (!status.unlocked) {
    screen = <Unlock onDone={reload} />;
  } else if (!status.backup_confirmed) {
    screen = <Backup onDone={reload} />;
  } else if (!status.preferences.chosen) {
    screen = <PreferencesStep initial={status.preferences} onDone={reload} />;
  } else {
    // The open wallet: the sidebar and its pages (wallet-prototype.dc.html).
    const preferences = status.preferences;
    // What shows now: the theme chosen, or else the computer's own.
    const dark =
      preferences.theme === "dark" ||
      (preferences.theme === "system" &&
        typeof window.matchMedia === "function" &&
        window.matchMedia("(prefers-color-scheme: dark)").matches);
    const pageContent =
      page === "settings" ? (
        <Settings
          preferences={preferences}
          onPreferences={changePreferences}
          onClose={() => setPage("wallet")}
          familyAvailable={status.family_available}
          mode={status.mode}
        />
      ) : page === "notices" ? (
        <Notices
          notices={notices}
          onClose={() => setPage("wallet")}
          onOpenChat={() => {
            setPage("wallet");
            setOpenChat((n) => n + 1);
          }}
          onOpenSettings={() => openUpdates(setPage)}
        />
      ) : null;
    return (
      <Main
        network={status.network}
        advanced={preferences.advanced}
        swapsLive={status.swaps_live}
        marketOpen={status.market_open}
        light={status.mode === "light"}
        openChat={openChat}
        page={page}
        onPage={setPage}
        pageContent={pageContent}
        unreadNotices={notices.filter((n) => !n.read).length}
        onAdvanced={(advanced) => changePreferences({ ...preferences, advanced })}
        dark={dark}
        onTheme={() => changePreferences({ ...preferences, theme: dark ? "light" : "dark" })}
        onLock={lock}
        error={error}
      />
    );
  }

  // Where a new wallet is in setup (wallet-prototype.dc.html): password,
  // recovery words, then the few choices. Unlocking and restoring show none.
  const step = !status
    ? 0
    : !status.wallet_exists
      ? setup === "create"
        ? 1
        : 0
      : status.unlocked && !status.backup_confirmed
        ? 2
        : status.unlocked && !status.preferences.chosen
          ? 3
          : 0;

  return (
    <div className="app setup">
      <header>
        <span className="brand">
          <KstdCoin size={36} />
          Keystead
        </span>
        {status && status.network !== "mainnet" && (
          <span className="badge badge-wait">{m.common.testNetworkBadge}</span>
        )}
        {step > 0 && <span className="setup-step">{m.common.setupStep(step, 3)}</span>}
      </header>
      {step > 0 && (
        <div
          className="setup-progress"
          role="progressbar"
          aria-label={m.common.setupProgress}
          aria-valuemin={0}
          aria-valuemax={3}
          aria-valuenow={step}
        >
          <span style={{ width: `${(step / 3) * 100}%` }} />
        </div>
      )}
      <main>
        <ErrorNote message={error} />
        {screen}
      </main>
    </div>
  );
}
