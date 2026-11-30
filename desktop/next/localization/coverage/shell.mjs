export const coverage = {
  pending: true,
  status: "foundation-partial",
  notes: "Existing account, navigation and theme strings migrated; command menu, global error and remaining shell states remain pending.",
  dynamicKeys: [
    { domain: "shell", expression: "group", catalogs: "all" },
    { domain: "shell", expression: "item.title", catalogs: "all" },
    { domain: "shell", expression: "title", catalogs: "all" },
    { domain: "*", expression: "status", keys: ["Importing…", "Connected", "Detected", "Choose session folder", "Undetected"] },
  ],
};
