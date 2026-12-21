// Writes every translated string beside its English, one row per locale
// and key, for native-speaker review (mainnet plan block 7). Run from
// apps/wallet after `pnpm install`:
//   node scripts/translation-review.mjs ../../docs/launch/translation-review.csv
// The catalogs are TypeScript, so Vite loads them; nothing is bundled.
import { createServer } from "vite";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const out = process.argv[2];
if (!out) {
  console.error("usage: node scripts/translation-review.mjs <out.csv>");
  process.exit(2);
}
globalThis.TRANSLATION_REVIEW_OUT = resolve(out);
const here = fileURLToPath(new URL(".", import.meta.url));
const server = await createServer({
  configFile: false,
  root: resolve(here, ".."),
  server: { middlewareMode: true },
  appType: "custom",
  logLevel: "error",
  optimizeDeps: { noDiscovery: true },
});
try {
  await server.ssrLoadModule(resolve(here, "translation-review-dump.ts"));
} finally {
  await server.close();
}
