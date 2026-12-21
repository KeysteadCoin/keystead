import { Fragment, createElement, type ReactNode } from "react";

/**
 * Picks the plural form for `n` by the language's own rules (Russian has
 * one, few and many; Chinese only other). A form a catalog leaves out
 * falls back to `other`.
 */
export function plural(
  locale: string,
  n: number,
  forms: Partial<Record<Intl.LDMLPluralRule, string>> & { other: string },
): string {
  const rule = new Intl.PluralRules(locale).select(n);
  return forms[rule] ?? forms.other;
}

/**
 * A message with `{name}` slots filled by elements, so a translation can
 * move a bold amount or a button anywhere in its sentence:
 * `fill(m.x.sentTo, { amount: <strong>{a}</strong> })` for
 * "You sent {amount} to them". A slot the message lacks is left out; an
 * unknown `{word}` stays as written. Everything else renders as text.
 */
export function fill(template: string, parts: Record<string, ReactNode>): ReactNode {
  const pieces = template.split(/\{(\w+)\}/);
  return pieces.map((piece, i) =>
    i % 2 === 0
      ? piece
      : createElement(Fragment, { key: i }, piece in parts ? parts[piece] : `{${piece}}`),
  );
}
