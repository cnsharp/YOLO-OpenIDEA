/* Adapter between the copied YOLO-VSC panel and OpenIDEA's web-frame APIs.
 *
 * The panel bundle is unchanged: it calls acquireVsCodeApi(), posts VS Code-style
 * messages, and listens on `window` "message" events. This file supplies that
 * shim, opens PTYs through openidea.postMessage (API 1.3), and forwards link
 * activations to the Rust component for navigation.
 */
(() => {
  'use strict';

  const data = window.__YOLO_DATA__ || { agents: [], matchers: [] };
  const MAX_SESSIONS = 8;
  const CHUNK = 16 * 1024;
  // PTY transport. 'selfhosted' bypasses the IDE's 256 KB web-frame PTY cap
  // using the plugin's own start_stream channel; 'embedded' is the original
  // IDE bridge (kept as a fallback). Switch here to revert without a rebuild.
  const PTY_BACKEND = 'selfhosted';
  const sessions = new Map();
  const state = {};
  let sessionSeq = 0;
  // The WASM PtyStore outlives this page (sessions survive web-view reloads),
  // so a per-page counter alone would reuse `s1` and collide with a live PTY.
  const sessionEpoch = Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
  let lastSessionId = ''; // drop target: most recently launched terminal
  let themeTick = 0;
  let catalogRefreshRequested = false;
  // null means "not probed yet" — show every agent until the Rust probe lands.
  let installedCommands = null;
  // icon filename -> data URL, downloaded once by the Rust catalog updater.
  const iconData = {};
  let settings = {
    skipEnabled: false, resumeMode: false, suppressSkipWarning: false, lastAgentId: '',
    shell: 'zsh', shellArgs: ['-li'],
    agents: [],
    fontFamily: '', fontSize: 13,
  };

  function allAgents() {
    // Catalog (bundled + hot-updated) decides WHICH agents exist; settings.agents
    // (keyed by id) decides EACH agent's parameters. Missing fields fall back to
    // bundled defaults via ??; empty string stays empty (disables a flag).
    const overlay = new Map();
    for (const r of (settings.agents || [])) if (r && r.id) overlay.set(r.id, r);

    const base = data.agents.map((a) => {
      const o = overlay.get(a.id);
      if (!o) return a;
      return {
        ...a,
        displayName: o.displayName || a.displayName,
        command: o.command || a.command,
        baseArgs: o.baseArgs ?? a.baseArgs,
        skipFlag: o.skipFlag ?? a.skipFlag,
        resumeFlag: o.resumeFlag ?? a.resumeFlag,
        iconUri: o.iconPath || a.iconUri,
      };
    });

    const baseIds = new Set(data.agents.map((a) => a.id));
    const custom = (settings.agents || [])
      .filter((r) => r && r.id && !baseIds.has(r.id) && r.command)
      .map((r) => ({
        id: r.id, displayName: r.displayName || r.id, command: r.command,
        baseArgs: r.baseArgs || '', skipFlag: r.skipFlag || '', resumeFlag: r.resumeFlag || '',
        resolvedPath: r.command, iconUri: r.iconPath || undefined,
      }));

    const all = [...base, ...custom];
    const installed = installedCommands;
    if (!installed) return all;
    // Filter by bundled command so a user-edited command can't hide its own row.
    const cmdById = new Map(data.agents.map((a) => [a.id, a.command.toLowerCase()]));
    return all.filter((a) => installed.has(cmdById.get(a.id) || String(a.command).toLowerCase()));
  }

  function applyDownloadedIcons() {
    for (const agent of data.agents) {
      if (!agent.iconUri && agent.icon && iconData[agent.icon]) {
        agent.iconUri = iconData[agent.icon];
      }
    }
  }

  const post = (obj) => openidea.postMessage(JSON.stringify(obj));
  const toPanel = (obj) => window.dispatchEvent(new MessageEvent('message', { data: obj }));

  function banner(text) {
    const el = document.getElementById('yolo-banner');
    if (!el) return;
    el.textContent = text;
    el.hidden = false;
    clearTimeout(banner.timer);
    banner.timer = setTimeout(() => { el.hidden = true; }, 8000);
  }

  /** Sandboxed iframes have no window.confirm, so use an in-page modal. */
  function ask(title, body, buttons) {
    return new Promise((resolve) => {
      // Only one modal at a time: repeated clicks (e.g. on a tab's ✕) used to
      // stack overlays, leaving stale modals on top after the first is answered
      // so the tab appeared impossible to close.
      document.querySelectorAll('.yolo-modal').forEach((el) => el.remove());
      const overlay = document.createElement('div');
      overlay.className = 'yolo-modal';
      const box = document.createElement('div');
      box.className = 'box';
      const heading = document.createElement('strong');
      heading.textContent = title;
      const text = document.createElement('p');
      text.textContent = body;
      const row = document.createElement('div');
      row.className = 'row';
      for (const button of buttons) {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = button.label;
        b.onclick = () => { overlay.remove(); resolve(button.value); };
        row.appendChild(b);
      }
      box.append(heading, text, row);
      overlay.appendChild(box);
      document.body.appendChild(overlay);
    });
  }

  function clampInt(n, min, max, fallback) {
    const v = Number(n);
    return Number.isFinite(v) ? Math.min(max, Math.max(min, Math.round(v))) : fallback;
  }

  function splitWs(s) {
    return String(s || '').trim().split(/\s+/).filter(Boolean);
  }

  function shellQuote(token) {
    return /^[A-Za-z0-9_@%+=:,./-]+$/.test(token) ? token : "'" + token.replace(/'/g, "'\\''") + "'";
  }

  function sendInput(sessionId, text) {
    const s = sessions.get(sessionId);
    const op = s && s.backend === 'selfhosted' ? 'sptyInput' : 'pty-input';
    for (let i = 0; i < text.length; i += CHUNK) {
      post({ op, sessionId, data: text.slice(i, i + CHUNK) });
    }
  }

  function initPayload() {
    const icons = {
      off: 'icons/skipY.svg', offDark: 'icons/skipY_dark.svg',
      on: 'icons/skipYOn.svg', onDark: 'icons/skipYOn_dark.svg',
    };
    const resume = {
      off: 'icons/resume.svg', offDark: 'icons/resume_dark.svg',
      on: 'icons/resumeOn.svg', onDark: 'icons/resumeOn_dark.svg',
    };
    return {
      type: 'init',
      matchers: data.matchers,
      agents: allAgents(),
      skipEnabled: !!settings.skipEnabled,
      resumeMode: !!settings.resumeMode,
      skipIcons: icons,
      resumeIcons: resume,
      cwd: '',
      lastAgentId: settings.lastAgentId || '',
      fontFamily: settings.fontFamily || '',
      fontSize: settings.fontSize || 13,
    };
  }

  function launch(msg) {
    const agent = allAgents().find((a) => a.id === msg.agentId);
    if (!agent) return;
    if (sessions.size >= MAX_SESSIONS) {
      banner('YOLO supports at most ' + MAX_SESSIONS + ' terminals at once.');
      return;
    }
    // Remember the agent actually launched (the "last used" one). Selecting in
    // the picker also sets this, but Launch is the real signal — record it here
    // so a reload restores whatever was most recently started.
    if (msg.agentId && settings.lastAgentId !== msg.agentId) {
      settings.lastAgentId = msg.agentId;
      post({ op: 'setLastAgent', agentId: msg.agentId });
    }

    const args = splitWs(agent.baseArgs);
    if (msg.skip) {
      if (agent.skipFlag) args.push(...splitWs(agent.skipFlag));
    }
    if (msg.resume) {
      if (agent.resumeFlag) args.push(...splitWs(agent.resumeFlag));
    }
    const cmdLine = [agent.command, ...args].map(shellQuote).join(' ');

    const id = 's' + sessionEpoch + '-' + (++sessionSeq);
    lastSessionId = id;
    const cols = clampInt(msg.cols, 2, 500, 100);
    const rows = clampInt(msg.rows, 1, 500, 28);
    const shell = settings.shell || 'zsh';
    // Run the agent directly via `shell -lic '<command>'` instead of typing it
    // into an interactive shell. This loads the login profile (nvm/path) but
    // produces NO prompt and NO echoed command line — the agent's own TUI owns
    // the PTY from the first byte. Strip any stale `-c` from the configured
    // flags, then append `-c` + the full command.
    const loginArgs = (Array.isArray(settings.shellArgs) ? settings.shellArgs : ['-li'])
      // Match compact short-flag bundles like -c / -lc / -lic (the old default
      // was -lic), but not unrelated long flags such as --config that merely
      // contain the "-c" substring.
      .filter((f) => typeof f === 'string' && !/^-[a-zA-Z]*c[a-zA-Z]*$/.test(f));
    const shellArgs = [...(loginArgs.length ? loginArgs : ['-li']), '-c', cmdLine];
    sessions.set(id, { agent, cols, rows, started: false, fallback: false, shell, shellArgs, backend: PTY_BACKEND });
    if (PTY_BACKEND === 'selfhosted') {
      // The tab bar only appears once the first tab is created, shrinking
      // #content by ~1 row. Spawning with the pre-tab dims and resizing right
      // after sends SIGWINCH while the agent TUI draws its startup frame,
      // leaving ghosted lines (TUIs that erase by line don't clear on redraw).
      // Arm the spawn state
      // BEFORE notifying the panel so an immediate post-layout resize can set
      // the final winsize; a short fallback spawns if no resize arrives.
      const spawn = (c, r) => {
        const s = sessions.get(id);
        if (!s || s.spawned) return;
        s.spawned = true;
        s.appliedCols = c; s.appliedRows = r;
        clearTimeout(s.spawnTimer);
        post({ op: 'sptySpawn', sessionId: id, program: shell, args: shellArgs, cols: c, rows: r });
        // If the first timer fire's client/view wasn't ready yet, nudge the
        // plugin from this live window context so it rebinds the poll timer and
        // flushes any undelivered output.
        setTimeout(() => {
          const cur = sessions.get(id);
          if (cur && !cur.started) post({ op: 'sptyPoll', sessionId: id });
        }, 1500);
      };
      const s = sessions.get(id);
      s.spawned = false;
      s.appliedCols = cols; s.appliedRows = rows;
      s.pendingSpawn = spawn;
      s.spawnTimer = setTimeout(() => spawn(cols, rows), 400);
    } else {
      post({ op: 'pty-spawn', sessionId: id, program: shell, args: shellArgs, cols, rows, env: { BASH_SILENCE_DEPRECATION_WARNING: '1' } });
    }
    // Create the panel tab IMMEDIATELY so the user sees the launch took effect.
    // Previously the tab only appeared on the first pty-data, and the agent CLI
    // can take 2-3 s to emit anything (login shell + nvm + CLI init) — which
    // looked like Launch had done nothing.
    toPanel({
      type: 'spawned', sessionId: id, agentId: agent.id,
      displayName: agent.displayName, iconUri: agent.iconUri,
      command: agent.command, backend: PTY_BACKEND,
    });
  }

  function onPanelMessage(msg) {
    switch (msg && msg.type) {
      case 'ready':
        // Answer immediately with the bundled list, then ask the Rust side to
        // hot-update it from the remote catalog (pushes `agentsUpdated` later).
        toPanel(initPayload());
        if (!catalogRefreshRequested) {
          catalogRefreshRequested = true;
          post({ op: 'ready' });
        }
        break;
      case 'launch':
        if (msg.skip && !settings.suppressSkipWarning) {
          ask('Skip permissions', 'The agent will run commands and edit files without confirmation.', [
            { label: 'Launch anyway', value: 'launch' },
            { label: "Don't show again", value: 'dismiss' },
            { label: 'Cancel', value: 'cancel' },
          ]).then((choice) => {
            if (choice === 'dismiss') {
              settings.suppressSkipWarning = true;
              post({ op: 'setSuppressSkipWarning' });
              launch(msg);
            } else if (choice === 'launch') {
              launch(msg);
            }
          });
        } else {
          launch(msg);
        }
        break;
      case 'input': {
        const s = sessions.get(msg.sessionId);
        if (s) sendInput(msg.sessionId, msg.data || '');
        break;
      }
      case 'resize': {
        const s = sessions.get(msg.sessionId);
        if (!s) break;
        const cols = clampInt(msg.cols, 2, 500, 100);
        const rows = clampInt(msg.rows, 1, 500, 28);
        if (s.backend === 'selfhosted') {
          if (!s.spawned && s.pendingSpawn) {
            // Wait for startup layout to settle, then spawn once at the final
            // size so no SIGWINCH hits the TUI's first frame.
            s.appliedCols = cols; s.appliedRows = rows;
            clearTimeout(s.spawnTimer);
            s.spawnTimer = setTimeout(() => s.pendingSpawn(cols, rows), 120);
            break;
          }
          if (cols === s.appliedCols && rows === s.appliedRows) break;
          // Coalesce rapid resizes so the in-PTY watcher only ever sees the
          // final size, never an intermediate one.
          clearTimeout(s.resizeTimer);
          s.resizeTimer = setTimeout(() => {
            const cur = sessions.get(msg.sessionId);
            if (!cur || !cur.spawned) return;
            cur.appliedCols = cols; cur.appliedRows = rows;
            post({ op: 'sptyResize', sessionId: msg.sessionId, cols, rows });
          }, 250);
        } else {
          post({ op: 'pty-resize', sessionId: msg.sessionId, cols, rows });
        }
        break;
      }
      case 'closeSession':
        ask('Close terminal', 'Kill the running agent in this tab?', [
          { label: 'Close', value: 'close' },
          { label: 'Cancel', value: 'cancel' },
        ]).then((choice) => {
          if (choice === 'close' && sessions.has(msg.sessionId)) {
            const s = sessions.get(msg.sessionId);
            // Close the tab locally; both transports are silent-stop on kill.
            sessions.delete(msg.sessionId);
            toPanel({ type: 'sessionClosed', sessionId: msg.sessionId });
            if (s && s.backend === 'selfhosted') {
              post({ op: 'sptyKill', sessionId: msg.sessionId });
            } else {
              post({ op: 'pty-kill', sessionId: msg.sessionId });
            }
          }
        });
        break;
      case 'setLastAgent':
        if (msg.agentId) {
          settings.lastAgentId = msg.agentId;
          post({ op: 'setLastAgent', agentId: msg.agentId });
        }
        break;
      case 'navigate':
        if (msg.payload) post(Object.assign({ op: 'navigate' }, msg.payload));
        break;
      case 'hover':
        if (msg.payload) post(Object.assign({ op: 'hover', reqId: msg.reqId }, msg.payload));
        break;
      case 'setSkip':
        settings.skipEnabled = !!msg.skip;
        post({ op: 'setToggle', key: 'skipEnabled', value: !!msg.skip });
        toPanel(initPayload());
        break;
      case 'setResume':
        settings.resumeMode = !!msg.resume;
        post({ op: 'setToggle', key: 'resumeMode', value: !!msg.resume });
        toPanel(initPayload());
        break;
      case 'openSettings':
        post({ op: 'openSettings' });
        break;
      case 'openManager':
        post({ op: 'openManager' });
        break;
      case 'openTerminalEditor':
        post({ op: 'openTerminalEditor', sessionId: msg.sessionId, content: msg.content || '' });
        break;
      case 'dropFiles': {
        // Fallback path from the copied panel's own DOM drop handler. In the
        // sandbox it has no File.path, so `files` are base64 data URLs. Route
        // them through the same Rust save-to-disk flow as IDE onFileDrop.
        const session = sessions.get(msg.sessionId);
        if (!session) break;
        if (Array.isArray(msg.paths) && msg.paths.length) {
          sendInput(msg.sessionId, msg.paths.map((p) => shellQuote(p)).join(' ') + ' ');
          break;
        }
        if (Array.isArray(msg.files) && msg.files.length) {
          const payloads = msg.files.map((f) => ({ name: String(f.name || 'dropped-file'), data: String(f.data || '') }));
          post({ op: 'dropFilesSave', sessionId: msg.sessionId, files: payloads });
        }
        break;
      }
      default:
        break;
    }
  }

  window.acquireVsCodeApi = () => ({
    postMessage: onPanelMessage,
    getState: () => state,
    setState: (next) => { Object.assign(state, next); },
  });

  openidea.onMessage((text) => {
    let m;
    try { m = JSON.parse(text); } catch { return; }

    switch (m.op) {
      // ---- Self-hosted PTY channel (Rust start_stream, no 256 KB cap) ----
      case 'sptyData': {
        const s = sessions.get(m.sessionId);
        if (!s) break;
        s.started = true;
        toPanel({ type: 'data', sessionId: m.sessionId, data: m.data });
        break;
      }
      case 'sptyExit': {
        sessions.delete(m.sessionId);
        toPanel({ type: 'sessionClosed', sessionId: m.sessionId });
        break;
      }
      case 'sptyError': {
        const s = sessions.get(m.sessionId);
        sessions.delete(m.sessionId);
        toPanel({ type: 'sessionClosed', sessionId: m.sessionId });
        // Capability not granted (or spawn failed) → fall back to the IDE bridge.
        if (s) {
          banner('Self-hosted PTY failed (' + (m.error || 'unknown') + ') — fell back to the IDE terminal bridge.');
          post({ op: 'pty-spawn', sessionId: m.sessionId, program: s.shell, args: s.shellArgs, cols: s.cols, rows: s.rows, env: { BASH_SILENCE_DEPRECATION_WARNING: '1' } });
          sessions.set(m.sessionId, { ...s, backend: 'embedded', started: false });
          toPanel({ type: 'spawned', sessionId: m.sessionId, agentId: s.agent.id, displayName: s.agent.displayName, iconUri: s.agent.iconUri, command: s.agent.command, backend: 'embedded', starting: true });
        }
        break;
      }
      case 'pty-data': {
        // ALWAYS ack, even if the session is gone. The IDE's PTY bridge sends
        // one chunk at a time and waits for the matching sequence before the
        // next; a missing ack leaves outputSize counting up until 256 KB and
        // it kills the session with "PTY output limit exceeded" (terminal
        // freezes / stops responding). Late data after a local close, or a
        // race before the spawn is registered, must not stall the flow.
        post({ op: 'pty-ack', sessionId: m.sessionId, sequence: m.sequence });
        const s = sessions.get(m.sessionId);
        if (!s) break;
        s.started = true;
        toPanel({ type: 'data', sessionId: m.sessionId, data: m.data });
        break;
      }
      case 'pty-exit': {
        if (!sessions.has(m.sessionId)) break; // already closed locally via pty-kill
        sessions.delete(m.sessionId);
        toPanel({ type: 'sessionClosed', sessionId: m.sessionId });
        break;
      }
      case 'pty-error': {
        const s = sessions.get(m.sessionId);
        // The IDE's plugin PTY bridge caps in-flight output at 256 KB and kills
        // the session on a burst. Rather than losing the agent mid-session,
        // reopen the same command in an IDE-native terminal (no such cap).
        if (s && /output limit/i.test(String(m.error || ''))) {
          sessions.delete(m.sessionId);
          toPanel({ type: 'sessionClosed', sessionId: m.sessionId });
          post({
            op: 'openNativeTerminal',
            title: 'YOLO: ' + (s.agent.displayName || s.agent.id),
            program: s.shell,
            args: s.shellArgs,
          });
          banner('Output exceeded the plugin PTY limit — reopened in an IDE terminal.');
        } else if (s && !s.started && !s.fallback) {
          s.fallback = true;
          s.shell = 'bash';
          // Re-spawn with the same `-c '<command>'` arguments (the old
          // interactive-shell + typed-command fallback no longer exists) so
          // bash actually launches the agent instead of an empty prompt.
          post({ op: 'pty-spawn', sessionId: m.sessionId, program: 'bash', args: s.shellArgs, cols: s.cols, rows: s.rows, env: { BASH_SILENCE_DEPRECATION_WARNING: '1' } });
        } else {
          sessions.delete(m.sessionId);
          toPanel({ type: 'sessionClosed', sessionId: m.sessionId });
          banner('Terminal error: ' + (m.error || 'unknown error') + '. Grant process:zsh or process:bash in Settings → Plugins.');
        }
        break;
      }
      case 'agentsUpdated':
        if (Array.isArray(m.agents)) {
          // Preserve locally bundled icons for agents the remote catalog does
          // not ship an icon for; remote entries carry all launch fields.
          const icons = new Map(data.agents.map((a) => [a.id, a.iconUri]));
          data.agents = m.agents.map((a) => {
            const local = icons.get(a.id);
            const uri = a.iconUri || local || iconData[a.icon];
            return uri ? Object.assign({}, a, { iconUri: uri }) : a;
          });
          toPanel(initPayload());
        }
        break;
      case 'icons':
        if (m.icons) {
          Object.assign(iconData, m.icons);
          applyDownloadedIcons();
          toPanel(initPayload());
        }
        break;
      case 'installed':
        if (Array.isArray(m.commands)) {
          installedCommands = new Set(m.commands.map((c) => String(c).toLowerCase()));
          toPanel(initPayload());
        }
        break;
      case 'settings': {
        const { op, ...values } = m;
        settings = Object.assign(settings, values);
        toPanel(initPayload());
        if (settings.fontFamily) document.body.style.setProperty('--vscode-editor-font-family', settings.fontFamily);
        document.body.style.setProperty('--yolo-theme-tick', String(++themeTick));
        break;
      }
      case 'hoverResult':
        toPanel({ type: 'hoverResult', reqId: m.reqId, text: m.text });
        break;
      case 'navigate-error':
        banner('Could not open that link: ' + (m.error || 'unknown error'));
        break;
      case 'dropFilesPaths': {
        // Rust saved the dropped files and returned host paths. Type the paths
        // (shell-quoted) into the target terminal so the agent can open them.
        const sid = m.sessionId || lastSessionId;
        const s = sessions.get(sid);
        if (s && Array.isArray(m.paths) && m.paths.length) {
          sendInput(sid, m.paths.map((p) => shellQuote(p)).join(' ') + ' ');
        }
        break;
      }
      case 'terminalInputEdited': {
        // User finished editing the Ctrl+G input file: clear the current input
        // line (Ctrl+U) then type the edited text back into that terminal.
        const sid = m.sessionId;
        const s = sessions.get(sid);
        if (s) {
          sendInput(sid, '\u0015'); // Ctrl+U — clear line, matching agent readline
          if (m.text) sendInput(sid, m.text);
        }
        break;
      }
      default:
        break;
    }
  });

  function applyTheme(theme) {
    const vars = (theme && theme.vars) || {};
    const set = (name, value) => { if (value) document.body.style.setProperty(name, value); };
    set('--vscode-sideBar-background', vars['--openidea-bg-elevated'] || vars['--openidea-bg']);
    set('--vscode-editor-background', vars['--openidea-bg']);
    set('--vscode-foreground', vars['--openidea-fg']);
    set('--vscode-editor-foreground', vars['--openidea-fg']);
    set('--vscode-terminal-foreground', vars['--openidea-fg']);
    set('--vscode-terminalCursor-foreground', vars['--openidea-accent']);
    set('--vscode-editorCursor-foreground', vars['--openidea-accent']);
    set('--vscode-terminal-selectionBackground', vars['--openidea-bg-selected']);
    set('--vscode-editor-selectionBackground', vars['--openidea-bg-selected']);
    set('--vscode-panel-border', vars['--openidea-border']);
    set('--vscode-focusBorder', vars['--openidea-focus-ring']);
    set('--vscode-editor-font-family', vars['--openidea-font-mono']);
    set('--vscode-font-family', vars['--openidea-font-ui']);
    document.body.classList.toggle('vscode-dark', !!(theme && theme.dark));
    // The copied panel re-themes xterm when the body style attribute changes.
    document.body.style.setProperty('--yolo-theme-tick', String(++themeTick));
  }

  if (openidea.theme) applyTheme(openidea.theme);
  if (openidea.onThemeChange) openidea.onThemeChange(applyTheme);

  // The IDE delivers dropped files as { name, data:Uint8Array } (it never
  // exposes host paths to a sandboxed frame). Forward them to Rust to be saved
  // locally; Rust replies with host paths which we then type into the CLI.
  function bytesToBase64(bytes) {
    const u = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
    let bin = '';
    const CH = 0x8000;
    for (let i = 0; i < u.length; i += CH) {
      bin += String.fromCharCode.apply(null, u.subarray(i, i + CH));
    }
    return btoa(bin);
  }
  if (openidea.onFileDrop) {
    openidea.onFileDrop((files) => {
      if (!files || !files.length) return;
      const payloads = files.map((f) => ({
        name: String(f.name || 'dropped-file'),
        data: bytesToBase64(f.data),
      }));
      post({ op: 'dropFilesSave', sessionId: lastSessionId, files: payloads });
    });
  }
})();
