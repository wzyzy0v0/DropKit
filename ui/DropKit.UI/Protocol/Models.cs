using System;
using System.Collections.Generic;
using System.Text.Json;

namespace DropKit.UI.Protocol;

/// <summary>协议版本，见 docs/前端协议.md。protocol 是大版本号：
/// 大版本不同才断开；同大版本内只加字段/能力，不改已有语义，
/// 不认识的字段、消息 type、能力名一律忽略（见「能力协商与扩展点」）。</summary>
public static class ProtocolVersion
{
    public const int Current = 1;
}

/// <summary>
/// 本前端支持的能力，hello 时以 capabilities 数组声明给协调进程。
/// 双方只用交集里的能力：协调进程不声明 custom-pages 时前端不渲染
/// 自定义页；前端不认识的能力名直接忽略，不因对方版本新就断开。
/// 新增能力时在这里加名字，并在渲染/处理侧真正实现后再声明，
/// 不许先声明后实现（协调进程会按声明下发对应数据）。
/// </summary>
public static class FrontendCapabilities
{
    public const string License = "license";
    public const string Components = "components";
    public const string Shortcuts = "shortcuts";
    public const string CustomPages = "custom-pages";
    public const string Update = "update";
    public const string Scope = "scope";
    public const string Repair = "repair";
    public const string I18n = "i18n";
    public const string Passive = "passive";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        License,
        Components,
        Shortcuts,
        CustomPages,
        Update,
        Scope,
        Repair,
        I18n,
        Passive,
    };
}

/// <summary>init.app：应用名/版本/发布者。版本只来自打包配置，前端不写死。</summary>
public sealed class AppInfo
{
    public string Name { get; init; } = "";
    public string Version { get; init; } = "";
    public string Publisher { get; init; } = "";

    /// <summary>init.app.main_exe：主程序相对安装目录的路径（如 "App.exe"
    /// 或 "bin\App.exe"），完成页「完成后启动」用。可选字段，旧协调
    /// 进程不下发时为空字符串，完成页不显示启动勾选。</summary>
    public string MainExe { get; init; } = "";

    /// <summary>init.app.icon_path：协调进程解出的应用图标文件
    /// （配置 [app] icon），窗口/任务栏图标与头部图用。可选字段，
    /// 旧协调进程或无图标包为空字符串。</summary>
    public string IconPath { get; init; } = "";

    /// <summary>init.app.icon_display_path：高清显示图（最大帧 PNG，
    /// 无角标），头部大图标用。直接渲染 .ico 会被解码器挑小帧放大
    /// 而模糊；旧协调进程不下发时为空，回退 IconPath。</summary>
    public string IconDisplayPath { get; init; } = "";
}

/// <summary>init.update：更新模式的更新信息。</summary>
public sealed class UpdateInfo
{
    public string InstalledVersion { get; init; } = "";
    public string NewVersion { get; init; } = "";
    public string NotesUrl { get; init; } = "";
    public bool RunningApp { get; init; }
    public bool Mandatory { get; init; }
    public string Channel { get; init; } = "";
    public bool UpToDate => NewVersion.Length == 0 ||
        string.Equals(NewVersion, InstalledVersion, StringComparison.Ordinal);
}

/// <summary>init.components[]：一个可勾选组件。</summary>
public sealed class ComponentInfo
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Description { get; init; } = "";
    public bool Required { get; init; }
    public bool Default { get; init; }

    /// <summary>init.components[].size_bytes：该组件文件总大小（字节）。
    /// 可选字段，旧协调进程不下发时为 0，界面不显示大小、不编数字。</summary>
    public ulong SizeBytes { get; init; }
}

/// <summary>init.custom_pages[].options[]：勾选/单选页的一个选项。</summary>
public sealed class CustomPageOptionInfo
{
    public string Id { get; init; } = "";
    public string Label { get; init; } = "";
    public string Description { get; init; } = "";
    public bool Default { get; init; }
}

/// <summary>
/// init.custom_pages[]：一个自定义向导页（配置 [[ui.pages]]），
/// 在组件页之后、目录页之前依次插入。kind：info 纯文本、
/// text 单行输入、checkbox 多选、radio 单选；答案经
/// install.options.answers 回传（text/radio 为字符串，
/// checkbox 为选中选项 id 数组）。不认识的 kind 跳过该页。
/// </summary>
public sealed class CustomPageInfo
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string Body { get; init; } = "";
    public string Kind { get; init; } = "";
    public bool Required { get; init; }
    public string Placeholder { get; init; } = "";
    public string DefaultValue { get; init; } = "";
    public IReadOnlyList<CustomPageOptionInfo> Options { get; init; } =
        Array.Empty<CustomPageOptionInfo>();

    public bool IsSupportedKind =>
        Kind is "info" or "text" or "checkbox" or "radio";
}

