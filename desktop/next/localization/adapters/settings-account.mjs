export function adapt({ localeHook, markStaticTitle, replace }) {
  const account = "features/account/AccountSettingsPage.tsx";
  localeHook(account);
  replace(account, 'function UpdateDisplayName() {', 'function UpdateDisplayName() {\n  const { t } = useDesktopLocale("settings-account");');
  replace(account, 'title: "Display Name Updated",', 'title: t("Display Name Updated"),');
  replace(account, 'description: "Your display name has been successfully updated.",', 'description: t("Your display name has been successfully updated."),');
  replace(account, '<Header title="Display Name" />', '<Header title={t("Display Name")} />');
  replace(account, '              Save\n', '              {t("Save")}\n');
  markStaticTitle("features/settings/SettingsPage.tsx", "Settings");
}
