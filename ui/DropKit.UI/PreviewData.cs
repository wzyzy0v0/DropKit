using System;
using System.IO;
using DropKit.UI.Protocol;

namespace DropKit.UI;

/// <summary>
/// 预览模式（无 --pipe 参数直接运行）的内置示例数据。
/// 目的只是开发调试时能把向导六页完整走一遍看版式与交互，
/// 不连管道、不写磁盘；界面上会明确标注预览模式。
/// 示例应用名/版本是占位数据，与任何真实打包配置无关。
/// </summary>
public static class PreviewData
{
    public static InitData Create(bool isChinese)
    {
        var appName = isChinese ? "示例应用" : "Sample App";
        var programFiles = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
        if (string.IsNullOrWhiteSpace(programFiles))
        {
            programFiles = @"C:\Program Files";
        }

        return new InitData
        {
            App = new AppInfo
            {
                Name = appName,
                Version = "1.0.0",
                Publisher = "Example",
                // 完成页「完成后启动」勾选在预览里也要能看到；预览不真
                // 启动（文件不存在，启动尝试会被界面吞掉）。
                MainExe = "SampleApp.exe",
            },
            LicenseText = isChinese ? ChineseLicense : EnglishLicense,
            Components = new[]
            {
                new ComponentInfo
                {
                    Id = "core",
                    Title = isChinese ? "核心文件" : "Core Files",
                    Description = isChinese ? "应用本体，必须安装" : "The application itself. Required.",
                    Required = true,
                    Default = true,
                    SizeBytes = 48UL * 1024 * 1024,
                },
                new ComponentInfo
                {
                    Id = "docs",
                    Title = isChinese ? "说明文档" : "Documentation",
                    Description = isChinese ? "离线帮助与示例文件" : "Offline help and sample files.",
                    Required = false,
                    Default = true,
                    SizeBytes = 13UL * 1024 * 512,
                },
                new ComponentInfo
                {
                    Id = "extras",
                    Title = isChinese ? "扩展组件" : "Extras",
                    Description = isChinese ? "可选插件，之后可在应用内补装" : "Optional add-ons. Can be added later from the app.",
                    Required = false,
                    Default = false,
                    SizeBytes = 12UL * 1024 * 1024,
                },
            },
            // 总占用 = 三个组件（48 + 6.5 + 12 MiB）+ 未分配到组件的
            // 2 MiB 基础文件，预览里能验证「已选占用」含基础文件的口径。
            InstallSizeBytes = 137UL * 1024 * 512,
            MinProgressMs = 4000,
            CustomPages = new[]
            {
                new CustomPageInfo
                {
                    Id = "extras",
                    Kind = "checkbox",
                    Title = isChinese ? "可选内容" : "Optional Content",
                    Body = isChinese
                        ? "选择要安装的附加内容。"
                        : "Choose the extra content to install.",
                    Options = new[]
                    {
                        new CustomPageOptionInfo
                        {
                            Id = "docs",
                            Label = isChinese ? "说明文档" : "Documentation",
                            Default = true,
                        },
                    },
                },
            },
            DefaultDir = Path.Combine(programFiles, appName),
            Strings = null,
        };
    }

    private const string ChineseLicense =
        "示例许可协议（预览模式占位文本）\r\n\r\n" +
        "本软件按现状提供，不附带任何明示或默示的担保。在适用法律允许的最大范围内，" +
        "作者不对因使用或无法使用本软件而产生的任何损害承担责任。\r\n\r\n" +
        "你可以自由使用、复制和分发本软件，但须保留版权声明与本许可文本。" +
        "真实安装包的许可协议由打包配置的 [ui] license 指向的文本文件提供，" +
        "经协调进程在 init 消息中下发到本页。";

    private const string EnglishLicense =
        "Sample License Agreement (preview placeholder)\r\n\r\n" +
        "This software is provided as is, without warranty of any kind. To the maximum " +
        "extent permitted by applicable law, the authors are not liable for any damages " +
        "arising from the use or inability to use this software.\r\n\r\n" +
        "You may use, copy, and distribute this software provided the copyright notice and " +
        "this license text are retained. In a real package the license text comes from the " +
        "file named by [ui] license in the packaging config and arrives in the init message.";
}
