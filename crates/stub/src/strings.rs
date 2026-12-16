//! Wizard strings: built-in zh-CN/en-US defaults merged with the
//! package's locale tables. Keys are fixed by docs/前端协议.md and
//! shared with the engine (`engine::i18n::STRING_KEYS`); the WinUI
//! front end receives the raw `strings` map in `init` and merges
//! the same way. Platform-independent so it is tested on Linux.

use std::collections::BTreeMap;

/// All wizard string keys, in protocol order.
pub const KEYS: &[&str] = engine::i18n::STRING_KEYS;

fn builtin(lang: &str) -> BTreeMap<&'static str, String> {
    // `{app}` / `{version}` placeholders are substituted by the wizard.
    let pairs: [(&str, &str); 65] = if lang.starts_with("zh") {
        [
            ("welcome_title", "欢迎安装 {app}"),
            (
                "welcome_body",
                "将把 {app} {version} 安装到这台电脑。安装前请关闭正在运行的 {app}。",
            ),
            ("license_title", "许可协议"),
            ("license_accept", "我接受许可协议"),
            ("components_title", "选择组件"),
            ("components_body", "选择要安装的组件。"),
            ("dir_title", "选择安装目录"),
            ("dir_body", "{app} 将安装到以下文件夹。"),
            ("dir_browse_title", "选择文件夹"),
            ("installing_title", "正在安装"),
            ("installing_body", "请稍候，正在安装 {app}。"),
            ("done_title", "安装完成"),
            ("done_body", "{app} {version} 已安装到 {dir}。"),
            ("back", "上一步"),
            ("next", "下一步"),
            ("install", "安装"),
            ("finish", "完成"),
            ("cancel", "取消"),
            ("browse", "浏览…"),
            ("cancel_confirm_title", "取消安装？"),
            (
                "cancel_confirm_body",
                "确定要取消吗？已写入的内容将被回滚。",
            ),
            ("error_title", "安装未完成"),
            ("error_body", "安装失败，改动已回滚。"),
            ("launch_after_install", "安装后启动 {app}"),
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
            ("update_available_title", "有可用更新"),
            ("update_available_body", "{new_version} 可用。"),
            ("update_now", "现在更新"),
            (
                "mandatory_update_body",
                "此更新为必须更新，安装后才能继续使用。",
            ),
            ("scope_title", "安装范围"),
            ("scope_user", "仅为我安装"),
            ("scope_user_body", "安装到当前用户账户，无需管理员权限。"),
            ("scope_machine", "为所有用户安装"),
            ("scope_machine_body", "安装到系统目录，需要管理员权限。"),
            ("repair_title", "修复 {app}"),
            (
                "repair_body",
                "将检查已安装文件与系统集成，并恢复缺失或损坏的内容。",
            ),
            ("repair", "修复"),
            ("repairing_title", "正在修复"),
            ("repair_done_title", "修复完成"),
            ("reboot_required_body", "需要重新启动电脑才能完成。"),
            ("reboot_now", "立即重新启动"),
            ("reboot_later", "稍后重新启动"),
            ("passive_installing", "正在安装 {app}…"),
            ("service_stage", "正在配置服务"),
            ("firewall_stage", "正在配置防火墙"),
            ("environment_stage", "正在更新环境变量"),
            ("hook_stage", "正在运行安装步骤"),
            ("unit_mb", "MB"),
            ("unit_gb", "GB"),
        ]
    } else {
        [
            ("welcome_title", "Welcome to {app} Setup"),
            ("welcome_body", "This will install {app} {version} on this computer. Close {app} before continuing."),
            ("license_title", "License Agreement"),
            ("license_accept", "I accept the license agreement"),
            ("components_title", "Choose Components"),
            ("components_body", "Select the components to install."),
            ("dir_title", "Choose Install Folder"),
            ("dir_body", "{app} will be installed in the folder below."),
            ("dir_browse_title", "Select Folder"),
            ("installing_title", "Installing"),
            ("installing_body", "Please wait while {app} is installed."),
            ("done_title", "Installation Complete"),
            ("done_body", "{app} {version} was installed to {dir}."),
            ("back", "Back"),
            ("next", "Next"),
            ("install", "Install"),
            ("finish", "Finish"),
            ("cancel", "Cancel"),
            ("browse", "Browse..."),
            ("cancel_confirm_title", "Cancel setup?"),
            ("cancel_confirm_body", "Cancel now? Changes made so far will be rolled back."),
            ("error_title", "Setup did not finish"),
            ("error_body", "Setup failed and changes were rolled back."),
            ("launch_after_install", "Launch {app} after installation"),
            ("uninstall_title", "Uninstall {app}"),
            ("uninstall_body", "This will remove {app} {version} program files, shortcuts and registry entries."),
            ("uninstall", "Uninstall"),
            ("keep_user_data", "Keep user files in the install folder"),
            ("uninstalling_title", "Uninstalling"),
            ("uninstall_done_title", "Uninstall Complete"),
            ("uninstall_done_body", "{app} {version} has been uninstalled."),
            ("uninstall_failed_title", "Uninstall did not finish"),
            ("update_title", "Update {app}"),
            ("update_body", "{version} is installed; {new_version} is available. Only changed files are downloaded."),
            ("update", "Update now"),
            ("updating_title", "Updating"),
            ("update_done_title", "Update Complete"),
            ("update_done_body", "{app} has been updated to {new_version}."),
            ("update_failed_title", "Update did not finish"),
            ("update_notes", "View release notes"),
            ("existing_version", "{existing_version} is installed; it will be upgraded to {version}."),
            ("update_available_title", "Update available"),
            ("update_available_body", "{new_version} is available."),
            ("update_now", "Update now"),
            ("mandatory_update_body", "This update is mandatory."),
            ("scope_title", "Install Scope"),
            ("scope_user", "Install for me only"),
            ("scope_user_body", "Installs into your user account; no administrator rights needed."),
            ("scope_machine", "Install for all users"),
            ("scope_machine_body", "Installs into the system folder; administrator rights required."),
            ("repair_title", "Repair {app}"),
            ("repair_body", "Checks installed files and system integration, and restores anything missing or damaged."),
            ("repair", "Repair"),
            ("repairing_title", "Repairing"),
            ("repair_done_title", "Repair Complete"),
            ("reboot_required_body", "A restart is required to finish."),
            ("reboot_now", "Restart now"),
            ("reboot_later", "Restart later"),
            ("passive_installing", "Installing {app}..."),
            ("service_stage", "Configuring services"),
            ("firewall_stage", "Configuring firewall"),
            ("environment_stage", "Updating environment"),
            ("hook_stage", "Running setup steps"),
            ("unit_mb", "MB"),
            ("unit_gb", "GB"),
        ]
    };
    pairs.into_iter().map(|(k, v)| (k, v.to_string())).collect()
}

/// Pick the language table for `lang`: exact package table first,
/// then same-primary-language, then built-ins. Package values
/// override built-ins key by key; missing keys fall back per key
/// (built-in en-US for non-built-in languages).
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

/// Substitute `{new_version}` / `{existing_version}` placeholders.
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
                assert!(resolved.contains_key(*key), "{lang} missing {key}");
            }
        }
        assert_eq!(resolve(&BTreeMap::new(), "zh-CN")["next"], "下一步");
        assert_eq!(resolve(&BTreeMap::new(), "en-US")["next"], "Next");
        assert_eq!(resolve(&BTreeMap::new(), "fr-FR")["next"], "Next");
        assert_eq!(
            resolve(&BTreeMap::new(), "zh-CN")["scope_user"],
            "仅为我安装"
        );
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
        assert_eq!(resolve(&strings, "zh-TW")["welcome_title"], "装 {app} 吧");
        assert_eq!(
            fill(&resolved["welcome_title"], "Hello", "1.0", "C:\\X"),
            "装 Hello 吧"
        );
    }
}
