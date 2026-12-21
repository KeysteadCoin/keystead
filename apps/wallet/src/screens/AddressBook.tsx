// The user's own names (ADR 0095): the address book in Send, and "Manage
// my addresses" in Receive. Local only; Rust checks every address.
import { useCallback, useEffect, useState, type FormEvent } from "react";
import { api, errorText, type ContactItem, type OwnAddressItem, type ReceiveInfo } from "../api";
import { ErrorNote, shorten } from "../components";
import { useMessages } from "../i18n";

/** The address book, loaded once and reloaded after a change. */
export function useAddressBook(): [ContactItem[], () => void] {
  const [contacts, setContacts] = useState<ContactItem[]>([]);
  const reload = useCallback(() => {
    api.addressBook().then(setContacts, () => setContacts([]));
  }, []);
  useEffect(reload, [reload]);
  return [contacts, reload];
}

/**
 * "Who are you paying?" (wallet-prototype.dc.html, Send): a row per saved
 * person with their address shortened, then "+ Someone new". Picking a
 * person fills in their address; Rust still checks it before every send.
 */
export function ContactChips({
  contacts,
  address,
  onPick,
  onNew,
  onChange,
}: {
  contacts: ContactItem[];
  address: string;
  onPick: (address: string) => void;
  onNew: () => void;
  onChange: () => void;
}) {
  const t = useMessages().tools.addressBook;
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (contacts.length === 0) return null;
  const chosen = contacts.some((c) => c.address === address.trim());
  async function remove(c: ContactItem) {
    setError(null);
    try {
      await api.removeContact(c.address);
      onChange();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <div className="payees">
      <div className="payees-head">
        <p className="flow-label" id="payees-label">
          {t.whoAreYouPaying}
        </p>
        <button
          type="button"
          className="link-button"
          aria-expanded={editing}
          onClick={() => setEditing(!editing)}
        >
          {editing ? t.done : t.editAddressBook}
        </button>
      </div>
      <div className="payee-list" role="group" aria-labelledby="payees-label">
        {contacts.map((c) =>
          editing ? (
            <div key={c.address} className="payee payee-edit">
              <span className="payee-name">{c.name}</span>
              <span className="mono payee-addr">{shorten(c.address, 8)}</span>
              <button type="button" className="small" onClick={() => void remove(c)}>
                {t.remove(c.name)}
              </button>
            </div>
          ) : (
            <button
              key={c.address}
              type="button"
              className="payee"
              aria-pressed={address.trim() === c.address}
              title={c.address}
              onClick={() => onPick(c.address)}
            >
              <span className="payee-coin" aria-hidden="true">
                KSTD
              </span>
              <span className="payee-name">{c.name}</span>
              <span className="mono payee-addr" aria-hidden="true">
                {shorten(c.address, 8)}
              </span>
            </button>
          ),
        )}
        {!editing && (
          <button type="button" className="payee payee-new" aria-pressed={!chosen} onClick={onNew}>
            {t.someoneNew}
          </button>
        )}
      </div>
      <ErrorNote message={error} />
    </div>
  );
}

/** Under a valid address that isn't in the address book yet: name it and
 * save it in one row (wallet-prototype.dc.html). */
export function SaveContact({ address, onSaved }: { address: string; onSaved: () => void }) {
  const t = useMessages().tools.addressBook;
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  async function save() {
    setError(null);
    try {
      await api.saveContact(address, name);
      setName("");
      onSaved();
    } catch (err) {
      setError(errorText(err));
    }
  }
  // Not a <form>: it sits inside Send's own form.
  return (
    <div className="save-contact" role="group" aria-label={t.saveToAddressBook}>
      <div className="save-contact-row">
        <input
          aria-label={t.theirName}
          placeholder={t.namePlaceholder}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              if (name.trim() !== "") void save();
            }
          }}
        />
        <button type="button" onClick={() => void save()} disabled={name.trim() === ""}>
          {t.saveToAddressBook}
        </button>
      </div>
      <ErrorNote message={error} />
    </div>
  );
}

/** One address's label, edited in place. */
function LabelEdit({ item, onSaved }: { item: OwnAddressItem; onSaved: () => void }) {
  const t = useMessages().tools.addressBook;
  const [label, setLabel] = useState(item.label ?? "");
  const [error, setError] = useState<string | null>(null);
  async function save() {
    setError(null);
    try {
      await api.setAddressLabel(item.address, label);
      onSaved();
    } catch (err) {
      setError(errorText(err));
    }
  }
  return (
    <div className="row label-edit">
      <input
        aria-label={t.labelFor(shorten(item.address))}
        value={label}
        placeholder={t.labelPlaceholder}
        onChange={(e) => setLabel(e.target.value)}
      />
      <button type="button" className="small" onClick={() => void save()}>
        {t.saveLabel}
      </button>
      <ErrorNote message={error} />
    </div>
  );
}

/** "Manage my addresses" (ux-guide §4, Receive): the addresses handed
 * out, their labels, and a new one. */
export function MyAddresses({ onShow }: { onShow: (info: ReceiveInfo) => void }) {
  const t = useMessages().tools.addressBook;
  const [items, setItems] = useState<OwnAddressItem[]>([]);
  const [editing, setEditing] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const [error, setError] = useState<string | null>(null);
  const reload = useCallback(() => {
    api.ownAddresses().then(setItems, (e) => setError(errorText(e)));
  }, []);
  useEffect(reload, [reload]);

  async function make(e: FormEvent) {
    e.preventDefault();
    setError(null);
    try {
      onShow(await api.newAddress(label));
      setLabel("");
      reload();
    } catch (err) {
      setError(errorText(err));
    }
  }

  async function show(address: string) {
    setError(null);
    try {
      onShow(await api.ownAddressInfo(address));
    } catch (err) {
      setError(errorText(err));
    }
  }

  return (
    <section className="inset" aria-labelledby="my-addresses-heading">
      <h3 id="my-addresses-heading">{t.myAddresses}</h3>
      <ul className="plain my-addresses">
        {items.map((a) => (
          <li key={a.address}>
            <div className="my-address">
              <span>
                <strong>{a.label ?? t.noLabel}</strong>{" "}
                <span className="mono muted">{shorten(a.address)}</span>
              </span>
              <span className={a.paid ? "badge" : "badge badge-wait"}>
                {a.current ? t.shownNow : a.paid ? t.paid : t.notPaidYet}
              </span>
            </div>
            <div className="row">
              <button type="button" className="small" onClick={() => void show(a.address)}>
                {t.showAddress}
              </button>
              <button
                type="button"
                className="small"
                aria-expanded={editing === a.address}
                onClick={() => setEditing(editing === a.address ? null : a.address)}
              >
                {a.label ? t.changeLabel : t.addLabel}
              </button>
            </div>
            {editing === a.address && (
              <LabelEdit
                item={a}
                onSaved={() => {
                  setEditing(null);
                  reload();
                }}
              />
            )}
          </li>
        ))}
      </ul>
      <form className="row label-edit" onSubmit={make}>
        <input
          aria-label={t.labelForNew}
          value={label}
          placeholder={t.labelPlaceholder}
          onChange={(e) => setLabel(e.target.value)}
        />
        <button type="submit" className="small">
          {t.newAddress}
        </button>
      </form>
      <p className="muted">
        {t.privacyNote}
      </p>
      <ErrorNote message={error} />
    </section>
  );
}
