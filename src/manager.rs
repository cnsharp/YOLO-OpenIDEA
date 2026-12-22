//! Agent Manager, ported from YOLO-VSC's `manage/` + `webview/manage.ts`.
//!
//! The web page (a second OpenIDEA web view) renders cards from `init` and
//! receives incremental `agentUpdate` / `busy` / `result` / `checking` messages.
//! Installs run through the same granted login shell as agent terminals, so no
//! per-agent `process:` grants are needed.

use std::collections::HashSet;

use openidea_plugin::{Invocation, NotificationLevel, host};

const CATALOG_JSON: &str = include_str!("../web/agents.json");

fn json_escape(value: &str) -> String {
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

fn catalog_entries() -> Vec<serde_json::Value> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(CATALOG_JSON) else { return Vec::new() };
    value.get("agents").and_then(|a| a.as_array()).cloned().unwrap_or_default()
}

/// Probe every catalog agent's version in a SINGLE login-shell invocation.
///
/// The plugin runtime gives each call a 5-second budget; spawning one
/// `zsh -lc '<cmd> --version'` per agent (twice — once in `cards_json`, once in
/// `check_versions`) traps the instance with "timed out after 5s". One shell
/// loops over the commands instead: `command -v` skips uninstalled agents and
/// installed ones print `id<TAB>first version line` for us to parse.
pub fn probe_versions(_ctx: &Invocation) -> std::collections::HashMap<String, String> {
    use std::collections::HashMap;
    let mut out = HashMap::new();
    // Manager tab messages carry no project context; use the process-level
    // runner (see installed::probe_and_push for the full rationale).
    let pairs: Vec<String> = catalog_entries()
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let command = entry.get("command")?.as_str()?;
            // Quote each pair: the `|` separator would otherwise be parsed as
            // a shell pipe in the `for e in ...` list (a syntax error).
            (!id.is_empty() && !command.is_empty()).then(|| format!("'{}|{}'", id, command))
        })
        .collect();
    if pairs.is_empty() {
        return out;
    }
    // Each `--version` is capped at 1s via perl's alarm so the whole loop
    // stays well under the 5-second call budget even if an agent's CLI hangs.
    let script = format!(
        "for e in {}; do id=${{e%%|*}}; c=${{e#*|}}; if command -v \"$c\" >/dev/null 2>&1; then printf '%s\\t' \"$id\"; perl -e 'alarm 1; exec @ARGV' \"$c\" --version 2>&1 | head -n 1; fi; done; true",
        pairs.join(" ")
    );
    let configured = host::setting("shell").unwrap_or_else(|| "zsh".into());
    let shells = [configured.as_str(), "zsh", "bash"];
    let mut seen = std::collections::HashSet::new();
    let mut output: Option<openidea_plugin::ProcessOutput> = None;
    // Mirror installed.rs: try the configured shell first, then fall back to
    // zsh/bash. The configured value may name a program without a process
    // grant, in which case only a granted fallback can run the probe.
    for shell in shells {
        if !seen.insert(shell) { continue; }
        let args = vec!["-lc".to_string(), script.clone()];
        if let Ok(o) = host::run_process(shell, &args, None) {
            if o.status.unwrap_or(-1) == 0 {
                output = Some(o);
                break;
            }
        }
    }
    let Some(output) = output else { return out };
    for line in output.stdout.lines() {
        let mut fields = line.splitn(2, '\t');
        // The id carries the pair's wrapping single quote from the shell loop.
        let id = fields.next().unwrap_or("").trim().trim_matches('\'');
        if id.is_empty() {
            continue;
        }
        let version = semver_in(fields.next().unwrap_or(""));
        if !version.is_empty() {
            out.insert(id.to_string(), version);
        }
    }
    out
}

fn semver_in(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut dots = 0;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                if bytes[i] == b'.' { dots += 1; }
                i += 1;
            }
            if dots >= 1 && i - start <= 32 {
                return text[start..i].trim_end_matches('.').to_string();
            }
            continue;
        }
        i += 1;
    }
    String::new()
}

fn compare_semver(a: &str, b: &str) -> i32 {
    let pa: Vec<u32> = a.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    let pb: Vec<u32> = b.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    for i in 0..pa.len().max(pb.len()) {
        let x = *pa.get(i).unwrap_or(&0);
        let y = *pb.get(i).unwrap_or(&0);
        if x != y { return if x < y { -1 } else { 1 }; }
    }
    0
}

