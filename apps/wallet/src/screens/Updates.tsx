// In-app updates and signed team announcements (docs/design/
// updates-and-vaults.md, Part 1). Everything shown here was checked in Rust
// first: an update only once its signature was, an announcement only once
// the team's signature was. Announcements are plain text: rendered as text,
// never as HTML or links, and their only action is Update now, which opens
// Settings → Updates (installing always needs the user's own confirm there).
import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { api, errorText, type Announcement, type AppVersion, type UpdateStatus } from "../api";
import { ErrorNote } from "../components";
import { messages, useMessages } from "../i18n";
import { useOneAtATime } from "../oneAtATime";
import "./updates.css";

/** The Settings section to open on; set by openUpdates, read once by Settings
 * on mount so an update action lands on the About & updates tab. */
let pendingTab: "about" | null = null;

/** Settings reads this once on mount to deep-link to a section. */
export function takePendingSettingsTab(): "about" | null {
  const t = pendingTab;
  pendingTab = null;
  return t;
}

/** Opens Settings and brings its Updates card into view. */
export function openUpdates(onPage: (page: "settings") => void) {
  pendingTab = "about";
  onPage("settings");
  setTimeout(() => {
    const heading = document.getElementById("updates-heading");
    // jsdom (tests) has no scrollIntoView.
    if (heading && typeof heading.scrollIntoView === "function") heading.scrollIntoView({ block: "start" });
  }, 50);
}

function checkedWhen(unix: number | null): string {
  const t = messages().tools.updates;
  if (unix === null) return t.notChecked;
  const minutes = Math.round((Date.now() / 1000 - unix) / 60);
  if (minutes < 1) return t.checkedJustNow;
  if (minutes < 60) return t.checkedMinutesAgo(minutes);
  const hours = Math.round(minutes / 60);
  if (hours < 24) return t.checkedHoursAgo(hours);
  return t.checkedOn(new Date(unix * 1000).toLocaleDateString());
}

/** Settings → Updates (prototype `setUpdates`): this build's version, the
 * check / Update now row, and the automatic-check switch. */
export function UpdatesCard() {
  const t = useMessages().tools.updates;
  const [version, setVersion] = useState<AppVersion | null>(null);
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [installing, setInstalling] = useState(false);

  // One round at a time (useOneAtATime): never a second call beside a
  // slow one.
  const rounds = useOneAtATime(() =>
    api.updateStatus().then(setStatus, (e) => setError(errorText(e))),
  );

  useEffect(() => {
    api.appVersion().then(setVersion, () => undefined);
    rounds.now();
    // A check runs in the background: keep the card current while open.
    const timer = setInterval(rounds.poll, 5000);
    return () => clearInterval(timer);
  }, [rounds]);

  async function check() {
    setError(null);
    try {
      setStatus(await api.updateCheck());
    } catch (e) {
      setError(errorText(e));
    }
  }

  async function install() {
    setError(null);
    setInstalling(true);
    try {
      // Closes the wallet, installs and restarts: nothing after this runs
      // unless it failed.
      await api.updateInstall();
    } catch (e) {
      setError(errorText(e));
      setInstalling(false);
    }
  }

  async function autoCheck(on: boolean) {
    setError(null);
    try {
      setStatus(await api.setUpdateAutoCheck(on));
    } catch (e) {
      setError(errorText(e));
    }
  }

  const current = version?.version ?? status?.current_version ?? "";
  const title = current
    ? `Keystead ${current}${version ? ` · ${t.networkNames[version.network]}` : ""}`
    : "Keystead";
  const ready = !!status?.downloaded && !!status.available;

  let hint: string;
  if (!status) hint = t.checkingBuild;
  else if (!status.configured) hint = status.off_reason ?? t.notSwitchedOn;
  else if (ready) hint = t.ready(status.available!.version);
  else if (status.checking) hint = t.checkingForNew;
  else hint = t.upToDate(checkedWhen(status.last_checked));

  return (
    <section className="card updates-card" aria-labelledby="updates-heading">
      <h2 id="updates-heading">{t.heading}</h2>
      <div className="set-row">
        <div>
          <strong className="updates-version">{title}</strong>
          <span className="muted" role="status">
            {hint}
          </span>
        </div>
        {ready ? (
          <button type="button" className="primary" onClick={() => setConfirming(true)} disabled={confirming || installing}>
            {t.updateNow}
          </button>
        ) : (
          <button
            type="button"
            onClick={check}
            disabled={!status?.configured || status.checking}
            title={status && !status.configured ? t.notSwitchedOnTitle : undefined}
          >
            {status?.checking ? t.checking : t.checkNow}
          </button>
        )}
      </div>

      {ready && status!.available!.notes && (
        <div className="updates-notes">
          <p className="updates-notes-title">{t.whatsNew(status!.available!.version)}</p>
          <p className="updates-notes-text">{status!.available!.notes}</p>
        </div>
      )}

      {confirming && ready && (
        <div className="updates-confirm" role="alertdialog" aria-labelledby="updates-confirm-title">
          <p id="updates-confirm-title">
            <strong>{t.confirmTitle(status!.available!.version)}</strong>
          </p>
          <p>{status!.install_note}</p>
          <div className="row">
            <button type="button" className="primary" onClick={install} disabled={installing}>
              {installing ? t.updating : t.updateAndRestart}
            </button>
            <button type="button" onClick={() => setConfirming(false)} disabled={installing}>
              {t.notNow}
            </button>
          </div>
        </div>
      )}

      {status?.problem && <p className="note note-warn">{status.problem}</p>}

      <label className="check">
        <input
          type="checkbox"
          checked={!!status?.auto_check}
          disabled={!status?.configured}
          onChange={(e) => autoCheck(e.target.checked)}
        />
        {t.autoCheck}
      </label>
      <p className="muted updates-fine">
        {t.backgroundNote}
      </p>
      <p className="muted updates-fine">
        {t.onlyFromApp}
      </p>
      <ErrorNote message={error} />
    </section>
  );
}

