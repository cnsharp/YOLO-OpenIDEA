//! Installed-agent probe, ported from IDEA's `InstalledAgents` / VSC's
//! `canExecute`. OpenIDEA plugins cannot run arbitrary processes, but they can
//! reuse the same granted login shell that agent terminals use, so a single
//! `process:zsh` (or `process:bash`) grant is enough to probe every agent.

use std::collections::HashSet;

use openidea_plugin::{Invocation, host};

use crate::catalog;

/// The trailing `true` is essential: with `&& echo`, the loop's exit status is
/// that of the LAST command — if the last agent isn't installed the shell
/// returns 1 and the caller discards every detected command. stdout is the real
/// signal here, so force a success status.
fn probe_script(commands: &[String]) -> String {
    format!(
        "for c in {}; do command -v \"$c\" >/dev/null 2>&1 && echo \"$c\"; done; true",
        commands.join(" ")
    )
}

/// Probe all catalog commands in one login-shell invocation and push the
/// lowercase set to the panel. If no shell is granted, nothing is pushed and
/// the panel keeps every agent selectable (graceful degradation).
/// Returns the detected lowercase commands so callers can build cards from the
/// FRESH result instead of re-reading storage (whose write may not be visible
/// to a subsequent read in the same call on some hosts).
pub fn probe_and_push(_ctx: &Invocation) -> Vec<String> {
    let commands = catalog::all_commands();
    if commands.is_empty() {
        return Vec::new();
    }

    // Use the process-level `host::run_process`, NOT `project.run_process`:
    // the Agent Manager is a web editor tab whose messages arrive without a
    // project/window context, so `ctx.project()` is None there. Depending on it
    // silently skipped the probe and pushed an empty installed set. The global
    // run still uses the granted login shell (cwd defaults to the home dir),
    // which is all `command -v` needs.
    let script = probe_script(&commands);
    let configured = host::setting("shell").unwrap_or_else(|| "zsh".into());
    let shells = [configured.as_str(), "zsh", "bash"];
    let mut installed: Vec<String> = Vec::new();
    let mut seen_shells = HashSet::new();
    for shell in shells {
        if !seen_shells.insert(shell) {
            continue;
        }
        let args = vec!["-lc".to_string(), script.clone()];
        match host::run_process(shell, &args, None) {
            Ok(output) if output.status.unwrap_or(-1) == 0 => {
                installed = output
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_lowercase())
                    .collect();
                break;
            }
            _ => continue,
        }
    }

    let json = serde_json::to_string(&installed).unwrap_or_else(|_| "[]".into());
    // Shared with the main panel and as a fallback for later sessions.
    let _ = host::storage::set("installed.commands", &json);
    let message = format!(r#"{{"op":"installed","commands":{}}}"#, json);
    let _ = host::post_view_message("yolo", &message);
    installed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_valid_probe_script() {
        let cmds = vec!["claude".to_string(), "code-x".to_string()];
        let script = probe_script(&cmds);
        assert!(script.contains("for c in claude code-x"));
        assert!(script.contains("command -v \"$c\""));
        assert!(script.ends_with("; true"), "loop exit status must be forced to 0");
    }
}
