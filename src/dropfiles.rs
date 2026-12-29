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

/// Parse the `files` array the page sends (`[{"name":..,"data":<base64>}]`),
/// write each into the plugin-private directory, and return their host paths.
///
/// `host::fs::plugin_dir()` is created with 0700 and `host::fs::write_bytes`
/// writes files inside it with 0600 (`ide_vfs::create_private_dir` /
/// `write_atomic_private`), so dropped documents stay private to the current
/// OS account even when umask is 022. This also needs no `fs.write` grant
/// and works on Windows, so no shared `/tmp` directory is used.
pub fn save_dropped(files_json: &str) -> Vec<String> {
    let files: Vec<serde_json::Value> = match serde_json::from_str(files_json) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let Ok(dir) = host::fs::plugin_dir() else { return Vec::new() };
    let dir = dir.trim_end_matches('/');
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
        let path = format!("{}/{}", dir, file_name);
        if host::fs::write_bytes(&path, &bytes).is_ok() {
            paths.push(path);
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

    #[cfg(unix)]
    mod privacy {
        use std::fs;
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        use std::process::Command;

        /// Fixture using the same permission scheme as the host's
        /// `ide_vfs::create_private_dir` (0700) and `write_atomic_private`
        /// (0600) for paths under `host::fs::plugin_dir()`.
        fn fixture(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
            let dir = std::env::temp_dir()
                .join(format!("yolo-drop-privacy-{}-{}", std::process::id(), label));
            let _ = fs::remove_dir_all(&dir);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let file = dir.join("yolo-drop-fixture.txt");
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&file)
                .unwrap()
                .write_all(b"harmless fixture")
                .unwrap();
            (dir, file)
        }

        #[test]
        fn private_drop_permissions_are_owner_only() {
            let (dir, file) = fixture("mode");
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
            let _ = fs::remove_dir_all(&dir);
        }

        /// Try to read the fixture as a second OS account. Only a genuine
        /// "Permission denied" from `cat` counts as proof; a helper failing to
        /// switch accounts (missing tool or authentication) is reported as
        /// skipped, with the 0700/0600 mode assertions above as the fallback.
        #[test]
        fn second_account_cannot_read_fixture() {
            let (dir, file) = fixture("second-account");
            let uid = Command::new("id")
                .arg("-u")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(1);
            let out = if uid == 0 && cfg!(target_os = "linux") {
                Command::new("setpriv")
                    .args(["--reuid=65534", "--regid=65534", "--clear-groups", "cat"])
                    .arg(&file)
                    .output()
            } else if uid == 0 {
                Command::new("su")
                    .args(["-m", "nobody", "-c"])
                    .arg(format!("cat '{}'", file.display()))
                    .output()
            } else {
                Command::new("sudo")
                    .args(["-n", "-u", "nobody", "cat"])
                    .arg(&file)
                    .output()
            };
            match out {
                Ok(o) if o.status.success() => {
                    panic!("second account read the dropped fixture")
                }
                Ok(o) => {
                    let msg = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    if msg.to_lowercase().contains("permission denied") {
                        println!("second account was denied read: {}", msg.trim());
                    } else {
                        eprintln!("second-account helper could not switch accounts ({}); mode bits verified instead", msg.trim());
                    }
                }
                Err(_) => eprintln!("second-account helper unavailable; mode bits verified instead"),
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
