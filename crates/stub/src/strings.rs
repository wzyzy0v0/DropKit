//! Wizard strings: built-in zh-CN/en-US defaults merged with the
//! package's `[strings.<lang>]` overrides. Keys are fixed by
//! docs/前端协议.md. The WinUI front end receives the raw `strings`
//! map in `init` and does its own merging; the native fallback wizard
//! uses this module. Platform-independent so it is tested on Linux.

use std::collections::BTreeMap;

/// All wizard string keys, in protocol order.
pub const KEYS: [&str; 31] = [
    "welcome_title",
    "welcome_body",
    "license_title",
    "components_title",
    "dir_title",
    "installing_title",
    "done_title",
    "done_body",
    "back",
    "next",
    "install",
    "finish",
    "cancel",
    "browse",
    "uninstall_title",
    "uninstall_body",
    "uninstall",
    "keep_user_data",
    "uninstalling_title",
    "uninstall_done_title",
    "uninstall_done_body",
    "uninstall_failed_title",
    "update_title",
    "update_body",
    "update",
    "updating_title",
    "update_done_title",
    "update_done_body",
    "update_failed_title",
    "update_notes",
    "existing_version",
];

fn builtin(lang: &str) -> BTreeMap<&'static str, String> {
    // `{app}` / `{version}` placeholders are substituted by the wizard.
    let pairs: [(&str, &str); 31] = if lang.starts_with("zh") {
        [
            ("welcome_title", "欢迎安装 {app}"),
            (
                "welcome_body",
                "将把 {app} {version} 安装到这台电脑。安装前请关闭正在运行的 {app}。",
            ),
            ("license_title", "许可协议"),
            ("components_title", "选择组件"),
            ("dir_title", "选择安装目录"),
            ("installing_title", "正在安装"),
            ("done_title", "安装完成"),
            ("done_body", "{app} {version} 已安装到 {dir}。"),
            ("back", "上一步"),
            ("next", "下一步"),
            ("install", "安装"),
            ("finish", "完成"),
            ("cancel", "取消"),
            ("browse", "浏览…"),
            ("uninstall_title", "卸载 {app}"),
            (
                "uninstall_body",
                "将删除 {app} {version} 的程序文件、快捷方式和注册表项。",
            ),
            ("uninstall", "卸载"),
            ("keep_user_data", "保留安装目录中的用户文件"),
            ("uninstalling_title", "正在卸载"),
            ("uninstall_done_title", "卸载完成"),
            ("uninstall_done_body", "{app} {version} 已卸载。"),
            ("uninstall_failed_title", "卸载未完成"),
            ("update_title", "更新 {app}"),
            (
                "update_body",
                "已安装 {version}，新版本 {new_version} 可用。更新只下载改动的文件。",
            ),
            ("update", "立即更新"),
            ("updating_title", "正在更新"),
            ("update_done_title", "更新完成"),
            ("update_done_body", "{app} 已更新到 {new_version}。"),
            ("update_failed_title", "更新未完成"),
            ("update_notes", "查看更新说明"),
            (
                "existing_version",
                "已安装 {existing_version}，将升级到 {version}。",
            ),
        ]
    } else {
        [
            ("welcome_title", "Welcome to {app} Setup"),
            (
                "welcome_body",
                "This will install {app} {version} on this computer. Close {app} before continuing.",
            ),
            ("license_title", "License Agreement"),
            ("components_title", "Choose Components"),
            ("dir_title", "Choose Install Folder"),
            ("installing_title", "Installing"),
            ("done_title", "Installation Complete"),
            ("done_body", "{app} {version} was installed to {dir}."),
            ("back", "Back"),
            ("next", "Next"),
            ("install", "Install"),
            ("finish", "Finish"),
            ("cancel", "Cancel"),
            ("browse", "Browse..."),
            ("uninstall_title", "Uninstall {app}"),
            (
                "uninstall_body",
                "This will remove {app} {version} program files, shortcuts and registry entries.",
            ),
            ("uninstall", "Uninstall"),
            ("keep_user_data", "Keep user files in the install folder"),
            ("uninstalling_title", "Uninstalling"),
            ("uninstall_done_title", "Uninstall Complete"),
            (
                "uninstall_done_body",
                "{app} {version} has been uninstalled.",
            ),
            ("uninstall_failed_title", "Uninstall did not finish"),
            ("update_title", "Update {app}"),
            (
                "update_body",
                "{version} is installed; {new_version} is available. Only changed files are downloaded.",
            ),
            ("update", "Update now"),
            ("updating_title", "Updating"),
            ("update_done_title", "Update Complete"),
            ("update_done_body", "{app} has been updated to {new_version}."),
            ("update_failed_title", "Update did not finish"),
            ("update_notes", "View release notes"),
            (
                "existing_version",
                "{existing_version} is installed; it will be upgraded to {version}.",
            ),
        ]
    };
    pairs.into_iter().map(|(k, v)| (k, v.to_string())).collect()
}

