using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text.Json;
using DropKit.UI.Protocol;

namespace DropKit.UI;

/// <summary>
/// 向导文案。来源优先级：init.strings（协调进程下发）&gt; 内置中英默认。
/// 语言按系统 UI 语言选：中文走 zh，其余走 en。
///
/// 协议键表（docs/前端协议.md 定版）：welcome_title、welcome_body、
/// license_title、components_title、dir_title、installing_title、
/// done_title、done_body、back、next、install、finish、cancel、browse。
/// 其余键（agree、desktop_shortcut 等）是前端内部文案，init.strings
/// 里若给了同名键也会覆盖，方便打包方统一改词。
///
/// init.strings 两种形状都认：
///   扁平：{"welcome_title": "...", ...}
///   分段：{"zh-CN": {...}, "en-US": {...}}（与配置 [strings.&lt;lang&gt;] 对应）
/// 文案里可用 {app}、{version}、{publisher}、{dir} 占位，运行时替换。
/// </summary>
public sealed class Strings
{
    private readonly Dictionary<string, string> _values;
    private readonly bool _isChinese;
    private readonly string _newVersion;
    private readonly string _existingVersion;

    private Strings(Dictionary<string, string> values, bool isChinese,
        string newVersion = "", string existingVersion = "")
    {
        _values = values;
        _isChinese = isChinese;
        _newVersion = newVersion;
        _existingVersion = existingVersion;
    }

    public bool IsChinese => _isChinese;

    public static Strings Create(InitData? init)
    {
        var language = init?.Language ?? "";
        var isChinese = language.Length > 0
            ? language.StartsWith("zh", StringComparison.OrdinalIgnoreCase)
            : string.Equals(
                CultureInfo.CurrentUICulture.TwoLetterISOLanguageName,
                "zh",
                StringComparison.OrdinalIgnoreCase);

        var values = new Dictionary<string, string>(
            isChinese ? ChineseDefaults : EnglishDefaults,
            StringComparer.Ordinal);

        if (init?.Strings is { } stringsEl)
        {
            foreach (var (key, value) in ExtractOverrides(stringsEl, isChinese, language))
            {
                if (!string.IsNullOrWhiteSpace(value))
                {
                    values[key] = value;
                }
            }
        }

        return new Strings(values, isChinese,
            init?.Update?.NewVersion ?? "", init?.ExistingVersion ?? "");
    }

    /// <summary>取文案并替换占位符。未知键返回键名本身，便于发现漏配。</summary>
    public string Get(string key, AppInfo? app = null, string? dir = null)
    {
        if (!_values.TryGetValue(key, out var text))
        {
            return key;
        }

        if (app is not null)
        {
            text = text
                .Replace("{app}", app.Name, StringComparison.Ordinal)
                .Replace("{version}", app.Version, StringComparison.Ordinal)
                .Replace("{publisher}", app.Publisher, StringComparison.Ordinal);
        }

        if (dir is not null)
        {
            text = text.Replace("{dir}", dir, StringComparison.Ordinal);
        }

        text = text
            .Replace("{new_version}", _newVersion, StringComparison.Ordinal)
            .Replace("{existing_version}", _existingVersion, StringComparison.Ordinal);

        return text;
    }

    private static IEnumerable<KeyValuePair<string, string>> ExtractOverrides(
        JsonElement stringsEl, bool isChinese, string language = "")
    {
        // 先判断形状：只要有一个值是对象，就按分段处理，挑匹配语言那段；
        // 挑不到就退到另一段（打包方只配一种语言时也别把文案全丢了）。
        JsonElement? section = null;
        var hasSection = false;
        foreach (var prop in stringsEl.EnumerateObject())
        {
            if (prop.Value.ValueKind == JsonValueKind.Object)
            {
                hasSection = true;
                if (language.Length > 0
                    && string.Equals(prop.Name, language, StringComparison.OrdinalIgnoreCase))
                {
                    section = prop.Value;
                    break;
                }
                if (IsMatchingLanguage(prop.Name, isChinese))
                {
                    section ??= prop.Value;
                }

                section ??= prop.Value;
            }
        }

        var source = hasSection && section is not null ? section.Value : stringsEl;
        foreach (var prop in source.EnumerateObject())
        {
            if (prop.Value.ValueKind == JsonValueKind.String)
            {
                yield return new KeyValuePair<string, string>(
                    prop.Name, prop.Value.GetString() ?? "");
            }
        }
    }

