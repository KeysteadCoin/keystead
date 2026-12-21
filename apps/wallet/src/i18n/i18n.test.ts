import { describe, expect, it } from "vitest";
import { detectLocale, fill, LOCALES, plural } from ".";
import { en, type Messages } from "./en";
import { es } from "./es";
import { ptBR } from "./pt-BR";
import { ru } from "./ru";
import { zhCN } from "./zh-CN";

const DRAFTS: [string, Messages][] = [
  ["es", es],
  ["pt-BR", ptBR],
  ["ru", ru],
  ["zh-CN", zhCN],
];

/** Every leaf of a catalog: its dotted path and the value there. */
function leaves(node: unknown, path = ""): [string, unknown][] {
  if (node && typeof node === "object") {
    return Object.entries(node).flatMap(([k, v]) => leaves(v, path ? `${path}.${k}` : k));
  }
  return [[path, node]];
}

/** Samples for a function message's arguments: numbers and words both. */
function call(f: (...a: never[]) => unknown): unknown {
  const args = Array.from({ length: f.length }, (_, i) => (i % 2 ? 3 : "x")) as never[];
  return f(...args);
}

describe("languages", () => {
  it("picks the computer's language, a near one, or English", () => {
    expect(detectLocale(["en-GB"])).toBe("en");
    expect(detectLocale(["es-MX"])).toBe("es");
    expect(detectLocale(["pt-BR"])).toBe("pt-BR");
    expect(detectLocale(["pt-PT"])).toBe("pt-BR");
    expect(detectLocale(["ru-RU"])).toBe("ru");
    expect(detectLocale(["zh-CN"])).toBe("zh-CN");
    expect(detectLocale(["zh-TW"])).toBe("zh-CN");
    expect(detectLocale(["fr-FR", "ru"])).toBe("ru");
    expect(detectLocale(["xx-YY"])).toBe("en");
    expect(detectLocale([])).toBe("en");
  });

  it("picks plural forms by the language's own rules", () => {
    const forms = { one: "1 block", few: "few blocks", many: "many blocks", other: "blocks" };
    expect(plural("en", 1, forms)).toBe("1 block");
    expect(plural("en", 5, forms)).toBe("blocks");
    expect(plural("ru", 3, forms)).toBe("few blocks");
    expect(plural("ru", 5, forms)).toBe("many blocks");
    expect(plural("zh-CN", 1, forms)).toBe("blocks");
  });

  it("fills slots with elements and leaves unknown ones as written", () => {
    expect(fill("Sent {amount} to {who} {x}", { amount: "5 KSTD", who: "Ana" })).toEqual([
      "Sent ",
      expect.objectContaining({ props: { children: "5 KSTD" } }),
      " to ",
      expect.objectContaining({ props: { children: "Ana" } }),
      " ",
      expect.objectContaining({ props: { children: "{x}" } }),
      "",
    ]);
  });

  it("lists English first and every language by its own name", () => {
    expect(LOCALES[0].code).toBe("en");
    expect(new Set(LOCALES.map((l) => l.code)).size).toBe(LOCALES.length);
  });

  it("has no empty message and nothing that would parse as HTML", () => {
    for (const [path, value] of leaves(en)) {
      const text = typeof value === "function" ? call(value as never) : value;
      expect(typeof text, path).toBe("string");
      expect((text as string).trim(), path).not.toBe("");
      expect(text as string, path).not.toMatch(/<[a-z/!]/i);
    }
  });

  describe.each(DRAFTS)("the %s catalog", (code, catalog) => {
    const english = new Map(leaves(en));
    const mine = leaves(catalog);

    it("has every English message, of the same kind, and nothing else", () => {
      expect(mine.map(([path]) => path)).toEqual([...english.keys()]);
      for (const [path, value] of mine) {
        const original = english.get(path);
        expect(typeof value, path).toBe(typeof original);
        if (typeof value === "function") {
          expect(value.length, path).toBe((original as (...a: never[]) => unknown).length);
        }
      }
    });

    it("keeps every {slot} the English has, and adds none", () => {
      const slots = (t: string) => [...t.matchAll(/\{(\w+)\}/g)].map((x) => x[1]).sort();
      for (const [path, value] of mine) {
        const text = typeof value === "function" ? call(value as never) : value;
        const original = english.get(path);
        const was = typeof original === "function" ? call(original as never) : original;
        expect(slots(text as string), `${code} ${path}`).toEqual(slots(was as string));
      }
    });

    it("has no empty message and nothing that would parse as HTML", () => {
      for (const [path, value] of mine) {
        const text = typeof value === "function" ? call(value as never) : value;
        expect(typeof text, path).toBe("string");
        expect((text as string).trim(), path).not.toBe("");
        expect(text as string, path).not.toMatch(/<[a-z/!]/i);
      }
    });

    it("shows the decimal point amount fields read", () => {
      // Amount fields take a dot ("1.5"); an example with "1,5" would teach
      // people to type an amount the field reads differently.
      expect(catalog.main.send.amountExample).toMatch(/1\.5/);
      expect(catalog.main.send.amountExample).not.toMatch(/1,5/);
    });

    it("is translated: few messages are still the English", () => {
      const same = mine.filter(
        ([path, value]) => typeof value === "string" && value === english.get(path) && /[a-z]{3}/i.test(value),
      );
      // Names, units and the odd word that reads the same are fine.
      expect(same.length / mine.length).toBeLessThan(0.05);
    });
  });
});
