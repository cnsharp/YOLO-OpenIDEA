//! Settings state for the panel. Values come from (in priority order) the
//! custom Global settings page's storage blob, legacy persisted keys, the
//! IDE's native setting store, then schema defaults. The sandboxed web page
//! cannot access host APIs, so this module reads them and pushes the result.

use openidea_plugin::host;
use serde_json::{Map, Value, json};

/// Storage blob written by the custom Global settings page (settings tab).
pub const STORAGE_KEY: &str = "settings.v1";

/// The 10 settings and their JSON-typed defaults — single source of truth for
/// reading, coercion in settings_page.rs, and the custom page's form model.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("skipEnabled", "false"),
    ("resumeMode", "false"),
    ("suppressSkipWarning", "false"),
    ("lastAgentId", "\"\""),
    ("shell", "\"zsh\""),
    ("shellArgs", "[\"-li\"]"),
    ("agents", "[]"),
    ("linkColor", "\"#1E64B4\""),
    ("fontFamily", "\"\""),
    ("fontSize", "13"),
];

fn default_json(key: &str) -> Value {
    DEFAULTS
        .iter()
        .find(|(k, _)| *k == key)
        .and_then(|(_, v)| serde_json::from_str(v).ok())
        .unwrap_or(Value::Null)
}

/// Read the settings blob once (if present).
fn blob() -> Option<Map<String, Value>> {
    let raw = host::storage::get(STORAGE_KEY).ok().flatten()?;
    serde_json::from_str(&raw).ok()
}

/// Update a single key in the settings blob, preserving all other keys.
/// Used by the toolbar Skip/Resume toggles so their state survives reload.
pub fn update_blob(key: &str, value: Value) {
    let mut map = blob().unwrap_or_default();
    map.insert(key.to_string(), value);
    if let Ok(json) = serde_json::to_string(&Value::Object(map)) {
        let _ = host::storage::set(STORAGE_KEY, &json);
    }
}

/// Effective value for one key: custom Global blob → legacy key → schema default.
/// Native IDE settings were removed — all values live in the `settings.v1` blob
/// written by the plugin's own Settings web tab.
fn read(blob: &Option<Map<String, Value>>, key: &str) -> Value {
    if let Some(map) = blob
        && let Some(v) = map.get(key)
    {
        return v.clone();
    }
    // Legacy: lastAgentId used to be stored as a plain string key.
    if key == "lastAgentId"
        && let Some(raw) = host::storage::get("lastAgentId").ok().flatten()
        && !raw.is_empty()
    {
        return json!(raw);
    }
    default_json(key)
}

fn as_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|s| s.as_str()).unwrap_or("")
}

fn as_array<'a>(v: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    v.get(key).and_then(|a| a.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

fn join_ws(a: &str, b: &str) -> String {
    [a, b].iter().filter(|s| !s.is_empty()).map(|s| s.trim()).filter(|s| !s.is_empty())
        .collect::<Vec<_>>().join(" ")
}

