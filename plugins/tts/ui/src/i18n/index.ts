import { english, type TranslationKey } from './en.ts';
import { spanish } from './es.ts';
import { portuguese } from './pt.ts';
import { french } from './fr.ts';
import { chinese } from './zh.ts';
import { japanese } from './ja.ts';

/** Mirrors the host frontend locales so a language switch never falls back
 * to English for a language the host itself speaks. */
export const supportedLocales = ['en', 'es', 'pt', 'fr', 'zh', 'ja'] as const;
export type Locale = (typeof supportedLocales)[number];
export type { TranslationKey };

const dictionary: Record<Locale, Record<string, string>> = {
  en: { ...english },
  es: { ...spanish },
  pt: { ...portuguese },
  fr: { ...french },
  zh: { ...chinese },
  ja: { ...japanese },
};

export function toLocale(raw: string): Locale {
  const base = raw.toLowerCase().split('-')[0] ?? 'en';
  return (supportedLocales as readonly string[]).includes(base) ? (base as Locale) : 'en';
}

export function t(
  locale: Locale,
  key: TranslationKey | string,
  values: Record<string, string | number> = {},
): string {
  const item = dictionary[locale]?.[key as TranslationKey]
    ?? dictionary.en?.[key as TranslationKey]
    ?? key;
  return item.replace(/\{(\w+)\}/g, (placeholder, name: string) => {
    const value = values[name];
    return value === undefined ? placeholder : String(value);
  });
}
