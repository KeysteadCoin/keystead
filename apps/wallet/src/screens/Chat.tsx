// Chat (ADR 0037-0039): talk to people you invite, and ask each other for
// money. Messages are end-to-end encrypted in Rust; this screen only ever
// sees names, message text (already made safe to show), invite links and
// safety codes. A request for money only fills the Send form: the payment
// still goes through the send review. Groups (ADR 0044, 0045): text only,
// one admin, joining takes a yes.
import { useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import {
  api,
  errorText,
  type Channel,
  type ChannelMessage,
  type ChatContact,
  type ChatGroup,
  type ChatGroupMember,
  type ChatGroupMessage,
  type ChatInvite,
  type ChatMessage,
  type ChatStatus,
  type ChatPayment,
  type LinkRequest,
} from "../api";
import { ErrorNote, Field, Money, QrCode, shorten } from "../components";
import { fill, messages, useMessages } from "../i18n";
import type { Messages } from "../i18n/en";
import { ScanQr } from "./ScanQr";

/**
 * Runs `load` now and every `ms`, never two at once: a chat round can hold
 * chat for several seconds, and calls must not pile up behind it.
 */
function usePoll(load: () => Promise<void>, ms: number) {
  useEffect(() => {
    let live = true;
    let busy = false;
    const tick = () => {
      if (busy || !live) return;
      busy = true;
      void load().finally(() => {
        busy = false;
      });
    };
    tick();
    const timer = setInterval(tick, ms);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [load, ms]);
}

function when(seconds: number): string {
  return new Date(seconds * 1000).toLocaleString();
}

/** How many relays carry the messages, in one line (ADR 0094). */
export function relayLine(relays: string[], project: string[]): string {
  const n = relays.length;
  const ours = n > 0 && relays.every((r) => project.includes(r));
  const m = messages();
  return ours ? m.chat.relayCountProject(n) : m.chat.relayCount(n);
}

/** Up to 3 relays, one box each; the project's own are labelled so. */
export function RelayFields({
  value,
  onChange,
  project = [],
}: {
  value: string[];
  onChange: (relays: string[]) => void;
  project?: string[];
}) {
  const m = useMessages();
  const boxes = [0, 1, 2].map((i) => value[i] ?? "");
  return (
    <>
      {boxes.map((relay, i) => (
        <Field
          key={i}
          label={i === 0 ? m.chat.relayLabel(i + 1) : m.chat.relayLabelOptional(i + 1)}
          hint={project.includes(relay.trim()) ? m.chat.runByProject : undefined}
        >
          <input
            value={relay}
            placeholder="relay.example.org:9333"
            spellCheck={false}
            onChange={(e) => {
              const next = [...boxes];
              next[i] = e.target.value;
              onChange(next);
            }}
          />
        </Field>
      ))}
    </>
  );
}

export const named = (relays: string[]) => relays.map((r) => r.trim()).filter((r) => r !== "");

/** The wallet is open but has no chat here: bring it back, or start fresh. */
function SetUp({ onDone, project }: { onDone: () => void; project: string[] }) {
  const m = useMessages();
  // The network's own relays to start with (ADR 0094); any can be changed.
  const [relays, setRelays] = useState<string[]>(project);
  const [problems, setProblems] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirmFresh, setConfirmFresh] = useState(false);

  async function bringBack(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    setProblems([]);
    try {
      const result = await api.chatRestore(named(relays));
      if (result.restored) onDone();
      else setProblems(result.problems);
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function startFresh() {
    setBusy(true);
    setError(null);
    try {
      await api.chatStartFresh(named(relays));
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  return (
    <section className="card narrow" aria-labelledby="chat-setup-heading">
      <h1 id="chat-setup-heading">{m.chat.setUp.title}</h1>
      <p>{m.chat.setUp.notHereYet}</p>
      <form onSubmit={bringBack}>
        <h2>{m.chat.setUp.bringBackHeading}</h2>
        <p>{m.chat.setUp.bringBackIntro}</p>
        <p className="muted">{m.chat.relaysExplained}</p>
        <RelayFields value={relays} onChange={setRelays} project={project} />
        {problems.length > 0 && (
          <ul className="note note-warn" role="status" aria-label={m.chat.setUp.whatHappened}>
            {problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        )}
        <button className="primary" type="submit" disabled={busy}>
          {busy ? m.chat.setUp.looking : m.chat.setUp.bringBack}
        </button>
      </form>
      <h2>{m.chat.setUp.freshHeading}</h2>
      {confirmFresh ? (
        <div className="note note-warn">
          <p>{m.chat.setUp.freshWarning}</p>
          <p className="muted">{m.chat.setUp.freshRelays}</p>
          <button className="primary" type="button" onClick={startFresh} disabled={busy}>
            {m.chat.setUp.yesStartFresh}
          </button>{" "}
          <button type="button" onClick={() => setConfirmFresh(false)}>
            {m.common.back}
          </button>
        </div>
      ) : (
        <button type="button" onClick={() => setConfirmFresh(true)}>
          {m.chat.setUp.startFresh}
        </button>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/** Another chat of this wallet, started on another device, holds some of our relays. */
function OtherChat({ onDone }: { onDone: () => void }) {
  const m = useMessages();
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function keep() {
    setError(null);
    try {
      await api.chatKeepThisChat();
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <div className="note note-warn" role="status">
      <p>{m.chat.otherChat.text}</p>
      {confirm ? (
        <>
          <p>{m.chat.otherChat.confirm}</p>
          <button className="primary" type="button" onClick={keep}>
            {m.chat.otherChat.yesKeep}
          </button>{" "}
          <button type="button" onClick={() => setConfirm(false)}>
            {m.common.back}
          </button>
        </>
      ) : (
        <button type="button" onClick={() => setConfirm(true)}>
          {m.chat.otherChat.keepUsing}
        </button>
      )}
      <ErrorNote message={error} />
    </div>
  );
}

/** Chat is set up but has nowhere to send messages yet. */
function ChooseRelays({ onDone }: { onDone: () => void }) {
  const m = useMessages();
  const [relays, setRelays] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    try {
      await api.chatSetRelays(named(relays));
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <form className="card narrow" onSubmit={save} aria-labelledby="chat-relays-heading">
      <h2 id="chat-relays-heading">{m.chat.chooseRelays.title}</h2>
      <p>{m.chat.relaysExplained}</p>
      <RelayFields value={relays} onChange={setRelays} />
      <ErrorNote message={error} />
      <button className="primary" type="submit">
        {m.chat.chooseRelays.save}
      </button>
    </form>
  );
}

function ChooseName({ onDone }: { onDone: () => void }) {
  const m = useMessages();
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  async function save(e: FormEvent) {
    e.preventDefault();
    setError(null);
    try {
      await api.chatSetName(name);
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <form onSubmit={save}>
      <Field label={m.chat.chooseName.label} hint={m.chat.chooseName.hint}>
        <input value={name} onChange={(e) => setName(e.target.value)} />
      </Field>
      <button type="submit" disabled={name.trim() === ""}>
        {m.chat.chooseName.save}
      </button>
      <ErrorNote message={error} />
    </form>
  );
}

/** Make an invite, or use one someone gave you. */
function AddSomeone({ onBack, onConnected }: { onBack: () => void; onConnected: () => void }) {
  const m = useMessages();
  const [invite, setInvite] = useState<ChatInvite | null>(null);
  const [copied, setCopied] = useState(false);
  const [link, setLink] = useState("");
  const [scanning, setScanning] = useState(false);
  /** An invite from someone already a contact: kept only if they sent it. */
  const [already, setAlready] = useState<{ contact: number; name: string } | null>(null);
  const [sent, setSent] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function makeInvite() {
    setError(null);
    setCopied(false);
    try {
      setInvite(await api.chatNewInvite());
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function copy() {
    if (!invite) return;
    try {
      await navigator.clipboard.writeText(invite.link);
      setCopied(true);
    } catch {
      setError(m.chat.add.copyFailed);
    }
  }

  async function accept(text: string) {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const accepted = await api.chatAcceptInvite(text.trim());
      setLink("");
      if (accepted.already !== null) setAlready({ contact: accepted.contact, name: accepted.already });
      else setSent(true);
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function cancelAccepted() {
    if (!already) return;
    setError(null);
    try {
      await api.chatCancelPending(already.contact);
      setAlready(null);
      onBack();
    } catch (err) {
      setError(errorText(err));
    }
  }

  if (scanning) {
    return (
      <ScanQr<string>
        read={api.scanChatInvite}
        intro={m.chat.add.scanIntro}
        onResult={(found) => {
          setScanning(false);
          void accept(found);
        }}
        onClose={() => setScanning(false)}
      />
    );
  }

  return (
    <section className="card narrow" aria-labelledby="chat-add-heading">
      <div className="row">
        <h1 id="chat-add-heading">{m.chat.addSomeone}</h1>
        <span className="spacer" />
        <button type="button" onClick={onBack}>
          {m.chat.backToChats}
        </button>
      </div>
      {already ? (
        <div className="note note-warn" role="alert">
          <p>
            {fill(m.chat.add.already, {
              contact: <strong className="wrap">{already.name}</strong>,
              name: already.name,
            })}
          </p>
          <button type="button" className="primary" onClick={() => {
            setAlready(null);
            onConnected();
          }}>
            {m.chat.add.keepIt(already.name)}
          </button>{" "}
          <button type="button" onClick={cancelAccepted}>
            {m.chat.add.cancelIt}
          </button>
        </div>
      ) : sent ? (
        <div className="note" role="status">
          <p>{m.chat.add.done}</p>
          <button type="button" className="primary" onClick={onConnected}>
            {m.chat.add.ok}
          </button>
        </div>
      ) : (
        <>
          <h2>{m.chat.add.inviteHeading}</h2>
          <p>{m.chat.add.inviteIntro}</p>
          {invite ? (
            <>
              <QrCode modules={invite.qr} label={m.chat.add.inviteQr} />
              <Field label={m.chat.add.yourInvite}>
                <textarea readOnly value={invite.link} rows={3} className="mono wrap" />
              </Field>
              <p className="muted">{m.chat.add.worksUntil(when(invite.expires))}</p>
              <button type="button" onClick={copy}>
                {copied ? m.chat.add.copied : m.chat.add.copyInvite}
              </button>{" "}
              <button type="button" onClick={makeInvite}>
                {m.chat.add.makeAnother}
              </button>
            </>
          ) : (
            <button type="button" className="primary" onClick={makeInvite}>
              {m.chat.add.makeInvite}
            </button>
          )}
          <h2>{m.chat.add.useInviteHeading}</h2>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void accept(link);
            }}
          >
            <Field label={m.chat.add.pasteInvite}>
              <textarea
                value={link}
                rows={3}
                spellCheck={false}
                onChange={(e) => setLink(e.target.value)}
              />
            </Field>
            <button className="primary" type="submit" disabled={busy || link.trim() === ""}>
              {m.chat.add.connect}
            </button>{" "}
            <button type="button" onClick={() => setScanning(true)}>
              {m.chat.add.scanQr}
            </button>
          </form>
        </>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

function Message({
  m,
  name,
  contact,
  onPay,
}: {
  m: ChatMessage;
  name: string;
  contact: number;
  onPay: (request: LinkRequest, from: ChatPayment) => void;
}) {
  const t = useMessages();
  const who = m.outgoing ? t.chat.you : name;
  let body;
  if (m.kind === "payment_request") {
    body = (
      <>
        <p>
          {fill(m.outgoing ? t.chat.request.youAskedFor : t.chat.request.theyAskFor, {
            name,
            amount:
              m.amount === null ? (
                t.chat.request.unreadableAmount
              ) : m.coin === "KSTD" ? (
                <Money kstd={m.amount} />
              ) : (
                <span className="wrap">
                  {m.amount} {m.coin}
                </span>
              ),
          })}
        </p>
        {m.text !== "" && <p className="chat-text">{m.text}</p>}
        {m.warning && (
          <p className="note note-warn" role="alert">
            {m.warning}
          </p>
        )}
        {!m.outgoing &&
          (m.answered ? (
            <p className="muted">{t.chat.request.toldPaid(name)}</p>
          ) : m.payable && m.address !== null && m.amount !== null ? (
            <button
              type="button"
              className="primary"
              onClick={() =>
                onPay(
                  {
                    address: m.address!,
                    amount: m.amount,
                    message: m.text || null,
                    warning: m.warning,
                  },
                  { contact, message: m.id, name },
                )
              }
            >
              {t.chat.request.pay}
            </button>
          ) : (
            <p className="muted">{t.chat.request.cantPay}</p>
          ))}
      </>
    );
  } else if (m.kind === "paid") {
    // Their word only: whether money arrived shows in History, never here.
    body = m.outgoing ? (
      <p>
        {fill(t.chat.request.youSaidPaid, {
          transaction: <span className="mono">{shorten(m.text)}</span>,
        })}
      </p>
    ) : (
      <p>
        {fill(t.chat.request.theySaidPaid, {
          name,
          transaction: m.text !== "" && (
            <>
              {" "}
              {fill(t.chat.request.paidTransaction, {
                transaction: <span className="mono">{shorten(m.text)}</span>,
              })}
            </>
          ),
        })}
      </p>
    );
  } else {
    body = <p className="chat-text">{m.text}</p>;
  }
  return (
    <li className={m.outgoing ? "chat-message chat-out" : "chat-message chat-in"}>
      <span className="muted">
        {who} · {when(m.stored_at)}
      </span>
      {body}
    </li>
  );
}

/** How near the bottom (in pixels) still counts as reading the newest. */
const NEAR_BOTTOM_PX = 48;

/** Keeps a message list on its newest message (the bottom; lists are oldest
 * first): when the chat opens, and when a new message arrives while the
 * reader is at or near the bottom. Someone who scrolled up to read older
 * messages is left where they are, unless they send one themselves
 * (`toNewest`). `newest` names the newest message, so a new one is noticed
 * even when the list is full (the latest 200) and its length no longer
 * changes. */
function useNewestInView(newest: string) {
  const list = useRef<HTMLUListElement>(null);
  const atBottom = useRef(true);
  useEffect(() => {
    const el = list.current;
    if (el && atBottom.current) el.scrollTop = el.scrollHeight;
  }, [newest]);
  const onScroll = useCallback(() => {
    const el = list.current;
    if (el) atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight <= NEAR_BOTTOM_PX;
  }, []);
  // Their own message: show it, wherever they were.
  const toNewest = useCallback(() => {
    atBottom.current = true;
  }, []);
  return { list, onScroll, toNewest };
}

/** What changes when a list gets a new newest message. */
function newestKey(messages: readonly unknown[]): string {
  return `${messages.length}:${JSON.stringify(messages[messages.length - 1] ?? null)}`;
}

function Thread({
  contact,
  onBack,
  onPay,
  onAdd,
  reload,
}: {
  contact: ChatContact;
  onBack: () => void;
  onPay: (request: LinkRequest, from: ChatPayment) => void;
  onAdd: () => void;
  reload: () => void;
}) {
  const t = useMessages();
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [text, setText] = useState("");
  const [asking, setAsking] = useState(false);
  const [amount, setAmount] = useState("");
  const [note, setNote] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const id = contact.id;

  const load = useCallback(async () => {
    try {
      setMessages(await api.chatMessages(id, 200));
    } catch (err) {
      setError(errorText(err));
    }
  }, [id]);
  usePoll(load, 3000);

  // Open on screen: what arrived counts as read.
  useEffect(() => {
    if (contact.unread > 0) void api.chatMarkRead(id).then(reload, () => undefined);
  }, [id, contact.unread, reload]);

  const { list, onScroll, toNewest } = useNewestInView(newestKey(messages));

  async function send(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.chatSendText(id, text);
      setText("");
      toNewest();
      await load();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function ask(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.chatRequestPayment(id, amount, note);
      setAmount("");
      setNote("");
      setAsking(false);
      await load();
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }

  async function cancelPending() {
    setError(null);
    try {
      await api.chatCancelPending(id);
      reload();
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <section className="card" aria-labelledby="chat-thread-heading">
      <div className="row">
        <div>
          <h1 id="chat-thread-heading" className="chat-name" tabIndex={-1}>
            {contact.name || t.chat.someone}
          </h1>
          <p className="chat-sub">{t.chat.thread.encrypted}</p>
        </div>
        <span className="spacer" />
        <button type="button" onClick={onBack}>
          {t.chat.backToChats}
        </button>
      </div>
      {contact.no_answer ? (
        <div className="note note-warn" role="status">
          <p>{t.chat.thread.noAnswer(contact.name || t.chat.them)}</p>
          <p className="muted">{t.chat.thread.stopWaitingNote}</p>
          <button type="button" onClick={onAdd}>
            {t.chat.addSomeone}
          </button>{" "}
          <button type="button" onClick={cancelPending}>
            {t.chat.thread.stopWaiting}
          </button>
        </div>
      ) : contact.reconnecting ? (
        <div className="note" role="status">
          <p>{t.chat.thread.reconnecting(contact.name || t.chat.them)}</p>
          <button type="button" onClick={cancelPending}>
            {t.chat.thread.stopWaiting}
          </button>
        </div>
      ) : contact.needs_reconnect ? (
        <div className="note note-warn" role="status">
          <p>{t.chat.thread.needsReconnect}</p>
          <button type="button" onClick={onAdd}>
            {t.chat.addSomeone}
          </button>
        </div>
      ) : !contact.confirmed ? (
        <p className="note" role="status">
          {t.chat.thread.waitingAnswer}
        </p>
      ) : (
        contact.pending > 0 && (
          <div className="note note-warn" role="status">
            <p>{t.chat.thread.pendingInvite}</p>
            <button type="button" onClick={cancelPending}>
              {t.chat.thread.cancelThatInvite}
            </button>
          </div>
        )
      )}
      <details>
        <summary>{t.chat.thread.checkSafety}</summary>
        <p>{t.chat.thread.safetyIntro}</p>
        <p className="mono">{contact.safety_code}</p>
      </details>
      {messages.length === 0 ? (
        <p className="muted">{t.chat.noMessages}</p>
      ) : (
        <ul className="plain chat-messages" aria-label={t.chat.messages} ref={list} onScroll={onScroll}>
          {messages.map((m, i) => (
            <Message
              key={`${m.stored_at}-${i}`}
              m={m}
              name={contact.name || t.chat.someone}
              contact={contact.id}
              onPay={onPay}
            />
          ))}
        </ul>
      )}
      {!contact.needs_reconnect && (
        <>
          <form onSubmit={send} className="chat-compose">
            <Field label={t.chat.message}>
              <textarea value={text} rows={3} onChange={(e) => setText(e.target.value)} />
            </Field>
            <button className="primary" type="submit" disabled={busy || text.trim() === ""}>
              {t.chat.send}
            </button>{" "}
            <button type="button" onClick={() => setAsking(!asking)} aria-expanded={asking}>
              {t.chat.thread.askForMoney}
            </button>
          </form>
          {asking && (
            <form onSubmit={ask} aria-label={t.chat.thread.askForMoney}>
              <p>{t.chat.thread.askIntro}</p>
              <Field label={t.chat.thread.amountKstd}>
                <input value={amount} inputMode="decimal" onChange={(e) => setAmount(e.target.value)} />
              </Field>
              <Field label={t.chat.thread.whatFor}>
                <input value={note} maxLength={80} onChange={(e) => setNote(e.target.value)} />
              </Field>
              <button className="primary" type="submit" disabled={busy || amount.trim() === ""}>
                {t.chat.thread.sendRequest}
              </button>
            </form>
          )}
        </>
      )}
      <ErrorNote message={error} />
    </section>
  );
}

/** Contacts who have answered: the only ones who can be put in a group. */
function Pick({
  contacts,
  picked,
  onChange,
  label,
}: {
  contacts: ChatContact[];
  picked: number[];
  onChange: (picked: number[]) => void;
  label: string;
}) {
  const m = useMessages();
  const ready = contacts.filter((c) => c.confirmed && !c.needs_reconnect);
  if (ready.length === 0) {
    return <p className="note">{m.chat.group.noOneToAdd}</p>;
  }
  return (
    <fieldset className="choice">
      <legend>{label}</legend>
      {ready.map((c) => (
        <label key={c.id} className="check">
          <input
            type="checkbox"
            checked={picked.includes(c.id)}
            onChange={(e) =>
              onChange(e.target.checked ? [...picked, c.id] : picked.filter((p) => p !== c.id))
            }
          />{" "}
          {c.name || m.chat.someone}
        </label>
      ))}
    </fieldset>
  );
}

/** Start a group you run: a name and who's in it. */
function NewGroup({
  contacts,
  onBack,
  onMade,
}: {
  contacts: ChatContact[];
  onBack: () => void;
  onMade: (group: number) => void;
}) {
  const m = useMessages();
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<number[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function make(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onMade(await api.chatCreateGroup(name, picked));
    } catch (err) {
      setError(errorText(err));
    }
    setBusy(false);
  }
  return (
    <form className="card narrow" onSubmit={make} aria-labelledby="chat-new-group-heading">
      <div className="row">
        <h1 id="chat-new-group-heading">{m.chat.group.newTitle}</h1>
        <span className="spacer" />
        <button type="button" onClick={onBack}>
          {m.chat.backToChats}
        </button>
      </div>
      <p>{m.chat.group.newIntro}</p>
      <Field label={m.chat.group.name}>
        <input value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />
      </Field>
      <Pick contacts={contacts} picked={picked} onChange={setPicked} label={m.chat.whoToAsk} />
      <ErrorNote message={error} />
      <button className="primary" type="submit" disabled={busy || name.trim() === "" || picked.length === 0}>
        {m.chat.group.create}
      </button>
    </form>
  );
}

/** Someone asked you into a group: join, or say no. */
function GroupInvite({ group, onDone }: { group: ChatGroup; onDone: () => void }) {
  const m = useMessages();
  const [error, setError] = useState<string | null>(null);
  async function answer(join: boolean) {
    setError(null);
    try {
      await (join ? api.chatGroupJoin(group.id) : api.chatGroupLeave(group.id));
      onDone();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <li className="note" aria-label={m.chat.group.inviteTo(group.name || m.chat.group.aGroup)}>
      <p>
        {fill(m.chat.group.askedYouIn, {
          admin: <strong className="wrap">{group.admin_name || m.chat.someone}</strong>,
          group: <strong className="wrap">{group.name || m.chat.group.noName}</strong>,
        })}
      </p>
      <button type="button" className="primary" onClick={() => answer(true)}>
        {m.chat.group.join}
      </button>{" "}
      <button type="button" onClick={() => answer(false)}>
        {m.chat.group.noThanks}
      </button>
      <ErrorNote message={error} />
    </li>
  );
}

/** One member, with Remove for the group's admin (after a confirm). */
function MemberRow({
  m,
  canRemove,
  onRemove,
}: {
  m: ChatGroupMember;
  canRemove: boolean;
  onRemove: (m: ChatGroupMember) => Promise<void>;
}) {
  const t = useMessages();
  const [confirm, setConfirm] = useState(false);
  const name = m.you ? t.chat.you : m.name || t.chat.group.memberNotConnected;
  return (
    <li>
      <strong className="wrap">{name}</strong>
      {m.admin && <span className="badge"> {t.chat.group.runsIt}</span>}
      {!m.you && !m.linked && <span className="badge badge-wait"> {t.chat.group.notConnectedYet}</span>}
      {!m.you && <span className="mono muted"> · {m.safety_code}</span>}
      {canRemove && !m.you && (
        confirm ? (
          <span>
            {" "}
            {t.chat.group.removeConfirm(name)}{" "}
            <button type="button" className="primary" onClick={() => void onRemove(m)}>
              {t.chat.group.yesRemove}
            </button>{" "}
            <button type="button" onClick={() => setConfirm(false)}>
              {t.common.back}
            </button>
          </span>
        ) : (
          <>
            {" "}
            <button type="button" onClick={() => setConfirm(true)}>
              {t.chat.group.remove}
            </button>
          </>
        )
      )}
    </li>
  );
}

function GroupThread({
  group,
  contacts,
  onBack,
  reload,
}: {
  group: ChatGroup;
  contacts: ChatContact[];
  onBack: () => void;
  reload: () => void;
}) {
  const t = useMessages();
  const [messages, setMessages] = useState<ChatGroupMessage[]>([]);
  const [text, setText] = useState("");
  const [adding, setAdding] = useState(false);
  const [picked, setPicked] = useState<number[]>([]);
  const [leaving, setLeaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const id = group.id;
  const title = group.name || t.chat.group.fallbackTitle;

  const load = useCallback(async () => {
    try {
      setMessages(await api.chatGroupMessages(id, 200));
    } catch (err) {
      setError(errorText(err));
    }
  }, [id]);
  usePoll(load, 3000);

  useEffect(() => {
    if (group.unread > 0) void api.chatGroupMarkRead(id).then(reload, () => undefined);
  }, [id, group.unread, reload]);

  const { list, onScroll, toNewest } = useNewestInView(newestKey(messages));

  async function run(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await action();
      reload();
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function send(e: FormEvent) {
    e.preventDefault();
    if (await run(() => api.chatGroupSendText(id, text))) {
      setText("");
      toNewest();
      await load();
    }
  }

  const inIt = group.state === "joined";
  const canWrite = inIt && !group.needs_check;
  const notIn = contacts.filter(
    (c) => !group.members.some((m) => m.contact === c.id),
  );

  return (
    <section className="card" aria-labelledby="chat-group-heading">
      <div className="row">
        <h1 id="chat-group-heading" className="chat-name" tabIndex={-1}>
          {title}
        </h1>
        <span className="spacer" />
        <button type="button" onClick={onBack}>
          {t.chat.backToChats}
        </button>
      </div>
      {group.state === "joining" && (
        <p className="note" role="status">
          {t.chat.group.waitingLetIn(group.admin_name || t.chat.group.theAdmin)}
        </p>
      )}
      {group.state === "removed" && (
        <p className="note note-warn" role="status">
          {t.chat.group.removed(group.admin_name || t.chat.group.theAdmin)}
        </p>
      )}
      {group.state === "left" && (
        <p className="note" role="status">
          {t.chat.group.left}
        </p>
      )}
      {group.needs_check && (
        <div className="note note-warn" role="alert">
          <p>{t.chat.group.needsCheck}</p>
          <button
            type="button"
            className="primary"
            disabled={busy}
            onClick={() => void run(() => api.chatGroupConfirm(id))}
          >
            {t.chat.group.everyoneListed}
          </button>
        </div>
      )}
      {group.waiting > 0 && canWrite && (
        <p className="note" role="status">
          {t.chat.group.waiting(group.waiting)}
        </p>
      )}
      <details open={group.needs_check}>
        <summary>
          {group.admin && group.invited > 0
            ? t.chat.group.whoIsInAsked(group.members.length, group.invited)
            : t.chat.group.whoIsIn(group.members.length)}
        </summary>
        <p className="muted">
          {group.admin
            ? t.chat.group.youRunIt
            : t.chat.group.adminRunsIt(group.admin_name || t.chat.group.itsAdmin)}
        </p>
        <ul className="plain" aria-label={t.chat.group.members}>
          {group.members.map((m) => (
            <MemberRow
              key={m.id}
              m={m}
              canRemove={group.admin && inIt}
              onRemove={async (member) => {
                await run(() => api.chatGroupRemove(id, member.id));
              }}
            />
          ))}
        </ul>
        {group.admin && inIt && (
          adding ? (
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                if (await run(() => api.chatGroupAdd(id, picked))) {
                  setPicked([]);
                  setAdding(false);
                }
              }}
            >
              <Pick contacts={notIn} picked={picked} onChange={setPicked} label={t.chat.whoToAsk} />
              <button className="primary" type="submit" disabled={busy || picked.length === 0}>
                {t.chat.group.askThem}
              </button>{" "}
              <button type="button" onClick={() => setAdding(false)}>
                {t.common.back}
              </button>
            </form>
          ) : (
            <button type="button" onClick={() => setAdding(true)}>
              {t.chat.group.addPeople}
            </button>
          )
        )}
      </details>
      {messages.length === 0 ? (
        <p className="muted">{t.chat.noMessages}</p>
      ) : (
        <ul className="plain chat-messages" aria-label={t.chat.messages} ref={list} onScroll={onScroll}>
          {messages.map((m, i) => (
            <li key={`${m.stored_at}-${i}`} className={m.outgoing ? "chat-message chat-out" : "chat-message chat-in"}>
              <span className="muted">
                {m.outgoing ? t.chat.you : m.from || t.chat.group.someoneGone} · {when(m.stored_at)}
              </span>
              <p className="chat-text">{m.text}</p>
            </li>
          ))}
        </ul>
      )}
      {canWrite && (
        <form onSubmit={send}>
          <Field label={t.chat.message} hint={t.chat.group.writeHint}>
            <textarea value={text} rows={3} onChange={(e) => setText(e.target.value)} />
          </Field>
          <button className="primary" type="submit" disabled={busy || text.trim() === ""}>
            {t.chat.send}
          </button>
        </form>
      )}
      {(group.state === "joined" || group.state === "joining") && (
        leaving ? (
          <div className="note note-warn">
            <p>
              {group.admin
                ? t.chat.group.closeConfirm(title)
                : t.chat.group.leaveConfirm(title, group.admin_name || t.chat.group.itsAdmin)}
            </p>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={async () => {
                if (await run(() => api.chatGroupLeave(id))) setLeaving(false);
              }}
            >
              {group.admin ? t.chat.group.yesClose : t.chat.group.yesLeave}
            </button>{" "}
            <button type="button" onClick={() => setLeaving(false)}>
              {t.common.back}
            </button>
          </div>
        ) : (
          <button type="button" onClick={() => setLeaving(true)}>
            {group.admin ? t.chat.group.close : t.chat.group.leave}
          </button>
        )
      )}
      <ErrorNote message={error} />
    </section>
  );
}

function groupState(g: ChatGroup): string | null {
  const m = messages().chat.group;
  if (g.needs_check) return m.stateCheck;
  if (g.state === "joining") return m.stateJoining;
  if (g.state === "removed") return m.stateRemoved;
  if (g.state === "left") return m.stateLeft;
  return null;
}

function contactState(c: ChatContact): string | null {
  const m = messages().chat.contactState;
  if (c.no_answer) return m.noAnswer;
  if (c.reconnecting) return m.reconnecting;
  if (c.needs_reconnect) return m.needsReconnect;
  if (!c.confirmed) return m.waiting;
  return null;
}

export function Chat({
  onPay,
}: {
  onPay: (request: LinkRequest, from: ChatPayment) => void;
}) {
  const m = useMessages();
  const [status, setStatus] = useState<ChatStatus | null>(null);
  const [contacts, setContacts] = useState<ChatContact[]>([]);
  const [groups, setGroups] = useState<ChatGroup[]>([]);
  const [view, setView] = useState<"list" | "add" | "new-group" | number | { group: number } | { channel: string }>("list");
  const [channels, setChannels] = useState<Channel[]>([]);
  // The official channels, apart from chat's own round: reading them is
  // network work Rust does at most every 20 seconds.
  const loadChannels = useCallback(async () => {
    try {
      setChannels(await api.channels());
    } catch {
      // Tried again on the next round.
    }
  }, []);
  usePoll(loadChannels, 15000);

  const load = useCallback(async () => {
    try {
      const now = await api.chatStatus();
      setStatus(now);
      setContacts(now.ready ? await api.chatContacts() : []);
      setGroups(now.ready ? await api.chatGroups() : []);
    } catch {
      // Tried again on the next round.
    }
  }, []);
  usePoll(load, 3000);
  const reload = useCallback(() => void load(), [load]);

  if (!status) return <p className="note">{m.chat.opening}</p>;
  if (!status.ready) {
    if (status.can_set_up) return <SetUp onDone={reload} project={status.project_relays} />;
    return (
      <section className="card narrow">
        <h1>{m.chat.title}</h1>
        {status.problems.length > 0 ? (
          status.problems.map((p) => (
            <p key={p} className="note note-warn" role="status">
              {p}
            </p>
          ))
        ) : (
          <p>{m.chat.unavailable}</p>
        )}
      </section>
    );
  }

  const open = typeof view === "number" ? contacts.find((c) => c.id === view) : undefined;
  const openGroup =
    typeof view === "object" && "group" in view ? groups.find((g) => g.id === view.group) : undefined;
  const channel = typeof view === "object" && "channel" in view ? view.channel : null;
  const back = () => setView("list");

  // The right-hand pane (prototype: the open conversation).
  let main: ReactNode;
  if (open) {
    main = (
      <Thread key={open.id} contact={open} onBack={back} onPay={onPay} onAdd={() => setView("add")} reload={reload} />
    );
  } else if (openGroup) {
    main = <GroupThread key={openGroup.id} group={openGroup} contacts={contacts} onBack={back} reload={reload} />;
  } else if (view === "new-group") {
    main = (
      <NewGroup
        contacts={contacts}
        onBack={back}
        onMade={(group) => {
          setView({ group });
          reload();
        }}
      />
    );
  } else if (view === "add") {
    main = (
      <AddSomeone
        onBack={back}
        onConnected={() => {
          back();
          reload();
        }}
      />
    );
  } else if (channel) {
    main = (
      <OfficialChannel
        key={channel}
        channel={channel}
        info={channels.find((c) => c.id === channel)}
        onBack={back}
        reload={loadChannels}
      />
    );
  } else {
    main = (
      <div className="chat-empty">
        <p className="chat-empty-title">{m.chat.list.pickConversation}</p>
        <p className="muted">
          {m.chat.list.onlyYou}
          {status.relays.length > 0 && ` ${relayLine(status.relays, status.project_relays)}`}
        </p>
        {contacts.length === 0 && (
          <p>{m.chat.list.noOneYet}</p>
        )}
      </div>
    );
  }

  const listed = groups.filter((g) => g.state !== "invited");
  return (
    <>
      <h1 id="chat-heading" tabIndex={-1}>
        {m.chat.title}
      </h1>
      {status.needs_relays && <ChooseRelays onDone={reload} />}
      {status.name === "" && <ChooseName onDone={reload} />}
      {status.other_chat_elsewhere && <OtherChat onDone={reload} />}
      {status.problems.length > 0 && (
        <ul className="note note-warn" role="status" aria-label={m.chat.list.problems}>
          {status.problems.map((p) => (
            <li key={p}>{p}</li>
          ))}
        </ul>
      )}
      <section className="chat-two" aria-labelledby="chat-heading">
        <nav className="chat-list" aria-label={m.chat.list.conversations}>
          <div className="chat-actions">
            <button type="button" className="primary wide" onClick={() => setView("new-group")}>
              {m.chat.list.newGroup}
            </button>
            <button type="button" className="wide" onClick={() => setView("add")}>
              {m.chat.list.addSomeone}
            </button>
          </div>

          <p className="chat-section">
            {m.chat.list.officialHeading}
            {!channels.some((c) => c.note === null) && (
              <>
                {" "}
                <span className="soon">{m.chat.comingSoon}</span>
              </>
            )}
          </p>
          <ul className="plain" aria-label={m.chat.list.official}>
            {officialChannels(m).map((ch) => {
              const live = channels.find((c) => c.id === ch.id);
              return (
                <li key={ch.id}>
                  <button
                    type="button"
                    className="chat-contact"
                    aria-pressed={channel === ch.id}
                    onClick={() => setView({ channel: ch.id })}
                  >
                    <strong>{live?.name ?? ch.name}</strong>
                    <span className="muted">{live?.sub ?? ch.sub}</span>
                    {live && live.unread > 0 && <span className="badge badge-new"> {m.chat.newCount(live.unread)}</span>}
                  </button>
                </li>
              );
            })}
          </ul>

          {groups.some((g) => g.state === "invited") && (
            <ul className="plain" aria-label={m.chat.list.groupInvites}>
              {groups
                .filter((g) => g.state === "invited")
                .map((g) => (
                  <GroupInvite key={g.id} group={g} onDone={reload} />
                ))}
            </ul>
          )}
          {listed.length > 0 && (
            <>
              <p className="chat-section">{m.chat.list.groups}</p>
              <ul className="plain" aria-label={m.chat.list.groups}>
                {listed.map((g) => {
                  const state = groupState(g);
                  return (
                    <li key={g.id}>
                      <button
                        type="button"
                        className="chat-contact"
                        aria-pressed={openGroup?.id === g.id}
                        onClick={() => setView({ group: g.id })}
                      >
                        <strong>{g.name || m.chat.group.fallbackTitle}</strong>
                        <span className="muted">{m.chat.list.groupLine(g.members.length)}</span>
                        {g.unread > 0 && <span className="badge badge-new"> {m.chat.newCount(g.unread)}</span>}
                        {state && <span className="badge badge-wait"> {state}</span>}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </>
          )}

          <p className="chat-section">{m.chat.list.direct}</p>
          {contacts.length === 0 ? (
            <p className="muted chat-none">{m.chat.list.noneYet}</p>
          ) : (
            <ul className="plain" aria-label={m.chat.list.people}>
              {contacts.map((c) => {
                const state = contactState(c);
                return (
                  <li key={c.id}>
                    <button
                      type="button"
                      className="chat-contact"
                      aria-pressed={open?.id === c.id}
                      onClick={() => setView(c.id)}
                    >
                      <strong>{c.name || m.chat.someone}</strong>
                      <span className="muted">{m.chat.list.encrypted}</span>
                      {c.unread > 0 && <span className="badge badge-new"> {m.chat.newCount(c.unread)}</span>}
                      {state && <span className="badge badge-wait"> {state}</span>}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
          <p className="muted chat-fine">{m.chat.list.onlyYouAdd}</p>
        </nav>
        <div className="chat-main">{main}</div>
      </section>
    </>
  );
}

/** The official channels (wallet-prototype.dc.html, Chat): team posts,
 * signed by the team key and checked in Rust before they're shown, and open
 * rooms. What each channel can do comes from Rust (`api.channels()`); these
 * are the words around it, from the prototype. */
function officialChannels(m: Messages) {
  const c = m.chat.channels;
  return [
    { id: "dev", ...c.dev, placeholder: "", sendLabel: m.chat.send, warn: "" },
    { id: "general", ...c.general, sendLabel: m.chat.send },
    { id: "ideas", ...c.ideas, warn: "" },
    { id: "requests", ...c.requests, warn: "" },
  ];
}

function OfficialChannel({
  channel,
  info,
  onBack,
  reload,
}: {
  channel: string;
  info: Channel | undefined;
  onBack: () => void;
  reload: () => Promise<void>;
}) {
  const t = useMessages();
  const official = officialChannels(t);
  const ch = official.find((c) => c.id === channel) ?? official[0];
  const [messages, setMessages] = useState<ChannelMessage[]>([]);
  const { list, onScroll, toNewest } = useNewestInView(newestKey(messages));
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Works here: Rust says so, with nothing in the way.
  const works = info !== undefined && info.note === null;

  const load = useCallback(async () => {
    try {
      setMessages(await api.channelMessages(channel));
      // Opening it marked its posts as looked at: the list's count follows.
      await reload();
    } catch (err) {
      setError(errorText(err));
    }
  }, [channel, reload]);
  usePoll(load, 15000);

  async function run(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await action();
      await load();
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function send(e: FormEvent) {
    e.preventDefault();
    toNewest();
    if (await run(() => api.channelPost(channel, text))) setText("");
  }

  return (
    <section className="card chat-channel" aria-labelledby="chat-channel-heading">
      <div className="row">
        <h2 id="chat-channel-heading" className="chat-name">
          {info?.name ?? ch.name}
          {!works && (
            <>
              {" "}
              <span className="soon">{t.chat.comingSoon}</span>
            </>
          )}
        </h2>
        <span className="spacer" />
        <button type="button" className="small" onClick={onBack}>
          {t.chat.backToChats}
        </button>
      </div>
      <p className="muted">
        {works ? t.chat.channel.publicChannel : ch.about}
      </p>
      {info?.note && (
        <p className="note" role="status">
          {info.note}
        </p>
      )}
      {works && info?.problem && (
        <p className="note note-warn" role="status">
          {info.problem}
        </p>
      )}
      {works && ch.warn !== "" && <p className="note note-warn">{ch.warn}</p>}
      <p className="note">{t.chat.channel.neverFirst}</p>
      {works &&
        (messages.length === 0 ? (
          <p className="muted">{t.chat.channel.noPosts}</p>
        ) : (
          <ul className="plain chat-messages" aria-label={t.chat.channel.posts} ref={list} onScroll={onScroll}>
            {messages.map((m) => (
              <li key={m.id} className={m.mine ? "chat-message chat-out" : "chat-message chat-in"}>
                <span className={m.team ? "chat-sub" : "muted"}>
                  {m.team ? t.chat.channel.team : m.author} · {when(m.time)}
                </span>
                <p className="chat-text">{m.text}</p>
                {m.votes !== null && (
                  <button
                    type="button"
                    className="small"
                    aria-pressed={m.my_vote}
                    aria-label={t.chat.channel.voteFor(m.votes)}
                    disabled={busy || m.my_vote || !info?.can_vote}
                    onClick={() => void run(() => api.channelVote(channel, m.id))}
                  >
                    ▲ {m.votes}
                  </button>
                )}
              </li>
            ))}
          </ul>
        ))}
      {info?.can_post ? (
        <form onSubmit={send} className="chat-compose">
          <Field label={t.chat.message}>
            <textarea
              value={text}
              rows={2}
              maxLength={500}
              placeholder={ch.placeholder}
              onChange={(e) => setText(e.target.value)}
            />
          </Field>
          <button className="primary" type="submit" disabled={busy || text.trim() === ""}>
            {ch.sendLabel}
          </button>
        </form>
      ) : (
        info?.kind === "team" && (
          <p className="muted">{t.chat.channel.onlyTeam}</p>
        )
      )}
      <ErrorNote message={error} />
    </section>
  );
}
