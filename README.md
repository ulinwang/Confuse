# Confuse

Confuse is a local observability workspace for coding agents and Langfuse SDK telemetry on Apple Silicon Macs.

## Desktop architecture

Confuse reuses and adapts the MIT-licensed Next.js frontend from Langfuse v4.88.0. It replaces the upstream Docker Compose deployment with a self-contained macOS app. Electron runs the standalone Next.js workspace with its bundled Node.js runtime and launches a local Rust backend that collects telemetry and stores it in SQLite. The DMG includes the services and runtime needed to open the workspace immediately after installation. [Langfuse v4.88.0 source](https://github.com/langfuse/langfuse/tree/v4.88.0) · [Langfuse Docker Compose deployment](https://langfuse.com/self-hosting/deployment/docker-compose)

The build excludes Langfuse Enterprise Edition source directories. The installed app ships the original Langfuse license with the bundled workspace and includes the Confuse license with the upstream copyright attribution to ClickHouse, Inc. [Confuse license](LICENSE) · [Upstream license](https://github.com/langfuse/langfuse/blob/9eea2e60a1222936d78a28a0f0b2cafe690fc2a5/LICENSE)

The [backend architecture review](docs/backend-architecture.md) compares the responsibilities of the original Langfuse modules with Confuse. The [procedure inventory](docs/procedure-owners.tsv) maps each desktop operation to its owning module. Run `node scripts/check-procedures.mjs` to check it.

## Evaluator plugins

Open **Evaluators → Plugins** to install a local `.confuse-plugin` file and enable it in the current project. Choose **New evaluator → Plugin** to configure and test it. Offline evaluators run locally. Model-assisted evaluators need explicit project authorization and can send one prompt per sample to the approved connection. Check the package source and data it can send before enabling automatic evaluation.

The [plugin guide](docs/evaluator-plugins.md) covers the package format, limits, version history and recovery. Try the [offline comparison](examples/plugins/exact-match) and [model-assisted review](examples/plugins/semantic-review) examples.

## Install

Find `Confuse-<version>-arm64.dmg` in the release assets. Mount it and drag **Confuse** into Applications. Open `Install.txt` in the DMG for first-launch instructions if macOS blocks the app. [GitHub Releases](https://github.com/ulinwang/Confuse/releases)

When upgrading from a previous local desktop build, quit the previous app before opening Confuse. Confuse can reuse your existing projects and model credentials.

Connect Kimi Code, Codex, Claude Code, DeepSeek Harness, Pi, Antigravity, and Antigravity IDE during first-run setup or through **Connect Agents** in the account menu. Choose which Agents to connect and whether to import each Agent's existing sessions. Closing the window keeps collection active. Quit Confuse to stop it. On the next start, the backend imports eligible Agent records saved while Confuse was closed.

Antigravity and Antigravity IDE import the local JSONL transcripts from `~/.gemini/antigravity` and `~/.gemini/antigravity-ide`, respectively. For a custom location, choose the profile folder or its `brain` folder. [Google Antigravity transcript paths](https://antigravity.google/docs/hooks)

Settings shows the local SDK address and creates project keys. Configure model connections for Topics, Playground, evaluations, and AI Gateway. Topics uses the selected project model endpoints to summarize traces and embed and name the summaries.

Use **Confuse → Uninstall Confuse…** to clear the installed app's data and model keys. The app uses its own data root and reads selected Agent directories.

## Build and verify

On an Apple Silicon Mac with Xcode command line tools and Node.js 24, run the following commands.

```sh
cargo build --locked
npm ci --prefix desktop
npm ci --prefix desktop/next --ignore-scripts --legacy-peer-deps
npm run build --prefix desktop
npm start --prefix desktop
```

Run the Rust and desktop tests with `cargo test --locked` and `npm test --prefix desktop`. Run `./scripts/verify-sdk.sh` to exercise official Python 5.2.0 and JS/TS 6.1.1 SDKs against a temporary local project. SDK verification uses Python 3.12 and Node.js 24.

### Next.js desktop workspace

The importer reads the pinned Langfuse Git objects from commit `9eea2e60a1222936d78a28a0f0b2cafe690fc2a5` and writes the original page hashes into the build manifest. Set `CONFUSE_LANGFUSE_SOURCE` to reuse a local checkout containing that commit. Node.js 24 builds the standalone directory with its assets and license.

Set `CONFUSE_DATA_DIR` to an isolated directory for fixture testing. Run `npm run audit:next --prefix desktop` to report page entry coverage and tRPC references by route. Add `-- --json` for the complete report.

Install uv before building the DMG. After the workspace operation checks pass, run `cargo build --release --locked` and `npm run package --prefix desktop`. The arm64 DMG under `dist` contains the standalone Next.js renderer, Rust backend, and Harbor runtime with license notices. For local development, prepare the same Harbor runtime with `npm run build:harbor --prefix desktop`. Local packages are ad hoc signed. Set `CONFUSE_SIGN_IDENTITY` and `CONFUSE_NOTARY_PROFILE` for a signed and notarized distribution build. [uv installation guide](https://docs.astral.sh/uv/getting-started/installation/)

[Acceptance rules](docs/acceptance.md) · [Verification matrix](docs/acceptance.tsv)
