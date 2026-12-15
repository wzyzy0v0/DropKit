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

    private Strings(Dictionary<string, string> values, bool isChinese)
    {
        _values = values;
        _isChinese = isChinese;
    }

    public bool IsChinese => _isChinese;

    public static Strings Create(InitData? init)
    {
        var isChinese = string.Equals(
            CultureInfo.CurrentUICulture.TwoLetterISOLanguageName,
            "zh",
            StringComparison.OrdinalIgnoreCase);

        var values = new Dictionary<string, string>(
            isChinese ? ChineseDefaults : EnglishDefaults,
            StringComparer.Ordinal);

        if (init?.Strings is { } stringsEl)
        {
            foreach (var (key, value) in ExtractOverrides(stringsEl, isChinese))
            {
                if (!string.IsNullOrWhiteSpace(value))
                {
                    values[key] = value;
                }
            }
        }

        return new Strings(values, isChinese);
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

        return text;
    }

    private static IEnumerable<KeyValuePair<string, string>> ExtractOverrides(
        JsonElement stringsEl, bool isChinese)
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
                if (IsMatchingLanguage(prop.Name, isChinese))
                {
                    section = prop.Value;
                    break;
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
        ["welcome_body"] = "安装向导将把 {app} {version} 安装到这台电脑。继续之前建议关闭正在运行的 {app}，避免文件被占用。",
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
        ["uninstall_body"] = "将从这台电脑删除 {app} {version} 的程序文件、快捷方式和注册表项。点击「卸载」继续。",
        ["uninstall"] = "卸载",
        ["keep_user_data"] = "保留安装目录中的用户文件",
        ["uninstalling_title"] = "正在卸载 {app}",
        ["uninstall_done_title"] = "卸载完成",
        ["uninstall_done_body"] = "{app} {version} 已卸载，程序文件、快捷方式与注册表项已清除，不留残留。",
        ["uninstall_failed_title"] = "卸载未完成",
        // 前端内部键
        ["window_title_suffix"] = "安装程序",
        ["uninstall_window_suffix"] = "卸载程序",
        ["keep_user_data_hint"] = "勾选后只删除程序文件，安装目录里你自己的文件会保留；不勾选则整个安装目录一并删除。",
        ["uninstalling_hint"] = "卸载进行中，请不要关闭窗口。",
        ["uninstall_error_body"] = "卸载过程中出现问题，部分内容可能未能删除。",
        ["info_install_dir"] = "安装目录",
        ["step_uninstall_confirm"] = "确认",
        ["step_uninstall"] = "卸载",
        ["powered_by"] = "安装程序由 DropKit 驱动",
        ["license_body_hint"] = "请阅读以下许可协议，勾选同意后继续。",
        ["license_empty"] = "此安装包未提供许可协议文本。",
        ["agree"] = "我已阅读并同意上述许可协议",
        ["components_hint"] = "勾选要安装的组件。必需组件无法取消。",
        ["component_required"] = "必需",
        ["dir_hint"] = "选择 {app} 的安装目录。",
        ["dir_label"] = "安装目录",
        ["dir_invalid"] = "请输入有效的绝对路径，例如 C:\\Program Files\\{app}。",
        ["desktop_shortcut"] = "创建桌面快捷方式",
        ["start_menu_shortcut"] = "创建开始菜单快捷方式",
        ["installing_hint"] = "安装进行中，请不要关闭窗口。安装要么完整完成，要么自动回滚到安装前状态。",
        ["error_title"] = "安装未完成",
        ["error_body"] = "安装过程中出现问题，已回滚到安装前状态。",
        ["error_code"] = "退出码 {code}",
        ["close"] = "关闭",
        ["preview_banner"] = "预览模式：未连接安装协调进程，本次不会真正安装任何文件。",
        ["preview_done_body"] = "预览结束。未连接协调进程，没有文件被写入磁盘。",
        ["connecting"] = "正在连接安装协调进程",
        ["connect_failed_title"] = "无法连接安装协调进程",
        ["connect_failed_body"] = "前端没能连上协调进程的命名管道。可以关闭本窗口后重新运行安装包；若反复出现，说明安装包的界面组件已损坏。",
        ["protocol_mismatch_title"] = "协议版本不匹配",
        ["protocol_mismatch_body"] = "协调进程与前端的协议版本不一致，已停止安装。请使用同一安装包内的组件，不要混用不同版本的安装包。",
        ["connection_lost_title"] = "与协调进程的连接已断开",
        ["connection_lost_body"] = "安装结果未知。请重新运行安装包确认状态；已写入的文件由协调进程的事务日志负责回滚或续装判定。",
        ["fatal_title"] = "界面出现错误",
        ["restart_required"] = "需要重启电脑后才算完成。",
        ["components_empty"] = "此安装包没有可选组件，直接继续即可。",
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
        ["notes_title"] = "安装说明",
        ["note_admin"] = "需要管理员权限，确认安装时系统会弹出授权窗口。",
        ["note_rollback"] = "安装失败会自动回滚，不会留下装了一半的文件。",
        ["note_uninstall"] = "之后可在系统设置的应用列表中卸载。",
        // 占用汇总（{size} 由界面格式化后替换，与 error_code 的 {code} 同理）
        ["selected_size"] = "已选占用 {size}",
        ["selected_size_components_only"] = "（仅统计组件大小）",
        // 目录页
        ["admin_hint"] = "安装到系统目录需要管理员权限，确认安装时会弹出系统授权窗口。",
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
        ["welcome_body"] = "This wizard will install {app} {version} on this computer. Close {app} before continuing so its files are not in use.",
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
        ["uninstall_body"] = "This will remove {app} {version} program files, shortcuts and registry entries from this computer. Choose Uninstall to continue.",
        ["uninstall"] = "Uninstall",
        ["keep_user_data"] = "Keep user files in the install folder",
        ["uninstalling_title"] = "Uninstalling {app}",
        ["uninstall_done_title"] = "Uninstall Complete",
        ["uninstall_done_body"] = "{app} {version} has been uninstalled. Program files, shortcuts and registry entries are removed with nothing left behind.",
        ["uninstall_failed_title"] = "Uninstall Did Not Complete",
        // 前端内部键
        ["window_title_suffix"] = "Setup",
        ["uninstall_window_suffix"] = "Uninstall",
        ["keep_user_data_hint"] = "When selected, only program files are removed and your own files in the install folder stay. Otherwise the whole install folder is deleted.",
        ["uninstalling_hint"] = "Uninstall is in progress. Do not close this window.",
        ["uninstall_error_body"] = "Something went wrong during uninstall. Some items may not have been removed.",
        ["info_install_dir"] = "Install folder",
        ["step_uninstall_confirm"] = "Confirm",
        ["step_uninstall"] = "Uninstall",
        ["powered_by"] = "Powered by DropKit",
        ["license_body_hint"] = "Read the license agreement below, then select the check box to continue.",
        ["license_empty"] = "This package does not include a license text.",
        ["agree"] = "I have read and agree to the license agreement",
        ["components_hint"] = "Select the components to install. Required components cannot be cleared.",
        ["component_required"] = "Required",
        ["dir_hint"] = "Choose where {app} will be installed.",
        ["dir_label"] = "Install folder",
        ["dir_invalid"] = "Enter a valid absolute path, for example C:\\Program Files\\{app}.",
        ["desktop_shortcut"] = "Create a desktop shortcut",
        ["start_menu_shortcut"] = "Create a Start menu shortcut",
        ["installing_hint"] = "Installation is in progress. Do not close this window. The install either completes in full or rolls back to the previous state.",
        ["error_title"] = "Installation Did Not Complete",
        ["error_body"] = "Something went wrong during installation. Changes have been rolled back.",
        ["error_code"] = "Exit code {code}",
        ["close"] = "Close",
        ["preview_banner"] = "Preview mode: not connected to the setup coordinator. Nothing will be installed.",
        ["preview_done_body"] = "Preview finished. No coordinator was connected and no files were written.",
        ["connecting"] = "Connecting to the setup coordinator",
        ["connect_failed_title"] = "Cannot Connect to the Setup Coordinator",
        ["connect_failed_body"] = "The interface could not connect to the coordinator pipe. Close this window and run the installer again. If this keeps happening, the interface files in the package are damaged.",
        ["protocol_mismatch_title"] = "Protocol Version Mismatch",
        ["protocol_mismatch_body"] = "The coordinator and the interface use different protocol versions, so installation has stopped. Use the components from a single installer package.",
        ["connection_lost_title"] = "Connection to the Coordinator Was Lost",
        ["connection_lost_body"] = "The installation result is unknown. Run the installer again to check the state; the coordinator transaction journal decides rollback or completion for files already written.",
        ["fatal_title"] = "Interface Error",
        ["restart_required"] = "Restart the computer to finish.",
        ["components_empty"] = "This package has no optional components. Continue to the next step.",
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
        ["notes_title"] = "Before you install",
        ["note_admin"] = "Administrator permission is required. Windows will ask for approval when installation starts.",
        ["note_rollback"] = "If installation fails, changes roll back automatically and no partial install is left behind.",
        ["note_uninstall"] = "You can uninstall later from the app list in Windows Settings.",
        // Selected-size summary ({size} is replaced by the UI after formatting,
        // same as {code} in error_code)
        ["selected_size"] = "Selected size: {size}",
        ["selected_size_components_only"] = "(components only)",
        // Directory page
        ["admin_hint"] = "Installing to a system folder requires administrator permission. Windows will ask for approval when installation starts.",
        ["shortcuts_title"] = "Shortcuts",
        // Progress and result pages
        ["log_label"] = "Installation log",
        ["log_label_uninstall"] = "Uninstall log",
        ["result_dir_label"] = "Install folder",
        ["launch_after"] = "Launch {app} when finished",
    };
}
