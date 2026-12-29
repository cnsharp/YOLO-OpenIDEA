# Agent YOLO for OpenIDEA

A port of the [YOLO IntelliJ plugin](https://github.com/cnsharp/YOLO-IntelliJ) to OpenIDEA. It adds a right-side **Agent YOLO**
tool window with an agent picker, a Launch button, one xterm tab per launched
agent, Skip-permissions / Resume toggles, and clickable paths / URLs / symbols in
terminal output.

This is a different product from `YOLO-IntelliJ` and `YOLO-VSC`: the panel is an
OpenIDEA web view and terminals use the API 1.3 web-frame PTY bridge. The Rust
plugin SDK is pulled from the official OpenIDEA git repo at tag `v0.1.61`
(API 1.24) and cached by cargo in `~/.cargo/git/checkouts/`, shared across all
plugin projects.

The plugin/marketplace icon and the Agent Manager tab icon are the official
YOLO brand icons migrated from `YOLO-IntelliJ` (`pluginIcon.svg` /
`pluginIcon_dark.svg` → `icons/yolo-plugin*.svg`), with light/dark variants.

## Build

```sh
cargo test
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/openidea_plugin_yolo.wasm dist/plugin.wasm
# or simply: openidea-plugin build .
```

`dist/plugin.wasm` is a build artifact (gitignored), so run the build before
loading the plugin from a fresh clone.

## Dev load

```sh
openidea-plugin link
```

Then in OpenIDEA: **Settings → Plugins → Reload**, and grant both
`process:/usr/bin/script` (the PTY wrapper) and `process:zsh` (or
`process:bash` — the selected shell), plus `net:raw.githubusercontent.com`
if you want catalog hot-updates. Without the shell grant the panel opens but
Launch reports that the shell is not approved; `process:/usr/bin/script` alone
is not enough.

## How agent launching works

The plugin owns a self-hosted PTY channel to avoid the IDE web-frame PTY
bridge's 256 KB output cap (which kills sessions when an agent resumes long
history). It spawns `/usr/bin/script -q -F /dev/null` under a fixed `/bin/sh -c`
wrapper that sets `TERM=xterm-256color` and the initial window size, then
`exec "$@"` — the selected shell (`zsh -li -c '<agent> [flags]'`) and its args
are passed as separate argv, never interpolated into shell text. Output is
polled on self-rescheduling timers and forwarded to the xterm.js panel via
`post_view_message`; input and resize travel back as `sptyInput` / `sptyResize`.

Both capabilities are enforced separately: the host verifies the
`process:/usr/bin/script` binary hash for the wrapper, and the plugin checks
the selected shell's own `process:<program>` grant before starting the wrapper.
Granting one login shell preserves the user's profile (nvm, etc.) and lets all
agents in `web/agents.json` launch with their `baseArgs`, `skipFlag` and
`resumeFlag` from the signed bundle.

### Cross-platform (Windows / Linux)

The WASM core is platform-independent. Only the shell is platform-specific,
and the plugin uses a POSIX login shell everywhere:

- **macOS / Linux**: the default `zsh` (or `bash`) works out of the box.
- **Windows**: install **Git for Windows** (GitHub Desktop bundles it) and set
  the plugin's `Shell program` setting to Git Bash, e.g. `bash` (grant
  `process:bash`) or its full path `C:\Program Files\Git\bin\bash.exe`. Git Bash
  provides the POSIX shell, `command -v`, `printf` and the profile loading the
  launch and probe scripts rely on. Then grant `process:bash` in
  Settings › Plugins › Agent YOLO and make sure the agent CLI (`claude`,
  `codex`, …) is on that shell's PATH.

Set `Shell arguments` to `["-li"]` (the default); it works in zsh, bash and
Git Bash alike. If an agent's binary was granted before a system/Git update
changed it, re-approve `process:<program>` so the recorded hash matches.

After changing shell or grants, reload the plugin once.

## Layout

- `plugin.toml` — manifest: right-side web view, `project.read`, optional shell grants
- `src/lib.rs` — tiny WASM component: reveal command + link navigation back into the IDE
- `web/index.html` — the tool-window page (sandboxed iframe, relative assets only)
- `web/bridge.js` — adapts the copied VS Code panel to `window.openidea` and the PTY protocol
- `web/panel.js`, `web/panel.css` — copied from `YOLO-VSC/media/dist/`
- `web/agents.json`, `web/agents/` — copied from `YOLO-VSC`

## Agent catalog hot-update

