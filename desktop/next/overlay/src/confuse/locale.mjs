export const localeStorageKey = "confuse-ui-language";

/** @typedef {"zh-CN" | "en"} Locale */

/** @type {ReadonlyArray<{value: Locale, label: string}>} */
export const languages = [
  { value: "zh-CN", label: "简体中文" },
  { value: "en", label: "English" },
];

/** @param {unknown} value @returns {value is Locale} */
export function isWorkspaceLanguage(value) {
  return languages.some((language) => language.value === value);
}

/** @param {ReadonlyArray<string>} preferredLanguages @returns {Locale} */
export function systemLanguage(preferredLanguages) {
  for (const tag of preferredLanguages) {
    try {
      const locale = new Intl.Locale(tag);
      if (locale.language === "zh") return "zh-CN";
      if (locale.language === "en") return "en";
    } catch {
      // Some operating systems report a non-BCP 47 identifier for a language.
    }
  }
  return "en";
}
