//! OpenIDEA side of the YOLO panel.
//!
//! The panel itself is a web view (`web/index.html`); terminals are owned by the
//! page through the API 1.3 PTY bridge. This component only provides the two
//! things the sandboxed page cannot do: reveal the tool window and open files,
//! URLs and symbols when a link in terminal output is activated.

mod catalog;
mod dropfiles;
mod installed;
mod manager;
mod pty;
mod settings;
mod settings_page;

use openidea_plugin::views::{View, ViewEvent, Views, Viewport, WebTab};
use openidea_plugin::{Error, Event, EventKind, Invocation, Plugin, host, register_plugin};

/// Stable key for the single Agent Manager editor tab. Reopening focuses it.
const MANAGER_TAB_KEY: &str = "yolo-manager";
/// Stable key for the custom pure-Global settings tab.
const SETTINGS_TAB_KEY: &str = "yolo-settings";

fn open_manager_tab() -> Result<(), Error> {
    host::open_web_tab(&WebTab::new("manager", MANAGER_TAB_KEY, "Agent Manager"))
}

fn open_settings_tab() -> Result<(), Error> {
    host::open_web_tab(&WebTab::new("settings", SETTINGS_TAB_KEY, "YOLO Settings"))
}

#[derive(Default)]
struct Yolo {
    // Last text written back per Ctrl+G session, to avoid duplicate write-backs
    // when both auto-save (FileSaved) and tab close (FileClosed) fire.
    written: std::collections::HashMap<String, String>,
    // Self-hosted PTY sessions (bypass the IDE's 256 KB PTY output cap).
    ptys: pty::PtyStore,
}

impl Yolo {
    /// Read a terminal-input-{sid}.txt file and send its text back to that
    /// terminal, but only if the content changed since the last write-back.
    fn write_back(&mut self, path: &str) {
        let Some(name) = path.rsplit('/').next() else { return };
        let Some(sid) = name.strip_prefix("terminal-input-").and_then(|s| s.strip_suffix(".txt")) else { return };
        let Ok(content) = host::fs::read_file(path) else { return };
        if self.written.get(sid).is_some_and(|t| t == &content) {
            return;
        }
        self.written.insert(sid.to_string(), content.clone());
        let reply = format!(
            r#"{{"op":"terminalInputEdited","sessionId":"{}","text":"{}"}}"#,
            escape_json(sid), escape_json(&content)
        );
        let _ = host::post_view_message("yolo", &reply);
    }
}

impl Plugin for Yolo {
    fn activate(&mut self, _ctx: &openidea_plugin::Context) -> Result<(), Error> {
        host::subscribe(EventKind::Scheduled)?;
        host::subscribe(EventKind::SettingsChanged)?;
        host::subscribe(EventKind::FileSaved)?;
        host::subscribe(EventKind::FileClosed)?;
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        for event in events {
            match event {
                Event::Scheduled => {
                    catalog::refresh();
                    installed::probe_and_push(ctx);
                }
                Event::Timer(id) => {
                    // Self-hosted PTY: drain output for the session whose
                    // poll timer fired. Timer carries the window client.
                    pty::on_timer(id, &mut self.ptys);
                }
                Event::Other { kind, .. } if kind == "settings-changed" => settings::push(),
                // Ctrl+G editor: auto-save (FileSaved) and tab close (FileClosed)
                // both write back the edited input line. write_back dedupes.
                Event::FileSaved(path) => self.write_back(path),
                Event::Other { kind, data } if kind == "file-closed" => {
                    // data is a JSON-serialized path (with surrounding quotes).
                    let p = data.trim().trim_matches('"');
                    self.write_back(p);
                }
                _ => {}
            }
        }
    }

    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "yolo.open" => {
                host::reveal_view("yolo")?;
                Ok(None)
            }
            "yolo.manage" => {
                open_manager_tab()?;
                Ok(None)
            }
            "yolo.settings" => {
                open_settings_tab()?;
                Ok(None)
            }
            _ => Err(Error::NotFound(id.into())),
        }
    }
}

