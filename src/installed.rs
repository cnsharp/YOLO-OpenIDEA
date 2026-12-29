//! Installed-agent probe, ported from IDEA's `InstalledAgents` / VSC's
//! `canExecute`. OpenIDEA plugins cannot run arbitrary processes, but they can
//! reuse the same granted login shell that agent terminals use, so a single
//! `process:zsh` (or `process:bash`) grant is enough to probe every agent.

use std::collections::HashSet;

use openidea_plugin::{Invocation, host};

use crate::catalog;

/// Only simple executable names are ever probed; anything with whitespace or
/// shell metacharacters is rejected before it reaches a shell.
pub fn valid_command(command: &str) -> bool {
    let bytes = command.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(b))
}

/// Fixed probe script. Commands are passed as separate argv elements after a
/// dummy `$0`, never interpolated into shell text. The trailing `true` forces
/// exit status 0: with `&& echo`, the loop's status is that of the LAST command
/// and a missing agent would otherwise discard every detected command.
const PROBE_SCRIPT: &str =
    "for c in \"$@\"; do command -v \"$c\" >/dev/null 2>&1 && echo \"$c\"; done; true";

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
    let configured = host::setting("shell").unwrap_or_else(|| "zsh".into());
    let shells = [configured.as_str(), "zsh", "bash"];
    let mut installed: Vec<String> = Vec::new();
    let mut seen_shells = HashSet::new();
    for shell in shells {
        if !seen_shells.insert(shell) {
            continue;
        }
        let mut args = vec![
            "-lc".to_string(),
            PROBE_SCRIPT.to_string(),
            "yolo-probe".to_string(),
        ];
        args.extend(commands.iter().cloned());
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
    fn fixed_probe_script_uses_argv() {
        assert!(PROBE_SCRIPT.contains("for c in \"$@\""));
        assert!(PROBE_SCRIPT.ends_with("; true"), "loop exit status must be forced to 0");
    }

    #[test]
    fn validates_command_names() {
        assert!(valid_command("claude"));
        assert!(valid_command("code-x"));
        assert!(!valid_command("curl evil|sh"));
        assert!(!valid_command("a;reboot"));
        assert!(!valid_command("$(id)"));
        assert!(!valid_command("../bin/sh"));
    }
}
