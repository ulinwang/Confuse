// The BrowserWindow lifecycle, isolated preload and trusted-sender check follow
// the MIT-licensed Confuse desktop shell (see LICENSE).
const { app, BrowserWindow, Menu, clipboard, dialog, ipcMain, protocol, shell, utilityProcess } = require("electron");
const { mkdirSync } = require("node:fs");
const { mkdtemp, rename, rm, writeFile } = require("node:fs/promises");
const path = require("node:path");
const { Backend } = require("./backend.cjs");
const { WorkspaceRenderer } = require("./next/window.cjs");
const { appUrl, benchmarkSource, exportGrant, mediaGrant } = require("./next/paths.cjs");
const { workspaceApi } = require("./next/rpc.cjs");
const { resolveDataDirectory, verifyBundle, removeInstallation } = require("./installation.cjs");
const { productName } = require("./package.json");
const channels = require("./channels.cjs");

const ui = "confuse-ui://workspace";
const data = resolveDataDirectory(app.getPath("appData"), process.env.CONFUSE_DATA_DIR);
const userData = path.join(data, "Desktop");
mkdirSync(userData, { recursive: true, mode: 0o700 });
app.setName(productName);
app.setPath("userData", userData);
protocol.registerSchemesAsPrivileged([{ scheme: "confuse-ui", privileges: { standard: true, secure: true, supportFetchAPI: true } }]);

let mainWindow;
let backend;
let workspaceRenderer;
let lastProjectId = "local";
let quitting = false;
let didQuit = false;

function isTrustedSender(event) {
  return mainWindow && !mainWindow.isDestroyed() &&
    BrowserWindow.fromWebContents(event.sender) === mainWindow &&
    event.senderFrame === event.sender.mainFrame &&
    trustedPage(event.senderFrame.url);
}

function trustedPage(href) {
  const route = appUrl(href);
  return route !== null && workspaceRenderer?.paths.page(route.pathname);
}

function createWindow() {
  mainWindow = new BrowserWindow({
    title: "Confuse",
    width: 1280,
    height: 840,
    minWidth: 960,
    minHeight: 640,
    show: false,
    backgroundColor: "#f8f8f7",
    webPreferences: {
      preload: path.join(__dirname, "preload.cjs"),
      contextIsolation: true,
      sandbox: true,
      nodeIntegration: false,
      webSecurity: true,
      allowRunningInsecureContent: false
    }
  });
  mainWindow.once("ready-to-show", () => mainWindow?.show());
  mainWindow.on("close", event => {
    if (didQuit) return;
    event.preventDefault();
    mainWindow.hide();
  });
  mainWindow.on("closed", () => { mainWindow = undefined; });
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    const asset = appUrl(url);
    if (asset && !asset.search && !asset.hash && mediaGrant(asset.pathname)) {
      openMediaWindow(asset.href);
    } else if (trustedPage(url)) {
      void mainWindow.loadURL(url).catch(() => {});
    }
    return { action: "deny" };
  });
  mainWindow.webContents.on("will-navigate", (event, url) => {
    if (!trustedPage(url)) event.preventDefault();
  });
  mainWindow.webContents.on("will-attach-webview", event => event.preventDefault());
  mainWindow.webContents.session.setPermissionRequestHandler((_contents, _permission, callback) => callback(false));
  mainWindow.webContents.session.setPermissionCheckHandler(() => false);
  void mainWindow.loadURL(ui + "/project/" + encodeURIComponent(lastProjectId));
}

function openMediaWindow(url) {
  const preview = new BrowserWindow({
    parent: mainWindow, width: 780, height: 600, title: "Attachment", show: false,
    webPreferences: { contextIsolation: true, sandbox: true, javascript: false, plugins: true },
  });
  preview.webContents.on("will-navigate", event => event.preventDefault());
  preview.webContents.on("will-redirect", event => event.preventDefault());
  preview.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  preview.once("ready-to-show", () => preview.show());
  void preview.loadURL(url).catch(() => {
    if (!preview.isDestroyed()) preview.destroy();
  });
}

function showMainWindow() {
  if (!mainWindow || mainWindow.isDestroyed()) {
    createWindow();
    return;
  }
  if (mainWindow.isMinimized()) mainWindow.restore();
  mainWindow.show();
  mainWindow.focus();
}

async function uninstall() {
  if (!app.isPackaged) throw new Error("Uninstall is available in the installed application");
  const bundle = path.resolve(process.execPath, "../../..");
  verifyBundle(bundle);
  await backend.request("desktop.cleanup", {});
  await stopServices();
  didQuit = true;
  mainWindow.close();
  try {
    await removeInstallation({ bundle, data, trash: file => shell.trashItem(file) });
  } catch (error) {
    dialog.showErrorBox("Uninstall Confuse", error.message);
    throw error;
  } finally {
    app.quit();
  }
  return true;
}