impl Views for Yolo {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        Ok(View::message("The YOLO panel is rendered by web/index.html."))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        // Custom pure-Global settings tab. Same tab_message protocol as manager.
        if view == "settings" {
            let Some(msg) = event.tab_message() else { return Ok(()) };
            settings_page::handle(&msg.key, &msg.text);
            return Ok(());
        }
        // The Agent Manager is a web editor tab: its page's `openidea.postMessage`
        // arrives as a `tab-message` carrying the per-tab key, and replies must go
        // back through `post_tab_message` with that same key.
        if view == "manager" {
            let Some(msg) = event.tab_message() else { return Ok(()) };
            let text = msg.text;
            match json_string(&text, "op").as_deref() {
                Some("managerReady") => {
                    // Keep this call SHORT: the version probe is a ~3.6s shell
                    // loop; combining it with the installed probe here used to
                    // blow the 5-second budget and trap. Send the card list with
                    // the fresh installed set (storage write-back is not visible
                    // to a read in the same call); the page then auto-fires a
                    // `refresh` so version detection runs in its OWN call with
                    // a full 5-second budget.
                    let installed: std::collections::HashSet<String> =
                        installed::probe_and_push(ctx).into_iter().collect();
                    let no_versions = std::collections::HashMap::new();
                    manager::send_init(&msg.key, &installed, &no_versions);
                }
                Some("managerCheck") => {
                    let versions = manager::probe_versions(ctx);
                    manager::check_versions(&msg.key, &versions);
                }
                Some("managerInstall") => {
                    let agent_id = json_string(&text, "agentId").unwrap_or_default();
                    let upgrade = text.contains("\"upgrade\":true");
                    manager::install(&msg.key, &agent_id, upgrade, ctx);
                }
                Some("managerUpgradeAll") => manager::upgrade_all(&msg.key, ctx),
                _ => {}
            }
            return Ok(());
        }

        let ViewEvent::Message(text) = event else { return Ok(()) };

        // The panel announces `ready` every time it opens. Mirror the VS Code
        // port's startup hot-update: refetch the remote catalog and push the
        // result to the page (no plugin reload, live PTYs untouched).
        if json_string(&text, "op").as_deref() == Some("ready") {
            settings::push();
            catalog::refresh();
            installed::probe_and_push(ctx);
            return Ok(());
        }