/// The Agent Manager is a web editor tab; messages go back to the specific tab
/// instance through `post_tab_message` (keyed by the tab's stable key).
fn post(key: &str, message: &str) {
    let _ = host::post_tab_message("manager", key, message);
}

fn cards_json(installed: &HashSet<String>, versions: &std::collections::HashMap<String, String>) -> String {
    let mut parts = Vec::new();
    for entry in catalog_entries() {
        let get = |key: &str| entry.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let id = get("id");
        if id.is_empty() { continue }
        let command = get("command");
        let is_installed = installed.contains(&command.to_lowercase());
        let status = get("status");
        if status == "closed" && !is_installed { continue }
        let install = entry.get("install");
        let can_act = install.map(|s| s.get("type").and_then(|v| v.as_str()) != Some("url")).unwrap_or(false);
        let current = versions.get(&id).cloned().unwrap_or_default();
        let latest = get("latestVersion");
        let state = if current.is_empty() || latest.is_empty() {
            "NA"
        } else if compare_semver(&current, &latest) < 0 {
            "UPDATE_AVAILABLE"
        } else {
            "UP_TO_DATE"
        };
        parts.push(format!(
            r#"{{"id":"{}","displayName":"{}","command":"{}","iconUri":"../agents/{}.png","installed":{},"url":"{}","status":"{}","current":"{}","latest":"{}","canInstall":{},"canUpgrade":{},"statusFlag":{}}}"#,
            json_escape(&id), json_escape(&get("displayName")), json_escape(&command),
            json_escape(&id), is_installed, json_escape(&get("url")), state,
            json_escape(&current), json_escape(&latest), can_act, can_act,
            if status == "closed" && is_installed { "\"Discontinued\"" } else { "null" },
        ));
    }
    format!("[{}]", parts.join(","))
}

fn build_command(entry: &serde_json::Value, upgrade: bool) -> String {
    let Some(spec) = entry.get("install") else { return String::new() };
    let get = |key: &str| spec.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let pkg = get("pkg");
    let kind = get("type");
    if upgrade && !get("updateCmd").is_empty() {
        return get("updateCmd");
    }
    match kind.as_str() {
        "npm" => format!("npm install -g {}{}", if upgrade { "" } else { "" }, shell_quote(&pkg)),
        "pip" => format!("python3 -m pip install{}{}", if upgrade { " --upgrade" } else { "" }, format!(" {}", shell_quote(&pkg))),
        "brew" => format!("brew {} {}", if upgrade { "upgrade" } else { "install" }, shell_quote(&pkg)),
        "shell" => if upgrade && !get("updateCmd").is_empty() { get("updateCmd") } else { get("cmd") },
        _ => String::new(),
    }
}

fn shell_quote(token: &str) -> String {
    if token.is_empty() { return String::new() }
    if token.chars().all(|c| c.is_ascii_alphanumeric() || "._@+-/".contains(c)) {
        token.to_string()
    } else {
        format!("'{}'", token.replace('\'', "'\\''"))
    }
}

fn find_entry(agent_id: &str) -> Option<serde_json::Value> {
    catalog_entries().into_iter().find(|e| {
        e.get("id").and_then(|v| v.as_str()) == Some(agent_id)
    })
}

pub fn send_init(key: &str, installed: &HashSet<String>, versions: &std::collections::HashMap<String, String>) {
    post(key, &format!(
        r#"{{"type":"init","agents":{},"strings":{{}}}}"#, cards_json(installed, versions)
    ));
}

