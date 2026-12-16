//! Interruption recovery: a journal left behind by a killed
//! install/update is replayed by the next run, restoring the
//! pre-transaction state instead of leaving a half install.

use engine::journal::{Journal, JournalHeader, Undo};
use engine::{
    build_package, install, recover_pending, uninstall, InstallOptions, InstalledState,
    InstallerSpec, Package,
};
use std::path::{Path, PathBuf};

fn spec(version: &str) -> InstallerSpec {
    InstallerSpec::from_toml(&format!(
        r#"
[app]
name = "Hello"
version = "{version}"
id = "hello-app"
[[files]]
source = "a.txt"
"#
    ))
    .unwrap()
}

fn build(root: &Path, version: &str, content: &str) -> PathBuf {
    let src = root.join(format!("src-{version}"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), content).unwrap();
    let bytes = build_package(&spec(version), &src, b"STUB", 3).unwrap();
    let pkg_path = root.join(format!("setup-{version}.exe"));
    std::fs::write(&pkg_path, bytes).unwrap();
    pkg_path
}

fn install_pkg(pkg_path: &Path, dir: &Path) {
    let mut package = Package::open(pkg_path).unwrap();
    let platform = engine::default_platform();
    let options = InstallOptions {
        dir_override: Some(dir.to_path_buf()),
        desktop_shortcut: Some(false),
        start_menu_shortcut: Some(false),
        ..Default::default()
    };
    let mut log = |_: &str| {};
    install(&mut package, platform.as_ref(), &options, &mut log).unwrap();
}

#[test]
fn interrupted_upgrade_recovers_previous_version() {
    let root = std::env::temp_dir().join(format!("dropkit-recovery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let dir = root.join("install");
    install_pkg(&build(&root, "1.0.0", "v1"), &dir);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v1");

    // Simulate a kill mid-upgrade: journal + backup recorded, file
    // already overwritten, process dies before commit.
    let state_dir = InstalledState::state_dir(&dir);
    let mut journal = Journal::create_with_header(
        &state_dir,
        JournalHeader {
            operation: "install".into(),
            app_id: "hello-app".into(),
            from_version: "1.0.0".into(),
            to_version: "1.1.0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let backup = journal.next_backup();
    std::fs::copy(dir.join("a.txt"), &backup).unwrap();
    journal
        .record(Undo::RestoreBackup {
            backup,
            target: dir.join("a.txt"),
        })
        .unwrap();
    std::fs::write(dir.join("a.txt"), "v2-partial").unwrap();
    drop(journal); // process "dies": no commit, no rollback

    let platform = engine::default_platform();
    let mut log = |_: &str| {};
    let report = recover_pending(&dir, platform.as_ref(), &mut log)
        .unwrap()
        .expect("pending journal must be recovered");
    assert_eq!(report.restored_version.as_deref(), Some("1.0.0"));
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v1");
    assert!(!state_dir.join("journal.json").exists());
    // Second recovery is a no-op.
    assert!(recover_pending(&dir, platform.as_ref(), &mut log)
        .unwrap()
        .is_none());

    // The upgrade can now run cleanly, and uninstall leaves nothing.
    install_pkg(&build(&root, "1.1.0", "v2"), &dir);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v2");
    uninstall(&dir, platform.as_ref(), &mut log).unwrap();
    assert!(!dir.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn interrupted_fresh_install_recovers_to_nothing() {
    let root = std::env::temp_dir().join(format!("dropkit-recovery2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("install");
    let state_dir = InstalledState::state_dir(&dir);
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut journal = Journal::create_with_header(
        &state_dir,
        JournalHeader {
            operation: "install".into(),
            app_id: "hello-app".into(),
            to_version: "1.0.0".into(),
            install_dir_created: true,
            ..Default::default()
        },
    )
    .unwrap();
    journal
        .record(Undo::RemovePath {
            path: dir.join("a.txt"),
        })
        .unwrap();
    std::fs::write(dir.join("a.txt"), "partial").unwrap();
    drop(journal);

    // Uninstall after an interrupted fresh install: recovery rolls
    // it back and uninstall reports nothing left, successfully.
    let platform = engine::default_platform();
    let mut log = |_: &str| {};
    uninstall(&dir, platform.as_ref(), &mut log).unwrap();
    assert!(!dir.exists(), "install dir must be gone after recovery");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn install_auto_recovers_leftover_journal() {
    let root = std::env::temp_dir().join(format!("dropkit-recovery3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let dir = root.join("install");
    install_pkg(&build(&root, "1.0.0", "v1"), &dir);
    // Leftover journal from a killed upgrade that already replaced
    // a.txt and state.json would be version 1.1.0; recovery inside
    // the next install must restore 1.0.0 before proceeding.
    let state_dir = InstalledState::state_dir(&dir);
    let mut journal = Journal::create_with_header(
        &state_dir,
        JournalHeader {
            operation: "install".into(),
            app_id: "hello-app".into(),
            from_version: "1.0.0".into(),
            to_version: "1.1.0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let backup = journal.next_backup();
    std::fs::copy(dir.join("a.txt"), &backup).unwrap();
    journal
        .record(Undo::RestoreBackup {
            backup,
            target: dir.join("a.txt"),
        })
        .unwrap();
    std::fs::write(dir.join("a.txt"), "corrupt-partial").unwrap();
    drop(journal);

    install_pkg(&build(&root, "1.1.0", "v2"), &dir);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v2");
    assert!(!state_dir.join("journal.json").exists());
    let state = InstalledState::load(&dir).unwrap();
    assert_eq!(state.version, "1.1.0");
    let _ = std::fs::remove_dir_all(&root);
}
