import { packager } from "@electron/packager";
import { execFileSync } from "node:child_process";
import { access, cp, mkdir, mkdtemp, readFile, rename, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { prepareHarborRuntime } from "./harbor-runtime.mjs";

const out = path.resolve("..", "dist");
const stage = await mkdtemp(path.join(tmpdir(), "confuse-dmg-"));
const backend = path.resolve("..", "target", "release", "confuse");
const workspace = path.resolve("next", ".workspace", "web", ".next", "standalone");
const manifest = JSON.parse(await readFile("package.json", "utf8"));
const { productName, appBundleId, version } = manifest;
const bundleName = productName + ".app";
const installGuide = "Install.txt";
const destination = path.join(out, productName + "-" + version + "-arm64.dmg");
const signIdentity = process.env.CONFUSE_SIGN_IDENTITY || "-";
const signing = signIdentity === "-" ? ["--sign", "-"] : ["--sign", signIdentity, "--options", "runtime", "--timestamp"];
const applicationFiles = new Set([
  "", "/main.cjs", "/preload.cjs", "/backend.cjs", "/channels.cjs", "/installation.cjs",
  "/package.json", "/next", "/next/window.cjs", "/next/paths.cjs", "/next/rpc.cjs",
  "/next/procedures.json",
]);

function run(command, args) {
  execFileSync(command, args, { stdio: "inherit" });
}
try {
  await access(backend);
  await access(path.join(workspace, ".workspace", "web", "confuse-upstream.json"));
  await access(path.join(workspace, "render-server.cjs"));
  await access(path.join(workspace, "LICENSE"));
  await access(installGuide);
  await mkdir(out, { recursive: true });
  const harbor = prepareHarborRuntime();
  const [packagePath] = await packager({
    dir: ".",
    out: path.join(stage, "package"),
    name: productName,
    appBundleId,
    appVersion: version,
    electronVersion: manifest.devDependencies.electron,
    platform: "darwin",
    arch: "arm64",
    asar: true,
    prune: false,
    ignore: file => !applicationFiles.has(file),
    extraResource: [backend]
  });
  const bundle = path.join(packagePath, bundleName);
  const resources = path.join(bundle, "Contents", "Resources");
  await cp(workspace, path.join(resources, "standalone"), { recursive: true, verbatimSymlinks: true });
  await cp(harbor, path.join(resources, "harbor-runtime"), { recursive: true, verbatimSymlinks: true });
  await cp(path.resolve("..", "LICENSE"), path.join(resources, "LICENSE"));
  await rename(path.join(resources, "confuse"), path.join(resources, "confuse-backend"));
  run("/usr/bin/codesign", ["--force", "--deep", ...signing, bundle]);
  run("/usr/bin/codesign", ["--verify", "--deep", "--strict", bundle]);
  const volume = path.join(stage, "volume");
  await mkdir(volume);
  await rename(bundle, path.join(volume, bundleName));
  await symlink("/Applications", path.join(volume, "Applications"));
  await cp(installGuide, path.join(volume, installGuide));
  run("/usr/bin/hdiutil", ["create", "-ov", "-format", "UDZO", "-volname", productName, "-srcfolder", volume, destination]);
  run("/usr/bin/hdiutil", ["verify", destination]);
  if (process.env.CONFUSE_NOTARY_PROFILE && signIdentity !== "-") {
    run("/usr/bin/xcrun", ["notarytool", "submit", destination, "--keychain-profile", process.env.CONFUSE_NOTARY_PROFILE, "--wait"]);
    run("/usr/bin/xcrun", ["stapler", "staple", destination]);
  }
} finally {
  await rm(stage, { force: true, recursive: true });
}