/// Pick the language table for `lang` (e.g. `"zh-CN"`): exact match in
/// the package strings first, then any same-primary-language table,
/// then built-ins for that primary language. Package values override
/// built-ins key by key; missing keys keep the built-in text.
pub fn resolve(
    strings: &BTreeMap<String, BTreeMap<String, String>>,
    lang: &str,
) -> BTreeMap<String, String> {
    let primary = lang.split('-').next().unwrap_or("en");
    let mut out: BTreeMap<String, String> = builtin(primary)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let table = strings.get(lang).or_else(|| {
        strings
            .iter()
            .find(|(tag, _)| tag.split('-').next() == Some(primary))
            .map(|(_, table)| table)
    });
    if let Some(table) = table {
        for (key, value) in table {
            if KEYS.contains(&key.as_str()) && !value.is_empty() {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

/// Substitute `{new_version}` / `{existing_version}` placeholders
/// (update and existing-install strings).
pub fn fill_versions(template: &str, new_version: &str, existing_version: &str) -> String {
    template
        .replace("{new_version}", new_version)
        .replace("{existing_version}", existing_version)
}

/// Substitute `{app}`, `{version}` and `{dir}` placeholders.
pub fn fill(template: &str, app: &str, version: &str, dir: &str) -> String {
    template
        .replace("{app}", app)
        .replace("{version}", version)
        .replace("{dir}", dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_all_keys_in_both_languages() {
        for lang in ["zh-CN", "en-US", "fr-FR"] {
            let resolved = resolve(&BTreeMap::new(), lang);
            for key in KEYS {
                assert!(resolved.contains_key(key), "{lang} missing {key}");
            }
        }
        assert_eq!(resolve(&BTreeMap::new(), "zh-CN")["next"], "下一步");
        assert_eq!(resolve(&BTreeMap::new(), "en-US")["next"], "Next");
        // Unknown language falls back to English built-ins.
        assert_eq!(resolve(&BTreeMap::new(), "fr-FR")["next"], "Next");
    }

    #[test]
    fn package_strings_override_key_by_key() {
        let mut strings = BTreeMap::new();
        strings.insert(
            "zh-CN".to_string(),
            BTreeMap::from([
                ("welcome_title".to_string(), "装 {app} 吧".to_string()),
                ("bogus_key".to_string(), "ignored".to_string()),
            ]),
        );
        let resolved = resolve(&strings, "zh-CN");
        assert_eq!(resolved["welcome_title"], "装 {app} 吧");
        assert_eq!(resolved["next"], "下一步");
        assert!(!resolved.contains_key("bogus_key"));
        // Same primary language matches a different region tag.
        assert_eq!(resolve(&strings, "zh-TW")["welcome_title"], "装 {app} 吧");
        assert_eq!(
            fill(&resolved["welcome_title"], "Hello", "1.0", "C:\\X"),
            "装 Hello 吧"
        );
    }
}