    private static bool IsMatchingLanguage(string sectionName, bool isChinese)
    {
        var name = sectionName.Trim().ToLowerInvariant().Replace('_', '-');
        return isChinese
            ? name.StartsWith("zh", StringComparison.Ordinal)
            : name.StartsWith("en", StringComparison.Ordinal);
    }

    private static readonly Dictionary<string, string> ChineseDefaults = new()
    {
        // 协议定版键
        ["welcome_title"] = "欢迎安装 {app}",
        ["welcome_body"] = "将把 {app} {version} 安装到这台电脑。安装前请关闭正在运行的 {app}。",
        ["license_title"] = "许可协议",
        ["components_title"] = "选择组件",
        ["dir_title"] = "安装位置",
        ["installing_title"] = "正在安装 {app}",
        ["done_title"] = "安装完成",
        ["done_body"] = "{app} 已安装完成。",
        ["back"] = "上一步",
        ["next"] = "下一步",
        ["install"] = "安装",
        ["finish"] = "完成",
        ["cancel"] = "取消",
        ["browse"] = "浏览",
        ["uninstall_title"] = "卸载 {app}",
        ["uninstall_body"] = "将删除 {app} {version} 的程序文件、快捷方式和注册表项。",
        ["uninstall"] = "卸载",
        ["keep_user_data"] = "保留安装目录中的用户文件",
        ["uninstalling_title"] = "正在卸载 {app}",
        ["uninstall_done_title"] = "卸载完成",
        ["uninstall_done_body"] = "{app} {version} 已卸载。",
        ["uninstall_failed_title"] = "卸载未完成",
        ["update_title"] = "更新 {app}",
        ["update_body"] = "已安装 {version}，新版本 {new_version} 可用。更新只下载改动的文件。",
        ["update"] = "立即更新",
        ["updating_title"] = "正在更新 {app}",
        ["update_done_title"] = "更新完成",
        ["update_done_body"] = "{app} 已更新到 {new_version}。",
        ["update_failed_title"] = "更新未完成",
        ["update_notes"] = "查看更新说明",
        ["existing_version"] = "已安装 {existing_version}，将升级到 {version}。",
        ["license_accept"] = "我接受许可协议",
        ["components_body"] = "选择要安装的组件。",
        ["dir_body"] = "{app} 将安装到以下文件夹。",
        ["dir_browse_title"] = "选择文件夹",
        ["installing_body"] = "请稍候，正在安装 {app}。",
        ["cancel_confirm_title"] = "取消安装？",
        ["cancel_confirm_body"] = "确定要取消吗？已写入的内容将被回滚。",
        ["launch_after_install"] = "安装后启动 {app}",
        ["update_available_title"] = "有可用更新",
        ["update_available_body"] = "{new_version} 可用。",
        ["update_now"] = "现在更新",
        ["mandatory_update_body"] = "此更新为必须更新，安装后才能继续使用。",
        ["scope_title"] = "安装范围",
        ["scope_user"] = "仅为我安装",
        ["scope_user_body"] = "安装到当前用户账户，无需管理员权限。",
        ["scope_machine"] = "为所有用户安装",
        ["scope_machine_body"] = "安装到系统目录，需要管理员权限。",
        ["repair_title"] = "修复 {app}",
        ["repair_body"] = "将检查已安装文件与系统集成，并恢复缺失或损坏的内容。",
        ["repair"] = "修复",
        ["repairing_title"] = "正在修复",
        ["repair_done_title"] = "修复完成",
        ["reboot_required_body"] = "需要重新启动电脑才能完成。",
        ["reboot_now"] = "立即重新启动",
        ["reboot_later"] = "稍后重新启动",
        ["passive_installing"] = "正在安装 {app}…",
        ["service_stage"] = "正在配置服务",
        ["firewall_stage"] = "正在配置防火墙",
        ["environment_stage"] = "正在更新环境变量",
        ["hook_stage"] = "正在运行安装步骤",
        ["unit_mb"] = "MB",
        ["unit_gb"] = "GB",
        // 前端内部键
        ["window_title_suffix"] = "安装程序",
        ["uninstall_window_suffix"] = "卸载程序",
        ["uninstalling_hint"] = "请不要关闭窗口。",
        ["uninstall_error_body"] = "部分内容未能删除。",
        ["info_install_dir"] = "安装目录",
        ["step_uninstall_confirm"] = "确认",
        ["step_uninstall"] = "卸载",
        ["step_update_confirm"] = "确认",
        ["step_update"] = "更新",
        ["update_window_suffix"] = "更新程序",
        ["repair_window_suffix"] = "修复程序",
        ["step_repair_confirm"] = "确认",
        ["step_repair"] = "修复",
        ["repairing_hint"] = "请不要关闭窗口。",
        ["log_label_repair"] = "修复日志",
        ["repair_failed_title"] = "修复未完成",
        ["repair_error_body"] = "修复失败，已回滚。",
        ["repair_done_body"] = "{app} 已修复。",
        ["updating_hint"] = "请不要关闭窗口。",
        ["update_error_body"] = "更新失败，已回滚。",
        ["log_label_update"] = "更新日志",
        ["update_up_to_date"] = "已是最新版本 {version}。",
        ["update_running"] = "更新前请先关闭正在运行的应用。",
        ["info_installed_version"] = "已安装版本",
        ["info_new_version"] = "新版本",
        ["powered_by"] = "安装程序由 DropKit 驱动",
        ["license_empty"] = "此安装包未提供许可协议文本。",
        ["agree"] = "我已阅读并同意上述许可协议",
        ["component_required"] = "必需",
        ["dir_label"] = "安装目录",
        ["dir_invalid"] = "请输入有效的绝对路径，例如 C:\\Program Files\\{app}。",
        ["desktop_shortcut"] = "创建桌面快捷方式",
        ["start_menu_shortcut"] = "创建开始菜单快捷方式",
        ["installing_hint"] = "请不要关闭窗口。",
        ["error_title"] = "安装未完成",
        ["error_body"] = "安装失败，已回滚。",
        ["error_code"] = "退出码 {code}",
        ["close"] = "关闭",
        ["preview_banner"] = "预览模式，不会安装任何文件。",
        ["preview_done_body"] = "预览结束，未写入任何文件。",
        ["connecting"] = "正在连接安装协调进程",
        ["connect_failed_title"] = "无法连接安装协调进程",
        ["connect_failed_body"] = "关闭本窗口后重新运行安装包。",
        ["protocol_mismatch_title"] = "协议版本不匹配",
        ["protocol_mismatch_body"] = "协议版本不一致，已停止安装。",
        ["connection_lost_title"] = "与协调进程的连接已断开",
        ["connection_lost_body"] = "安装结果未知，请重新运行安装包确认。",
        ["fatal_title"] = "界面出现错误",
        ["restart_required"] = "需要重启电脑后才算完成。",
        ["components_empty"] = "没有可选组件。",
        ["publisher_label"] = "发布者 {publisher}",
        ["version_label"] = "版本 {version}",
        // 步骤栏（与向导页一一对应，自定义页映射到组件步）
        ["step_welcome"] = "欢迎",
        ["step_license"] = "许可协议",
        ["step_components"] = "组件",
        ["step_directory"] = "安装目录",
        ["step_install"] = "安装",
        ["step_done"] = "完成",
        // 欢迎页信息卡与安装说明
        ["info_version"] = "版本",
        ["info_publisher"] = "发布者",
        ["info_size"] = "预计占用",
        ["info_dir"] = "默认安装目录",
        // 占用汇总（{size} 由界面格式化后替换，与 error_code 的 {code} 同理）
        ["selected_size"] = "已选占用 {size}",
        ["selected_size_components_only"] = "（仅统计组件大小）",
        // 目录页
        ["shortcuts_title"] = "快捷方式",
        // 进度页与完成页
        ["log_label"] = "安装日志",
        ["log_label_uninstall"] = "卸载日志",
        ["result_dir_label"] = "安装目录",
        ["launch_after"] = "完成后启动 {app}",
    };

