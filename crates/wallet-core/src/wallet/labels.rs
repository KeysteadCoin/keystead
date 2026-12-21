//! Names the user gives things, kept on this computer only (ADR 0095): an
//! address book of people to pay, labels on this wallet's own receive
//! addresses, and names for stakes. Plain text in `wallet.db`, which is
//! not encrypted, so nothing here is trusted for anything but display:
//! every address is checked against its network, and an own address is
//! re-derived from the keys before it is shown as ours. No key is made or
//! used here beyond the receive addresses the wallet already derives.

use rusqlite::{params, OptionalExtension};

use super::{lock_from, KeyChain, Wallet, WalletError, MAX_OPEN_REQUESTS};
use crate::link::display_safe;
use keystead_common::address;

/// The longest name or label, in characters.
pub const MAX_LABEL_CHARS: usize = 40;
/// The most people the address book holds.
pub const MAX_CONTACTS: usize = 1_000;

/// One person in the address book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub address: String,
    pub name: String,
}

/// One of this wallet's receive addresses that has been handed out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnAddress {
    pub address: String,
    pub label: Option<String>,
    /// Money has arrived at it.
    pub paid: bool,
    /// The one Receive shows now.
    pub current: bool,
}

/// A name as typed, made safe to show (no hidden or control characters,
/// one line), or `None` when nothing is left. Longer than
/// [`MAX_LABEL_CHARS`] is refused, not cut, so a name never changes
/// silently.
pub fn clean_label(text: &str) -> Result<Option<String>, WalletError> {
    let one_line = one_line(text);
    if one_line.chars().count() > MAX_LABEL_CHARS {
        return Err(WalletError::BadLabel);
    }
    Ok((!one_line.is_empty()).then_some(one_line))
}

