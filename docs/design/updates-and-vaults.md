# Later: in-app updates, announcements, and multisig Vaults

Status: **parked**, for when the feature set is further along. Nothing here is decided or built. Each part needs its own plan from Code, the owner's sign-off, and the separate review, because both touch key handling.

Suggested order: **updates first** (they're how every later fix reaches people), then **Vaults**, before outside testers keep real-looking balances.

---

## Part 1 — Updates and announcements

### The problem
Simple-mode users rarely update unless the app asks them to. Update notices are also a classic scam ("urgent update, download here"), so they must be impossible to fake.

### 1. Announcements nobody can miss
- **Signed.** Each announcement is signed with an offline team key and checked in Rust against a public key built into the app. Unsigned or badly signed ones are dropped silently and logged.
- **Text only.** No links, no addresses, no requests. The only possible action is **Update now**, which goes to the built-in updater. A forged or stolen announcement can't point anyone to a fake download or ask for recovery words.
- **Three levels:**
  | Level | Shown as | Goes away |
  |---|---|---|
  | Info | Banner on Home | When dismissed |
  | Important | Banner on every screen | When updated |
  | Critical (security fix, or network upgrade the wallet must follow) | Full-screen notice on every app start: "Update now" / "Remind me later" | When updated |
- **A network-version warning from the chain itself.** When most recent blocks signal rules this version doesn't know (ADR 0053 version-bit signals), show the Important banner "Most of the network runs a newer version: update to stay on the same chain." It needs no server and can't be faked.
- **Also in Notifications:** an entry for each new version ("Update ready: Keystead 0.4.2 · Signed by the Keystead team. Signature checked ✓", as in the prototype).

### 2. Settings → Updates
- The current version: "Keystead 0.4.1 · Up to date" or "0.4.2 available", with plain-language release notes.
- **Update now:** downloads, checks the signature and installs in one step, via the Tauri v2 updater plugin. That plugin only installs updates signed with the release key, whose public key is built into the app.
- **Check for updates automatically:** a switch, on by default.
- **Before restarting,** the app warns that mining and staking votes pause for about a minute.
- **Wallet data is untouched.**

### Decisions for the owner
- **Who holds the update signing key.** It's the most powerful key in the project, since it can push code to every wallet. Keep it offline, ideally split between more than one person. Treat it like the dev-fund multisig (Open Decision #7). Never in the repo or CI.
- **Where releases are hosted,** for example GitHub releases under the project's anonymous organisation. A check reveals the user's IP and version to that host, so it goes through Tor when Tor is on.
- **Auto-install or not.** Recommended: download automatically, install only when the user clicks.
- **Ties to existing commitments:** reproducible builds, code-signed releases, and the anonymous-launch hosting question.

### Prompt for Code
```
Plan (don't build yet) in-app updates and signed announcements for the wallet:
1. Updater: Tauri's updater plugin with signature checking; the public key built into the app; the signing key offline and never in the repo or CI (who holds it is my decision, list the options). Check on start and every 12 hours when "Check for updates automatically" is on (default on), through Tor when Tor is on. Download automatically, install only when the user clicks, and warn first that mining and staking votes pause during the restart.
2. Settings → Updates: current version, "Up to date" / "N.N.N available" with plain-language notes, Update now, the auto-check switch.
3. Signed announcements: a small JSON next to the update manifest, signed with an offline key, checked in Rust. Text only: no links, no addresses, no requests. The only possible action is "Update now". Levels: info (dismissable Home banner), important (banner on every screen until updated), critical (full-screen notice on every app start until updated). Unsigned or bad ones are dropped silently and logged.
4. Network-version warning from the chain itself: when most recent blocks signal rules this version doesn't know (ADR 0053 version-bit signals), show the important banner "Most of the network runs a newer version: update to stay on the same chain", with no server needed.
5. A Notifications entry for each new version, plus tests: forged and expired announcements, a bad update signature, a downgrade refused.
Send me the plan with the key-holding options and where releases are hosted; touches release signing, so it needs my sign-off and the separate review.
```

After the plan is approved, the banner, the critical notice and the Settings section get designed to match the prototype.

---

## Part 2 — Multisig Vaults for users

### Where things stand (checked 2026-10-30)
- **Consensus already supports it:**
  - every lock can be an m-of-n key set, up to 15 keys (ADR 0002, `crates/consensus/src/tx.rs`, `MAX_MULTISIG_KEYS`);
  - a multisig address looks the same as a single-key one until spent;
  - policies (ADR 0050) allow up to 4 spending options per coin, each with an optional wait.
- **`wallet-core::keys::sign_input`** signs m-of-n, but only when one process holds all the needed keys. That suits the dev fund's keytool, not users.
- **What users have today:**
  - family recovery (SLIP-39) splits the *backup*, but signing still uses one key on one PC;
  - the 24-hour safety wait and daily limit are enforced by the app, so malware that steals the seed skips them.
- **Missing:**
  - user multisig wallets;
  - a format for passing half-signed payments between devices (like Bitcoin's PSBT);
  - any second device: no phone app, and no hardware wallet supports KSTD.

### Why it matters
The pitch is "not lost or hacked." Today one infected PC is a single point of failure. Multisig is the only protection that holds when the computer itself is compromised.

**Counterpoint:** for beginners, multisig can cause more losses than it prevents: a lost key, mixed-up devices, an unavailable co-signer. Most real losses are lost phrases and scams. So it's **optional, never the default.**

### The design: an optional "Vault"
- **Everyday wallet:** single key, for spending money, as today.
- **Vault:** 2-of-3 for savings:
  1. **Key 1** on this PC.
  2. **Key 2** on a second device (another computer now; the phone app later).
  3. **Key 3** is a printed recovery key stored somewhere else.

  Losing one key loses nothing, and a thief needs two.
- **Simple mode** shows it as "Move savings to your Vault". Setup test-signs with every key before any money can go in.
- **Shared wallets:** a custom m-of-n (couples, a band, a small business) on the same machinery.
- **Inheritance:** a Vault can add an heir option with a wait, using ADR 0050 policies.
- **Vault card:** a backup listing all public keys and the threshold. Without it, the remaining keys can't find the coins. Any 2 keys plus the card restore the Vault.
- **Not possible without a consensus change:** "money is held for 7 days after you press Send". Waits count from when a coin was received, not from when a spend starts. That would need a new feature (a covenant, or a reserved witness version per ADR 0050), with its own ADR and sign-off.
- **Scope:** KSTD only at first. Multisig for BTC and the other coins is a separate job for each chain.

### Open questions
- Which second device to support until the phone app exists: a second PC, a USB-stick signer, or a future Keystead hardware-wallet app.
- How half-signed payments travel: file, QR, an encrypted chat message, or all three.
- Whether the printed key is a full seed phrase or a single key.

### Prompt for Code
```
Plan (don't build yet) user multisig "Vaults" in the wallet. Consensus already supports m-of-n locks (≤15 keys, ADR 0002) and policies with waits (ADR 0050); this is wallet-core + app only, KSTD only.
1. Vault = 2-of-3 by default (this device, a second device, a printed recovery key); also allow custom m-of-n for shared wallets. Keys derived on each device, never moved; only public keys exchanged.
2. A partially-signed transaction format (PSBT-like): what's being paid, to whom, the fee, the inputs, the signatures so far. Every signer's device shows and checks all of it before signing. Versioned, size-bounded, fuzzed. Exchange by file, QR, or an encrypted chat message.
3. Vault backup: a "vault card" with all public keys and the threshold (without it, the remaining keys can't find the coins). Restore from any 2 keys plus the card.
4. Setup flow that test-signs with every key before allowing deposits; Simple mode copy ("Move savings to your Vault").
5. Optional heir option using ADR 0050 policies.
6. Tests: wrong/missing co-signer, tampered half-signed tx (amount, address, fee changed), restore from each pair of keys, a hostile-data fuzz target for the new format.
Send me the plan with options for the second device until the phone app exists. Touches key handling: needs my sign-off and the separate review.
```