/// <summary>
/// init 消息解析后的向导数据。解析刻意容错：字段缺失给空默认值，
/// 不认识的字段/能力/kind 忽略，不因协调进程版本新就崩；
/// 但 protocol 大版本严格校验（见 ProtocolClient）。
/// </summary>
public sealed class InitData
{
    public AppInfo App { get; init; } = new();
    public string LicenseText { get; init; } = "";
    public IReadOnlyList<ComponentInfo> Components { get; init; } = Array.Empty<ComponentInfo>();
    public string DefaultDir { get; init; } = "";

    /// <summary>init.install_size_bytes：全部装完的总占用（字节，含未
    /// 分配到组件的文件）。可选字段，旧协调进程不下发时为 0，
    /// 界面隐藏预计占用行。</summary>
    public ulong InstallSizeBytes { get; init; }

    /// <summary>init.min_progress_ms：进度页最短展示时长（毫秒），
    /// 只影响界面呈现（百分比平滑扫完、完成页延迟），不拖慢实际
    /// 安装。旧协调进程不下发时默认 3500；0 表示关闭。</summary>
    public int MinProgressMs { get; init; } = 3500;

    /// <summary>init.mode："install"（默认，旧协调进程不下发）或
    /// "uninstall"。卸载时向导走确认 -&gt; 进度 -&gt; 完成三步。</summary>
    public string Mode { get; init; } = "install";

    public bool IsUninstall =>
        string.Equals(Mode, "uninstall", StringComparison.OrdinalIgnoreCase);

    public bool IsUpdate =>
        string.Equals(Mode, "update", StringComparison.OrdinalIgnoreCase);

    public bool IsRepair =>
        string.Equals(Mode, "repair", StringComparison.OrdinalIgnoreCase);

    /// init.scope_policy: machine/user/both (empty from old coordinators).
    public string ScopePolicy { get; init; } = "";
    public string DefaultScope { get; init; } = "";
    public IReadOnlyList<string> ExistingScopes { get; init; } = Array.Empty<string>();
    public string MachineDir { get; init; } = "";
    public string UserDir { get; init; } = "";
    /// Resolved wizard language (BCP 47) and direction.
    public string Language { get; init; } = "";
    public bool Rtl { get; init; }
    /// Passive: progress only, auto-start, no finish page.
    public bool Passive { get; init; }

    /// <summary>init.existing_version：本机已装版本（安装模式），
    /// 空表示未装；DefaultDir 已指向旧安装目录。</summary>
    public string ExistingVersion { get; init; } = "";

    /// <summary>init.update：更新模式信息，其余模式为 null。</summary>
    public UpdateInfo? Update { get; init; }

    /// <summary>init.capabilities 原样保留（去重、保序，含不认识的名字）。
    /// 是否可用看 <see cref="HasNegotiatedCapability"/>，不认识的名字自然不在交集里。</summary>
    public IReadOnlyList<string> Capabilities { get; init; } = Array.Empty<string>();

    /// <summary>init 里是否带了合法的 capabilities 数组。旧协调进程不带此字段，
    /// 此时按旧行为工作（核心页照常显示；custom_pages 旧进程也不会下发）。
    /// 带了数组就以它为准：没声明的能力不用，哪怕数据字段同时下发了。</summary>
    public bool CapabilitiesDeclared { get; init; }

    /// <summary>init.custom_pages 原样保留（含不认识的 kind），渲染时再过滤。</summary>
    public IReadOnlyList<CustomPageInfo> CustomPages { get; init; } =
        Array.Empty<CustomPageInfo>();

    /// <summary>能力是否在双方交集里：本前端支持且协调进程在 init 里声明了。</summary>
    public bool HasNegotiatedCapability(string capability)
    {
        foreach (var supported in FrontendCapabilities.All)
        {
            if (!string.Equals(supported, capability, StringComparison.Ordinal))
            {
                continue;
            }

            foreach (var declared in Capabilities)
            {
                if (string.Equals(declared, capability, StringComparison.Ordinal))
                {
                    return true;
                }
            }

            return false;
        }

        return false;
    }

    /// <summary>init.strings 原样保留（可能是扁平键值，也可能按语言分段），
    /// 由 Strings 负责挑语言、补默认。</summary>
    public JsonElement? Strings { get; init; }

