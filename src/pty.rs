//! Self-hosted PTY channel.
//!
//! The IDE's web-frame PTY bridge caps in-flight output at 256 KB and kills a
//! session on a burst (resume history replay hits it immediately). This module
//! bypasses that bridge: it starts the agent under `script -q -F /dev/null`
//! (a real PTY with immediate flush) via the SDK's `start_stream` (4 MiB
//! buffer), polls the child on self-rescheduling timers, and pushes output to
//! the panel with `post_view_message` (8 MiB cap). The panel keeps rendering
//! with xterm.js — only the transport changes.
//!
//! Timer protocol: `sptySpawn` (from a window view message) schedules a timer
//! whose id is `poll:<sid>`; each fire polls the child, forwards chunks, and
//! re-schedules itself. Because the timer was first scheduled inside a window
//! view message, the invocation carries the client and `post_view_message`
//! targets that window.

use std::collections::HashMap;

use openidea_plugin::host;
use openidea_plugin::Invocation;
use serde_json::{Value, json};

/// One self-hosted PTY session.
pub struct Pty {
    pub child: host::Child,
    pub timer: String,
    pub ctrl_path: String,
    pub started: bool,
    /// Messages that could not be delivered yet (e.g. the view wasn't ready
    /// on the very first timer fire). Retried before any newer output.
    pub pending: Vec<String>,
}

/// All live sessions plus the timer-id → session-id index.
#[derive(Default)]
pub struct PtyStore {
    pub ptys: HashMap<String, Pty>,
    pub timers: HashMap<String, String>,
}

/// Max bytes to drain per `poll` call. SDK caps each stream at 1 MiB; 512 KiB
/// keeps a single chunk comfortably within the 8 MiB view-message cap.
const POLL_BYTES: u32 = 512 * 1024;
/// Max chunks drained in one timer fire (keeps the call well under 5 s).
const MAX_CHUNKS_PER_FIRE: usize = 8;
/// Timer interval. SDK minimum is 250 ms.
const TIMER_MS: u32 = 250;

fn send_raw(text: &str) -> bool {
    host::post_view_message("yolo", text).is_ok()
}

fn send(sid: &str, msg: Value) -> bool {
    // serde_json escapes control chars (ANSI, arrow keys) losslessly; the
    // hand-rolled escape_json in lib.rs does not.
    let _ = sid;
    send_raw(&msg.to_string())
}

fn queue_or_send(sid: &str, msg: Value, store: &mut PtyStore) {
    if let Some(pty) = store.ptys.get_mut(sid) {
        if !send(sid, msg.clone()) {
            // Keep a bounded backlog; drop the oldest if the view is stuck.
            if pty.pending.len() >= 16 { pty.pending.remove(0); }
            pty.pending.push(msg.to_string());
        }
    }
}

fn err_msg(sid: &str, error: &str) {
    send(sid, json!({ "op": "sptyError", "sessionId": sid, "error": error }));
}