Ported from YOLO-VSC's `agentCatalog.ts`. When the panel opens (or every hour),
the Rust component fetches the official v2 catalog from
`raw.githubusercontent.com/cnsharp/Agent-YOLO/main/meta/agents.json`, merges
**display metadata only** (display name, icon, status) into the bundled catalog
by id, caches the merged list and ETag in plugin storage, and pushes
`agentsUpdated` to the page. Executables and launch flags always come from the
signed bundle (`web/agents.json`); remote-only ids and remote `command` /
`baseArgs` / `skipFlag` / `resumeFlag` values are ignored, so a changed feed can
never introduce a new command or inject into the installed-agent probe. The
bridge rebuilds the dropdown on `init` — no plugin reload and no interruption to
running PTY sessions. Network failures are silent and leave the current list
untouched. The `net:raw.githubusercontent.com` grant is optional; without it
the bundled catalog is used.

## Settings

The toolbar's **Settings ⚙** button opens the plugin's own **YOLO Settings** web
tab (`web/settings/`), a pure-Global settings page with no IDE Global/Project
scope switch. It renders three groups (Launch / Agents / Terminal) and stores
all values in the plugin's global `settings.v1` blob (via the Rust `settings`
tab). Value priority is: custom blob → legacy key → schema default.

The three schema files (`settings/{general,agents,terminal}.json`) are the
source of truth for fields, titles, groups and defaults. **There are no IDE
native settings pages** — everything is configured from the plugin's own
Settings tab; Settings › Plugins only shows permissions (capabilities).

- **Launch** — default Skip/Resume toggles, suppress the skip warning, shell program and args
- **Agents** — per-agent skip/resume flag overrides, extra launch args, custom agents (icons picked from a local image)
- **Terminal** — font family and size

The Rust component pushes a `settings` message to the panel on open and
whenever settings change. The bridge applies them to the dropdown, command
assembly and PTY shell; toggles on the toolbar are persisted to the blob too.

## Scope

Included: agent picker, Launch, multiple PTY tabs, Skip/Resume, xterm rendering,
link detection and hover tooltips, theme sync, remote catalog hot-update,
IDEA-style settings pages, the skip-permission warning with "Don't show again",
close-tab confirmation, drag-and-drop paths, and `lastAgentId` restoration.
Standard readline keys (Ctrl+A/E/U/K) work via the shell. **Ctrl+G** captures the
agent's current input line (the terminal line at the cursor) into a file in the
plugin directory and opens it in an OpenIDEA editor (`host::open_editor`) so the
text can be select-all / copied — instead of Claude Code opening external VS Code.

Drag-and-drop: OpenIDEA's sandboxed web frame never exposes host file paths —
`openidea.onFileDrop` only delivers `{ name, data }` bytes. The bridge forwards
those to the WASM component, which writes `yolo-drop-*` files into the
plugin-private directory (`host::fs::plugin_dir()`, 0700 directory / 0600
files) and sends the host paths back; the page types those paths into the
terminal. No `fs.write` grant is needed, and dropped bytes stay private to the
current OS account rather than being copied into a shared `/tmp` directory.
The copied panel's own DOM drop handler is kept only as a fallback for the
same flow.

Installed-agent detection runs in one login-shell invocation (`command -v` over
all catalog commands), reusing the same `process:zsh` / `process:bash` grant as
agent terminals. If no shell is granted, all agents stay selectable rather than
blocking the panel.

Every agent ships a bundled local icon (`web/agents/{id}.png`), so all icons
render offline with no network. A per-icon downloader existed but was disabled:
a loop of `host::fetch` calls spends the plugin's 5-second call budget and traps
the WASM instance ("timed out after 5s"). The catalog hot-update is limited to a
single bounded fetch for the same reason. Remote-only agents without a bundled
icon fall back to the generic glyph.

## Agent Manager

An editor tab (`YOLO: Manage Agents` command or the manager button) shows the
card grid ported from YOLO-VSC: installed/latest versions, update-available
badges, discontinued flags, Install / Update / Website actions and Update all.
It is declared as a `[[contributes.webTabs]]` (API 1.23) with a stable key, so
reopening focuses the existing tab; messages use `post_tab_message` rather than
`post_view_message`.
Installs and version probes run through the same granted login shell as agent
terminals, so no per-agent process grants are needed. npm / pip / brew commands
are built from each agent's `install` spec exactly as in the VSC port.

**Install-action security note:** many `shell`-type install actions in
`web/agents.json` download a script over HTTPS and pipe it directly to a shell —
for example `curl -fsSL https://claude.ai/install.sh | bash` on macOS/Linux and
`irm https://claude.ai/install.ps1 | iex` on Windows. Others run `npm install -g`,
`python3 -m pip install`, or `brew install`. These commands come from the vendor
specs bundled with the plugin and execute with your user privileges inside the
granted login shell; the plugin neither reviews nor sandboxes the downloaded
scripts. Only use Install / Update / Update all for vendors whose install scripts
you have inspected and trust.

Known divergences from IDEA / VS Code:
- Ctrl+T / Esc are passed to xterm as raw bytes (no IDE-level key interception).
- Link colours come from the agent's own ANSI output; xterm.js does not expose
  a separate hyperlink colour setting.
