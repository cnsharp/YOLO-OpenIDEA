//! Save files dropped onto the web view into the plugin's private directory
//! and return their host paths, so the sandboxed page can type those paths
//! into a terminal. The IDE deliberately does not expose host paths to a web
//! frame (`onFileDrop` only delivers `{ name, data }` bytes), so this is the
//! only way for an agent CLI to open a dropped file.

use openidea_plugin::host;

/// Decode standard base64 (with optional padding) into bytes.
fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for b in bytes {
        let v = val(b)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Keep only a safe file base name; dropped names can contain path parts.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "dropped-file".to_string()
    } else {
        cleaned
    }
}

const TMP_DIR: &str = "/tmp/agent-yolo";

/// Create the drop directory via a granted login shell (the SDK has no mkdir
/// API, and fs::write_bytes does not create parents). Tries the configured
/// shell then zsh/bash, mirroring installed.rs.
fn ensure_tmp_dir() {
    let configured = host::setting("shell").unwrap_or_else(|| "zsh".into());
    let shells = [configured.as_str(), "zsh", "bash"];
    let mut seen = std::collections::HashSet::new();
    let script = format!("mkdir -p {}", TMP_DIR);
    for shell in shells {
        if !seen.insert(shell) { continue; }
        let args = vec!["-lc".to_string(), script.clone()];
        if let Ok(out) = host::run_process(shell, &args, None) {
            if out.status.unwrap_or(-1) == 0 { return; }
        }
    }
}

/// Directories to try, in order, for dropping files. `/tmp/agent-yolo` gives
/// agents a short, familiar absolute path; the plugin's private dir is the
/// no-grant fallback (needed on Windows without Git Bash, and if fs.write:/tmp
/// is not approved).
fn drop_dirs() -> Vec<String> {
    let mut dirs = vec![TMP_DIR.to_string()];
    if let Ok(d) = host::fs::plugin_dir() {
        dirs.push(d.trim_end_matches('/').to_string());
    }
    dirs
}

/// Parse the `files` array the page sends (`[{"name":..,"data":<base64>}]`),
/// write each to a temp directory, and return their absolute paths.
pub fn save_dropped(files_json: &str) -> Vec<String> {
    let files: Vec<serde_json::Value> = match serde_json::from_str(files_json) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    ensure_tmp_dir();
    let dirs = drop_dirs();
    let mut paths = Vec::new();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // A counter + timestamp keeps names unique within and across sessions.
    for (i, f) in files.iter().enumerate() {
        let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("dropped-file");
        let data = f.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let Some(bytes) = b64_decode(data) else { continue };
        if bytes.is_empty() {
            continue;
        }
        let file_name = format!("yolo-drop-{}-{}-{}", stamp, i, safe_name(name));
        for dir in &dirs {
            let path = format!("{}/{}", dir, file_name);
            if host::fs::write_bytes(&path, &bytes).is_ok() {
                paths.push(path);
                break;
            }
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello".to_vec());
        assert_eq!(b64_decode("AAECAw==").unwrap(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("/tmp/a b.txt"), "a_b.txt");
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("..."), "dropped-file");
    }
}
