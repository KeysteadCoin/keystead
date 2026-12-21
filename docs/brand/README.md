# Keystead brand

## The KSTD coin

The Keystead coin is the mark for **KSTD the coin**. Use it wherever KSTD appears as a coin among coins, and on supporting documents.

<p align="center"><img src="kstd-coin-256.png" width="160" alt="The Keystead coin"></p>

**Files** (transparent PNG, cut from the struck coin; the master is 1024 px):

| File | Use |
|---|---|
| `kstd-coin-1024.png` | Master: print, the whitepaper, press and exchange listing kits |
| `kstd-coin-512.png` | Large on-screen use: website header, social images |
| `kstd-coin-256.png` | Documents, READMEs, and the wallet's welcome and unlock screens (shown at 120–160 px; also `apps/wallet/src/assets/kstd-coin-256.png`) |
| `kstd-coin-128.png` | In-app coin icon, shown at 40–64 px (also `apps/wallet/src/assets/kstd-coin.png`) |
| `kstd-coin-64.png`, `kstd-coin-32.png` | Lists and tables; 32 px is the smallest readable size |

**Rules:**
- Don't redraw, recolour, stretch or crop the coin, and don't add effects; use the files as they are.
- Smaller than 32 px it can't be read: use the key mark there instead (below).
- Give it room: clear space of at least a quarter of its width on every side.
- It works on light and dark backgrounds as it is.

## Where the wallet uses it

- **Beside the name "Keystead":** at the top of the sidebar (40 px) and in the header of the setup and unlock screens (36 px).
- **Large on the welcome and unlock screens** (120 px, from `kstd-coin-256.png`).
- **As KSTD's icon** in coin lists (48 px).

The line-drawn **key mark** (`KeyMark` in `apps/wallet/src/components.tsx`) is kept for sizes below 32 px, where the coin can't be read (favicons, tray and small app icons).

## Names

- **Keystead** is the project and the app. **KSTD** is the coin's ticker.
- **SC1E** (self-custody, one ecosystem) appears on the coin. It's the network's name, not a person's: no personal names go on brand material.