    public static InitData Parse(JsonElement root)
    {
        if (root.ValueKind != JsonValueKind.Object)
        {
            return new InitData();
        }

        var app = new AppInfo();
        if (root.TryGetProperty("app", out var appEl) && appEl.ValueKind == JsonValueKind.Object)
        {
            app = new AppInfo
            {
                Name = GetString(appEl, "name"),
                Version = GetString(appEl, "version"),
                Publisher = GetString(appEl, "publisher"),
                MainExe = GetString(appEl, "main_exe"),
                IconPath = GetString(appEl, "icon_path"),
                IconDisplayPath = GetString(appEl, "icon_display_path"),
            };
        }

        var components = new List<ComponentInfo>();
        if (root.TryGetProperty("components", out var compsEl)
            && compsEl.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in compsEl.EnumerateArray())
            {
                if (item.ValueKind != JsonValueKind.Object)
                {
                    continue;
                }

                var id = GetString(item, "id");
                if (string.IsNullOrWhiteSpace(id))
                {
                    continue;
                }

                components.Add(new ComponentInfo
                {
                    Id = id,
                    Title = GetString(item, "title"),
                    Description = GetString(item, "description"),
                    Required = GetBool(item, "required"),
                    Default = GetBool(item, "default"),
                    SizeBytes = GetUInt64(item, "size_bytes"),
                });
            }
        }

        JsonElement? strings = null;
        if (root.TryGetProperty("strings", out var stringsEl)
            && stringsEl.ValueKind == JsonValueKind.Object)
        {
            strings = stringsEl.Clone();
        }

        var (capabilities, capabilitiesDeclared) = ParseCapabilities(root);