/// Migrate the legacy 4-rule settings (permissionRules/resumeRules/agentBaseArgs/
/// customTools) into the single `agents` overlay table. Only when the blob has
/// no `agents` key yet but has at least one legacy key. Pure in-memory (bundled
/// catalog via include_str!), no host I/O — keeps the 5s budget safe.
fn migrate_agents(blob: &Option<Map<String, Value>>) -> Option<Vec<Value>> {
    let b = blob.as_ref()?;
    if b.contains_key("agents") { return None; }
    let legacy = ["permissionRules", "resumeRules", "agentBaseArgs", "customTools"];
    if !legacy.iter().any(|k| b.contains_key(*k)) { return None; }

    let catalog = crate::catalog::bundled();
    let mut rows: Map<String, Value> = Map::new();

    // resolve a legacy agentId (was id OR command) to a canonical id.
    let resolve = |key: &str| -> String {
        if key.is_empty() { return String::new(); }
        if let Some(a) = catalog.iter().find(|a| a.id == key) { return a.id.clone(); }
        if let Some(a) = catalog.iter().find(|a| a.command.eq_ignore_ascii_case(key)) { return a.id.clone(); }
        key.to_string()
    };
    // get-or-create a row prefilled from the bundled catalog.
    fn ensure(rows: &mut Map<String, Value>, id: &str, catalog: &[crate::catalog::Agent]) -> Value {
        if let Some(r) = rows.get(id) { return r.clone(); }
        let d = catalog.iter().find(|a| a.id == id);
        let row = json!({
            "id": id,
            "displayName": d.map(|a| a.display_name.clone()).unwrap_or_default(),
            "command": d.map(|a| a.command.clone()).unwrap_or_default(),
            "baseArgs": d.map(|a| a.base_args.clone()).unwrap_or_default(),
            "skipFlag": d.map(|a| a.skip_flag.clone()).unwrap_or_default(),
            "resumeFlag": d.map(|a| a.resume_flag.clone()).unwrap_or_default(),
            "iconPath": ""
        });
        rows.insert(id.to_string(), row.clone());
        row
    }

    // customTools → full custom rows.
    for t in as_array(b, "customTools") {
        let id = as_str(t, "id");
        if id.is_empty() { continue; }
        rows.insert(id.to_string(), json!({
            "id": id,
            "displayName": as_str(t, "displayName"),
            "command": as_str(t, "command"),
            "baseArgs": as_str(t, "baseArgs"),
            "skipFlag": "",
            "resumeFlag": "",
            "iconPath": as_str(t, "iconPath")
        }));
    }
    // agentBaseArgs: legacy semantics appended to bundled baseArgs.
    for r in as_array(b, "agentBaseArgs") {
        let id = resolve(as_str(r, "id"));
        if id.is_empty() { continue; }
        let mut row = ensure(&mut rows, &id, &catalog);
        let merged = join_ws(as_str(&row, "baseArgs"), as_str(r, "args"));
        row["baseArgs"] = json!(merged);
        rows.insert(id, row);
    }
    for r in as_array(b, "permissionRules") {
        let id = resolve(as_str(r, "agentId"));
        if id.is_empty() { continue; }
        let mut row = ensure(&mut rows, &id, &catalog);
        row["skipFlag"] = json!(as_str(r, "flag"));
        rows.insert(id, row);
    }
    for r in as_array(b, "resumeRules") {
        let id = resolve(as_str(r, "agentId"));
        if id.is_empty() { continue; }
        let mut row = ensure(&mut rows, &id, &catalog);
        row["resumeFlag"] = json!(as_str(r, "flag"));
        rows.insert(id, row);
    }
    Some(rows.into_values().collect())
}

/// All 10 effective values, keyed by name.
pub fn payload_values() -> Map<String, Value> {
    let blob = blob();
    let mut map = Map::new();
    for (key, _) in DEFAULTS {
        let mut value = read(&blob, key);
        // Toolbar "Don't show again" writes skipWarningDismissed at runtime;
        // it wins over the declared setting, keep the OR semantics.
        if *key == "suppressSkipWarning"
            && host::storage::get("skipWarningDismissed").ok().flatten().as_deref() == Some("true")
        {
            value = json!(true);
        }
        // Legacy 4-rule blob → migrated agents table (overrides the default []).
        if *key == "agents" && let Some(rows) = migrate_agents(&blob) {
            value = Value::Array(rows);
        }
        map.insert(key.to_string(), value);
    }
    map
}

/// The `settings` message consumed by `web/bridge.js`.
pub fn payload() -> String {
    let mut map = Map::new();
    map.insert("op".into(), json!("settings"));
    for (k, v) in payload_values() {
        map.insert(k, v);
    }
    serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| r#"{"op":"settings"}"#.into())
}

