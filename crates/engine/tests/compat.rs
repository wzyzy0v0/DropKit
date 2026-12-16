//! Format-freeze compatibility fixtures (v1.0 promise, see
//! docs/兼容承诺.md): artifacts written by older DropKit versions
//! must keep parsing and working, and unknown future fields must be
//! ignored rather than rejected.

use engine::{uninstall, InstalledState, InstallerSpec};

#[test]
fn pre_v05_state_file_loads_and_uninstalls() {
    let root = std::env::temp_dir().join(format!("dropkit-compat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("install");
    let state_dir = InstalledState::state_dir(&dir);
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(dir.join("a.txt"), "old").unwrap();
    // State file as written before v0.5: no state_schema, scope,
    // arch, install_id, integration or file_hashes.
    let state_json = format!(
        r#"{{
  "app_id": "hello-app",
  "name": "Hello",
  "version": "0.9.0",
  "publisher": "Example",
  "install_dir": "{}",
  "files": ["a.txt"],
  "shortcuts": [],
  "registry_keys": [],
  "autostart_name": null,
  "components": []
}}"#,
        dir.display().to_string().replace('\\', "\\\\")
    );
    std::fs::write(state_dir.join("state.json"), state_json).unwrap();
    let state = InstalledState::load(&dir).expect("old state must load");
    assert_eq!(state.version, "0.9.0");
    assert_eq!(state.scope, engine::InstallScope::Machine);
    assert_eq!(state.arch, "x64");
    let platform = engine::default_platform();
    let mut log = |_: &str| {};
    uninstall(&dir, platform.as_ref(), &mut log).unwrap();
    assert!(!dir.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_without_schema_version_defaults_to_1() {
    let spec = InstallerSpec::from_toml(
        r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "a.txt"
"#,
    )
    .unwrap();
    assert_eq!(spec.schema_version, 1);
    // Machine scope is the historical default for old configs.
    assert_eq!(spec.app.scope, engine::ScopePolicy::Machine);
}

#[test]
fn feed_schema_1_and_unknown_fields_parse() {
    // Schema 1 feed (pre-signing) with an unknown future field:
    // both must be accepted; signature requirements are enforced
    // separately by config, not by the parser.
    let feed: engine::UpdateFeed = serde_json::from_str(
        r#"{
  "app_id": "hello-app",
  "future_field": {"anything": true},
  "releases": [{
    "version": "1.1.0",
    "files": [{"path": "a.txt", "size": 3,
               "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]
  }]
}"#,
    )
    .unwrap();
    assert_eq!(feed.schema_version, 1);
    assert_eq!(feed.releases[0].version, "1.1.0");
}

#[test]
fn manifest_with_unknown_future_fields_parses() {
    let manifest: engine::Manifest = serde_json::from_str(
        r#"{
  "format_version": 1,
  "payload_offset": 100,
  "future_section": [1, 2, 3],
  "spec": {
    "schema_version": 1,
    "app": {"name": "Hello", "version": "1.0.0", "id": "hello-app",
            "publisher": "Example", "future_app_field": "x"},
    "files": [{"source": "a.txt"}]
  },
  "files": []
}"#,
    )
    .unwrap();
    assert_eq!(manifest.spec.app.id, "hello-app");
}

#[test]
fn toml_config_typos_still_rejected() {
    // Manifest JSON is lenient, but authoring a config with a typo
    // must fail loudly instead of silently dropping the setting.
    let err = InstallerSpec::from_toml(
        r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
scpoe = "user"
[[files]]
source = "a.txt"
"#,
    )
    .unwrap_err();
    assert!(err.to_string().contains("app.scpoe"), "{err}");
}
