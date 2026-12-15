//! End-to-end engine tests on a fake platform: pack -> install -> upgrade
//! -> rollback -> uninstall, all on the real filesystem.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use engine::config::ShortcutLocation;
use engine::{
    build_package, install, uninstall, Error, InstallOptions, InstallerSpec, Package, Platform,
    Result, UninstallInfo,
};

#[derive(Default)]
struct FakePlatform {
    root: PathBuf,
    registry: Mutex<HashMap<(String, String), String>>,
    uninstall_entry: Mutex<Option<(String, String)>>, // (display name, version)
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
    fn set_registry_value(&self, key: &str, name: &str, value: &str) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .insert((key.to_string(), name.to_string()), value.to_string());
        Ok(())
    }
    fn delete_registry_key(&self, key: &str) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .retain(|(k, _), _| !k.starts_with(key));
        Ok(())
    }
    fn delete_registry_value(&self, key: &str, name: &str) -> Result<()> {
        self.registry
            .lock()
            .unwrap()
            .remove(&(key.to_string(), name.to_string()));
        Ok(())
    }
    fn create_shortcut(
        &self,
        name: &str,
        target: &Path,
        _args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        let dir = match location {
            ShortcutLocation::Desktop => self.root.join("Desktop"),
            ShortcutLocation::StartMenu => self.root.join("StartMenu"),
        };
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.lnk"));
        std::fs::write(&path, target.to_string_lossy().as_bytes())?;
        Ok(path)
    }
    fn set_autostart(&self, name: &str, command: &str) -> Result<()> {
        self.set_registry_value(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
            command,
        )
    }
    fn delete_autostart(&self, name: &str) -> Result<()> {
        self.delete_registry_value(r"Software\Microsoft\Windows\CurrentVersion\Run", name)
    }
    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String> {
        *self.uninstall_entry.lock().unwrap() =
            Some((info.display_name.clone(), info.display_version.clone()));
        Ok(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            info.app_id
        ))
    }
    fn unregister_uninstall(&self, _app_id: &str) -> Result<()> {
        *self.uninstall_entry.lock().unwrap() = None;
        Ok(())
    }
    fn schedule_delete(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dropkit-e2e-{}-{}-{}",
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

fn make_package(root: &Path, version: &str, files: &[(&str, &str)]) -> PathBuf {
    let src = root.join(format!("src-{version}"));
    std::fs::create_dir_all(src.join("app")).unwrap();
    for (name, content) in files {
        let path = src.join("app").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let spec = InstallerSpec::from_toml(&format!(
        r#"
[app]
name = "Hello"
version = "{version}"
publisher = "wzyzy0v0"
id = "hello-app"
main_exe = "hello.exe"

[[files]]
source = "app"

[[shortcuts]]
name = "Hello"
target = "hello.exe"
location = "desktop"

[[associations]]
extension = ".hello"
prog_id = "Hello.Document"
description = "Hello document"

[autostart]
name = "Hello"
target = "hello.exe"
"#
    ))
    .unwrap();
    let bytes = build_package(&spec, &src, b"FAKE-STUB", 3).unwrap();
    let path = root.join(format!("setup-{version}.exe"));
    std::fs::write(&path, bytes).unwrap();
    path
}

fn options(dir: &Path) -> InstallOptions {
    InstallOptions {
        dir_override: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

#[test]
fn install_upgrade_uninstall_zero_residual() {
    let root = temp_root("lifecycle");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let install_dir = root.join("install");
    let mut log = |_: &str| {};

    // Fresh install v1.
    let pkg1 = make_package(
        &root,
        "1.0.0",
        &[("hello.exe", "exe-v1"), ("old.txt", "old")],
    );
    let mut package = Package::open(&pkg1).unwrap();
    let state = install(&mut package, &platform, &options(&install_dir), &mut log).unwrap();
    assert_eq!(state.version, "1.0.0");
    assert_eq!(
        std::fs::read_to_string(install_dir.join("hello.exe")).unwrap(),
        "exe-v1"
    );
    assert!(root.join("Desktop/Hello.lnk").exists());
    assert_eq!(
        platform.uninstall_entry.lock().unwrap().clone(),
        Some(("Hello".to_string(), "1.0.0".to_string()))
    );
    assert!(platform
        .registry
        .lock()
        .unwrap()
        .contains_key(&(r"Software\Classes\.hello".to_string(), "".to_string())));

    // Upgrade to v2: hello.exe replaced, old.txt removed, new.txt added.
    let pkg2 = make_package(
        &root,
        "2.0.0",
        &[("hello.exe", "exe-v2"), ("new.txt", "new")],
    );
    let mut package = Package::open(&pkg2).unwrap();
    let state = install(&mut package, &platform, &options(&install_dir), &mut log).unwrap();
    assert_eq!(state.version, "2.0.0");
    assert_eq!(
        std::fs::read_to_string(install_dir.join("hello.exe")).unwrap(),
        "exe-v2"
    );
    assert!(!install_dir.join("old.txt").exists());
    assert!(install_dir.join("new.txt").exists());
    assert_eq!(
        platform.uninstall_entry.lock().unwrap().clone(),
        Some(("Hello".to_string(), "2.0.0".to_string()))
    );

    // Downgrade back to v1 is refused.
    let mut package = Package::open(&pkg1).unwrap();
    match install(&mut package, &platform, &options(&install_dir), &mut log) {
        Err(Error::Downgrade { .. }) => {}
        other => panic!("expected downgrade refusal, got {other:?}"),
    }

    // Uninstall leaves nothing behind.
    uninstall(&install_dir, &platform, &mut log).unwrap();
    assert!(!install_dir.exists(), "install dir should be gone");
    assert!(!root.join("Desktop/Hello.lnk").exists());
    assert!(platform.uninstall_entry.lock().unwrap().is_none());
    assert!(platform.registry.lock().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_fresh_install_rolls_back_to_nothing() {
    let root = temp_root("rollback-fresh");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let install_dir = root.join("install");
    let mut log = |_: &str| {};

    let pkg = make_package(
        &root,
        "1.0.0",
        &[("hello.exe", "exe"), ("a.txt", "a"), ("b.txt", "b")],
    );
    let mut package = Package::open(&pkg).unwrap();
    let mut opts = options(&install_dir);
    opts.fail_after_steps = Some(3);
    let result = install(&mut package, &platform, &opts, &mut log);
    assert!(result.is_err());
    assert!(
        !install_dir.exists(),
        "rolled-back fresh install must leave no directory, found: {:?}",
        std::fs::read_dir(&install_dir).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
    );
    assert!(!root.join("Desktop/Hello.lnk").exists());
    assert!(platform.uninstall_entry.lock().unwrap().is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_upgrade_restores_previous_version() {
    let root = temp_root("rollback-upgrade");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let install_dir = root.join("install");
    let mut log = |_: &str| {};

    let pkg1 = make_package(
        &root,
        "1.0.0",
        &[("hello.exe", "exe-v1"), ("keep.txt", "keep")],
    );
    let mut package = Package::open(&pkg1).unwrap();
    install(&mut package, &platform, &options(&install_dir), &mut log).unwrap();

    let pkg2 = make_package(
        &root,
        "2.0.0",
        &[("hello.exe", "exe-v2"), ("extra.txt", "x")],
    );
    let mut package = Package::open(&pkg2).unwrap();
    let mut opts = options(&install_dir);
    opts.fail_after_steps = Some(4);
    assert!(install(&mut package, &platform, &opts, &mut log).is_err());

    // Old version fully intact, no v2 leftovers.
    assert_eq!(
        std::fs::read_to_string(install_dir.join("hello.exe")).unwrap(),
        "exe-v1"
    );
    assert!(install_dir.join("keep.txt").exists());
    assert!(!install_dir.join("extra.txt").exists());
    let state = engine::InstalledState::load(&install_dir).unwrap();
    assert_eq!(state.version, "1.0.0");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unknown_component_rejected_before_touching_disk() {
    let root = temp_root("bad-component");
    let platform = FakePlatform {
        root: root.clone(),
        ..Default::default()
    };
    let install_dir = root.join("install");
    let mut log = |_: &str| {};
    let pkg = make_package(&root, "1.0.0", &[("hello.exe", "exe")]);
    let mut package = Package::open(&pkg).unwrap();
    let mut opts = options(&install_dir);
    opts.components = Some(vec!["nope".to_string()]);
    match install(&mut package, &platform, &opts, &mut log) {
        Err(Error::InvalidArgs(_)) => {}
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
    assert!(!install_dir.exists());
    let _ = std::fs::remove_dir_all(&root);
}