pub fn check_versions(key: &str, versions: &std::collections::HashMap<String, String>) {
    post(key, r#"{"type":"checking","checking":true}"#);
    for entry in catalog_entries() {
        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let command = entry.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if id.is_empty() || command.is_empty() { continue }
        let current = versions.get(&id).cloned().unwrap_or_default();
        let latest = entry.get("latestVersion").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let state = if current.is_empty() || latest.is_empty() {
            "NA"
        } else if compare_semver(&current, &latest) < 0 {
            "UPDATE_AVAILABLE"
        } else {
            "UP_TO_DATE"
        };
        post(key, &format!(
            r#"{{"type":"agentUpdate","agentId":"{}","status":"{}","current":"{}","latest":"{}"}}"#,
            json_escape(&id), state, json_escape(&current), json_escape(&latest)
        ));
    }
    post(key, r#"{"type":"checking","checking":false}"#);
}

pub fn install(key: &str, agent_id: &str, upgrade: bool, _ctx: &Invocation) {
    let Some(entry) = find_entry(agent_id) else { return };
    let display = entry.get("displayName").and_then(|v| v.as_str()).unwrap_or(agent_id);
    let command = build_command(&entry, upgrade);
    if command.is_empty() {
        let site = entry.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if site.is_empty() {
            post(key, &format!(
                r#"{{"type":"result","agentId":"{}","ok":false,"message":"No install URL"}}"#,
                json_escape(agent_id)
            ));
            return;
        }
        let _ = host::open_url(site);
        post(key, &format!(
            r#"{{"type":"result","agentId":"{}","ok":true,"message":"Opened website"}}"#,
            json_escape(agent_id)
        ));
        return;
    }

    post(key, &format!(
        r#"{{"type":"busy","agentId":"{}","busy":true,"label":"Installing {}"}}"#,
        json_escape(agent_id), json_escape(display)
    ));
    let shell = host::setting("shell").unwrap_or_else(|| "zsh".into());
    let script = format!("PAGER=cat GIT_PAGER=cat {command}");
    let args = vec!["-lc".to_string(), script];
    let result = host::run_process(&shell, &args, None);
    let (ok, message) = match result {
        Ok(output) if output.status.unwrap_or(-1) == 0 => {
            (true, format!("{} {}", if upgrade { "Updated" } else { "Installed" }, display))
        }
        Ok(output) => {
            let detail = output.stdout.trim().lines().last().or_else(|| output.stderr.trim().lines().last()).unwrap_or("unknown error");
            (false, format!("Failed: {detail}"))
        }
        Err(e) => (false, format!("Failed: {e}")),
    };
    post(key, &format!(r#"{{"type":"busy","agentId":"{}","busy":false}}"#, json_escape(agent_id)));
    post(key, &format!(
        r#"{{"type":"result","agentId":"{}","ok":{},"message":"{}"}}"#,
        json_escape(agent_id), ok, json_escape(&message)
    ));
    if ok {
        host::notify(NotificationLevel::Info, "YOLO", &message);
    }
}

pub fn upgrade_all(key: &str, ctx: &Invocation) {
    let versions = probe_versions(ctx);
    for entry in catalog_entries() {
        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() { continue }
        let latest = entry.get("latestVersion").and_then(|v| v.as_str()).unwrap_or("");
        let current = versions.get(id).cloned().unwrap_or_default();
        if !current.is_empty() && !latest.is_empty() && compare_semver(&current, &latest) < 0
            && !build_command(&entry, true).is_empty()
        {
            install(key, id, true, ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_is_extracted() {
        assert_eq!(semver_in("claude-code 2.1.319 (abc)"), "2.1.319");
        assert_eq!(semver_in("version: v1.19.5"), "1.19.5");
        assert_eq!(semver_in("no numbers here"), "");
    }

    #[test]
    fn semver_compares() {
        assert_eq!(compare_semver("1.2.3", "1.2.4"), -1);
        assert_eq!(compare_semver("2026.11.05", "2026.10.01"), 1);
        assert_eq!(compare_semver("2.1.3", "2.1.3"), 0);
    }

    #[test]
    fn install_commands_are_built() {
        let npm: serde_json::Value = serde_json::from_str(r#"{"install":{"type":"npm","pkg":"cline"}}"#).unwrap();
        assert_eq!(build_command(&npm, false), "npm install -g cline");
        assert_eq!(build_command(&npm, true), "npm install -g cline");
        let pip: serde_json::Value = serde_json::from_str(r#"{"install":{"type":"pip","pkg":"aider-chat"}}"#).unwrap();
        assert_eq!(build_command(&pip, true), "python3 -m pip install --upgrade aider-chat");
        let shell: serde_json::Value = serde_json::from_str(r#"{"install":{"type":"shell","cmd":"curl x | bash","updateCmd":"claude update"}}"#).unwrap();
        assert_eq!(build_command(&shell, true), "claude update");
    }
}
