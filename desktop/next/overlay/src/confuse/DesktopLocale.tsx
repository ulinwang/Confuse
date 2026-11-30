import { createContext, type ReactNode, useCallback, useContext, useEffect, useState } from "react";
import { isWorkspaceLanguage, type Locale, localeStorageKey, systemLanguage } from "./locale.mjs";
import { invoke } from "./native";
import simplifiedChinese from "./messages.zh-CN.json";

type Substitutions = Record<string, string | number>;
type DesktopLocale = {
  locale: Locale;
  selectLanguage: (language: string) => void;
  t: (text: string, substitutions?: Substitutions) => string;
};

const chinese: Readonly<Record<string, string>> = simplifiedChinese;
const LocaleContext = createContext<DesktopLocale>({
  locale: "en",
  selectLanguage: () => {},
  t: (text, substitutions) => translate("en", text, substitutions),
});

function translate(locale: Locale, text: string, substitutions?: Substitutions) {
  const message = locale === "zh-CN" && Object.hasOwn(chinese, text) ? chinese[text] : text;
  return substitutions
    ? message.replace(/\{(\w+)\}/g, (match, key: string) => String(substitutions[key] ?? match))
    : message;
}

export function DesktopLocaleProvider({ children }: { children: ReactNode }) {
  const [stored, setStored] = useState<Locale>();
  const [system, setSystem] = useState<Locale>("en");
  const locale = stored ?? system;

  useEffect(() => {
    const saved = window.localStorage.getItem(localeStorageKey);
    if (isWorkspaceLanguage(saved)) {
      setStored(saved);
      return;
    }

    let active = true;
    void invoke<string[]>("desktop.get-preferred-languages").then(
      (languages) => { if (active) setSystem(systemLanguage(languages)); },
      () => { if (active) setSystem(systemLanguage(navigator.languages)); },
    );
    return () => { active = false; };
  }, []);

  useEffect(() => { document.documentElement.lang = locale; }, [locale]);

  const selectLanguage = useCallback((language: string) => {
    if (!isWorkspaceLanguage(language)) return;
    window.localStorage.setItem(localeStorageKey, language);
    setStored(language);
  }, []);

  const t = useCallback((text: string, substitutions?: Substitutions) =>
    translate(locale, text, substitutions), [locale]);
  return <LocaleContext.Provider value={{ locale, selectLanguage, t }}>{children}</LocaleContext.Provider>;
}

export function useDesktopLocale() {
  return useContext(LocaleContext);
}
