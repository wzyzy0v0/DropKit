//! v0.5 end-to-end: per-user scope coexistence, system integration
//! accounting, repair/verify drift, signed-feed update with
//! rollout. Runs on Linux against a fake platform that records
//! registry/env/service/firewall state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use engine::config::ShortcutLocation;
use engine::journal::{FirewallSnapshot, ServiceSnapshot};
use engine::platform::EnvValue;
use engine::{
    apply_update_options, build_package, check_update_options, feed_for_release_with_data, install,
    repair_install, uninstall_with_options, verify_install, Error, InstallOptions, InstallScope,
    InstallerSpec, Package, Platform, Result, UninstallInfo, UninstallOptions, UpdateOptions,
};

#[derive(Default)]
struct FakePlatform {
    root: PathBuf,
    registry: Mutex<HashMap<(String, String, String), String>>, // hive,key,name
    env: Mutex<HashMap<(String, String), EnvValue>>,
    services: Mutex<HashMap<String, ServiceSnapshot>>,
    firewall: Mutex<HashMap<String, FirewallSnapshot>>,
    locations: Mutex<HashMap<String, PathBuf>>, // scope -> dir
}

impl Platform for FakePlatform {
    fn is_admin(&self) -> bool {
        true
    }
    fn elevate_and_rerun(&self) -> Result<i32> {
        Err(Error::Elevation("fake".into()))
    }
    fn harden_dll_search(&self) {}
    fn program_files_dir(&self) -> PathBuf {
        self.root.join("Program Files")
    }
    fn local_app_data_dir(&self) -> PathBuf {
        self.root.join("LocalAppData")
    }
    fn program_data_dir(&self) -> PathBuf {
        self.root.join("ProgramData")
    }
    fn set_registry_value(&self, key: &str, name: &str, value: &str) -> Result<()> {
        self.set_registry_value_scoped(InstallScope::Machine, key, name, value)
    }
    fn delete_registry_key(&self, key: &str) -> Result<()> {
        self.delete_registry_key_scoped(InstallScope::Machine, key)
    }
    fn delete_registry_value(&self, key: &str, name: &str) -> Result<()> {
        self.delete_registry_value_scoped(InstallScope::Machine, key, name)
    }
    fn set_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
    ) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .insert((scope.hive().into(), key.into(), name.into()), value.into());
        Ok(())
    }
    fn get_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
    ) -> Option<EnvValue> {
        self.registry
            .lock()
            .unwrap()
            .get(&(scope.hive().into(), key.into(), name.into()))
            .map(|value| EnvValue {
                value: value.clone(),
                expand: false,
            })
    }
    fn delete_registry_key_scoped(&self, scope: InstallScope, key: &str) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .retain(|(hive, k, _), _| !(hive == scope.hive() && k.starts_with(key)));
        Ok(())
    }
    fn delete_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
    ) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .remove(&(scope.hive().into(), key.into(), name.into()));
        Ok(())
    }
    fn create_shortcut(
        &self,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        self.create_shortcut_scoped(InstallScope::Machine, name, target, args, location)
    }
    fn create_shortcut_scoped(
        &self,
        scope: InstallScope,
        name: &str,
        target: &Path,
        _args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        let dir = self.root.join(scope.as_str()).join(match location {
            ShortcutLocation::Desktop => "Desktop",
            ShortcutLocation::StartMenu => "StartMenu",
        });
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.lnk"));
        std::fs::write(&path, target.to_string_lossy().as_bytes())?;
        Ok(path)
    }
    fn set_autostart(&self, name: &str, command: &str) -> Result<()> {
        self.set_autostart_scoped(InstallScope::Machine, name, command)
    }
    fn delete_autostart(&self, name: &str) -> Result<()> {
        self.delete_autostart_scoped(InstallScope::Machine, name)
    }
    fn set_autostart_scoped(&self, scope: InstallScope, name: &str, command: &str) -> Result<()> {
        self.set_registry_value_scoped(
            scope,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
            command,
        )
    }
    fn delete_autostart_scoped(&self, scope: InstallScope, name: &str) -> Result<()> {
        self.delete_registry_value_scoped(
            scope,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
        )
    }
    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String> {
        self.locations
            .lock()
            .unwrap()
            .insert(info.scope.as_str().into(), info.install_location.clone());
        let key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            info.app_id
        );
        self.set_registry_value_scoped(info.scope, &key, "DisplayName", &info.display_name)?;
        self.set_registry_value_scoped(
            info.scope,
            &key,
            "InstallLocation",
            &info.install_location.to_string_lossy(),
        )?;
        Ok(format!("{}\\{key}", info.scope.hive()))
    }
    fn unregister_uninstall(&self, app_id: &str) -> Result<()> {
        self.unregister_uninstall_scoped(app_id, InstallScope::Machine)
    }
    fn unregister_uninstall_scoped(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        self.locations.lock().unwrap().remove(scope.as_str());
        self.delete_registry_key_scoped(
            scope,
            &format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}"),
        )
    }
    fn registered_install_location_scoped(
        &self,
        _app_id: &str,
        scope: InstallScope,
    ) -> Option<PathBuf> {
        self.locations.lock().unwrap().get(scope.as_str()).cloned()
    }
    fn env_get(&self, scope: InstallScope, name: &str) -> Option<EnvValue> {
        self.env
            .lock()
            .unwrap()
            .get(&(scope.as_str().into(), name.into()))
            .cloned()
    }
    fn env_set(&self, scope: InstallScope, name: &str, value: Option<&EnvValue>) -> Result<()> {
        let mut env = self.env.lock().unwrap();
        match value {
            Some(value) => {
                env.insert((scope.as_str().into(), name.into()), value.clone());
            }
            None => {
                env.remove(&(scope.as_str().into(), name.into()));
            }
        }
        Ok(())
    }
    fn service_query(&self, name: &str) -> Option<ServiceSnapshot> {
        self.services.lock().unwrap().get(name).cloned()
    }
    fn service_create(&self, snapshot: &ServiceSnapshot, _password: Option<&str>) -> Result<()> {
        self.services
            .lock()
            .unwrap()
            .insert(snapshot.name.clone(), snapshot.clone());
        Ok(())
    }
    fn service_update(&self, snapshot: &ServiceSnapshot, password: Option<&str>) -> Result<()> {
        self.service_create(snapshot, password)
    }
    fn service_delete(&self, name: &str, _timeout: u64) -> Result<bool> {
        self.services.lock().unwrap().remove(name);
        Ok(false)
    }
    fn service_start(&self, name: &str) -> Result<()> {
        if let Some(service) = self.services.lock().unwrap().get_mut(name) {
            service.running = true;
        }
        Ok(())
    }
    fn service_stop(&self, name: &str, _timeout: u64) -> Result<()> {
        if let Some(service) = self.services.lock().unwrap().get_mut(name) {
            service.running = false;
        }
        Ok(())
    }
    fn firewall_query(&self, registered_name: &str) -> Option<FirewallSnapshot> {
        self.firewall.lock().unwrap().get(registered_name).cloned()
    }
    fn firewall_create(&self, snapshot: &FirewallSnapshot) -> Result<()> {
        self.firewall
            .lock()
            .unwrap()
            .insert(snapshot.registered_name.clone(), snapshot.clone());
        Ok(())
    }
    fn firewall_delete(&self, registered_name: &str) -> Result<()> {
        self.firewall.lock().unwrap().remove(registered_name);
        Ok(())
    }
    fn schedule_delete(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dropkit-v05-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spec_toml(version: &str, extra: &str) -> String {
    format!(
        r#"
[app]
name = "Hello"
version = "{version}"
publisher = "DropKit Tests"
id = "hello-app"
main_exe = "hello.exe"
scope = "both"
default_scope = "user"

[[files]]
source = "app"

[[shortcuts]]
name = "Hello"
target = "hello.exe"
location = "desktop"
{extra}
"#
    )
}

fn make_package(root: &Path, version: &str, extra: &str) -> (PathBuf, InstallerSpec) {
    let src = root.join(format!("src-{version}"));
    std::fs::create_dir_all(src.join("app")).unwrap();
    std::fs::write(src.join("app/hello.exe"), format!("hello {version}")).unwrap();
    std::fs::write(src.join("app/service.exe"), "service").unwrap();
    let spec = InstallerSpec::from_toml(&spec_toml(version, extra)).unwrap();
    let stub = root.join("stub.bin");
    std::fs::write(&stub, b"stub").unwrap();
    let bytes = build_package(&spec, &src, b"stub", 3).unwrap();
    let package_path = root.join(format!("HelloSetup-{version}.exe"));
    std::fs::write(&package_path, bytes).unwrap();
    (package_path, spec)
}

fn options(scope: InstallScope, dir: &Path) -> InstallOptions {
    InstallOptions {
        dir_override: Some(dir.to_path_buf()),
        scope: Some(scope),
        ..Default::default()
    }
}

#[test]
fn both_scopes_coexist_and_uninstall_is_scoped() {
    let root = temp_root("scopes");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let (package_path, _spec) = make_package(&root, "1.0.0", "");
    let user_dir = root.join("user-install");
    let machine_dir = root.join("machine-install");
    let mut log = |_: &str| {};
    for (scope, dir) in [
        (InstallScope::User, &user_dir),
        (InstallScope::Machine, &machine_dir),
    ] {
        let mut package = Package::open(&package_path).unwrap();
        let state = install(&mut package, &platform, &options(scope, dir), &mut log).unwrap();
        assert_eq!(state.scope, scope);
        assert!(!state.install_id.is_empty());
    }
    // Both registrations exist in their own hives.
    assert!(platform
        .get_registry_value_scoped(
            InstallScope::User,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\hello-app",
            "DisplayName"
        )
        .is_some());
    assert!(platform
        .get_registry_value_scoped(
            InstallScope::Machine,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\hello-app",
            "DisplayName"
        )
        .is_some());
    // Uninstalling the user copy leaves the machine copy intact.
    uninstall_with_options(
        &user_dir,
        &platform,
        &UninstallOptions::default(),
        &mut log,
        &mut |_| {},
    )
    .unwrap();
    assert!(platform
        .registered_install_location_scoped("hello-app", InstallScope::Machine)
        .is_some());
    assert!(machine_dir.join("hello.exe").exists());
}

#[test]
fn integration_install_verify_repair_uninstall() {
    let root = temp_root("integration");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let extra = r#"
[[environment]]
name = "PATH"
action = "append"
value = "{install_dir}"

[[services]]
name = "HelloService"
binary = "service.exe"
start = "auto"

[[firewall_rules]]
name = "Hello"
direction = "in"
protocol = "tcp"
local_ports = "18080"
"#;
    let (package_path, _spec) = make_package(&root, "1.0.0", extra);
    let dir = root.join("install");
    let mut log = |_: &str| {};
    let mut package = Package::open(&package_path).unwrap();
    install(
        &mut package,
        &platform,
        &options(InstallScope::Machine, &dir),
        &mut log,
    )
    .unwrap();
    let path_env = platform.env_get(InstallScope::Machine, "PATH").unwrap();
    assert!(path_env.value.contains(&dir.to_string_lossy().to_string()));
    assert!(platform.service_query("HelloService").is_some());
    assert!(platform.firewall_query("DropKit:hello-app:Hello").is_some());

    // Introduce drift: delete a file, the service and the PATH segment.
    std::fs::remove_file(dir.join("hello.exe")).unwrap();
    platform.services.lock().unwrap().remove("HelloService");
    platform
        .env_set(InstallScope::Machine, "PATH", None)
        .unwrap();
    let (_state, drift) = verify_install(&dir, &platform).unwrap();
    assert!(drift.iter().any(|d| d.kind == "file_missing"), "{drift:?}");
    assert!(
        drift.iter().any(|d| d.kind == "service_missing"),
        "{drift:?}"
    );
    assert!(drift.iter().any(|d| d.kind == "env_missing"), "{drift:?}");

    let mut package = Package::open(&package_path).unwrap();
    let outcome = repair_install(
        &mut package,
        &dir,
        &platform,
        &options(InstallScope::Machine, &dir),
        &mut log,
        &mut |_| {},
    )
    .unwrap();
    assert!(
        outcome.drift.iter().all(|d| d.repaired),
        "{:?}",
        outcome.drift
    );
    assert!(dir.join("hello.exe").exists());
    assert!(platform.service_query("HelloService").is_some());
    let (_state, drift) = verify_install(&dir, &platform).unwrap();
    assert!(drift.is_empty(), "{drift:?}");

    // Uninstall removes every integration record.
    uninstall_with_options(
        &dir,
        &platform,
        &UninstallOptions::default(),
        &mut log,
        &mut |_| {},
    )
    .unwrap();
    assert!(platform.service_query("HelloService").is_none());
    assert!(platform.firewall_query("DropKit:hello-app:Hello").is_none());
    let path_after = platform
        .env_get(InstallScope::Machine, "PATH")
        .map(|v| v.value)
        .unwrap_or_default();
    assert!(!path_after.contains(&dir.to_string_lossy().to_string()));
}

#[test]
fn signed_feed_update_and_tamper_rejection() {
    let root = temp_root("feed");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    // RFC 8032 test seed; public key pinned in config.
    let seed: [u8; 32] = engine::feed_signing::hex_decode(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    )
    .unwrap()
    .try_into()
    .unwrap();
    let public = engine::feed_signing::public_key_hex(&seed);
    let update_cfg = format!(
        r#"
[update]
feed_url = "feed.json"
channel = "stable"
public_key = "{public}"
require_signature = true
"#
    );
    let (package_path, spec) = make_package(&root, "1.0.0", &update_cfg);
    let dir = root.join("install");
    let mut log = |_: &str| {};
    let mut package = Package::open(&package_path).unwrap();
    install(
        &mut package,
        &platform,
        &options(InstallScope::User, &dir),
        &mut log,
    )
    .unwrap();

    // Publish 1.1.0 as a signed feed with local files.
    let feed_dir = root.join("feed");
    std::fs::create_dir_all(&feed_dir).unwrap();
    std::fs::write(feed_dir.join("hello.exe"), "hello 1.1.0").unwrap();
    std::fs::write(feed_dir.join("service.exe"), "service").unwrap();
    let mut feed = feed_for_release_with_data(
        &{
            let mut newer = spec.clone();
            newer.app.version = "1.1.0".into();
            newer
        },
        vec![
            ("hello.exe".into(), b"hello 1.1.0".to_vec()),
            ("service.exe".into(), b"service".to_vec()),
        ],
        None,
    );
    feed.sequence = 1;
    feed.issued_at = Some(engine::timeutil::format_rfc3339_utc(
        engine::timeutil::now_unix(),
    ));
    let mut signed = serde_json::to_value(&feed).unwrap();
    signed["signatures"] = engine::feed_signing::signatures_for(&signed, &[seed]).unwrap();
    let feed_path = feed_dir.join("feed.json");
    std::fs::write(&feed_path, serde_json::to_string_pretty(&signed).unwrap()).unwrap();

    let update_options = UpdateOptions {
        feed_override: Some(feed_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let check = check_update_options(&spec, &dir, &update_options, 30, &mut log).unwrap();
    assert!(check.signature_verified);
    assert_eq!(check.available.as_ref().unwrap().version, "1.1.0");
    apply_update_options(
        &spec,
        &dir,
        &platform,
        &update_options,
        &mut log,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("hello.exe")).unwrap(),
        "hello 1.1.0"
    );
    let state = engine::InstalledState::load(&dir).unwrap();
    assert_eq!(state.feed_sequence, 1);
    assert_eq!(state.scope, InstallScope::User);

    // Tampered feed (version bumped after signing) is rejected.
    let tampered = std::fs::read_to_string(&feed_path)
        .unwrap()
        .replace("1.1.0", "9.9.9");
    std::fs::write(&feed_path, tampered).unwrap();
    let result = check_update_options(&spec, &dir, &update_options, 30, &mut log);
    assert!(result.is_err());
    assert_eq!(result.err().unwrap().exit_code() as i32, 4);
}