/// `text` safe to show on one line: whitespace (tabs and line breaks are
/// control characters, which `display_safe` would remove outright) becomes
/// single spaces, and hidden and control characters go.
fn one_line(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    display_safe(&spaced)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A name read back from `wallet.db`, which is not encrypted and may have
/// been edited: made safe to show again, and never longer than a name
/// typed here could be (review of ADR 0095).
fn stored(text: String) -> String {
    one_line(&text).chars().take(MAX_LABEL_CHARS).collect()
}

impl Wallet {
    /// The address book, by name.
    pub fn address_book(&self) -> Result<Vec<Contact>, WalletError> {
        let hrp = self.params.hrp;
        let rows: Vec<(Vec<u8>, String)> = self
            .db
            .prepare("SELECT lock, name FROM address_book ORDER BY name COLLATE NOCASE, lock")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (lock, name) in rows {
            // A row edited into something that isn't an address is skipped.
            let Ok(lock) = lock_from(lock) else { continue };
            out.push(Contact {
                address: address::encode(hrp, &lock.0)?,
                name: stored(name),
            });
        }
        Ok(out)
    }

    /// Adds someone to the address book, or renames them. The address must
    /// be one of this network's.
    pub fn save_contact(&mut self, text: &str, name: &str) -> Result<Contact, WalletError> {
        let lock = address::decode(self.params.hrp, text.trim())?;
        let name = clean_label(name)?.ok_or(WalletError::BadLabel)?;
        let known: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM address_book WHERE lock = ?1)",
            params![lock.to_vec()],
            |row| row.get(0),
        )?;
        if !known {
            let count: usize =
                self.db
                    .query_row("SELECT COUNT(*) FROM address_book", [], |row| row.get(0))?;
            if count >= MAX_CONTACTS {
                return Err(WalletError::AddressBookFull);
            }
        }
        self.db.execute(
            "INSERT INTO address_book (lock, name) VALUES (?1, ?2)
             ON CONFLICT (lock) DO UPDATE SET name = excluded.name",
            params![lock.to_vec(), name],
        )?;
        Ok(Contact {
            address: address::encode(self.params.hrp, &lock)?,
            name,
        })
    }

    /// Takes someone out of the address book. Nothing else changes: their
    /// payments stay in history.
    pub fn remove_contact(&mut self, text: &str) -> Result<(), WalletError> {
        let lock = address::decode(self.params.hrp, text.trim())?;
        self.db.execute(
            "DELETE FROM address_book WHERE lock = ?1",
            params![lock.to_vec()],
        )?;
        Ok(())
    }

    /// The address book's addresses, as locks, for the look-alike check.
    pub(super) fn contact_locks(&self) -> Result<Vec<Vec<u8>>, WalletError> {
        Ok(self
            .db
            .prepare("SELECT lock FROM address_book")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// This wallet's receive addresses that have been handed out (used,
    /// labelled, or the one Receive shows now), newest first, each checked
    /// against the keys.
    pub fn own_addresses(&self) -> Result<Vec<OwnAddress>, WalletError> {
        if !self.backup_confirmed()? {
            return Err(WalletError::BackupNotConfirmed);
        }
        let current = self.receive_lock()?;
        let rows: Vec<(u32, Vec<u8>, bool, Option<String>)> = self
            .db
            .prepare(
                "SELECT a.idx, a.lock,
                        EXISTS (SELECT 1 FROM coins c WHERE c.lock = a.lock),
                        l.label
                 FROM addresses a LEFT JOIN address_labels l ON l.lock = a.lock
                 WHERE a.chain = ?1 AND (a.used = 1 OR l.label IS NOT NULL OR a.lock = ?2)
                 ORDER BY a.idx DESC",
            )?
            .query_map(
                params![KeyChain::Receive.number(), current.0.to_vec()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (index, lock, paid, label) in rows {
            let lock = self.checked_lock(KeyChain::Receive, index, lock)?;
            out.push(OwnAddress {
                address: address::encode(self.params.hrp, &lock.0)?,
                label: label.map(stored).filter(|l| !l.is_empty()),
                paid,
                current: lock == current,
            });
        }
        Ok(out)
    }

    /// A receive address never shown before, with a label, for "Manage my
    /// addresses": the one after Receive's, which may already have been
    /// given to someone, so it stays as it is. Unlike a chat request past
    /// the cap, it never gives an open address again: with
    /// [`MAX_OPEN_REQUESTS`] unpaid ones open it is refused, so a restore
    /// from the words still finds every payment (the unpaid run, Receive's
    /// own included, stays under the lookahead).
    pub fn new_labelled_address(&mut self, label: &str) -> Result<String, WalletError> {
        if !self.backup_confirmed()? {
            return Err(WalletError::BackupNotConfirmed);
        }
        let label = clean_label(label)?;
        if self.active_plan()?.is_some() {
            return Err(WalletError::PlanAddressOnly);
        }
        if self.open_request_addresses()?.len() >= MAX_OPEN_REQUESTS {
            return Err(WalletError::TooManyOpenAddresses);
        }
        let receive = KeyChain::Receive.number();
        let current = self.first_unused(KeyChain::Receive)?;
        // The lookahead keeps unused addresses past Receive's; none means
        // the database was edited or cut short.
        let (index, lock): (u32, Vec<u8>) = self
            .db
            .query_row(
                "SELECT idx, lock FROM addresses
                 WHERE chain = ?1 AND used = 0
                   AND idx > (SELECT idx FROM addresses WHERE chain = ?1 AND lock = ?2)
                 ORDER BY idx LIMIT 1",
                params![receive, current.0.to_vec()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| WalletError::Corrupt("no unused receive address is stored".into()))?;
        let lock = self.checked_lock(KeyChain::Receive, index, lock)?;
        // Handed out from now on, paid or not, with its label: both or
        // neither. The lookahead then moves past it.
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE addresses SET used = 1 WHERE chain = ?1 AND idx = ?2",
            params![receive, index],
        )?;
        if let Some(label) = &label {
            tx.execute(
                "INSERT INTO address_labels (lock, label) VALUES (?1, ?2)
                 ON CONFLICT (lock) DO UPDATE SET label = excluded.label",
                params![lock.0.to_vec(), label],
            )?;
        }
        tx.commit()?;
        self.ensure_lookahead()?;
        Ok(address::encode(self.params.hrp, &lock.0)?)
    }

    /// Labels one of this wallet's receive addresses; an empty label
    /// removes it. Refused for an address that isn't ours.
    pub fn set_address_label(&mut self, text: &str, label: &str) -> Result<(), WalletError> {
        let lock = address::decode(self.params.hrp, text.trim())?;
        let ours: Option<u32> = self
            .db
            .query_row(
                "SELECT idx FROM addresses WHERE chain = ?1 AND lock = ?2",
                params![KeyChain::Receive.number(), lock.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(index) = ours else {
            return Err(WalletError::NotOurAddress);
        };
        self.checked_lock(KeyChain::Receive, index, lock.to_vec())?;
        match clean_label(label)? {
            Some(label) => self.db.execute(
                "INSERT INTO address_labels (lock, label) VALUES (?1, ?2)
                 ON CONFLICT (lock) DO UPDATE SET label = excluded.label",
                params![lock.to_vec(), label],
            )?,
            None => self.db.execute(
                "DELETE FROM address_labels WHERE lock = ?1",
                params![lock.to_vec()],
            )?,
        };
        Ok(())
    }

    /// Names a stake, by the transaction that made it; an empty name
    /// removes it. A stake's name stays with that transaction, so it is
    /// there whether or not the stake is in a block yet.
    pub fn set_stake_name(&mut self, txid: &str, name: &str) -> Result<(), WalletError> {
        let txid = stake_key(txid).ok_or(WalletError::NoSuchStake)?;
        match clean_label(name)? {
            Some(name) => self.db.execute(
                "INSERT INTO stake_names (txid, name) VALUES (?1, ?2)
                 ON CONFLICT (txid) DO UPDATE SET name = excluded.name",
                params![txid, name],
            )?,
            None => self
                .db
                .execute("DELETE FROM stake_names WHERE txid = ?1", params![txid])?,
        };
        Ok(())
    }

    /// The name given to the stake made by `txid`, if any.
    pub fn stake_name(&self, txid: &str) -> Result<Option<String>, WalletError> {
        let Some(txid) = stake_key(txid) else {
            return Ok(None);
        };
        Ok(self
            .db
            .query_row(
                "SELECT name FROM stake_names WHERE txid = ?1",
                params![txid],
                |row| row.get(0),
            )
            .optional()?
            .map(stored)
            .filter(|n| !n.is_empty()))
    }
}

/// A transaction id as stored: 64 lowercase hex characters. A stake's id
/// ("txid:vout") is taken too, by its transaction.
fn stake_key(text: &str) -> Option<String> {
    let txid = text.split(':').next()?.trim().to_ascii_lowercase();
    (txid.len() == 64 && txid.bytes().all(|b| b.is_ascii_hexdigit())).then_some(txid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_one_safe_line_and_never_cut() {
        assert_eq!(
            clean_label("  Rent \n for\tOctober ").unwrap().as_deref(),
            Some("Rent for October")
        );
        assert_eq!(clean_label("Mo\u{202E}m").unwrap().as_deref(), Some("Mom"));
        assert_eq!(clean_label(" \u{200B} ").unwrap(), None);
        assert_eq!(
            clean_label(&"a".repeat(MAX_LABEL_CHARS))
                .unwrap()
                .map(|s| s.len()),
            Some(MAX_LABEL_CHARS)
        );
        assert!(matches!(
            clean_label(&"a".repeat(MAX_LABEL_CHARS + 1)),
            Err(WalletError::BadLabel)
        ));
    }

    #[test]
    fn stake_keys_are_transaction_ids() {
        let txid = "AB".repeat(32);
        assert_eq!(stake_key(&format!("{txid}:0")), Some("ab".repeat(32)));
        assert_eq!(stake_key("not a txid"), None);
        assert_eq!(stake_key(&"ab".repeat(31)), None);
    }

    use crate::keystore::KdfParams;
    use keystead_consensus::Network;

    const PASSWORD: &str = "a password";

    fn wallet() -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, PASSWORD, fast).unwrap();
        wallet.mark_backup_confirmed().unwrap();
        (dir, wallet)
    }

    fn someone(n: u8) -> String {
        address::encode(Network::Regtest.params().hrp, &[n; 32]).unwrap()
    }

    #[test]
    fn the_address_book_keeps_people_by_name_and_feeds_the_look_alike_check() {
        let (dir, mut wallet) = wallet();
        let (sam, alex) = (someone(1), someone(2));
        wallet.save_contact(&sam, "Sam").unwrap();
        wallet.save_contact(&alex, "  alex \n").unwrap();
        // Renaming keeps one entry.
        wallet.save_contact(&sam, "Sam B").unwrap();
        let book = wallet.address_book().unwrap();
        assert_eq!(
            book,
            [
                Contact {
                    address: alex.clone(),
                    name: "alex".into()
                },
                Contact {
                    address: sam.clone(),
                    name: "Sam B".into()
                },
            ]
        );
        // Their addresses are known to the look-alike check.
        let known = wallet.known_locks().unwrap();
        assert!(known.contains(&vec![1u8; 32]) && known.contains(&vec![2u8; 32]));

        // Refused: no name, a name too long, not an address, another network's.
        assert!(matches!(
            wallet.save_contact(&sam, " "),
            Err(WalletError::BadLabel)
        ));
        assert!(matches!(
            wallet.save_contact(&sam, &"x".repeat(MAX_LABEL_CHARS + 1)),
            Err(WalletError::BadLabel)
        ));
        assert!(wallet.save_contact("not an address", "Pat").is_err());
        let mainnet = address::encode(Network::Mainnet.params().hrp, &[3; 32]).unwrap();
        assert!(wallet.save_contact(&mainnet, "Pat").is_err());

        // Kept when the wallet opens again, and removable.
        drop(wallet);
        let mut again = Wallet::open(dir.path(), Network::Regtest, PASSWORD).unwrap();
        assert_eq!(again.address_book().unwrap().len(), 2);
        again.remove_contact(&alex).unwrap();
        assert_eq!(again.address_book().unwrap()[0].name, "Sam B");
        assert!(!again.known_locks().unwrap().contains(&vec![2u8; 32]));
    }

    #[test]
    fn the_address_book_has_a_limit() {
        let (_dir, mut wallet) = wallet();
        for n in 0..MAX_CONTACTS {
            let lock: [u8; 32] =
                std::array::from_fn(|i| if i < 8 { (n >> (i * 8)) as u8 } else { 9 });
            wallet
                .save_contact(
                    &address::encode(Network::Regtest.params().hrp, &lock).unwrap(),
                    "P",
                )
                .unwrap();
        }
        assert!(matches!(
            wallet.save_contact(&someone(200), "One more"),
            Err(WalletError::AddressBookFull)
        ));
        // Renaming someone already there still works.
        let first = wallet.address_book().unwrap()[0].address.clone();
        wallet.save_contact(&first, "Renamed").unwrap();
    }

    #[test]
    fn labelled_addresses_are_new_ours_and_capped() {
        let (_dir, mut wallet) = wallet();
        let current = wallet.receive_address().unwrap();
        let rent = wallet.new_labelled_address("Rent").unwrap();
        assert_ne!(rent, current, "a new address, not the one Receive showed");
        assert_eq!(
            wallet.receive_address().unwrap(),
            current,
            "Receive's stays as it was"
        );
        let listed = wallet.own_addresses().unwrap();
        let shown = listed.iter().find(|a| a.address == rent).unwrap();
        assert_eq!(shown.label.as_deref(), Some("Rent"));
        assert!(!shown.paid && !shown.current);
        assert!(listed
            .iter()
            .any(|a| a.current && a.address == wallet.receive_address().unwrap()));

        // Relabel, then clear.
        wallet.set_address_label(&rent, "Rent, flat 2").unwrap();
        let label = |w: &Wallet| {
            w.own_addresses()
                .unwrap()
                .into_iter()
                .find(|a| a.address == rent)
                .unwrap()
                .label
        };
        assert_eq!(label(&wallet).as_deref(), Some("Rent, flat 2"));
        wallet.set_address_label(&rent, "").unwrap();
        assert_eq!(label(&wallet), None);

        // Never someone else's address.
        assert!(matches!(
            wallet.set_address_label(&someone(4), "Mine?"),
            Err(WalletError::NotOurAddress)
        ));

        // At most MAX_OPEN_REQUESTS unpaid ones: refused, never given again.
        let mut made = vec![rent];
        while made.len() < MAX_OPEN_REQUESTS {
            made.push(wallet.new_labelled_address("").unwrap());
        }
        assert!(matches!(
            wallet.new_labelled_address("One more"),
            Err(WalletError::TooManyOpenAddresses)
        ));
        let unique: std::collections::BTreeSet<_> = made.iter().collect();
        assert_eq!(unique.len(), MAX_OPEN_REQUESTS);
    }

    #[test]
    fn no_new_address_before_the_recovery_phrase_is_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, PASSWORD, fast).unwrap();
        assert!(matches!(
            wallet.new_labelled_address("Rent"),
            Err(WalletError::BackupNotConfirmed)
        ));
    }

    /// Review of ADR 0095: a chat request past the cap never reuses an
    /// address the user labelled (and gave to someone in particular).
    #[test]
    fn chat_requests_past_the_cap_never_reuse_a_labelled_address() {
        let (_dir, mut wallet) = wallet();
        let rent = wallet.new_labelled_address("Rent").unwrap();
        let mut requests = Vec::new();
        while wallet.open_request_addresses().unwrap().len() < MAX_OPEN_REQUESTS {
            requests.push(wallet.request_address().unwrap().address);
        }
        for _ in 0..(2 * MAX_OPEN_REQUESTS) {
            let again = wallet.request_address().unwrap().address;
            assert_ne!(again, rent);
            assert!(requests.contains(&again));
        }
        // All of them labelled: refused rather than reusing one.
        for address in &requests {
            wallet.set_address_label(address, "Someone").unwrap();
        }
        assert!(matches!(
            wallet.request_address(),
            Err(WalletError::TooManyOpenAddresses)
        ));
    }

    #[test]
    fn names_edited_in_the_database_are_made_safe_again() {
        let (_dir, mut wallet) = wallet();
        let sam = someone(1);
        wallet.save_contact(&sam, "Sam").unwrap();
        let long = "y".repeat(500);
        wallet
            .db
            .execute(
                "UPDATE address_book SET name = ?1",
                params![format!("Ev\u{202E}il\n{long}")],
            )
            .unwrap();
        let name = &wallet.address_book().unwrap()[0].name;
        assert!(name.starts_with("Evil "));
        assert_eq!(name.chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn stakes_can_be_named_by_their_transaction() {
        let (_dir, mut wallet) = wallet();
        let txid = "cd".repeat(32);
        wallet
            .set_stake_name(&format!("{txid}:0"), "Holiday")
            .unwrap();
        assert_eq!(
            wallet.stake_name(&txid).unwrap().as_deref(),
            Some("Holiday")
        );
        assert_eq!(
            wallet.stake_name(&format!("{txid}:1")).unwrap().as_deref(),
            Some("Holiday")
        );
        wallet.set_stake_name(&txid, "").unwrap();
        assert_eq!(wallet.stake_name(&txid).unwrap(), None);
        assert!(matches!(
            wallet.set_stake_name("nope", "Holiday"),
            Err(WalletError::NoSuchStake)
        ));
    }
}
