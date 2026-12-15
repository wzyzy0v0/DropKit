using System;
using System.IO;
using Microsoft.UI.Xaml;

namespace DropKit.UI;

/// <summary>
/// 应用入口。启动参数由协调进程传入：--pipe &lt;管道名&gt; --token &lt;令牌&gt;
/// （见 docs/前端协议.md）。没有 --pipe 时进入预览模式：用内置示例数据
/// 走完向导，不连管道、不真安装，供开发调试与界面验收。
/// </summary>
public partial class App : Application
{
    private MainWindow? _window;

    public App()
    {
        InitializeComponent();
        UnhandledException += OnUnhandledException;
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var launch = LaunchOptions.Parse(Environment.GetCommandLineArgs());
        _window = new MainWindow(launch);
        _window.Activate();
    }

    private void OnUnhandledException(object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
    {
        // 不假死、不静默崩：落一份日志到临时目录便于排查，界面上给出
        // 明确错误页让用户能关掉窗口。协调进程侧另有 hello 超时回退，
        // 启动期崩溃（运行时缺失等）由那边兜底。
        try
        {
            var logPath = Path.Combine(Path.GetTempPath(), "dropkit-ui-error.log");
            File.AppendAllText(logPath,
                $"[{DateTimeOffset.Now:yyyy-MM-dd HH:mm:ss}] {e.Exception}{Environment.NewLine}");
        }
        catch
        {
            // 日志写不进去就算了，不能因为记日志再崩一次。
        }

        if (_window is not null)
        {
            e.Handled = true;
            _window.ShowFatalError(e.Exception.Message);
        }
    }
}

/// <summary>启动参数解析。容忍 --pipe 值 与 --pipe=值 两种写法。</summary>
public sealed class LaunchOptions
{
    public string? PipeName { get; private init; }
    public string? Token { get; private init; }

    /// <summary>无 --pipe 即预览模式。</summary>
    public bool IsPreview => string.IsNullOrWhiteSpace(PipeName);

    public static LaunchOptions Parse(string[] argv)
    {
        string? pipe = null;
        string? token = null;

        for (var i = 1; i < argv.Length; i++)
        {
            var arg = argv[i];
            if (TryTakeValue(argv, ref i, "--pipe", out var pipeValue))
            {
                pipe = pipeValue;
            }
            else if (TryTakeValue(argv, ref i, "--token", out var tokenValue))
            {
                token = tokenValue;
            }
            // 未知参数忽略：协调进程将来加参数时旧前端不至于起不来。
        }

        return new LaunchOptions { PipeName = pipe, Token = token };
    }

    private static bool TryTakeValue(string[] argv, ref int index, string name, out string? value)
    {
        var arg = argv[index];
        if (string.Equals(arg, name, StringComparison.OrdinalIgnoreCase))
        {
            value = index + 1 < argv.Length ? argv[++index] : null;
            return true;
        }

        var prefix = name + "=";
        if (arg.StartsWith(prefix, StringComparison.OrdinalIgnoreCase))
        {
            value = arg[prefix.Length..];
            return true;
        }

        value = null;
        return false;
    }
}