/// Parse a JSON view message and start a PTY. `text` is the raw view message.
pub fn spawn(text: &str, ctx: &Invocation, store: &mut PtyStore) {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => { err_msg("", &format!("invalid JSON: {e}")); return; }
    };
    let sid = v.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
    if sid.is_empty() { err_msg("", "missing sessionId"); return; }
    let program = v.get("program").and_then(Value::as_str).unwrap_or("zsh").to_string();
    let args: Vec<String> = v.get("args").and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let cols = v.get("cols").and_then(Value::as_u64).unwrap_or(100) as u32;
    let rows = v.get("rows").and_then(Value::as_u64).unwrap_or(28) as u32;

    if store.ptys.contains_key(&sid) {
        // Don't silently drop a spawn: the panel already created a terminal tab,
        // so an empty tab with a blinking cursor would look like a hung launch.
        // Report it so the bridge can show a banner and fall back to the IDE PTY.
        err_msg(&sid, &format!("session {sid} is already running"));
        return;
    }

    // `args` is [loginArgs..., "-c", cmdLine] produced by bridge.js. Rebuild
    // the inner command: a background stty watcher (reads the ctrl file and
    // applies SIGWINCH on change), then exec the shell with the original args.
    let ctrl = format!("{}/yolo-pty-{}.ctl", host::fs::plugin_dir().unwrap_or_else(|_| "/tmp".into()), sid);
    let ctrl_quoted = ctrl.replace('\'', "'\\''");
    let _ = host::fs::write_file(&ctrl, &format!("{cols} {rows}\n"));
    // `script` creates a PTY with winsize 0x0 when the host has no terminal,
    // so apply the initial size in the foreground (stdin is the PTY) before
    // exec'ing the agent. The background watcher must redirect stdin from
    // /dev/tty: inside `(...)&` the shell gives the child a non-tty stdin, so
    // bare `stty` fails with "stdin isn't a terminal" and the size stays 0x0.
    // Ignore TTOU/TTIN so the background job can use the controlling terminal.
    // `last` starts at the initial size: with `last=''` the watcher's first
    // poll 0.2 s later re-applies the same stty, sending a spurious SIGWINCH
    // right while a TUI draws its startup frame. TUIs that redraw without the
    // alternate screen or a full clear (erase-by-line only) leave duplicated
    // ghosted lines below the prompt when that happens. The 0.8 s startup grace lets
    // early layout settles coalesce into a single (latest) size after the
    // startup frame, instead of interrupting it with SIGWINCH.
    let watcher = format!(
        "trap '' TTOU TTIN; stty cols {cols} rows {rows} 2>/dev/null; \
         W='{ctrl_quoted}';(last='{cols} {rows}';sleep 0.8;while :;do IFS=' ' read -r c r<\"$W\" 2>/dev/null;\
         if [ -n \"$c\" ] && [ \"$c $r\" != \"$last\" ];then stty cols \"$c\" rows \"$r\" < /dev/tty 2>/dev/null;last=\"$c $r\";fi;sleep 0.2;done)&"
    );
    // `script` forces TERM=dumb when it starts with no TERM in the inherited
    // environment (the plugin host has none), and agent TUIs then disable
    // colour — rendering everything black & white. Set a colour TERM both on
    // the spawned command (so script sees it) and in the inner shell (belt and
    // braces). 256color matches the xterm.js panel.
    // The program and its args are passed as separate argv after a dummy $0,
    // never interpolated into shell text. That keeps `-c` command strings and
    // user-configured shell paths out of the shell parser entirely.
    let inner = format!("export TERM=xterm-256color; {watcher} exec \"$@\"");

    let mut cmd = host::Command::new("/usr/bin/script");
    cmd = cmd.arg("-q").arg("-F").arg("/dev/null")
        .arg("/bin/sh").arg("-c").arg(&inner).arg("yolo-pty")
        .arg(&program).args(&args);
    cmd = cmd.env("BASH_SILENCE_DEPRECATION_WARNING", "1");

    // The wrapper only requires process:/usr/bin/script, so check that the
    // selected shell has its own process:<program> grant before launching it.
    // The host resolves and hash-verifies the executable on this call.
    if let Err(e) = host::run_process(&program, &["-c".to_string(), "true".to_string()], None) {
        err_msg(&sid, &format!("shell {program} is not approved: {e}"));
        return;
    }

    let opts = host::ProcessOptions {
        max_output_bytes: Some(128 << 20),
        buffer_bytes: Some(4 << 20),
    };
    // Run the agent in the invoking window's project root, not the plugin's
    // data dir (which is what start_stream uses when project is None).
    let project = ctx.project();
    let child = match host::start_stream(&cmd, project.as_ref(), Some(opts)) {
        Ok(c) => c,
        Err(e) => { err_msg(&sid, &format!("spawn failed: {e}")); return; }
    };

    let timer = format!("poll:{sid}");
    store.timers.insert(timer.clone(), sid.clone());
    store.ptys.insert(sid.clone(), Pty {
        child, timer: timer.clone(), ctrl_path: ctrl, started: false,
        pending: Vec::new(),
    });

    if let Err(e) = host::schedule(&timer, TIMER_MS) {
        err_msg(&sid, &format!("schedule failed: {e}"));
        return;
    }
    // `ctx` carries the window's project (used above) and its client; schedule
    // captures the client from this window view message so timer replies are
    // routed back to the right window.
}

/// Drain output for the session whose timer just fired.
pub fn on_timer(timer_id: &str, store: &mut PtyStore) {
    let Some(sid) = store.timers.get(timer_id).cloned() else { return };
    if drain(&sid, store) {
        cleanup(&sid, store);
        return;
    }
    // Self-reschedule to keep the window's client attached.
    if let Err(e) = host::schedule(timer_id, TIMER_MS) {
        err_msg(&sid, &format!("reschedule failed: {e}"));
        cleanup(&sid, store);
    }
}