        let op = json_string(&text, "op").unwrap_or_default();
        match op.as_str() {
            // Self-hosted PTY channel. These run in a window view message so
            // schedule/timers carry the client and post_view_message targets
            // the right window. Must not use the `pty-` prefix (IDE intercepts).
            "sptySpawn" => {
                pty::spawn(&text, ctx, &mut self.ptys);
                return Ok(());
            }
            "sptyInput" => {
                pty::input(&text, &mut self.ptys);
                return Ok(());
            }
            "sptyResize" => {
                pty::resize(&text, &self.ptys);
                return Ok(());
            }
            "sptyKill" => {
                pty::kill(&text, &mut self.ptys);
                return Ok(());
            }
            "sptyPoll" => {
                pty::poll_now(&text, &mut self.ptys);
                return Ok(());
            }
            "openManager" => {
                open_manager_tab()?;
                return Ok(());
            }
            "openSettings" => {
                open_settings_tab()?;
                return Ok(());
            }
            "setSuppressSkipWarning" => {
                let _ = host::storage::set("skipWarningDismissed", "true");
                return Ok(());
            }
            "setLastAgent" => {
                if let Some(id) = json_string(&text, "agentId") {
                    // read() prefers the settings.v1 blob over the legacy plain
                    // key, so persist the last-used agent INTO THE BLOB. Writing
                    // only the legacy key (as before) left the stale blob value
                    // winning on the next load — the "last used agent" never stuck.
                    settings::update_blob("lastAgentId", serde_json::Value::String(id));
                }
                return Ok(());
            }
            "setToggle" => {
                // Persist the toolbar Skip/Resume toggles into the settings blob
                // so their state survives a plugin reload.
                let key = json_string(&text, "key").unwrap_or_default();
                if key == "skipEnabled" || key == "resumeMode" {
                    let value = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v.get("value").and_then(|b| b.as_bool()))
                        .unwrap_or(false);
                    settings::update_blob(&key, serde_json::Value::Bool(value));
                }
                return Ok(());
            }
            "openNativeTerminal" => {
                // Fallback for the IDE's 256 KB in-flight PTY output cap
                // (ptyBridge.ts MAX_OUTPUT): launch the agent in an IDE-native
                // terminal tab, which has no such cap. Uses the same approved
                // process:<shell> grant as the embedded PTY.
                let title = json_string(&text, "title").unwrap_or_else(|| "YOLO Agent".into());
                let program = json_string(&text, "program").unwrap_or_else(|| "zsh".into());
                let args: Vec<String> = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v.get("args").and_then(|a| a.as_array()).cloned())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                if !program.is_empty() {
                    let _ = host::open_terminal(&title, &program, &args);
                }
                return Ok(());
            }
            "openTerminalEditor" => {
                // Ctrl+G: dump the agent's input line into a uniquely-named
                // file the IDE opens in a normal editor. The sessionId is in
                // the name so a FileSaved event can route the edited text back
                // to the right terminal. open_editor accepts plugin-dir paths.
                let session_id = json_string(&text, "sessionId").unwrap_or_default();
                let content = json_string(&text, "content").unwrap_or_default();
                let dir = host::fs::plugin_dir().unwrap_or_else(|_| "/tmp".into());
                let path = format!("{}/terminal-input-{}.txt", dir.trim_end_matches('/'), session_id);
                if host::fs::write_file(&path, &content).is_ok() {
                    let _ = host::open_editor(&path, None);
                }
                return Ok(());
            }
            "dropFilesSave" => {
                // The IDE gives the web frame only file bytes; save them here
                // and send back host paths for the page to type into the CLI.
                let session_id = json_string(&text, "sessionId").unwrap_or_default();
                let files_json = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v.get("files").cloned())
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "[]".into());
                let paths = dropfiles::save_dropped(&files_json);
                let paths_json = serde_json::to_string(&paths).unwrap_or_else(|_| "[]".into());
                let reply = format!(
                    r#"{{"op":"dropFilesPaths","sessionId":"{}","paths":{}}}"#,
                    escape_json(&session_id), paths_json
                );
                let _ = host::post_view_message("yolo", &reply);
                return Ok(());
            }
            _ => {}
        }

        // Hover previews are answered back to the page; the copied panel shows
        // them as tooltips on terminal links (the same as the VS Code port).
        if op == "hover" {
            let req_id = json_number(&text, "reqId").unwrap_or(0);
            let description = describe_link(&text, ctx);
            let reply = format!(
                r#"{{"op":"hoverResult","reqId":{},"text":"{}"}}"#,
                req_id,
                escape_json(&description)
            );
            let _ = host::post_view_message("yolo", &reply);
            return Ok(());
        }

        let kind = json_string(&text, "kind").unwrap_or_default();
        match kind.as_str() {
            "url" => {
                if let Some(url) = json_string(&text, "url") {
                    return host::open_url(&url);
                }
            }
            "file" => {
                if let Some(path) = json_string(&text, "path") {
                    let path = absolute_path(&path, ctx);
                    // Terminal links are 1-based; the host takes 0-based UTF-16 positions.
                    let line = json_number(&text, "line").unwrap_or(1).saturating_sub(1);
                    let column = json_number(&text, "column").unwrap_or(1).saturating_sub(1);
                    return host::open_location(&path, line, column);
                }
            }
            "type" | "member" => {
                if let Some((path, line, character)) = find_symbol(&text, ctx) {
                    return host::open_location(&path, line, character);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

register_plugin!(Yolo, views);

/// Mirror of the VS Code port's `describeLink`: the tooltip text for a terminal link.
fn describe_link(text: &str, ctx: &Invocation) -> String {
    let kind = json_string(text, "kind").unwrap_or_default();
    match kind.as_str() {
        "url" => format!("Open URL: {}", json_string(text, "url").unwrap_or_default()),
        "file" => {
            let path = json_string(text, "path").unwrap_or_default();
            let line = json_number(text, "line").unwrap_or(0);
            let column = json_number(text, "column").unwrap_or(0);
            let suffix = match (line, column) {
                (0, 0) => String::new(),
                (0, c) => format!(":{c}"),
                (l, 0) => format!(":{l}"),
                (l, c) => format!(":{l}:{c}"),
            };
            format!("Open {path}{suffix}")
        }
        "type" | "member" => match find_symbol(text, ctx) {
            Some((path, line, character)) => {
                format!("Go to {} → {}:{}:{}", json_string(text, "name")
                    .or_else(|| json_string(text, "member"))
                    .unwrap_or_default(), path, line + 1, character + 1)
            }
            None => format!("No symbol found: {}", json_string(text, "name")
                .or_else(|| json_string(text, "member"))
                .unwrap_or_default()),
        },
        _ => String::new(),
    }
}

/// Resolve a symbol link to the closest definition, preferring a matching container.
fn find_symbol(text: &str, ctx: &Invocation) -> Option<(String, u32, u32)> {
    let name = json_string(text, "name").or_else(|| json_string(text, "member"))?;
    let container = json_string(text, "className").or_else(|| json_string(text, "container"));
    let project = ctx.project()?;
    let symbols = project.symbols(&name, 20).ok()?;
    let pick = symbols
        .iter()
        .find(|s| container.as_deref().is_none_or(|c| s.container.as_deref() == Some(c)))
        .or_else(|| symbols.first())?;
    let at = pick.location.range.start;
    Some((pick.location.path.clone(), at.line, at.character))
}

fn escape_json(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Terminal links often carry project-relative paths; the host wants an absolute one.
fn absolute_path(path: &str, ctx: &Invocation) -> String {
    let is_absolute = path.starts_with('/')
        || (path.len() >= 2 && path.as_bytes()[1] == b':');
    if is_absolute {
        return path.to_string();
    }
    match ctx.project().and_then(|p| p.root().ok()) {
        Some(root) => format!("{}/{}", root.trim_end_matches('/'), path),
        None => path.to_string(),
    }
}

/// Minimal JSON string reader for the small link payload the page sends.
/// Escapes are decoded just enough for file paths (`\/`, `\\`, `\"`, `\n`).
fn json_string(data: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(i) = data[from..].find(&needle) {
        let after = &data[from + i + needle.len()..];
        // The key can also appear as a *value* (e.g. "kind":"url" before "url":...).
        // Skip those matches instead of failing the whole lookup.
        let Some(rest) = after.trim_start().strip_prefix(':') else {
            from += i + needle.len();
            continue;
        };
        let rest = rest.trim_start();
        if let Some(raw) = rest.strip_prefix('"') {
            let mut out = String::new();
            let mut escaped = false;
            for c in raw.chars() {
                if escaped {
                    match c {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        other => out.push(other),
                    }
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    return Some(out);
                } else {
                    out.push(c);
                }
            }
        }
        from += i + needle.len();
    }
    None
}

fn json_number(data: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(i) = data[from..].find(&needle) {
        let after = &data[from + i + needle.len()..];
        if let Some(rest) = after.trim_start().strip_prefix(':') {
            let value: String = rest.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            if !value.is_empty() {
                return value.parse().ok();
            }
        }
        from += i + needle.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_link_payload_fields() {
        let msg = r#"{"kind":"file","path":"src/Main.kt","line":12,"column":3}"#;
        assert_eq!(json_string(msg, "kind").as_deref(), Some("file"));
        assert_eq!(json_string(msg, "path").as_deref(), Some("src/Main.kt"));
        assert_eq!(json_number(msg, "line"), Some(12));
        assert_eq!(json_number(msg, "column"), Some(3));
    }

    #[test]
    fn reads_hover_envelope() {
        let msg = r#"{"op":"hover","reqId":7,"kind":"url","url":"https://example.com/a?b=1"}"#;
        assert_eq!(json_string(msg, "op").as_deref(), Some("hover"));
        assert_eq!(json_number(msg, "reqId"), Some(7));
        assert_eq!(json_string(msg, "url").as_deref(), Some("https://example.com/a?b=1"));
    }

    #[test]
    fn escapes_tooltip_text() {
        assert_eq!(escape_json("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }

    #[test]
    fn decodes_escaped_path() {
        let msg = r#"{"path":"C:\\work\\a.kt"}"#;
        assert_eq!(json_string(msg, "path").as_deref(), Some(r"C:\work\a.kt"));
    }
}
