// Loaded by translation-review.mjs. Flattens each catalog and writes the CSV.
import { en } from "../src/i18n/en";
import { es } from "../src/i18n/es";
import { ptBR } from "../src/i18n/pt-BR";
import { ru } from "../src/i18n/ru";
import { zhCN } from "../src/i18n/zh-CN";
import { writeFileSync } from "fs";
const locales: Record<string, any> = { es, "pt-BR": ptBR, ru, "zh-CN": zhCN };
const SAFETY = /send|recover|phrase|words|seed|password|limit|wait|warn|scam|address|fee|confirm|backup|safety|restore|key|amount|irrevers|danger|lost|steal|never|careful|review|delete|reset/i;
const PRI: Record<string, number> = { setup: 1, settings: 1, common: 1, main: 1, coins: 1, earn: 2, tools: 2, chat: 2, soon: 3 };
const flat = (o: any, p = "", out: Record<string, any> = {}) => {
  for (const [k, v] of Object.entries(o)) {
    const key = p ? `${p}.${k}` : k;
    if (v && typeof v === "object" && !Array.isArray(v)) flat(v, key, out);
    else out[key] = v;
  }
  return out;
};
const show = (v: any) => (typeof v === "function" ? v.toString() : Array.isArray(v) ? JSON.stringify(v) : String(v));
const q = (s: string) => '"' + s.replace(/"/g, '""').replace(/\r?\n/g, " ") + '"';
const E = flat(en);
const rows = ["priority,locale,key,english,translation,same_as_english"];
const counts: Record<string, number[]> = {};
for (const [loc, cat] of Object.entries(locales)) {
  const F = flat(cat);
  counts[loc] = [0, 0, 0, 0];
  for (const key of Object.keys(E)) {
    const top = key.split(".")[0];
    let pr = PRI[top] ?? 2;
    const tr = F[key];
    if (pr === 1 && !SAFETY.test(key + " " + show(E[key]))) pr = 2;
    const label = pr === 1 ? "1-money-or-safety" : pr === 2 ? "2-everyday" : "3-preview-screens";
    counts[loc][pr - 1]++;
    const same = tr !== undefined && show(tr) === show(E[key]);
    rows.push([label, loc, key, q(show(E[key])), q(tr === undefined ? "(missing)" : show(tr)), same ? "yes" : ""].join(","));
  }
}
writeFileSync((globalThis as any).TRANSLATION_REVIEW_OUT, "\uFEFF" + rows.join("\n") + "\n", "utf8");
console.log(JSON.stringify({ english_keys: Object.keys(E).length, counts }));
