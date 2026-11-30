export function adapt({ localeHook, markStaticTitle, replace }) {
  markStaticTitle("features/playground/page/PlaygroundPage.tsx", "Playground");
  const messages = "features/playground/page/components/Messages.tsx";
  localeHook(messages);
  replace(messages, 'const SubmitButton = () => {', 'const SubmitButton = () => {\n  const { t } = useDesktopLocale("playground");');
  replace(messages, '<p>{isStreaming ? "Stop" : "Submit"}</p>', '<p>{t(isStreaming ? "Stop" : "Submit")}</p>');
}
