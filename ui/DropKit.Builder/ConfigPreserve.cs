using System;
using System.Collections.Generic;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;

namespace DropKit.Builder;

/// <summary>
/// 图形打包器重新保存配置时保留未建模内容：打开已有 TOML 后再保存，
/// 界面没有对应字段的段落（如 [[ui.pages]] 自定义页、[extensions]、
/// [strings.*]、[signing]、[[environment]] / [[services]] /
/// [[firewall_rules]] / [[hooks]]、[winget]、自定义 [[components]] / [[dependencies]]）
/// 逐字保留，不因往返保存丢失。界面已建模段落里未建模的键（如
/// [ui] min_progress_ms、[update] enabled、[[files]] 的额外键）
/// 合并回生成的对应段落。用户在界面里删掉的文件/取消勾选的
/// 依赖与快捷方式不保留（那是明确的删除动作）。
///
/// 纯文本处理、无界面依赖，可单独编译做往返断言测试。
/// </summary>
public static class ConfigPreserve
{
    private sealed class Section
    {
        public required string Header;          // 规范化表头，如 "[app]" / "[[files]]"
        public required List<string> Lines;     // 含表头行在内的原文行
        public string Identity = "";            // 数组段的身份键值（id/dest/location…）
    }

    // 界面建模的单表段及其建模键；段内其余键行保留合并。
    private static readonly Dictionary<string, string[]> ModeledSingleKeys = new()
    {
        ["[app]"] = new[]
        {
            "name", "version", "publisher", "id", "install_dir",
            "main_exe", "icon", "installer_icon", "uninstaller_icon",
            "scope", "default_scope", "arch",
        },
        ["[ui]"] = new[] { "mode", "license" },
        ["[update]"] = new[] { "feed_url", "channel", "public_key", "require_signature" },
        ["[autostart]"] = new[] { "enabled", "name", "target" },
    };

    // 界面建模的数组段：身份键 + 建模键。
    private static readonly Dictionary<string, (string IdentityKey, string[] Keys)>
        ModeledArrayKeys = new()
        {
            ["[[components]]"] = ("id",
                new[] { "id", "title", "required", "default", "depends_on" }),
            ["[[files]]"] = ("dest",
                new[] { "source", "dest", "component" }),
            ["[[shortcuts]]"] = ("location",
                new[] { "name", "target", "location" }),
            ["[[associations]]"] = ("extension",
                new[] { "extension", "prog_id", "description" }),
            ["[[protocols]]"] = ("scheme",
                new[] { "scheme", "description" }),
            ["[[dependencies]]"] = ("id",
                new[] { "id", "name", "kind", "min_version", "action" }),
        };

    // 界面能代表的数组段实例身份；不在此列的实例整段保留
    // （如自定义组件、自定义依赖、非常规快捷方式位置）。
    // [[files]] 不在此列：文件在界面里删掉就是删掉。
    private static readonly Dictionary<string, string[]> RepresentableIds = new()
    {
        ["[[components]]"] = new[] { "core", "docs" },
        ["[[shortcuts]]"] = new[] { "desktop", "start_menu" },
        ["[[dependencies]]"] = new[]
        {
            "windows-app-runtime", "dotnet", "webview2", "vcredist",
        },
    };

    /// <summary>
    /// 把 original 里未建模的内容合并进 generated（界面生成的新
    /// 配置）。original 为空时原样返回 generated。
    /// </summary>
    public static string Merge(string generated, string? original)
    {
        if (string.IsNullOrWhiteSpace(original))
        {
            return generated;
        }

        var genSections = Split(generated);
        var origSections = Split(original);
        var appended = new List<Section>();
        var associationCount = 0;
        var protocolCount = 0;

        foreach (var section in origSections)
        {
            if (section.Header.Length == 0)
            {
                // 表头之前的顶层键：schema_version 由界面生成，
                // 其余顶层键保留到文件头。
                var extra = section.Lines
                    .Where(line => KeyOf(line) is { } key && key != "schema_version")
                    .ToList();
                if (extra.Count > 0 && genSections.Count > 0)
                {
                    genSections[0].Lines.InsertRange(0, extra);
                }
                continue;
            }

            if (ModeledSingleKeys.TryGetValue(section.Header, out var modeledKeys))
            {
                var extra = ExtraLines(section, modeledKeys);
                if (extra.Count == 0)
                {
                    continue;
                }
                var target = genSections.FirstOrDefault(s => s.Header == section.Header);
                if (target is not null)
                {
                    target.Lines.AddRange(extra);
                }
                else
                {
                    // 生成配置里没有该段（如清掉 feed 后 [update]
                    // 消失）：只带未建模键把段落补回。
                    appended.Add(new Section
                    {
                        Header = section.Header,
                        Lines = new List<string> { section.Lines[0] }.Concat(extra).ToList(),
                    });
                }
                continue;
            }

            if (ModeledArrayKeys.TryGetValue(section.Header, out var arraySpec))
            {
                // 关联/协议界面只建模第一个，其余整段保留。
                if (section.Header == "[[associations]]" && ++associationCount > 1 ||
                    section.Header == "[[protocols]]" && ++protocolCount > 1)
                {
                    appended.Add(section);
                    continue;
                }
                var target = genSections.FirstOrDefault(s =>
                    s.Header == section.Header &&
                    string.Equals(s.Identity, section.Identity,
                        StringComparison.OrdinalIgnoreCase));
                if (target is not null)
                {
                    target.Lines.AddRange(ExtraLines(section, arraySpec.Keys));
                    continue;
                }
                // 生成配置里没有对应实例：界面代表不了的整段
                // 保留；界面能代表但用户取消/删掉的不保留。
                if (RepresentableIds.TryGetValue(section.Header, out var ids) &&
                    !ids.Contains(section.Identity, StringComparer.OrdinalIgnoreCase))
                {
                    appended.Add(section);
                }
                continue;
            }

            // 未建模段落（[[ui.pages]]、[extensions]、[strings.*]、
            // [signing] 等）整段逐字保留。
            appended.Add(section);
        }

        var sb = new StringBuilder();
        foreach (var section in genSections.Concat(appended))
        {
            foreach (var line in section.Lines)
            {
                sb.AppendLine(line);
            }
        }
        return sb.ToString();
    }