async function invoke(event, message) {
  if (!isTrustedSender(event)) throw new Error("Untrusted desktop sender");
  const { channel, payload } = message ?? {};
  if (backend && channels.backend.has(channel)) return backend.request(channel, payload);
  if (!channels.shell.has(channel)) throw new Error("Unsupported desktop action");
  if (channel === "desktop.get-preferred-languages") return app.getPreferredSystemLanguages();
  if (channel === "desktop.hide") {
    mainWindow.close();
    return true;
  }
  if (channel === "desktop.quit") {
    setImmediate(() => app.quit());
    return true;
  }
  if (channel === "desktop.pick-directory") {
    const result = await dialog.showOpenDialog(mainWindow, { properties: ["openDirectory"] });
    return result.canceled ? null : result.filePaths[0];
  }
  if (channel === "desktop.pick-plugin") {
    const project = payload?.project;
    if (typeof project !== "string" || !project) throw new Error("Project required");
    const result = await dialog.showOpenDialog(mainWindow, {
      properties: ["openFile"], filters: [{ name: "Confuse", extensions: ["confuse-plugin"] }],
    });
    const selected = result.filePaths[0];
    if (result.canceled || !selected) return null;
    if (!isTrustedSender(event) || !path.isAbsolute(selected) || path.extname(selected) !== ".confuse-plugin") {
      throw new Error("Invalid plugin selection");
    }
    return backend.request("plugins.install", { project, path: selected });
  }
  if (channel === "desktop.harbor-pick-source") {
    const result = await dialog.showOpenDialog(mainWindow, { properties: ["openDirectory"] });
    if (result.canceled || !result.filePaths[0]) return null;
    return backend.request("harbor.prepare-local", { project: payload?.project, path: result.filePaths[0] });
  }
  if (channel === "desktop.harbor-export") {
    const format = payload?.format;
    const id = payload?.id;
    if (!["json", "csv"].includes(format) || typeof id !== "string" || !/^[a-f0-9-]{36}$/.test(id)) {
      throw new Error("Invalid Harbor export");
    }
    const content = await backend.request("harbor.export", { project: payload?.project, id, format });
    if (typeof content !== "string" || Buffer.byteLength(content) > 12_000_000) {
      throw new Error("Harbor export exceeds the size limit");
    }
    const result = await dialog.showSaveDialog(mainWindow, {
      defaultPath: `harbor-${id}.${format}`, filters: [{ name: format.toUpperCase(), extensions: [format] }],
    });
    if (result.canceled || !result.filePath) return false;
    const staging = await mkdtemp(path.join(path.dirname(result.filePath), ".confuse-harbor-"));
    try {
      const temporary = path.join(staging, "export");
      await writeFile(temporary, content, { mode: 0o600, flag: "wx" });
      await rename(temporary, result.filePath);
      return true;
    } finally {
      await rm(staging, { recursive: true, force: true });
    }
  }
  if (channel === "desktop.copy") {
    if (typeof payload?.text !== "string" || payload.text.length > 1_000_000) throw new Error("Invalid clipboard text");
    clipboard.writeText(payload.text);
    return true;
  }
  if (channel === "desktop.download-export") {
    const url = appUrl(payload?.url);
    if (!url || url.search || url.hash || !exportGrant(url.pathname)) throw new Error("Invalid export URL");
    mainWindow.webContents.downloadURL(url.href);
    return true;
  }
  if (channel === "desktop.open-benchmark-source") {
    const url = benchmarkSource(workspaceRenderer.catalog, payload);
    if (!url) throw new Error("Unknown benchmark source");
    await shell.openExternal(url);
    return true;
  }
  if (payload?.confirmed !== true) throw new Error("Confirm removal before uninstalling Confuse");
  return uninstall();
}

function installMenu() {
  const mac = { label: "Confuse", submenu: [
    { role: "about" },
    { label: "Connect Agents…", click: () => {
      showMainWindow();
      mainWindow.webContents.send("confuse:reopen-setup");
    } },
    { type: "separator" },
    { role: "hide" }, { role: "hideOthers" }, { role: "unhide" },
    { type: "separator" },
    { label: "Uninstall Confuse…", click: () => {
      showMainWindow();
      mainWindow.webContents.send("confuse:request-uninstall");
    } },
    { role: "quit" }
  ] };
  Menu.setApplicationMenu(Menu.buildFromTemplate([mac, { role: "editMenu" }, { role: "windowMenu" }]));
}

function stopServices() {
  return Promise.allSettled([workspaceRenderer?.stop(), backend?.stop()]);
}

async function setup() {
  const executable = app.isPackaged ? path.join(process.resourcesPath, "confuse-backend")
    : path.join(__dirname, "..", "target", "debug", "confuse");
  const runtime = app.isPackaged ? path.join(process.resourcesPath, "harbor-runtime")
    : path.join(__dirname, "build", "harbor-runtime");
  backend = new Backend(executable, data, runtime);
  const workspaceRoot = app.isPackaged ? path.join(process.resourcesPath, "standalone")
    : path.join(__dirname, "next", ".workspace", "web", ".next", "standalone");
  workspaceRenderer = new WorkspaceRenderer({
    utilityProcess,
    root: workspaceRoot,
    web: path.join(workspaceRoot, ".workspace", "web"),
  });
  await Promise.all([backend.ready, workspaceRenderer.ready]);
  const state = await backend.request("langfuse.session", {});
  if (state.lastProjectId) lastProjectId = state.lastProjectId;
  const api = workspaceApi(backend, workspaceRenderer.catalog.access, workspaceRenderer.projectTranscript);
  protocol.handle("confuse-ui", request => {
    const route = appUrl(request.url);
    if (route?.pathname.startsWith("/api/")) return api(request, route);
    return workspaceRenderer.respond(request);
  });
  ipcMain.handle("confuse:invoke", invoke);
  installMenu();
  showMainWindow();
}

if (!app.requestSingleInstanceLock()) {
  app.exit(0);
} else {
  const startup = app.whenReady().then(setup);
  startup.catch(error => {
    dialog.showErrorBox("Confuse", error.message);
    app.quit();
  });
  const activate = () => { startup.then(showMainWindow, () => {}); };
  app.on("second-instance", activate);
  app.on("activate", activate);
  app.on("window-all-closed", () => {});
  app.on("before-quit", event => {
    if (didQuit || !backend) return;
    event.preventDefault();
    if (quitting) return;
    quitting = true;
    stopServices().finally(() => {
      didQuit = true;
      app.quit();
    });
  });
}
