//! Backend for the custom, pure-Global settings web tab (`web/settings/`).
//! Reads/writes the `settings.v1` storage blob and replies over the tab channel.

use openidea_plugin::host;
use openidea_plugin::{FileDialog, FileFilter};
use serde_json::{Map, Value, json};

use crate::settings;

/// Merge the three schema files' `properties` into one `{ properties: {...} }`.
fn merged_schema() -> Value {
    let mut props = Map::new();
    for raw in [
        include_str!("../settings/general.json"),
        include_str!("../settings/agents.json"),
        include_str!("../settings/terminal.json"),
    ] {
        if let Ok(v) = serde_json::from_str::<Value>(raw)
            && let Some(p) = v.get("properties").and_then(|p| p.as_object())
        {
            for (k, def) in p {
                props.insert(k.clone(), def.clone());
            }
        }
    }
    json!({ "properties": Value::Object(props) })
}

/// Coerce an incoming value to the type of its default; invalid → default.
fn coerce(key: &str, value: &Value) -> Value {
    let default = settings::DEFAULTS
        .iter()
        .find(|(k, _)| *k == key)
        .and_then(|(_, v)| serde_json::from_str::<Value>(v).ok())
        .unwrap_or(Value::Null);
    match default {
        Value::Bool(_) => value.as_bool().map(Value::Bool).unwrap_or(default),
        Value::String(_) => value.as_str().map(|s| Value::String(s.to_string())).unwrap_or(default),
        Value::Number(_) => value.as_i64().map(|n| json!(n)).unwrap_or(default),
        Value::Array(_) => value.as_array().cloned().map(Value::Array).unwrap_or(default),
        _ => default,
    }
}

fn reply(key: &str, msg: Value) {
    let _ = host::post_tab_message("settings", key, &msg.to_string());
}

/// Best-effort MIME for a picked image: sniff magic bytes, fall back to extension.
fn image_mime(path: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { return "image/png"; }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return "image/jpeg"; }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { return "image/gif"; }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { return "image/webp"; }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
    if head.contains("<svg") { return "image/svg+xml"; }
    let lower = path.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") { return "image/jpeg"; }
    if lower.ends_with(".gif") { return "image/gif"; }
    if lower.ends_with(".webp") { return "image/webp"; }
    if lower.ends_with(".svg") { return "image/svg+xml"; }
    "image/png"
}

