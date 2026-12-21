# updates.keysteadcoin.com

How releases, the update manifest and announcements get onto Cloudflare (ADR 0100). The owner uploads by hand at first. **No Cloudflare token, account ID or signing key ever goes in this repo**; this folder holds only the plan, the `_headers` file and a script that writes `latest.json`.

## What the site holds

```
testnet/
  latest.json                      the update manifest (Tauri's format), short cache
  announcements.json               signed announcements (kstd-keytool announce-sign), short cache
  Keystead_0.1.1_x64-setup.exe     each release's installer, its version in its name
  Keystead_0.1.1_x64-setup.exe.sig its signature (Tauri's signer), for the manifest
_headers                           cache and security headers (copy of this folder's)
_redirects                         old or guessed names sent to the real files (copy of this folder's)
```

The app reads exactly `https://updates.keysteadcoin.com/testnet/latest.json` and `https://updates.keysteadcoin.com/testnet/announcements.json` (`apps/wallet/app-core/src/updates.rs`). Mainnet's paths come with mainnet.

## Keep the whole site in one folder outside the repo

For example `<releases>\updates-site\`, a folder outside the checkout (not the keys folder: installers don't belong in git). **A Cloudflare Pages upload replaces the whole site,** so the folder must always hold every file that should stay published: every installer still offered, not only the newest.

## Once: set up the project

1. Cloudflare dashboard → **Workers & Pages** → **Create** → **Pages** → **Upload assets**. Project name `keystead-updates`. Upload the folder (it can start with only `_headers` and an empty `testnet/`).
2. The project → **Custom domains** → add `updates.keysteadcoin.com`. If keysteadcoin.com's DNS is on Cloudflare this is automatic; if not, add a `CNAME` record `updates` → `keystead-updates.pages.dev` where the DNS is.
3. Check `https://updates.keysteadcoin.com/_headers` gives "not found" (Pages applies the file and doesn't serve it) and that `https://updates.keysteadcoin.com/testnet/` answers over HTTPS.

The account should have app-based two-factor, as the registrar does (ADR 0083).

## Each release

1. Build the signed release on the offline machine, with `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` set in that shell only, and `"createUpdaterArtifacts": true` under `bundle` in `tauri.conf.json` (ADR 0100). It gives `Keystead_<version>_x64-setup.exe` and its `.sig` under `bundle\nsis\`.
2. Write the manifest and copy the installer into the site folder:
   ```
   powershell -File tools\updates-site\make-latest-json.ps1 -Installer <target>\release\bundle\nsis\Keystead_0.1.1_x64-setup.exe -Notes "Fixes: a sync problem" -Site <releases>\updates-site
   ```
   It refuses an installer without its `.sig`, a version that isn't the app's (`tauri.conf.json`), or notes with a link or address (the app would drop them anyway). It prints the signature's trusted comment: check it names this version before uploading.
   **Hashes, `SHA256SUMS` and the download page come from one source,** the release manifest `tools/site/releases/testnet.json`. At staging, before signing: `python tools/site/release.py manifest <release folder> --commit <release commit>` (it hashes the files and takes the version from that commit's `Cargo.toml`), then `python tools/site/release.py sums --out <release folder>/updates-site-SHA256SUMS`, which is the file the release key signs. After publishing: `python tools/site/release.py page`, then deploy the main site; `wrangler deploy` runs `release.py check` first and refuses a page whose commit, version or hashes don't match the release (`--sums <file>` also compares a SHA256SUMS file).
3. Upload the whole site folder to the `keystead-updates` project (**Create deployment** → upload).
4. Check: `https://updates.keysteadcoin.com/testnet/latest.json` shows the new version, and an older build's Settings → Updates finds it.

## Announcements

Sign on the offline machine (`kstd-keytool announce-sign`), put the output in the site folder as `testnet/announcements.json`, and upload the whole folder.

## Later: uploading from the command line

`npx wrangler pages deploy <releases>\updates-site --project-name keystead-updates`, with `CLOUDFLARE_API_TOKEN` set in that shell only, for a token limited to **Cloudflare Pages: Edit** on this account. Never in a file in the repo, never in CI.