pub fn push() {
    let _ = host::post_view_message("yolo", &payload());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_complete_and_json_typed() {
        assert_eq!(DEFAULTS.len(), 10);
        for (key, raw) in DEFAULTS {
            let v: Value = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_ne!(v, Value::Null, "bad default for {key}");
        }
        assert!(DEFAULTS.iter().any(|(k, _)| *k == "agents"));
        assert!(!DEFAULTS.iter().any(|(k, _)| *k == "permissionRules"));
        // lastAgentId is remembered automatically (not exposed as a schema field),
        // so it must stay in DEFAULTS to be stored in the blob and echoed to the panel.
        assert!(DEFAULTS.iter().any(|(k, _)| *k == "lastAgentId"));
    }

    #[test]
    fn payload_carries_every_key() {
        let _host = openidea_plugin::mock::MockHost::install();
        let value: Value = serde_json::from_str(&payload()).unwrap();
        for (key, _) in DEFAULTS {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["op"], "settings");
    }

    #[test]
    fn blob_value_wins() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut blob = Map::new();
        blob.insert("fontSize".into(), json!(20));
        blob.insert("shell".into(), json!("bash"));
        host::storage::set(STORAGE_KEY, &serde_json::to_string(&blob).unwrap()).unwrap();
        let values = payload_values();
        assert_eq!(values["fontSize"], json!(20));
        assert_eq!(values["shell"], json!("bash"));
    }

    #[test]
    fn migrate_legacy_rules_into_agents() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut blob = Map::new();
        blob.insert("permissionRules".into(), json!([{"agentId":"claude","flag":"--custom-skip"}]));
        blob.insert("resumeRules".into(), json!([{"agentId":"claude","flag":"--my-resume"}]));
        blob.insert("agentBaseArgs".into(), json!([{"id":"claude","args":"--extra"}]));
        blob.insert("customTools".into(), json!([{"id":"mytool","displayName":"My Tool","command":"mytool","baseArgs":"x","iconPath":"/tmp/i.png"}]));
        host::storage::set(STORAGE_KEY, &serde_json::to_string(&blob).unwrap()).unwrap();
        let values = payload_values();
        let agents = values["agents"].as_array().unwrap();
        let claude = agents.iter().find(|r| r["id"] == "claude").unwrap();
        assert_eq!(claude["skipFlag"], json!("--custom-skip"));
        assert_eq!(claude["resumeFlag"], json!("--my-resume"));
        assert!(as_str(claude, "baseArgs").contains("--extra"));
        let mine = agents.iter().find(|r| r["id"] == "mytool").unwrap();
        assert_eq!(mine["command"], json!("mytool"));
    }

    #[test]
    fn no_migration_when_agents_present() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut blob = Map::new();
        blob.insert("agents".into(), json!([{"id":"x"}]));
        blob.insert("permissionRules".into(), json!([{"agentId":"claude","flag":"--should-not-appear"}]));
        host::storage::set(STORAGE_KEY, &serde_json::to_string(&blob).unwrap()).unwrap();
        let values = payload_values();
        let agents = values["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0]["id"], json!("x"));
    }

    #[test]
    fn update_blob_persists_toggle_and_preserves_other_keys() {
        let _host = openidea_plugin::mock::MockHost::install();
        // Start with a blob that has an unrelated key.
        let mut blob = Map::new();
        blob.insert("shell".into(), json!("bash"));
        host::storage::set(STORAGE_KEY, &serde_json::to_string(&blob).unwrap()).unwrap();
        // Toggle skipEnabled on.
        update_blob("skipEnabled", json!(true));
        // A fresh read reflects the persisted value and keeps shell.
        let values = payload_values();
        assert_eq!(values["skipEnabled"], json!(true));
        assert_eq!(values["shell"], json!("bash"));
        // Toggle it back off.
        update_blob("skipEnabled", json!(false));
        assert_eq!(payload_values()["skipEnabled"], json!(false));
        // lastAgentId must be readable from the blob even when a stale legacy
        // plain key holds a different value (read() prefers the blob).
        host::storage::set("lastAgentId", "stale-legacy").unwrap();
        update_blob("lastAgentId", json!("codebuddy"));
        assert_eq!(payload_values()["lastAgentId"], json!("codebuddy"));
    }
}