/// Handle one `settings` tab message. All replies go back through the tab.
pub fn handle(key: &str, text: &str) {
    let op = crate::json_string(text, "op").unwrap_or_default();

    match op.as_str() {
        "settingsLoad" => {
            let values = Value::Object(settings::payload_values());
            // Piggyback the cached installed-agent commands so the settings grid
            // can grey out agents whose command isn't available. Pure storage read
            // (no shell probe) — keeps this call within the 5s budget.
            let installed: Value = host::storage::get("installed.commands")
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_else(|| json!([]));
            reply(key, json!({ "op": "settingsLoaded", "schema": merged_schema(), "values": values, "installed": installed }));
        }
        "settingsSave" => {
            let incoming: Map<String, Value> = serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|v| v.get("values").and_then(|v| v.as_object()).cloned())
                .unwrap_or_default();
            let mut cleaned = Map::new();
            for (k, _) in settings::DEFAULTS {
                cleaned.insert(k.to_string(), coerce(k, incoming.get(*k).unwrap_or(&Value::Null)));
            }
            let blob = serde_json::to_string(&Value::Object(cleaned.clone())).unwrap_or_default();
            let _ = host::storage::set(settings::STORAGE_KEY, &blob);

            // Reply and push to the panel using `cleaned` DIRECTLY — a read-back
            // of storage in this same call would return the stale value.
            reply(key, json!({ "op": "settingsSaved", "ok": true }));
            let mut panel = Map::new();
            panel.insert("op".into(), json!("settings"));
            for (k, v) in cleaned {
                panel.insert(k, v);
            }
            let _ = host::post_view_message("yolo", &Value::Object(panel).to_string());
        }
        "settingsReset" => {
            let _ = host::storage::delete(settings::STORAGE_KEY);
            reply(key, json!({ "op": "settingsResetDone" }));
        }
        "pickIcon" => {
            // Let the user pick a local image, read its bytes and return a data
            // URL the sandboxed web view can render (CSP only allows img-src data:).
            let dialog = FileDialog {
                save: false,
                name: None,
                filters: vec![FileFilter {
                    name: "Images".into(),
                    extensions: vec!["png".into(), "jpg".into(), "jpeg".into(), "gif".into(), "webp".into(), "svg".into()],
                }],
            };
            let result = match host::pick_file("Choose agent icon", &dialog) {
                Ok(Some(path)) if !path.is_empty() => {
                    match host::fs::read_bytes(&path) {
                        Ok(bytes) if !bytes.is_empty() && bytes.len() <= 512 * 1024 => {
                            let mime = image_mime(&path, &bytes);
                            json!({ "op": "iconPicked", "ok": true, "dataUrl": format!("data:{};base64,{}", mime, crate::catalog::base64(&bytes)) })
                        }
                        Ok(_) => json!({ "op": "iconPicked", "ok": false, "message": "Image too large (max 512 KB)" }),
                        Err(_) => json!({ "op": "iconPicked", "ok": false, "message": "Could not read image" }),
                    }
                }
                _ => json!({ "op": "iconPicked", "ok": false, "cancelled": true }),
            };
            reply(key, result);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_has_expected_properties() {
        let schema = merged_schema();
        let props = schema["properties"].as_object().unwrap();
        // lastAgentId is intentionally NOT in the schema (the "default agent"
        // text field was removed — selection is remembered automatically), but
        // it remains in settings::DEFAULTS so the blob still stores it.
        assert_eq!(props.len(), 8);
        assert!(!props.contains_key("lastAgentId"));
        // fontFamily renders as a monospace-font dropdown in the settings tab.
        assert_eq!(props["fontFamily"]["presentation"], "font");
        assert_eq!(props["agents"]["type"], "array");
        let cols = props["agents"]["items"]["properties"].as_object().unwrap();
        assert_eq!(cols.len(), 7);
        assert!(cols.contains_key("skipFlag"));
        // Explicit column order must survive the JSON round trip (IntelliJ layout).
        let order = props["agents"]["order"].as_array().unwrap();
        let order: Vec<&str> = order.iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(order, ["iconPath", "id", "displayName", "command", "baseArgs", "skipFlag", "resumeFlag"]);
        assert_eq!(props["fontSize"]["type"], "integer");
    }

    #[test]
    fn coerce_enforces_types() {
        assert_eq!(coerce("fontSize", &json!("20")), json!(13)); // string → default
        assert_eq!(coerce("fontSize", &json!(20)), json!(20));
        assert_eq!(coerce("shell", &json!("bash")), json!("bash"));
        assert_eq!(coerce("skipEnabled", &json!(true)), json!(true));
        assert_eq!(coerce("shellArgs", &json!(["-l"])), json!(["-l"]));
        assert_eq!(coerce("shellArgs", &json!("oops")), json!(["-li"]));
        let a = json!([{"id":"x","skipFlag":"-y"}]);
        assert_eq!(coerce("agents", &a), a);
        assert_eq!(coerce("agents", &json!("oops")), json!([]));
    }

    #[test]
    fn load_replies_on_tab() {
        let h = openidea_plugin::mock::MockHost::install();
        handle("k1", r#"{"op":"settingsLoad"}"#);
        let msgs = h.tab_messages();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, "settings");
        assert_eq!(msgs[0].1, "k1");
        let body: Value = serde_json::from_str(&msgs[0].2).unwrap();
        assert_eq!(body["op"], "settingsLoaded");
        assert!(body["values"].get("shell").is_some());
        // installed commands are piggybacked for the settings grid greying.
        assert!(body.get("installed").is_some());
    }

    #[test]
    fn save_writes_blob_and_replies() {
        let h = openidea_plugin::mock::MockHost::install();
        let values = json!({"shell": "bash", "fontSize": 18, "agents": [{"id":"claude","skipFlag":"-y"}]});
        handle("k2", &format!(r#"{{"op":"settingsSave","values":{}}}"#, values));
        // blob written, with agents and no legacy keys
        let blob: Value = serde_json::from_str(
            &host::storage::get(settings::STORAGE_KEY).unwrap().unwrap()
        ).unwrap();
        assert_eq!(blob["shell"], "bash");
        assert_eq!(blob["fontSize"], 18);
        assert_eq!(blob["agents"][0]["id"], "claude");
        assert!(blob.get("permissionRules").is_none());
        // replies on tab (settingsSaved); panel push carries agents too
        let msgs = h.tab_messages();
        assert_eq!(msgs.len(), 1);
        let body: Value = serde_json::from_str(&msgs[0].2).unwrap();
        assert_eq!(body["op"], "settingsSaved");
    }

    #[test]
    fn image_mime_detects_common_formats() {
        assert_eq!(image_mime("x.png", &[0x89, b'P', b'N', b'G']), "image/png");
        assert_eq!(image_mime("x.jpg", &[0xFF, 0xD8, 0xFF]), "image/jpeg");
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'></svg>";
        assert_eq!(image_mime("x.svg", svg), "image/svg+xml");
        // extension fallback when bytes are unrecognised
        assert_eq!(image_mime("photo.webp", b"????"), "image/webp");
    }

    #[test]
    fn pick_icon_cancelled_when_no_file_chosen() {
        let _h = openidea_plugin::mock::MockHost::install();
        // MockHost::pick_file returns None (no dialog), so this must reply cancelled
        // without panicking.
        handle("k", r#"{"op":"pickIcon"}"#);
        let msgs = _h.tab_messages();
        assert_eq!(msgs.len(), 1);
        let body: Value = serde_json::from_str(&msgs[0].2).unwrap();
        assert_eq!(body["op"], "iconPicked");
    }
}
