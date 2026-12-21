import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { en, type Messages } from "./en";
import { es } from "./es";
import { ptBR } from "./pt-BR";
import { ru } from "./ru";
import { zhCN } from "./zh-CN";

/**
 * The app's languages. English is the reference: every other catalog is
 * typed as `Messages`, so the build fails when one misses a string or
 * takes a function's arguments differently.
 *
 * A catalog is plain data and functions, never HTML: every message renders
 * as text (engineering-rules.md, Security: received text and our own
 * alike).
 */
export type Locale = "en" | "es" | "pt-BR" | "ru" | "zh-CN";

export type LocaleInfo = {
  code: Locale;
  /** The language's own name, so someone who can't read English finds it. */
  name: string;
  /** Drafted by machine and not yet checked by a native speaker. */
  draft: boolean;
};

export const LOCALES: LocaleInfo[] = [
  { code: "en", name: "English", draft: false },
  { code: "es", name: "Español", draft: true },
  { code: "pt-BR", name: "Português (Brasil)", draft: true },
  { code: "ru", name: "Русский", draft: true },
  { code: "zh-CN", name: "简体中文", draft: true },
];

const CATALOGS: Record<Locale, Messages> = { en, es, "pt-BR": ptBR, ru, "zh-CN": zhCN };

const STORAGE_KEY = "keystead.language";

function isLocale(code: string | null | undefined): code is Locale {
  return !!code && LOCALES.some((l) => l.code === code);
}

/** The computer's language, when the app has it; else English. */
export function detectLocale(preferred: readonly string[] = navigator.languages ?? []): Locale {
  for (const tag of preferred) {
    if (isLocale(tag)) return tag;
    const base = tag.split("-")[0].toLowerCase();
    // "pt-PT" still reads Brazilian Portuguese better than English, and
    // "zh-TW" Simplified Chinese; an exact match above wins first.
    const near = LOCALES.find((l) => l.code.split("-")[0].toLowerCase() === base);
    if (near) return near.code;
  }
  return "en";
}

/**
 * The language saved on this computer. It lives outside the wallet (in the
 * app's own storage) because it is needed before any wallet exists or is
 * unlocked. Storage may be missing or refuse: then the computer's language.
 */
function savedLocale(): Locale {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (isLocale(saved)) return saved;
  } catch {
    // No storage: fall through.
  }
  return detectLocale();
}

let current: Locale = "en";

/** The messages in the language now showing, for code outside components. */
export function messages(): Messages {
  return CATALOGS[current];
}

export function currentLocale(): Locale {
  return current;
}

export { fill, plural } from "./plural";

type I18n = { m: Messages; locale: Locale; setLocale: (l: Locale) => void };

const Context = createContext<I18n>({ m: en, locale: "en", setLocale: () => undefined });

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => {
    current = savedLocale();
    return current;
  });
  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);
  function setLocale(next: Locale) {
    current = next;
    setLocaleState(next);
    try {
      localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // Not saved: it still applies until the app is closed.
    }
  }
  return (
    <Context.Provider value={{ m: CATALOGS[locale], locale, setLocale }}>{children}</Context.Provider>
  );
}

/** The messages in the language showing now. */
export function useMessages(): Messages {
  return useContext(Context).m;
}

export function useLocale(): [Locale, (l: Locale) => void] {
  const { locale, setLocale } = useContext(Context);
  return [locale, setLocale];
}

/** Lets the user pick a language; hidden while English is the only one. */
export function LanguagePicker({ id = "language" }: { id?: string }) {
  const m = useMessages();
  const [locale, setLocale] = useLocale();
  if (LOCALES.length < 2) return null;
  const info = LOCALES.find((l) => l.code === locale);
  return (
    <label className="field language-picker" htmlFor={id}>
      <span className="field-label">{m.common.language}</span>
      <select id={id} value={locale} onChange={(e) => setLocale(e.target.value as Locale)}>
        {LOCALES.map((l) => (
          <option key={l.code} value={l.code} lang={l.code}>
            {l.name}
          </option>
        ))}
      </select>
      {info?.draft && <span className="field-hint">{m.common.draftTranslation}</span>}
    </label>
  );
}
