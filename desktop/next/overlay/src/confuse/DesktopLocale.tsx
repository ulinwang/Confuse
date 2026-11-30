import { createContext, createElement, Fragment, type ReactNode, useCallback, useContext, useEffect, useMemo, useState } from "react";
import { isWorkspaceLanguage, type Locale, localeStorageKey, systemLanguage } from "./locale.mjs";
import { createLocaleHelpers } from "./i18n/messages.mjs";
import { invoke } from "./native";

type Message = string | { key?: string; one: string; other: string };
type RichSubstitutions = Record<string, ReactNode>;
type DesktopLocale = ReturnType<typeof createLocaleHelpers> & {
  locale: Locale;
  selectLanguage: (language: string) => void;
  rich: (message: Message, substitutions?: RichSubstitutions) => ReactNode[];
  link: (href: string, label: ReactNode, props?: Record<string, unknown>) => ReactNode;
};
type LocaleContextValue = Pick<DesktopLocale, "locale" | "selectLanguage">;

const LocaleContext = createContext<LocaleContextValue>({
  locale: "en",
  selectLanguage: () => {},
});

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

  return <LocaleContext.Provider value={{ locale, selectLanguage }}>{children}</LocaleContext.Provider>;
}

export function useDesktopLocale(domain?: string): DesktopLocale {
  const { locale, selectLanguage } = useContext(LocaleContext);
  const helpers = useMemo(() => createLocaleHelpers(locale, { domain }), [locale, domain]);
  const rich = useCallback((message: Message, substitutions?: RichSubstitutions) =>
    helpers.rich(message, substitutions).map((part, index) =>
      typeof part === "string" || typeof part === "number"
        ? part
        : createElement(Fragment, { key: index }, part)), [helpers]);
  const link = useCallback((href: string, label: ReactNode, props: Record<string, unknown> = {}) =>
    createElement("a", { ...props, href }, label), []);
  return { locale, selectLanguage, ...helpers, rich, link };
}
