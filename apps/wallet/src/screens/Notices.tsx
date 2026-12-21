// This session's notifications, raised by the wallet itself. There is no
// push server, so nobody else learns when you get paid.
import { useEffect } from "react";
import { api, type Notice } from "../api";
import { messages, useMessages } from "../i18n";

export function NEVER_ASKS(): string {
  return messages().tools.notices.neverAsks;
}

export function Notices({
  notices,
  onClose,
  onOpenChat,
  onOpenSettings,
}: {
  notices: Notice[];
  onClose: () => void;
  onOpenChat?: () => void;
  /** An update notice opens Settings → Updates. */
  onOpenSettings?: () => void;
}) {
  const m = useMessages();
  // Opening the list counts as reading it.
  useEffect(() => {
    void api.markNoticesRead().catch(() => undefined);
  }, [notices.length]);

  return (
    <div className="page notices-page">
      <div className="row notices-head">
        <h1>{m.tools.notices.heading}</h1>
        <span className="spacer" />
        <button type="button" className="small" onClick={onClose}>
          {m.tools.notices.backToWallet}
        </button>
      </div>
      {notices.length === 0 ? (
        <p className="card notice-empty">{m.tools.notices.empty}</p>
      ) : (
        <ul className="plain notice-list" aria-label={m.tools.notices.heading}>
          {notices.map((n) => (
            <li key={n.id} className={n.read ? "notice-card" : "notice-card notice-new"}>
              <span className="notice-dot" aria-hidden="true" />
              <div>
                <p className="notice-title">
                  <strong>{n.title}</strong>
                  {n.kind === "security" && <span className="badge badge-wait"> {m.tools.notices.security}</span>}
                  {!n.read && <span className="sr-only"> {m.tools.notices.isNew}</span>}
                </p>
                <p className="notice-body">{n.body}</p>
                <p className="notice-when">
                  {new Date(n.time * 1000).toLocaleString()}
                  {n.kind === "update" && onOpenSettings && (
                    <>
                      {" · "}
                      <button type="button" className="link-button" onClick={onOpenSettings}>
                        {m.tools.notices.openSettings}
                      </button>
                    </>
                  )}
                  {n.kind === "chat" && onOpenChat && (
                    <>
                      {" · "}
                      <button type="button" className="link-button" onClick={onOpenChat}>
                        {m.tools.notices.openChat}
                      </button>
                    </>
                  )}
                </p>
              </div>
            </li>
          ))}
        </ul>
      )}
      <p className="muted notice-fine">
        {m.tools.notices.neverAsks} {m.tools.notices.listScope}
      </p>
    </div>
  );
}