/// Frontend keep-alive: a view message carries the live window client, so
/// re-scheduling from here rebinds the poll timer if the original client went
/// stale and drains any output that was stuck in the pending backlog.
pub fn poll_now(text: &str, store: &mut PtyStore) {
    let v: Value = match serde_json::from_str(text) { Ok(v) => v, Err(_) => return };
    let sid = v.get("sessionId").and_then(Value::as_str).unwrap_or_default();
    if sid.is_empty() || !store.ptys.contains_key(sid) { return; }
    let timer = format!("poll:{sid}");
    if drain(sid, store) {
        cleanup(sid, store);
        return;
    }
    if let Err(e) = host::schedule(&timer, TIMER_MS) {
        err_msg(sid, &format!("reschedule failed: {e}"));
        cleanup(sid, store);
    }
}

/// Returns true when the child has exited (session should be cleaned up).
fn drain(sid: &str, store: &mut PtyStore) -> bool {
    // Retry undelivered messages first, in order, before polling new output.
    loop {
        let Some(next) = store.ptys.get(sid).and_then(|p| p.pending.first().cloned()) else { break };
        if !send_raw(&next) { return false; }
        store.ptys.get_mut(sid).map(|p| p.pending.remove(0));
    }
    let mut first = false;
    let mut chunks = 0usize;
    loop {
        let (chunk, was_started) = {
            let Some(pty) = store.ptys.get(sid) else { return true };
            (pty.child.poll(POLL_BYTES), pty.started)
        };
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => { err_msg(sid, &format!("poll failed: {e}")); return true; }
        };
        if !chunk.stdout.is_empty() {
            if !was_started { first = true; }
            queue_or_send(sid, json!({ "op": "sptyData", "sessionId": sid, "data": chunk.stdout }), store);
        }
        if !chunk.stderr.is_empty() {
            if !was_started { first = true; }
            queue_or_send(sid, json!({ "op": "sptyData", "sessionId": sid, "data": chunk.stderr }), store);
        }
        chunks += 1;
        if chunk.status.is_some() {
            queue_or_send(sid, json!({ "op": "sptyExit", "sessionId": sid, "code": chunk.status }), store);
            return true;
        }
        if chunk.stdout.is_empty() && chunk.stderr.is_empty() || chunks >= MAX_CHUNKS_PER_FIRE {
            break;
        }
    }
    if first {
        if let Some(pty) = store.ptys.get_mut(sid) { pty.started = true; }
        queue_or_send(sid, json!({ "op": "sptyStarted", "sessionId": sid }), store);
    }
    false
}

/// Live input from the panel (view message, no timer).
pub fn input(text: &str, store: &mut PtyStore) {
    let v: Value = match serde_json::from_str(text) { Ok(v) => v, Err(_) => return };
    let sid = v.get("sessionId").and_then(Value::as_str).unwrap_or_default();
    let data = v.get("data").and_then(Value::as_str).unwrap_or_default();
    if sid.is_empty() || data.is_empty() { return; }
    if let Some(pty) = store.ptys.get(sid) {
        if let Err(e) = pty.child.write(data) {
            err_msg(sid, &format!("write failed: {e}"));
        }
    }
}

/// Resize: update the ctrl file; the in-PTY watcher applies it via stty.
pub fn resize(text: &str, store: &PtyStore) {
    let v: Value = match serde_json::from_str(text) { Ok(v) => v, Err(_) => return };
    let sid = v.get("sessionId").and_then(Value::as_str).unwrap_or_default();
    let cols = v.get("cols").and_then(Value::as_u64).unwrap_or(0);
    let rows = v.get("rows").and_then(Value::as_u64).unwrap_or(0);
    if cols == 0 || rows == 0 { return; }
    if let Some(pty) = store.ptys.get(sid) {
        let _ = host::fs::write_file(&pty.ctrl_path, &format!("{cols} {rows}\n"));
    }
}

/// Kill a session and remove all its state.
pub fn kill(text: &str, store: &mut PtyStore) {
    let v: Value = match serde_json::from_str(text) { Ok(v) => v, Err(_) => return };
    let sid = v.get("sessionId").and_then(Value::as_str).unwrap_or_default();
    if sid.is_empty() { return; }
    if let Some(pty) = store.ptys.get(sid) {
        let _ = pty.child.kill();
        host::cancel_schedule(&pty.timer);
    }
    cleanup(sid, store);
}

fn cleanup(sid: &str, store: &mut PtyStore) {
    if let Some(pty) = store.ptys.remove(sid) {
        store.timers.remove(&pty.timer);
        // The ctrl file is a tiny leftover in the plugin dir; fs has no delete
        // API, and leaving it is harmless (next spawn with the same sid overwrites).
    }
}
