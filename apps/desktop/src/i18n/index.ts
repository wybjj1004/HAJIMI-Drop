import { invoke } from "@tauri-apps/api/core";

export type LocaleMeta = { code: string; name: string; native_name: string };
export type Locale = { meta: LocaleMeta; messages: Record<string, string> };

export function listLocales(): Promise<LocaleMeta[]> {
  return invoke("list_locales");
}

// Omit code to reload the current choice without writing a preference.
export function loadLocale(code?: string): Promise<Locale> {
  return invoke("load_locale", code === undefined ? {} : { code });
}

// Rust resolves the fallback chain for both the WebView and native menus.
export function translator({ messages }: Locale) {
  return (key: string, params: Record<string, unknown> = {}): string => {
    if (!Object.hasOwn(messages, key)) return key;
    return messages[key].replace(/\{(\w+)\}/g, (token, name: string) => {
      if (!Object.hasOwn(params, name)) return token;
      const value = params[name];
      return typeof value === "string" ? value : JSON.stringify(value) ?? token;
    });
  };
}
