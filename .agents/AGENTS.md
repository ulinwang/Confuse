# Confuse Agent Guide

## Historical product goals

These durable goals come from the user decisions in Codex thread `codex://threads/01a2196e-8fea-75d0-8b49-9418f543557b`. They describe the product direction and existing behavior to preserve, not a list of pending implementation work. Later decisions in that thread and the current [acceptance rules](../docs/acceptance.md) supersede earlier proposals.

### Product and architecture

- Confuse is a lightweight, local Apple Silicon macOS application for one macOS user and multiple isolated projects. It provides a desktop alternative to a containerized Langfuse deployment.
- The Rust backend owns local data, collection, and business processing. SQLite provides local storage, Electron provides the desktop shell, and the original Langfuse v4.88.0 Next.js application provides the workspace UI.
- The earlier Rust and GPUI frontend proposal was explicitly replaced by Electron and the upstream Next.js workspace. Do not return to a GPUI or simplified hand-written frontend.
- Use the pinned Langfuse v4.88.0 source as the visual, behavior, and API baseline. Preserve upstream page entries, navigation, toolbars, filters, detail panels, forms, styles, and interaction contracts. Embed desktop-only controls in the upstream layout instead of substituting simplified pages.
- Cover the upstream overview and dashboards, alerts, Tracing, Observations, Sessions, Topics, Prompts, Skills, datasets and experiments, evaluations and annotation, Scores, Playground, AI Gateway, and project settings. Use the acceptance rules and [verification matrix](../docs/acceptance.tsv) for exact route and action coverage.
- Accept local Agent telemetry and official Langfuse SDK traffic. The packaged application must remain usable without Docker, separately installed Node.js or Python, or external service daemons.

### Agent connections and projects

- Detect and connect Kimi Code, Codex, Claude Code, DeepSeek Harness, and Pi. First-run setup must let the user choose Agents and choose independently whether to import each Agent's existing sessions.
- Report background connection and import completion through the notification center. Preserve progress, failure reporting, and retry behavior.
- Register an Agent connection in the project selected when setup starts. Do not automatically create a separate project for each Agent.
- Preserve optional history import, incremental cursor-based collection, idempotent replay, project isolation, collection while the window is closed, and catch-up after application restarts.
- Topics is a core workspace capability. Preserve its map selector, filters, previews, run history, project model configuration, and navigation from a Topic to its associated Trace.
- Keep language preferences, Notifications, and Connect Agents as separate entries in the lower-left account menu. Language switching supports Simplified Chinese and English, updates visible text immediately, persists across refreshes and restarts, and initially follows the system language with English as the fallback.
- Preserve notification unread counts and status, mark-all-read, failed-import retry, and usable account-menu behavior with either navigation variant expanded or collapsed.
- Minimize changes to other software. Installation must be simple, and uninstalling Confuse must remove the changes Confuse made to Agent configuration without leaving residue in other Agent applications.

### Verification and release

- Define acceptance behavior before implementation. Every implementation PR references the relevant acceptance matrix IDs and runs the corresponding repository and real-device checks.
- Use actual rendering and packaged-application behavior as visual and lifecycle evidence. A computed style, successful build, or screenshot alone cannot replace the required data, interaction, or lifecycle assertions.
- Compare the installed workspace with the pinned upstream application using the same synthetic data. Check light and dark appearances at default and minimum window sizes.
- Preserve release evidence for upstream screenshot pairs, installer size, cold-start time, idle memory, installation, removal, fixture and SDK checks, and the candidate commit SHA.

## Supplemental UI constraints

Upstream Langfuse layout and styling take precedence. Apply these historical design constraints to Confuse-specific desktop controls without recreating upstream pages.

- Avoid nested cards, excessive separators, slogans, and explanatory filler text. Use alignment, typography, spacing, and whitespace to establish hierarchy.
- Keep most of the surface black, white, and neutral gray. Use one restrained accent color for primary actions or key data. Avoid gradients, highly saturated or neon colors, and complex card shadows.
- Reveal secondary actions when the user hovers, focuses, scrolls near, or begins interacting with the relevant region.
- Multi-level desktop menus need opening and closing delays and a safe triangle so diagonal pointer movement does not close the intended submenu.
- Inspect actual rendered alignment, wrapping, spacing, clipping, and overlay stacking after every UI change. Include light and dark appearances and default and minimum window sizes.

## PR and commit naming

Every pull request title and every human-authored commit subject must use Conventional Commits:

```text
<type>(<scope>): <summary>
```

The scope is optional. Use one of these types:

```text
feat fix docs style refactor perf test build ci chore revert
```

- Use lowercase for the type and scope. Use the scope to identify the affected area, such as `desktop`, `agents`, `sdk`, or `topics`.
- Begin the summary with a lowercase English imperative verb. Keep meaningful capitalization for proper nouns, and do not end the summary with a period.
- Keep the complete header within 72 characters.
- Make a PR title describe the entire change. Do not use only a branch name, issue number, or a vague summary such as `update` or `fix bug`.
- Give each commit its own accurate subject. Commits in one PR do not need identical titles.

Valid examples:

```text
feat(desktop): move Agent setup to the account menu
fix(sdk): preserve trace timestamps
docs: document release verification
```

Invalid examples:

```text
update
fix bug
codex/langfuse-next-workspace
#12
```

For a squash merge, use the compliant PR title as the commit subject and retain GitHub's automatic PR-number suffix. GitHub-generated merge commits may retain the default `Merge pull request ...` subject.
