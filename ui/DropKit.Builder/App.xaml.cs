using System;
using System.IO;
using Microsoft.UI.Xaml;

namespace DropKit.Builder;

public partial class App : Application
{
    private MainWindow? _window;

    public App()
    {
        InitializeComponent();
        UnhandledException += (_, e) =>
        {
            try
            {
                File.AppendAllText(
                    Path.Combine(Path.GetTempPath(), "dropkit-builder-error.log"),
                    $"[{DateTimeOffset.Now:yyyy-MM-dd HH:mm:ss}] {e.Exception}{Environment.NewLine}");
            }
            catch { }
            e.Handled = true;
            _window?.ShowError(e.Exception.Message);
        };
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        _window = new MainWindow(BuilderOptions.Parse(Environment.GetCommandLineArgs()));
        _window.Activate();
    }
}

/// <summary>
/// 启动参数：--config &lt;toml&gt; 打开配置；--build &lt;输出 exe&gt; 打开后直接
/// 生成并退出（自动化用）；--tools &lt;目录&gt; 指定 dropkit.exe /
/// dropkit-stub.exe / ui 发布目录所在位置；--sample 填示例数据。
/// </summary>
public sealed class BuilderOptions
{
    public string? ConfigPath { get; private init; }
    public string? BuildOutput { get; private init; }
    public string? ToolsDir { get; private init; }
    public bool Sample { get; private init; }

    public static BuilderOptions Parse(string[] argv)
    {
        string? config = null, build = null, tools = null;
        var sample = false;
        for (var i = 1; i < argv.Length; i++)
        {
            var arg = argv[i];
            string? Next() => i + 1 < argv.Length ? argv[++i] : null;
            if (arg == "--config") config = Next();
            else if (arg.StartsWith("--config=")) config = arg["--config=".Length..];
            else if (arg == "--build") build = Next();
            else if (arg.StartsWith("--build=")) build = arg["--build=".Length..];
            else if (arg == "--tools") tools = Next();
            else if (arg.StartsWith("--tools=")) tools = arg["--tools=".Length..];
            else if (arg == "--sample") sample = true;
        }
        return new BuilderOptions
        {
            ConfigPath = config,
            BuildOutput = build,
            ToolsDir = tools,
            Sample = sample,
        };
    }
}
