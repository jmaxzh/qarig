import { en, type Messages } from './en';
import { zh } from './zh';

export type { Messages };
export type Lang = 'en' | 'zh';

export const DICTIONARIES: Record<Lang, Messages> = { en, zh };
/** The value of `<html lang>`. */
export const HTML_LANG: Record<Lang, string> = { en: 'en', zh: 'zh-CN' };

/**
 * `?lang=zh|en` forces a language for this page. Otherwise Chinese anywhere among the
 * preferred languages is enough: on an English Windows it is often only the second one.
 */
export function detectLang(search: string, languages: readonly string[]): Lang {
  const fromUrl = new URLSearchParams(search).get('lang');
  if (fromUrl === 'zh' || fromUrl === 'en') return fromUrl;
  return languages.some((language) => /^zh\b/i.test(language)) ? 'zh' : 'en';
}

function pageLang(): Lang {
  // Unit tests run without a page, and must not depend on the language of the machine.
  if (typeof window === 'undefined') return 'en';
  const { language, languages } = window.navigator;
  return detectLang(window.location.search, [language, ...languages]);
}

/** The board's language. It is settled when the page loads and does not change while the page is open. */
export let lang: Lang = pageLang();
/**
 * The board's texts in that language. Read it when a text is needed, not in a module's
 * constants: those keep the first language when a test sets another one.
 */
export let t: Messages = DICTIONARIES[lang];

/** For unit tests. */
export function setLang(next: Lang): void {
  lang = next;
  t = DICTIONARIES[next];
}
