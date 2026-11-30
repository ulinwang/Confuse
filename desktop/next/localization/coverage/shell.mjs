export const coverage = {
  pending: true,
  status: "foundation-partial",
  notes: "Existing account, navigation and theme strings migrated; command menu, global error and remaining shell states remain pending.",
  dynamicKeys: [
    { domain: "shell", expression: "group", catalogs: "legacy" },
    { domain: "shell", expression: "item.title", catalogs: "legacy" },
    { domain: "shell", expression: "title", catalogs: "legacy" },
    { domain: "*", expression: "status", keys: ["Importing…", "Connected", "Detected", "Choose session folder", "Undetected"] },
  ],
};