    private static readonly Dictionary<string, string> EnglishDefaults = new()
    {
        // 协议定版键
        ["welcome_title"] = "Welcome to {app} Setup",
        ["welcome_body"] = "This will install {app} {version} on this computer. Close {app} before continuing.",
        ["license_title"] = "License Agreement",
        ["components_title"] = "Choose Components",
        ["dir_title"] = "Install Location",
        ["installing_title"] = "Installing {app}",
        ["done_title"] = "Installation Complete",
        ["done_body"] = "{app} has been installed.",
        ["back"] = "Back",
        ["next"] = "Next",
        ["install"] = "Install",
        ["finish"] = "Finish",
        ["cancel"] = "Cancel",
        ["browse"] = "Browse",
        ["uninstall_title"] = "Uninstall {app}",
        ["uninstall_body"] = "This will remove {app} {version} program files, shortcuts and registry entries.",
        ["uninstall"] = "Uninstall",
        ["keep_user_data"] = "Keep user files in the install folder",
        ["uninstalling_title"] = "Uninstalling {app}",
        ["uninstall_done_title"] = "Uninstall Complete",
        ["uninstall_done_body"] = "{app} {version} has been uninstalled.",
        ["uninstall_failed_title"] = "Uninstall Did Not Complete",
        ["update_title"] = "Update {app}",
        ["update_body"] = "{version} is installed; {new_version} is available. Only changed files are downloaded.",
        ["update"] = "Update now",
        ["updating_title"] = "Updating {app}",
        ["update_done_title"] = "Update Complete",
        ["update_done_body"] = "{app} has been updated to {new_version}.",
        ["update_failed_title"] = "Update Did Not Complete",
        ["update_notes"] = "View release notes",
        ["existing_version"] = "{existing_version} is installed; it will be upgraded to {version}.",
        // 前端内部键
        ["window_title_suffix"] = "Setup",
        ["uninstall_window_suffix"] = "Uninstall",
        ["uninstalling_hint"] = "Do not close this window.",
        ["uninstall_error_body"] = "Some items could not be removed.",
        ["info_install_dir"] = "Install folder",
        ["step_uninstall_confirm"] = "Confirm",
        ["step_uninstall"] = "Uninstall",
        ["step_update_confirm"] = "Confirm",
        ["step_update"] = "Update",
        ["update_window_suffix"] = "Update",
        ["updating_hint"] = "Do not close this window.",
        ["update_error_body"] = "Update failed and was rolled back.",
        ["log_label_update"] = "Update log",
        ["update_up_to_date"] = "{version} is already the latest version.",
        ["update_running"] = "Close the running app before updating.",
        ["info_installed_version"] = "Installed",
        ["info_new_version"] = "New version",
        ["powered_by"] = "Powered by DropKit",
        ["license_empty"] = "This package does not include a license text.",
        ["agree"] = "I have read and agree to the license agreement",
        ["component_required"] = "Required",
        ["dir_label"] = "Install folder",
        ["dir_invalid"] = "Enter a valid absolute path, for example C:\\Program Files\\{app}.",
        ["desktop_shortcut"] = "Create a desktop shortcut",
        ["start_menu_shortcut"] = "Create a Start menu shortcut",
        ["installing_hint"] = "Do not close this window.",
        ["error_title"] = "Installation Did Not Complete",
        ["error_body"] = "Installation failed and was rolled back.",
        ["error_code"] = "Exit code {code}",
        ["close"] = "Close",
        ["preview_banner"] = "Preview mode. Nothing will be installed.",
        ["preview_done_body"] = "Preview finished. No files were written.",
        ["connecting"] = "Connecting to the setup coordinator",
        ["connect_failed_title"] = "Cannot Connect to the Setup Coordinator",
        ["connect_failed_body"] = "Close this window and run the installer again.",
        ["protocol_mismatch_title"] = "Protocol Version Mismatch",
        ["protocol_mismatch_body"] = "Protocol versions do not match. Installation has stopped.",
        ["connection_lost_title"] = "Connection to the Coordinator Was Lost",
        ["connection_lost_body"] = "The installation result is unknown. Run the installer again to check.",
        ["fatal_title"] = "Interface Error",
        ["restart_required"] = "Restart the computer to finish.",
        ["components_empty"] = "No optional components.",
        ["publisher_label"] = "Publisher {publisher}",
        ["version_label"] = "Version {version}",
        // Step rail (one entry per wizard page; custom pages map to Components)
        ["step_welcome"] = "Welcome",
        ["step_license"] = "License",
        ["step_components"] = "Components",
        ["step_directory"] = "Location",
        ["step_install"] = "Install",
        ["step_done"] = "Done",
        // Welcome info card and notes
        ["info_version"] = "Version",
        ["info_publisher"] = "Publisher",
        ["info_size"] = "Estimated size",
        ["info_dir"] = "Default install folder",
        // Selected-size summary ({size} is replaced by the UI after formatting,
        // same as {code} in error_code)
        ["selected_size"] = "Selected size: {size}",
        ["selected_size_components_only"] = "(components only)",
        // Directory page
        ["shortcuts_title"] = "Shortcuts",
        // Progress and result pages
        ["log_label"] = "Installation log",
        ["log_label_uninstall"] = "Uninstall log",
        ["result_dir_label"] = "Install folder",
        ["launch_after"] = "Launch {app} when finished",
    };
}