/** The team's signed announcements, plus the chain's own network-version
 * warning (ADR 0053). Info shows on Home only and can be dismissed;
 * important shows on every screen until the user updates. */
export function UpdateBanners({ home, onUpdate }: { home: boolean; onUpdate: () => void }) {
  const t = useMessages().tools.updates;
  const [list, setList] = useState<Announcement[]>([]);
  const [network, setNetwork] = useState<string | null>(null);

  const rounds = useOneAtATime(() =>
    Promise.all([
      api.announcements().then(setList, () => undefined),
      api.networkVersionWarning().then(setNetwork, () => undefined),
    ]),
  );

  useEffect(() => {
    rounds.now();
    const timer = setInterval(rounds.poll, 5 * 60 * 1000);
    return () => clearInterval(timer);
  }, [rounds]);

  async function dismiss(id: number) {
    setList((l) => l.filter((a) => a.id !== id));
    await api.dismissAnnouncement(id).catch(() => undefined);
  }

  const shown = list.filter((a) => a.level === "important" || (a.level === "info" && home));
  if (shown.length === 0 && !network) return null;

  return (
    <div className="update-banners">
      {network && (
        <div className="update-banner update-banner-important" role="alert">
          <p>
            <strong>{t.updateKeystead}</strong> {network}
          </p>
          <button type="button" className="primary small" onClick={onUpdate}>
            {t.updateNow}
          </button>
        </div>
      )}
      {shown.map((a) => (
        <div
          key={a.id}
          className={`update-banner update-banner-${a.level}`}
          role={a.level === "important" ? "alert" : "status"}
        >
          <p>
            <strong>{t.fromTeam}</strong> {a.text}
          </p>
          {a.can_update_now && (
            <button type="button" className="primary small" onClick={onUpdate}>
              {t.updateNow}
            </button>
          )}
          {a.level === "info" && a.dismissable && (
            <button type="button" className="small" onClick={() => dismiss(a.id)} aria-label={t.dismissLabel}>
              {t.dismiss}
            </button>
          )}
        </div>
      ))}
    </div>
  );
}

/** A critical announcement: full screen when the wallet opens, every time,
 * until the user updates. "Remind me later" hides it for this session. */
export function CriticalNotice({ onUpdate }: { onUpdate: () => void }) {
  const t = useMessages().tools.updates;
  const [notice, setNotice] = useState<Announcement | null>(null);
  const [later, setLater] = useState(false);

  useEffect(() => {
    api.announcements().then(
      (list) => setNotice(list.find((a) => a.level === "critical") ?? null),
      () => undefined,
    );
  }, []);

  useEffect(() => {
    if (notice && !later) document.getElementById("critical-title")?.focus();
  }, [notice, later]);

  if (!notice || later) return null;
  // On the body, so nothing in the page's layout can clip it.
  return createPortal(
    <div className="critical-backdrop">
      <div className="critical-notice" role="alertdialog" aria-modal="true" aria-labelledby="critical-title">
        <p className="critical-kicker">{t.criticalKicker}</p>
        <h2 id="critical-title" tabIndex={-1}>
          {t.pleaseUpdate}
        </h2>
        <p className="critical-text">{notice.text}</p>
        <div className="row">
          {notice.can_update_now && (
            <button
              type="button"
              className="primary"
              onClick={() => {
                setLater(true);
                onUpdate();
              }}
            >
              {t.updateNow}
            </button>
          )}
          <button type="button" onClick={() => setLater(true)}>
            {t.remindLater}
          </button>
        </div>
        <p className="muted critical-fine">
          {t.criticalFine}
        </p>
      </div>
    </div>,
    document.body,
  );
}