    /// <summary>段内未建模的键行（含其上方紧邻的注释行）。</summary>
    private static List<string> ExtraLines(Section section, string[] modeledKeys)
    {
        var extra = new List<string>();
        var pendingComments = new List<string>();
        foreach (var line in section.Lines.Skip(1))
        {
            var trimmed = line.Trim();
            if (trimmed.StartsWith('#'))
            {
                pendingComments.Add(line);
                continue;
            }
            var key = KeyOf(line);
            if (key is not null && !modeledKeys.Contains(key))
            {
                extra.AddRange(pendingComments);
                extra.Add(line);
            }
            pendingComments.Clear();
        }
        return extra;
    }

    private static string? KeyOf(string line)
    {
        var match = Regex.Match(line, @"^\s*([A-Za-z0-9_-]+)\s*=");
        return match.Success ? match.Groups[1].Value : null;
    }

    private static string ValueOf(Section section, string key)
    {
        foreach (var line in section.Lines.Skip(1))
        {
            var match = Regex.Match(line,
                $@"^\s*{Regex.Escape(key)}\s*=\s*""([^""]*)""");
            if (match.Success)
            {
                return match.Groups[1].Value;
            }
        }
        return "";
    }

    /// <summary>按表头切分 TOML；多行字符串内的表头样式行不切分
    /// （跟踪 """ 与 ''' 的开合）。</summary>
    private static List<Section> Split(string text)
    {
        var sections = new List<Section>();
        var current = new Section { Header = "", Lines = new List<string>() };
        sections.Add(current);
        var inMultiline = false;
        foreach (var rawLine in text.Replace("\r\n", "\n").Split('\n'))
        {
            var line = rawLine.TrimEnd('\r');
            var headerMatch = inMultiline
                ? Match.Empty
                : Regex.Match(line, @"^\s*(\[\[?[^\]]+\]\]?)\s*(#.*)?$");
            if (headerMatch.Success)
            {
                current = new Section
                {
                    Header = Regex.Replace(headerMatch.Groups[1].Value, @"\s+", ""),
                    Lines = new List<string> { line },
                };
                sections.Add(current);
            }
            else
            {
                current.Lines.Add(line);
            }
            // 多行字符串开合跟踪（奇数个三引号即切换状态）。
            var triples = Regex.Matches(line, "\"\"\"|'''").Count;
            if (triples % 2 == 1)
            {
                inMultiline = !inMultiline;
            }
        }
        // 去掉尾部空行，避免往返保存时空行越积越多。
        foreach (var section in sections)
        {
            while (section.Lines.Count > 0 &&
                   string.IsNullOrWhiteSpace(section.Lines[^1]))
            {
                section.Lines.RemoveAt(section.Lines.Count - 1);
            }
            if (ModeledArrayKeys.TryGetValue(section.Header, out var spec))
            {
                section.Identity = ValueOf(section, spec.IdentityKey);
                if (section.Header == "[[files]]" && section.Identity.Length == 0)
                {
                    // 无 dest 的文件段以 source 文件名作身份。
                    var source = ValueOf(section, "source");
                    section.Identity = source.Split('/', '\\').LastOrDefault() ?? "";
                }
            }
        }
        return sections.Where(s => s.Lines.Count > 0).ToList();
    }
}