        return new InitData
        {
            App = app,
            LicenseText = GetString(root, "license_text"),
            Components = components,
            DefaultDir = GetString(root, "default_dir"),
            InstallSizeBytes = GetUInt64(root, "install_size_bytes"),
            MinProgressMs = root.TryGetProperty("min_progress_ms", out var minEl)
                && minEl.ValueKind == JsonValueKind.Number
                && minEl.TryGetInt32(out var minMs)
                    ? Math.Clamp(minMs, 0, 30_000)
                    : 3500,
            Mode = GetString(root, "mode") is { Length: > 0 } mode ? mode : "install",
            ExistingVersion = GetString(root, "existing_version"),
            Update = ParseUpdate(root),
            ScopePolicy = GetString(root, "scope_policy"),
            DefaultScope = GetString(root, "default_scope"),
            ExistingScopes = ParseStringArray(root, "existing_scopes"),
            MachineDir = GetString(root, "machine_dir"),
            UserDir = GetString(root, "user_dir"),
            Language = GetString(root, "language"),
            Rtl = GetBool(root, "rtl"),
            Passive = GetBool(root, "passive"),
            Strings = strings,
            Capabilities = capabilities,
            CapabilitiesDeclared = capabilitiesDeclared,
            CustomPages = ParseCustomPages(root),
        };
    }

    private static UpdateInfo? ParseUpdate(JsonElement root)
    {
        if (!root.TryGetProperty("update", out var el) ||
            el.ValueKind != JsonValueKind.Object)
        {
            return null;
        }
        return new UpdateInfo
        {
            InstalledVersion = GetString(el, "installed_version"),
            NewVersion = GetString(el, "new_version"),
            NotesUrl = GetString(el, "notes_url"),
            RunningApp = GetBool(el, "running_app"),
            Mandatory = GetBool(el, "mandatory"),
            Channel = GetString(el, "channel"),
        };
    }

    /// <summary>capabilities 容错解析：不是数组视为未声明（旧协调进程）；
    /// 数组里非字符串/空白项跳过，重复项去重。不认识的名字保留原样，
    /// 交集判定（HasNegotiatedCapability）会自然把它们排除。</summary>
    private static (IReadOnlyList<string> Capabilities, bool Declared) ParseCapabilities(
        JsonElement root)
    {
        if (!root.TryGetProperty("capabilities", out var capsEl)
            || capsEl.ValueKind != JsonValueKind.Array)
        {
            return (Array.Empty<string>(), false);
        }

        var capabilities = new List<string>();
        foreach (var item in capsEl.EnumerateArray())
        {
            if (item.ValueKind != JsonValueKind.String)
            {
                continue;
            }

            var name = (item.GetString() ?? "").Trim();
            if (name.Length == 0 || capabilities.Contains(name))
            {
                continue;
            }

            capabilities.Add(name);
        }

        return (capabilities, true);
    }

    /// <summary>custom_pages 容错解析：不是数组/项不是对象就跳过；
    /// 字段缺失或类型不对给空字符串。不认识的 kind 保留，
    /// 由渲染侧跳过（IsSupportedKind），解析层不丢数据也不崩。</summary>
    private static IReadOnlyList<CustomPageInfo> ParseCustomPages(JsonElement root)
    {
        if (!root.TryGetProperty("custom_pages", out var pagesEl)
            || pagesEl.ValueKind != JsonValueKind.Array)
        {
            return Array.Empty<CustomPageInfo>();
        }

        var pages = new List<CustomPageInfo>();
        foreach (var item in pagesEl.EnumerateArray())
        {
            if (item.ValueKind != JsonValueKind.Object)
            {
                continue;
            }

            var options = new List<CustomPageOptionInfo>();
            if (item.TryGetProperty("options", out var optionsEl)
                && optionsEl.ValueKind == JsonValueKind.Array)
            {
                foreach (var option in optionsEl.EnumerateArray())
                {
                    if (option.ValueKind != JsonValueKind.Object)
                    {
                        continue;
                    }
                    var optionId = GetString(option, "id");
                    if (string.IsNullOrWhiteSpace(optionId))
                    {
                        continue;
                    }
                    options.Add(new CustomPageOptionInfo
                    {
                        Id = optionId,
                        Label = GetString(option, "label"),
                        Description = GetString(option, "description"),
                        Default = GetBool(option, "default"),
                    });
                }
            }

            pages.Add(new CustomPageInfo
            {
                Id = GetString(item, "id"),
                Title = GetString(item, "title"),
                Body = GetString(item, "body"),
                Kind = GetString(item, "kind").Trim().ToLowerInvariant(),
                Required = GetBool(item, "required"),
                Placeholder = GetString(item, "placeholder"),
                DefaultValue = GetString(item, "default_value"),
                Options = options,
            });
        }

        return pages;
    }

    private static IReadOnlyList<string> ParseStringArray(JsonElement root, string name)
    {
        if (!root.TryGetProperty(name, out var el) || el.ValueKind != JsonValueKind.Array)
        {
            return Array.Empty<string>();
        }
        var values = new List<string>();
        foreach (var item in el.EnumerateArray())
        {
            if (item.ValueKind == JsonValueKind.String && item.GetString() is { Length: > 0 } value)
            {
                values.Add(value);
            }
        }
        return values;
    }

    internal static string GetString(JsonElement obj, string name)
    {
        return obj.TryGetProperty(name, out var el) && el.ValueKind == JsonValueKind.String
            ? el.GetString() ?? ""
            : "";
    }

    internal static bool GetBool(JsonElement obj, string name)
    {
        return obj.TryGetProperty(name, out var el)
            && (el.ValueKind == JsonValueKind.True || el.ValueKind == JsonValueKind.False)
            && el.GetBoolean();
    }

    internal static int GetInt(JsonElement obj, string name, int fallback)
    {
        return obj.TryGetProperty(name, out var el)
            && el.ValueKind == JsonValueKind.Number
            && el.TryGetInt32(out var value)
            ? value
            : fallback;
    }

    /// <summary>可选 u64 字段容错解析：缺失、类型不对、负数都给 0
    ///（界面按「未知」隐藏对应大小，不编数字）。数字字符串也认，
    /// 协调进程将来若改序列化方式前端不至于丢数据。</summary>
    internal static ulong GetUInt64(JsonElement obj, string name)
    {
        if (!obj.TryGetProperty(name, out var el))
        {
            return 0;
        }

        if (el.ValueKind == JsonValueKind.Number && el.TryGetUInt64(out var value))
        {
            return value;
        }

        if (el.ValueKind == JsonValueKind.String
            && ulong.TryParse(el.GetString(), out var parsed))
        {
            return parsed;
        }

        return 0;
    }
}

/// <summary>用户确认安装时发给协调进程的选项（install.options）。</summary>
public sealed class InstallOptions
{
    public required string Dir { get; init; }
    public required IReadOnlyList<string> Components { get; init; }
    public bool DesktopShortcut { get; init; }
    public bool StartMenuShortcut { get; init; }

    /// <summary>自定义页答案，键为页 id；值是 string（text/radio）
    /// 或 string[]（checkbox 选中选项 id）。</summary>
    public IReadOnlyDictionary<string, object> Answers { get; init; } =
        new Dictionary<string, object>();

    /// Chosen install scope ("user"/"machine"); empty = coordinator default.
    public string Scope { get; init; } = "";
}
