using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using DropKit.UI.Protocol;
using Microsoft.UI;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics;
using Windows.Storage.Pickers;
using Windows.System;
using WinRT.Interop;

namespace DropKit.UI;

/// <summary>
/// 安装向导主窗口：欢迎 -> 许可协议 -> 组件 ->（自定义页）-> 安装目录
/// -> 进度 -> 完成。自定义页来自 init.custom_pages（info / text /
/// checkbox / radio），在组件页之后依次插入，答案随 install 回传；
/// 没有时流程与原来完全一致。
///
/// 进程模型（docs/前端协议.md）：本进程不提权，只经命名管道和协调进程
/// 通信；写 Program Files / 注册表的是协调进程拉起的提权 worker。
/// 前端不提权还有个直接好处：FolderPicker 跑在用户会话里行为正常，
/// 避开提权进程弹系统选择器的已知坑（见 AGENTS.md）。
///
/// 无 --pipe 参数时是预览模式：内置示例数据走完向导，不真安装。
/// </summary>
public sealed partial class MainWindow : Window
{
    private enum WizardPage
    {
        Loading,
        Welcome,
        License,
        Scope,
        Components,

        /// <summary>自定义页（init.custom_pages 的 info 页），多页共用一个容器，
        /// 当前第几页看 _customPageIndex。</summary>
        Custom,
        Directory,
        Progress,
        Result,
    }

    /// <summary>横向步骤指示一步的视觉部件（BuildSteps 生成，ApplyStepStates
    /// 按当前页刷新状态）。Connector 是圆点右侧的横向连接线，最后一步为 null。</summary>
    private sealed class StepVisual
    {
        public required Border Circle { get; init; }
        public required TextBlock Inner { get; init; }
        public required TextBlock Label { get; init; }
        public Border? Connector { get; init; }
    }

    private static readonly string[] InstallStepKeys =
    {
        "step_welcome", "step_license", "step_components",
        "step_directory", "step_install", "step_done",
    };

    private static readonly string[] UninstallStepKeys =
    {
        "step_uninstall_confirm", "step_uninstall", "step_done",
    };

    private static readonly string[] UpdateStepKeys =
    {
        "step_update_confirm", "step_update", "step_done",
    };

    private static readonly string[] RepairStepKeys =
    {
        "step_repair_confirm", "step_repair", "step_done",
    };

    private string[] StepStringKeys => IsRepair
        ? RepairStepKeys
        : IsUpdate
            ? UpdateStepKeys
            : _init is { IsUninstall: true } ? UninstallStepKeys : InstallStepKeys;

    private bool IsUninstall => _init is { IsUninstall: true };

    private bool IsUpdate => _init is { IsUpdate: true };

    private bool IsRepair => _init is { IsRepair: true };

    private bool HasScopePage => _init is { ScopePolicy: "both" } && !IsUninstall
        && !IsUpdate && !IsRepair;

    private string ChosenScope => HasScopePage
        ? (ScopeMachineRadio.IsChecked == true ? "machine" : "user")
        : _init?.DefaultScope ?? "";

    private readonly LaunchOptions _launch;
    private readonly Microsoft.UI.Dispatching.DispatcherQueue _dispatcher;
    private readonly List<(ComponentInfo Info, CheckBox Check)> _componentChecks = new();
    private readonly List<StepVisual> _steps = new();

    /// <summary>过滤后真正要渲染的自定义页（kind=info 且能力在交集里），
    /// 顺序与 init.custom_pages 一致。为空时向导流程与原来完全一致。</summary>
    private List<CustomPageInfo> _customPages = new();
    private int _customPageIndex;

    /// <summary>自定义页答案（页 id -> string 或 string[]），
    /// LoadInit 时按页默认值预填，逐页离开时从控件读回。</summary>
    private readonly Dictionary<string, object> _answers = new();

    private Strings _strings;
    private InitData? _init;
    private ProtocolClient? _client;
    private WizardPage _page = WizardPage.Loading;
    private bool _installing;
    private bool _finished;

    /// <summary>结果页是否成功（步骤指示完成步状态与启动勾选显隐都看它）。</summary>
    private bool _resultSuccess;

    /// <summary>done 消息给的实际安装目录（预览模式为所选目录），
    /// 完成页目录信息与「完成后启动」拼路径用。</summary>
    private string _installedDir = "";
    private bool _cancelSent;
    private bool _suppressCancelOnClose;
    private DispatcherTimer? _previewTimer;
    private int _previewPercent;

    // 进度呈现平滑：小包真实安装一闪而过，显示百分比向真实目标
    // 递增但受「已用时/最短展示时长」上限约束，约 min_progress_ms
    // 扫完 0-100 再进完成页；大包真实进度更慢时以真实进度为准、
    // 不额外等待。只动呈现层，引擎与静默路径不受影响。
    private DispatcherTimer? _progressTimer;
    private DateTimeOffset _progressStart;
    private double _displayPercent;
    private double _targetPercent;
    private readonly Queue<(int Percent, string Text)> _stageQueue = new();
    private Action? _pendingResult;

    public MainWindow(LaunchOptions launch)
    {
        _launch = launch;
        _strings = Strings.Create(null);
        _dispatcher = Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread();

        InitializeComponent();
        SetupWindowChrome();
        LoadLogo();
        BuildSteps();
        WireEvents();
        ApplyStrings();
        ShowPage(WizardPage.Loading);
    }

    // ---------- 窗口与材质 ----------

    private void SetupWindowChrome()
    {
        Title = "DropKit";

        // WinUI 3 沉浸式标题栏：内容延伸进标题栏，自定义 TitleBarGrid
        // （图标 + 标题）与窗口内容共用同一 Mica 底，系统 caption 按钮
        // 融合在右上角，不再是经典 Win32 独立标题条。Tall 高度档
        // 与 Win11 规范一致（约 48px）。caption 按钮底色透明、悬停/
        // 按下态走系统主题，深浅色都成立；最大化禁用时系统自动
        // 隐藏/禁用对应按钮。
        try
        {
            ExtendsContentIntoTitleBar = true;
            SetTitleBar(TitleBarGrid);
            var titleBar = AppWindow.TitleBar;
            titleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
            titleBar.ButtonBackgroundColor = Colors.Transparent;
            titleBar.ButtonInactiveBackgroundColor = Colors.Transparent;
        }
        catch
        {
            // 标题栏定制失败退回系统标题栏，不影响安装流程。
            try { ExtendsContentIntoTitleBar = false; } catch { }
        }

        // Mica 材质（Base：全窗同一材质，头部/页脚透明叠在上面，
        // 内容装进居中卡片与卡外 Mica 分层）；Win10 不支持
        // 时 MicaController.IsSupported() 为 false，保持默认纯色底，
        // 不硬上。深浅色不设 RequestedTheme，跟随系统。根背景不涂死，
        // 材质才透得出来。
        try
        {
            if (MicaController.IsSupported())
            {
                SystemBackdrop = new MicaBackdrop { Kind = MicaKind.Base };
            }
        }
        catch
        {
            SystemBackdrop = null;
        }

        try
        {
            if (AppWindow.Presenter is OverlappedPresenter presenter)
            {
                // 安装向导固定尺寸：版式可控，也避免拉伸后大片空白。
                presenter.IsResizable = false;
                presenter.IsMaximizable = false;
                presenter.IsMinimizable = true;
            }
        }
        catch
        {
            // Presenter 拿不到就用默认窗口行为，不影响安装流程。
        }

        AppWindow.Resize(new SizeInt32(840, 600));
        AppWindow.Closing += OnWindowClosing;
    }

    /// <summary>按 DPI 缩放校正窗口物理尺寸并居中，Loaded 后 XamlRoot 才有缩放值。</summary>
    private void SizeAndCenterWindow()
    {
        try
        {
            var scale = RootGrid.XamlRoot?.RasterizationScale ?? 1.0;
            var width = (int)Math.Round(840 * scale);
            var height = (int)Math.Round(600 * scale);
            AppWindow.Resize(new SizeInt32(width, height));

            var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary);
            if (area is not null)
            {
                var work = area.WorkArea;
                AppWindow.Move(new PointInt32(
                    work.X + Math.Max(0, (work.Width - width) / 2),
                    work.Y + Math.Max(0, (work.Height - height) / 2)));
            }
        }
        catch
        {
            // 居中失败不致命，窗口照常显示。
        }
    }

    private void LoadLogo()
    {
        // logo.png 由 csproj 从仓库 assets/ 引用并复制到产物 Assets\ 下。
        // unpackaged 下按 exe 目录拼路径加载，不依赖 ms-appx 解析。
        try
        {
            var path = Path.Combine(AppContext.BaseDirectory, "Assets", "logo.png");
            if (File.Exists(path))
            {
                var logo = new BitmapImage(new Uri(path));
                LogoImage.Source = logo;
                TitleBarIcon.Source = logo;
                return;
            }
        }
        catch
        {
            // logo 加载失败只隐藏图片，不挡安装。
        }

        LogoImage.Visibility = Visibility.Collapsed;
        TitleBarIcon.Visibility = Visibility.Collapsed;
    }

    /// <summary>应用图标：.ico 设窗口/任务栏图标；头部大图标用协调
    /// 进程下发的高清显示图（最大帧 PNG、无角标），按显示尺寸乘 DPI
    /// 解码，避免小帧放大模糊。失败保持默认 logo。</summary>
    private void ApplyAppIcon(string iconPath, string displayPath)
    {
        if (!string.IsNullOrWhiteSpace(iconPath) && File.Exists(iconPath) &&
            iconPath.EndsWith(".ico", StringComparison.OrdinalIgnoreCase))
        {
            try
            {
                AppWindow.SetIcon(iconPath);
            }
            catch
            {
                // 窗口图标设置失败不挡安装流程。
            }
        }
        var shown = !string.IsNullOrWhiteSpace(displayPath) && File.Exists(displayPath)
            ? displayPath
            : iconPath;
        if (string.IsNullOrWhiteSpace(shown) || !File.Exists(shown))
        {
            return;
        }
        try
        {
            var scale = RootGrid.XamlRoot?.RasterizationScale ?? 1.0;
            var image = new BitmapImage(new Uri(shown))
            {
                // 头部图标显示 54px；按 DPI 解码到实际像素（至少
                // 2 倍），源图是最大帧，下采样保持清晰。
                DecodePixelWidth = Math.Max(108, (int)Math.Ceiling(54 * scale)),
                DecodePixelType = DecodePixelType.Physical,
            };
            LogoImage.Source = image;
            LogoImage.Visibility = Visibility.Visible;
            TitleBarIcon.Source = image;
            TitleBarIcon.Visibility = Visibility.Visible;
        }
        catch
        {
            // 图标解码失败保持默认 logo。
        }
    }

    // ---------- 头部横向步骤指示 ----------

    /// <summary>生成六步横向指示：22px 圆点（数字/对勾）+ 同行 11px
    /// 小标签 + 步间横向连接线，整组在头部居中，只占一行高（22px），
    /// 不占大面积。标签限宽 88 并省略截断，长译文不撑破窗口。
    /// 步骤名文案在 ApplyStrings 里填（init 到达后语言/覆盖词才定），
    /// 状态颜色在 ApplyStepStates 里按当前页刷。</summary>
    private void BuildSteps()
    {
        StepsPanel.Children.Clear();
        _steps.Clear();

        for (var i = 0; i < StepStringKeys.Length; i++)
        {
            var isLast = i == StepStringKeys.Length - 1;

            var inner = new TextBlock
            {
                Text = (i + 1).ToString(CultureInfo.InvariantCulture),
                FontSize = 11,
                FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Center,
            };
            var circle = new Border
            {
                Width = 22,
                Height = 22,
                CornerRadius = new CornerRadius(11),
                BorderThickness = new Thickness(1),
                HorizontalAlignment = HorizontalAlignment.Center,
                Child = inner,
            };

            var label = new TextBlock
            {
                FontSize = 11,
                MaxWidth = 76,
                MaxLines = 1,
                TextTrimming = TextTrimming.CharacterEllipsis,
                VerticalAlignment = VerticalAlignment.Center,
            };

            var unit = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Spacing = 5,
                VerticalAlignment = VerticalAlignment.Center,
            };
            unit.Children.Add(circle);
            unit.Children.Add(label);
            StepsPanel.Children.Add(unit);

            Border? connector = null;
            if (!isLast)
            {
                // 连接线与圆点同高对齐：上边距 = 圆点半径 11 - 线高一半 1。
                connector = new Border
                {
                    Width = 12,
                    Height = 2,
                    Margin = new Thickness(6, 10, 6, 0),
                    CornerRadius = new CornerRadius(1),
                    VerticalAlignment = VerticalAlignment.Top,
                };
                StepsPanel.Children.Add(connector);
            }

            _steps.Add(new StepVisual
            {
                Circle = circle,
                Inner = inner,
                Label = label,
                Connector = connector,
            });
        }
    }

    /// <summary>当前页对应的步骤序号。自定义页映射到组件步；连接中
    /// 还没进向导，给 -1（全未到）；成功结果页给 6（六步全完成打勾），
    /// 失败停在安装步。</summary>
    private int CurrentStepIndex => IsUninstall || IsUpdate || IsRepair
        ? _page switch
        {
            WizardPage.Welcome => 0,
            WizardPage.Progress => 1,
            WizardPage.Result => _resultSuccess ? StepStringKeys.Length : 1,
            _ => -1,
        }
        : _page switch
        {
            WizardPage.Welcome => 0,
            WizardPage.License or WizardPage.Scope => 1,
            WizardPage.Components or WizardPage.Custom => 2,
            WizardPage.Directory => 3,
            WizardPage.Progress => 4,
            WizardPage.Result => _resultSuccess ? StepStringKeys.Length : 4,
            _ => -1,
        };

    /// <summary>刷新步骤状态：已完成 Azure 实心圆点 + 对勾，当前步 Azure
    /// 实心圆点 + 数字 + 小标签加粗，未到步中性填充描边圆点 + 次要色。
    /// 连接线在已完成步右侧染 Azure，其余用分隔线色。
    /// 颜色全取主题刷（代码赋值不随系统深浅色自动更新，
    /// ActualThemeChanged 时会重刷）。</summary>
    private void ApplyStepStates()
    {
        var accent = ThemeBrush("AccentFillColorDefaultBrush")
            ?? new SolidColorBrush(ColorHelper.FromArgb(255, 0x00, 0x78, 0xD4));
        var onAccent = ThemeBrush("TextOnAccentFillColorPrimaryBrush")
            ?? new SolidColorBrush(ColorHelper.FromArgb(255, 255, 255, 255));
        var primary = ThemeBrush("TextFillColorPrimaryBrush");
        var secondary = ThemeBrush("TextFillColorSecondaryBrush");
        var circleStroke = ThemeBrush("ControlStrongStrokeColorDefaultBrush");
        var circleIdleFill = ThemeBrush("ControlFillColorDefaultBrush")
            ?? new SolidColorBrush(ColorHelper.FromArgb(0, 0, 0, 0));
        var connectorIdle = ThemeBrush("DividerStrokeColorDefaultBrush");

        var current = CurrentStepIndex;
        for (var i = 0; i < _steps.Count; i++)
        {
            var step = _steps[i];
            var completed = i < current;
            var isCurrent = i == current;

            step.Circle.Background = completed || isCurrent ? accent : circleIdleFill;
            step.Circle.BorderBrush = completed || isCurrent ? accent : circleStroke;

            if (completed)
            {
                // Segoe Fluent Icons 对勾，与完成页图标同码位。
                step.Inner.FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets");
                step.Inner.Text = "\uE73E";
                step.Inner.FontSize = 11;
                step.Inner.Foreground = onAccent;
            }
            else
            {
                step.Inner.ClearValue(TextBlock.FontFamilyProperty);
                step.Inner.Text = (i + 1).ToString(CultureInfo.InvariantCulture);
                step.Inner.FontSize = 11;
                step.Inner.Foreground = isCurrent ? onAccent : secondary;
            }

            step.Label.FontWeight = isCurrent
                ? Microsoft.UI.Text.FontWeights.SemiBold
                : Microsoft.UI.Text.FontWeights.Normal;
            step.Label.Foreground = completed || isCurrent ? primary : secondary;

            if (step.Connector is not null)
            {
                step.Connector.Background = completed ? accent : connectorIdle;
            }
        }
    }

    /// <summary>按名取主题刷。取不到返回 null，调用方给兜底，
    /// 不因某个资源名在旧系统上不存在就崩。</summary>
    private static Brush? ThemeBrush(string key)
    {
        try
        {
            return Application.Current.Resources.TryGetValue(key, out var value)
                ? value as Brush
                : null;
        }
        catch
        {
            return null;
        }
    }

    // ---------- 事件接线 ----------

    private void WireEvents()
    {
        RootGrid.Loaded += OnRootLoaded;
        RootGrid.KeyDown += OnRootKeyDown;
        // 代码里赋的主题刷（步骤指示、结果图标）不随系统深浅色自动更新，
        // 主题变了重刷一次；XAML 里的 ThemeResource 自己会跟随。
        RootGrid.ActualThemeChanged += (_, _) => ApplyStepStates();
        NextButton.Click += OnNextClick;
        BackButton.Click += OnBackClick;
        InstallButton.Click += OnInstallClick;
        UninstallButton.Click += OnUninstallClick;
        UpdateButton.Click += OnUpdateClick;
        RepairButton.Click += OnRepairClick;
        UpdateNotesButton.Click += OnUpdateNotesClick;
        FinishButton.Click += OnFinishClick;
        CancelButton.Click += OnCancelClick;
        BrowseButton.Click += OnBrowseClick;
        AgreeCheckBox.Checked += (_, _) => UpdateFooterState();
        AgreeCheckBox.Unchecked += (_, _) => UpdateFooterState();
        DirTextBox.TextChanged += (_, _) => UpdateFooterState();
    }

    private bool _started;

    private void OnRootLoaded(object sender, RoutedEventArgs e)
    {
        SizeAndCenterWindow();
        if (_started)
        {
            return;
        }

        _started = true;
        if (_launch.IsPreview)
        {
            LoadInit(PreviewData.Create(_strings.IsChinese));
        }
        else
        {
            _ = ConnectToCoordinatorAsync();
        }
    }

    private void OnRootKeyDown(object sender, KeyRoutedEventArgs e)
    {
        // Esc 等同取消（安装进行中无效，事务不做中途打断）。
        if (e.Key == VirtualKey.Escape && !_installing && _page != WizardPage.Result)
        {
            e.Handled = true;
            _ = CancelAndExitAsync();
        }
    }

    private void OnWindowClosing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        if (_installing)
        {
            // 安装开始后不提供取消：要么完成要么回滚，关窗直接拦下。
            args.Cancel = true;
            return;
        }

        if (!_finished && !_cancelSent && !_suppressCancelOnClose)
        {
            // 点窗口 X 等同取消：同步尽力发 cancel，协调进程退出码 0、不动磁盘。
            _cancelSent = true;
            _client?.TrySendCancelSync();
        }
    }

    // ---------- 协议连接 ----------

    private async Task ConnectToCoordinatorAsync()
    {
        var client = new ProtocolClient(_launch.PipeName!, _launch.Token);
        _client = client;
        client.MessageReceived += message =>
            _dispatcher.TryEnqueue(() => HandleCoordinatorMessage(message));
        client.Disconnected += reason =>
            _dispatcher.TryEnqueue(() => HandleDisconnected(reason));

        try
        {
            await client.ConnectAsync();
        }
        catch (Exception ex)
        {
            // 连不上明确报错，不假死；协调进程侧也会因 hello 超时回退原生界面。
            ShowErrorResult(
                _strings.Get("connect_failed_title"),
                _strings.Get("connect_failed_body"),
                detail: ex.Message,
                exitCode: null);
            return;
        }

        _ = WatchInitTimeoutAsync();
    }

    /// <summary>连上但迟迟不下发 init 也算故障，不能停在加载页假死。</summary>
    private async Task WatchInitTimeoutAsync()
    {
        await Task.Delay(TimeSpan.FromSeconds(15));
        _dispatcher.TryEnqueue(() =>
        {
            if (_init is null && !_finished && !_cancelSent && _page == WizardPage.Loading)
            {
                ShowErrorResult(
                    _strings.Get("connect_failed_title"),
                    _strings.Get("connect_failed_body"),
                    detail: "init timeout",
                    exitCode: null);
            }
        });
    }

    private void HandleCoordinatorMessage(CoordinatorMessage message)
    {
        switch (message)
        {
            case CoordinatorMessage.Init init:
                if (_init is null)
                {
                    LoadInit(init.Data);
                }
                break;

            case CoordinatorMessage.Progress progress:
                UpdateProgress(progress.Percent,
                    string.IsNullOrWhiteSpace(progress.Message) ? progress.Stage : progress.Message);
                break;

            case CoordinatorMessage.Log log:
                AppendLog(log.Message);
                break;

            case CoordinatorMessage.Done done:
                _finished = true;
                _installedDir = done.InstalledDir;
                if (done.ExitCode is 0 or 3010)
                {
                    _targetPercent = 100;
                    var body = _strings.Get(
                        IsUninstall ? "uninstall_done_body"
                            : IsRepair ? "repair_done_body"
                            : IsUpdate ? "update_done_body" : "done_body",
                        _init?.App, done.InstalledDir);
                    if (done.ExitCode == 3010)
                    {
                        body += Environment.NewLine + _strings.Get("restart_required");
                    }

                    // 进度页先按最短展示时长扫完 100% 再进完成页
                    // （大包真实耗时已超过时立即进，不额外等待）。
                    _pendingResult = () =>
                    {
                        _installing = false;
                        ShowResult(success: true,
                            _strings.Get(IsUninstall ? "uninstall_done_title"
                                : IsRepair ? "repair_done_title"
                                : IsUpdate ? "update_done_title" : "done_title"), body,
                            detail: done.InstalledDir, exitCode: null);
                    };
                }
                else
                {
                    _pendingResult = () =>
                    {
                        _installing = false;
                        ShowErrorResult(
                            _strings.Get(IsUninstall ? "uninstall_failed_title"
                                : IsRepair ? "repair_failed_title"
                                : IsUpdate ? "update_failed_title" : "error_title"),
                            _strings.Get(IsUninstall ? "uninstall_error_body"
                                : IsRepair ? "repair_error_body"
                                : IsUpdate ? "update_error_body" : "error_body"),
                            detail: "",
                            exitCode: done.ExitCode);
                    };
                }

                break;

            case CoordinatorMessage.Error error:
                _finished = true;
                _pendingResult = () =>
                {
                    _installing = false;
                    ShowErrorResult(
                        _strings.Get(IsUninstall ? "uninstall_failed_title"
                            : IsRepair ? "repair_failed_title"
                            : IsUpdate ? "update_failed_title" : "error_title"),
                        _strings.Get(IsUninstall ? "uninstall_error_body"
                            : IsRepair ? "repair_error_body"
                            : IsUpdate ? "update_error_body" : "error_body"),
                        detail: error.Message,
                        exitCode: error.ExitCode);
                };
                break;

            case CoordinatorMessage.ProtocolMismatch mismatch:
                _installing = false;
                _finished = true;
                _suppressCancelOnClose = true;
                ShowErrorResult(
                    _strings.Get("protocol_mismatch_title"),
                    _strings.Get("protocol_mismatch_body"),
                    detail: $"protocol={mismatch.RemoteVersion}, expected={ProtocolVersion.Current}",
                    exitCode: null);
                break;
        }
    }

    private void HandleDisconnected(string reason)
    {
        // done/error 已显示、或用户主动取消后的断开是正常收尾，不当错误。
        if (_finished || _cancelSent || _page == WizardPage.Result)
        {
            return;
        }

        _installing = false;
        _finished = true;
        if (_init is null)
        {
            ShowErrorResult(
                _strings.Get("connect_failed_title"),
                _strings.Get("connect_failed_body"),
                detail: reason,
                exitCode: null);
        }
        else
        {
            ShowErrorResult(
                _strings.Get("connection_lost_title"),
                _strings.Get("connection_lost_body"),
                detail: reason,
                exitCode: null);
        }
    }

    /// <summary>App 层未处理异常的兜底显示（已切回 UI 线程或在此切换）。</summary>
    public void ShowFatalError(string message)
    {
        if (!_dispatcher.HasThreadAccess)
        {
            _dispatcher.TryEnqueue(() => ShowFatalError(message));
            return;
        }

        _installing = false;
        _finished = true;
        ShowErrorResult(_strings.Get("fatal_title"), message, detail: "", exitCode: null);
    }

    // ---------- 数据填充 ----------

    private void LoadInit(InitData data)
    {
        _init = data;
        _strings = Strings.Create(data);
        BuildSteps(); // 步骤数按模式（安装六步 / 卸载三步）
        _customPages = FilterCustomPages(data);
        _customPageIndex = 0;
        _answers.Clear();
        foreach (var page in _customPages)
        {
            switch (page.Kind)
            {
                case "text":
                    _answers[page.Id] = page.DefaultValue;
                    break;
                case "checkbox":
                    _answers[page.Id] = page.Options
                        .Where(o => o.Default).Select(o => o.Id).ToArray();
                    break;
                case "radio":
                    _answers[page.Id] = page.DefaultValue.Length > 0
                        ? page.DefaultValue
                        : page.Options.FirstOrDefault(o => o.Default)?.Id ?? "";
                    break;
            }
        }
        ApplyAppIcon(data.App.IconPath, data.App.IconDisplayPath);
        ApplyStrings();
        BuildComponentList(data);
        LicenseTextBox.Text = string.IsNullOrWhiteSpace(data.LicenseText)
            ? _strings.Get("license_empty")
            : data.LicenseText;
        DirTextBox.Text = data.DefaultDir;
        RootGrid.FlowDirection = data.Rtl
            ? Microsoft.UI.Xaml.FlowDirection.RightToLeft
            : Microsoft.UI.Xaml.FlowDirection.LeftToRight;
        ScopeUserRadio.IsChecked = data.DefaultScope != "machine";
        ScopeMachineRadio.IsChecked = data.DefaultScope == "machine";
        ShowPage(WizardPage.Welcome);
        if (data.Passive)
        {
            // Progress only: start immediately, no interaction.
            if (IsUninstall)
            {
                OnUninstallClick(this, new RoutedEventArgs());
            }
            else if (IsUpdate)
            {
                OnUpdateClick(this, new RoutedEventArgs());
            }
            else if (IsRepair)
            {
                OnRepairClick(this, new RoutedEventArgs());
            }
            else
            {
                OnInstallClick(this, new RoutedEventArgs());
            }
        }
    }

    private void ApplyStrings()
    {
        var app = _init?.App;
        var appName = string.IsNullOrWhiteSpace(app?.Name) ? "DropKit" : app!.Name;

        // 窗口标题含应用名，CI 与用户都能一眼确认装的是什么。
        Title = _init is null
            ? "DropKit"
            : $"{appName} {_strings.Get(IsUninstall ? "uninstall_window_suffix"
                : IsRepair ? "repair_window_suffix"
                : IsUpdate ? "update_window_suffix" : "window_title_suffix")}";
        TitleBarText.Text = Title;
        FooterPoweredText.Text = _strings.Get("powered_by", app);
        HeaderAppName.Text = appName;
        // 版本 · 发布者全窗只在头部出现这一行小字。
        HeaderAppMeta.Text = _init is null
            ? _strings.Get("connecting")
            : string.Join("  ·  ", new[]
            {
                app!.Version.Trim(),
                app.Publisher.Trim(),
            }.Where(s => s.Length > 0));
        HeaderAppMeta.Visibility = VisibleIf(HeaderAppMeta.Text.Length > 0);

        for (var i = 0; i < _steps.Count && i < StepStringKeys.Length; i++)
        {
            _steps[i].Label.Text = _strings.Get(StepStringKeys[i], app);
        }

        PreviewBar.IsOpen = _launch.IsPreview && _init is not null;
        PreviewBar.Message = _strings.Get("preview_banner");

        ConnectingText.Text = _strings.Get("connecting");
        WelcomeTitle.Text = _strings.Get(
            IsUninstall ? "uninstall_title"
                : IsRepair ? "repair_title"
                : IsUpdate ? "update_title" : "welcome_title", app);
        WelcomeBody.Text = IsUpdate && _init?.Update is { UpToDate: true }
            ? _strings.Get("update_up_to_date", app)
            : _strings.Get(
                IsUninstall ? "uninstall_body"
                    : IsRepair ? "repair_body"
                    : IsUpdate ? "update_body" : "welcome_body", app);
        if (IsUpdate && _init?.Update is { Mandatory: true })
        {
            WelcomeBody.Text += Environment.NewLine + _strings.Get("mandatory_update_body", app);
        }
        if (IsUpdate && _init?.Update is { RunningApp: true, UpToDate: false })
        {
            WelcomeBody.Text += Environment.NewLine + _strings.Get("update_running", app);
        }
        if (!IsUpdate && !IsUninstall && !IsRepair &&
            !string.IsNullOrWhiteSpace(_init?.ExistingVersion))
        {
            WelcomeBody.Text += Environment.NewLine +
                _strings.Get("existing_version", app);
        }
        KeepDataPanel.Visibility = VisibleIf(IsUninstall);
        KeepDataCheckBox.Content = _strings.Get("keep_user_data", app);
        UpdateNotesButton.Content = _strings.Get("update_notes", app);
        UpdateNotesButton.Visibility = VisibleIf(
            IsUpdate && !string.IsNullOrWhiteSpace(_init?.Update?.NotesUrl));
        ExistingVersionText.Text = _strings.Get("existing_version", app);
        ExistingVersionText.Visibility = VisibleIf(
            !IsUpdate && !IsUninstall &&
            !string.IsNullOrWhiteSpace(_init?.ExistingVersion));

        // 欢迎页信息卡：缺哪项藏哪行；预计占用只在协调进程下发了
        // install_size_bytes（> 0）时显示，不编数字。
        if (IsUpdate)
        {
            SetInfoRow(InfoVersionLabel, InfoVersionValue,
                _strings.Get("info_installed_version", app), app?.Version);
            SetInfoRow(InfoPublisherLabel, InfoPublisherValue,
                _strings.Get("info_new_version", app), _init?.Update?.NewVersion);
            SetInfoRow(InfoSizeLabel, InfoSizeValue,
                _strings.Get("info_publisher", app), app?.Publisher);
        }
        else
        {
            SetInfoRow(InfoVersionLabel, InfoVersionValue,
                _strings.Get("info_version", app), app?.Version);
            SetInfoRow(InfoPublisherLabel, InfoPublisherValue,
                _strings.Get("info_publisher", app), app?.Publisher);
            SetInfoRow(InfoSizeLabel, InfoSizeValue,
                _strings.Get("info_size", app),
                _init is { InstallSizeBytes: > 0 }
                    ? FormatSize(_init.InstallSizeBytes)
                    : null);
        }
        SetInfoRow(InfoDirLabel, InfoDirValue,
            _strings.Get(IsUninstall || IsUpdate || IsRepair ? "info_install_dir" : "info_dir", app),
            _init?.DefaultDir);


        ScopeTitle.Text = _strings.Get("scope_title", app);
        ScopeUserRadio.Content = _strings.Get("scope_user", app);
        ScopeUserBody.Text = _strings.Get("scope_user_body", app);
        ScopeMachineRadio.Content = _strings.Get("scope_machine", app);
        ScopeMachineBody.Text = _strings.Get("scope_machine_body", app);

        LicenseTitle.Text = _strings.Get("license_title", app);
        AgreeCheckBox.Content = _strings.Get("agree", app);

        ComponentsTitle.Text = _strings.Get("components_title", app);

        DirTitle.Text = _strings.Get("dir_title", app);
        DirLabel.Text = _strings.Get("dir_label", app);
        ShortcutsTitle.Text = _strings.Get("shortcuts_title", app);
        DesktopShortcutCheckBox.Content = _strings.Get("desktop_shortcut", app);
        StartMenuShortcutCheckBox.Content = _strings.Get("start_menu_shortcut", app);

        InstallingTitle.Text = _strings.Get(
            IsUninstall ? "uninstalling_title"
                : IsRepair ? "repairing_title"
                : IsUpdate ? "updating_title" : "installing_title", app);
        InstallingHint.Text = _strings.Get(
            IsUninstall ? "uninstalling_hint"
                : IsRepair ? "repairing_hint"
                : IsUpdate ? "updating_hint" : "installing_hint", app);
        LogLabel.Text = _strings.Get(
            IsUninstall ? "log_label_uninstall"
                : IsRepair ? "log_label_repair"
                : IsUpdate ? "log_label_update" : "log_label", app);

        ResultDirLabel.Text = _strings.Get(
            IsUninstall || IsUpdate || IsRepair ? "info_install_dir" : "result_dir_label", app);
        LaunchCheckBox.Content = _strings.Get("launch_after", app);

        UpdateSelectedSize();

        BackButton.Content = _strings.Get("back", app);
        NextButton.Content = _strings.Get("next", app);
        InstallButton.Content = _strings.Get("install", app);
        UninstallButton.Content = _strings.Get("uninstall", app);
        UpdateButton.Content = _strings.Get(
            _init?.Update is { UpToDate: true } ? "finish" : "update", app);
        RepairButton.Content = _strings.Get("repair", app);
        FinishButton.Content = _strings.Get("finish", app);
        CancelButton.Content = _strings.Get("cancel", app);
        BrowseButton.Content = _strings.Get("browse", app);
    }

    /// <summary>欢迎页信息行一行：值为空就整行隐藏，不留空标签。</summary>
    private static void SetInfoRow(
        TextBlock label, TextBlock value, string labelText, string? valueText)
    {
        var show = !string.IsNullOrWhiteSpace(valueText);
        label.Text = labelText;
        value.Text = show ? valueText!.Trim() : "";
        label.Visibility = VisibleIf(show);
        value.Visibility = VisibleIf(show);
    }

    /// <summary>字节数格式化：B / KB / MB / GB，保留一位小数并去掉
    /// 末尾的 .0（如 68.5 MB、48 MB）。单位两语种通用。</summary>
    internal static string FormatSize(ulong bytes)
    {
        string[] units = { "B", "KB", "MB", "GB", "TB" };
        double value = bytes;
        var unit = 0;
        while (value >= 1024 && unit < units.Length - 1)
        {
            value /= 1024;
            unit++;
        }

        var text = unit == 0
            ? bytes.ToString(CultureInfo.InvariantCulture)
            : value.ToString("0.#", CultureInfo.InvariantCulture);
        return $"{text} {units[unit]}";
    }

    /// <summary>
    /// 已选占用文案，组件页汇总行与目录页占用提示共用。口径：
    /// 未分配到组件的文件大小 = install_size_bytes - 各组件 size 之和，
    /// 只要协调进程下发了总占用且算得出（总占用不小于组件合计），
    /// 就把这部分基础文件计入已选占用（不管勾没勾组件它都装）。
    /// 算不出基础文件、但组件大小已知时只显示组件合计并注明；
    /// 大小数据全缺失（旧协调进程）返回 null，界面隐藏汇总，不编数字。
    /// </summary>
    private string? SelectedSizeText()
    {
        if (_init is null)
        {
            return null;
        }

        ulong componentsTotal = 0;
        ulong selectedTotal = 0;
        foreach (var (info, check) in _componentChecks)
        {
            componentsTotal += info.SizeBytes;
            if (info.Required || check.IsChecked == true)
            {
                selectedTotal += info.SizeBytes;
            }
        }

        if (_init.InstallSizeBytes > 0 && _init.InstallSizeBytes >= componentsTotal)
        {
            var baseSize = _init.InstallSizeBytes - componentsTotal;
            return _strings.Get("selected_size", _init.App)
                .Replace("{size}", FormatSize(baseSize + selectedTotal),
                    StringComparison.Ordinal);
        }

        if (componentsTotal > 0)
        {
            return _strings.Get("selected_size", _init.App)
                .Replace("{size}", FormatSize(selectedTotal),
                    StringComparison.Ordinal)
                + " " + _strings.Get("selected_size_components_only", _init.App);
        }

        return null;
    }

    /// <summary>把已选占用同步到组件页汇总行与目录页提示行；
    /// 算不出就两处都隐藏。勾选变化时调用，实时更新。</summary>
    private void UpdateSelectedSize()
    {
        var text = SelectedSizeText();
        ComponentsSummaryText.Text = text ?? "";
        ComponentsSummaryBar.Visibility = VisibleIf(text is not null);
        DirSizeText.Text = text ?? "";
        DirSizeRow.Visibility = VisibleIf(text is not null);
    }

    private void BuildComponentList(InitData data)
    {
        ComponentsPanel.Children.Clear();
        _componentChecks.Clear();

        if (data.Components.Count == 0)
        {
            ComponentsPanel.Children.Add(new TextBlock
            {
                Text = _strings.Get("components_empty"),
                Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
            });
            UpdateSelectedSize();
            return;
        }

        foreach (var component in data.Components)
        {
            var check = new CheckBox
            {
                IsChecked = component.Required || component.Default,
                // required 组件禁用勾选，始终安装（协议口径）。
                IsEnabled = !component.Required,
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(0, 1, 0, 0),
                MinWidth = 0,
            };
            AutomationProperties.SetAutomationId(check, $"ComponentCheckBox_{component.Id}");
            // 勾选框本身无 Content（标题在卡片文本里），给自动化/读屏
            // 一个名字，避免读成无名复选框。
            AutomationProperties.SetName(check,
                string.IsNullOrWhiteSpace(component.Title) ? component.Id : component.Title);
            // 勾选变化实时刷新底部「已选占用」与目录页提示。
            check.Checked += (_, _) => UpdateSelectedSize();
            check.Unchecked += (_, _) => UpdateSelectedSize();
            _componentChecks.Add((component, check));

            // 标题行：标题 + 必需标注（纯文字，不做装饰徽章）。
            var titleRow = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Spacing = 8,
            };
            titleRow.Children.Add(new TextBlock
            {
                Text = string.IsNullOrWhiteSpace(component.Title)
                    ? component.Id
                    : component.Title,
                FontSize = 14,
                FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                TextWrapping = TextWrapping.Wrap,
                // 前景不赋值，走默认主题文字色，深浅色自动跟随。
            });
            if (component.Required)
            {
                titleRow.Children.Add(new TextBlock
                {
                    Text = _strings.Get("component_required"),
                    FontSize = 12,
                    VerticalAlignment = VerticalAlignment.Center,
                    Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
                });
            }

            var texts = new StackPanel { Spacing = 2 };
            texts.Children.Add(titleRow);
            if (!string.IsNullOrWhiteSpace(component.Description))
            {
                texts.Children.Add(new TextBlock
                {
                    Text = component.Description,
                    Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
                });
            }

            var grid = new Grid { ColumnSpacing = 12 };
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition
            {
                Width = new GridLength(1, GridUnitType.Star),
            });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            Grid.SetColumn(check, 0);
            grid.Children.Add(check);
            Grid.SetColumn(texts, 1);
            grid.Children.Add(texts);
            if (component.SizeBytes > 0)
            {
                var size = new TextBlock
                {
                    Text = FormatSize(component.SizeBytes),
                    VerticalAlignment = VerticalAlignment.Center,
                    Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
                };
                Grid.SetColumn(size, 2);
                grid.Children.Add(size);
            }

            // 每组件一行扁平列表，分隔线分行（卡内不再嵌套卡片）；
            // 样式里的 ThemeResource 深浅色自动跟随。
            ComponentsPanel.Children.Add(new Border
            {
                Style = (Style)Application.Current.Resources["ComponentRowStyle"],
                Padding = new Thickness(4, 14, 4, 14),
                Child = grid,
            });
        }

        UpdateSelectedSize();
    }

    /// <summary>
    /// 挑出真正渲染的自定义页：只留 kind=info，不认识的 kind 跳过。
    /// 能力协商：init 带了 capabilities 数组却没声明 custom-pages 时，
    /// 哪怕同时下发了 custom_pages 也不渲染（只用交集里的能力）；
    /// init 完全没带 capabilities（旧协调进程）时不设卡——旧进程不会
    /// 下发 custom_pages，真下发了说明对方有意让前端显示，照常渲染。
    /// </summary>
    private static List<CustomPageInfo> FilterCustomPages(InitData data)
    {
        if (data.CapabilitiesDeclared
            && !data.HasNegotiatedCapability(FrontendCapabilities.CustomPages))
        {
            return new List<CustomPageInfo>();
        }

        return data.CustomPages.Where(page => page.IsSupportedKind).ToList();
    }

    /// <summary>显示第 index 张自定义页：标题/正文 + 按 kind 生成
    /// 控件（text 输入框、checkbox 多选、radio 单选），初值取已存
    /// 答案。标题为空时退到页 id。</summary>
    private void ShowCustomPage(int index)
    {
        if (index < 0 || index >= _customPages.Count)
        {
            ShowPage(WizardPage.Directory);
            return;
        }

        _customPageIndex = index;
        var page = _customPages[index];
        CustomPageTitle.Text = string.IsNullOrWhiteSpace(page.Title) ? page.Id : page.Title;
        CustomPageBody.Text = page.Body;
        CustomPageBody.Visibility = VisibleIf(page.Body.Length > 0);
        CustomFieldsPanel.Children.Clear();
        _answers.TryGetValue(page.Id, out var answer);
        switch (page.Kind)
        {
            case "text":
            {
                var box = new TextBox
                {
                    Text = answer as string ?? page.DefaultValue,
                    PlaceholderText = page.Placeholder,
                    Height = 36,
                };
                AutomationProperties.SetAutomationId(box, "CustomTextBox");
                box.TextChanged += (_, _) => UpdateFooterState();
                CustomFieldsPanel.Children.Add(box);
                break;
            }
            case "checkbox":
            case "radio":
            {
                foreach (var option in page.Options)
                {
                    var label = string.IsNullOrWhiteSpace(option.Label)
                        ? option.Id
                        : option.Label;
                    FrameworkElement control;
                    if (page.Kind == "checkbox")
                    {
                        var check = new CheckBox
                        {
                            Content = label,
                            IsChecked = answer is string[] choices
                                ? choices.Contains(option.Id)
                                : option.Default,
                            MinWidth = 0,
                        };
                        AutomationProperties.SetAutomationId(
                            check, $"CustomOption_{option.Id}");
                        control = check;
                    }
                    else
                    {
                        var radio = new RadioButton
                        {
                            Content = label,
                            GroupName = $"custom-{page.Id}",
                            IsChecked = answer is string choice
                                ? choice == option.Id
                                : page.DefaultValue == option.Id || option.Default,
                            MinWidth = 0,
                        };
                        AutomationProperties.SetAutomationId(
                            radio, $"CustomOption_{option.Id}");
                        radio.Checked += (_, _) => UpdateFooterState();
                        control = radio;
                    }
                    if (string.IsNullOrWhiteSpace(option.Description))
                    {
                        CustomFieldsPanel.Children.Add(control);
                    }
                    else
                    {
                        var stack = new StackPanel { Spacing = 2 };
                        stack.Children.Add(control);
                        stack.Children.Add(new TextBlock
                        {
                            Text = option.Description,
                            Margin = new Thickness(28, 0, 0, 0),
                            Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
                        });
                        CustomFieldsPanel.Children.Add(stack);
                    }
                }
                break;
            }
        }
        ShowPage(WizardPage.Custom);
    }

    /// <summary>离开当前自定义页前把控件值读回 _answers。</summary>
    private void CaptureCustomAnswer()
    {
        if (_page != WizardPage.Custom
            || _customPageIndex < 0
            || _customPageIndex >= _customPages.Count)
        {
            return;
        }
        var page = _customPages[_customPageIndex];
        switch (page.Kind)
        {
            case "text":
                if (FindCustomControl<TextBox>("CustomTextBox") is { } box)
                {
                    _answers[page.Id] = box.Text.Trim();
                }
                break;
            case "checkbox":
                _answers[page.Id] = page.Options
                    .Where(o => FindCustomControl<CheckBox>($"CustomOption_{o.Id}")
                        is { IsChecked: true })
                    .Select(o => o.Id)
                    .ToArray();
                break;
            case "radio":
                _answers[page.Id] = page.Options
                    .FirstOrDefault(o => FindCustomControl<RadioButton>(
                        $"CustomOption_{o.Id}") is { IsChecked: true })?.Id ?? "";
                break;
        }
    }

    private T? FindCustomControl<T>(string automationId) where T : FrameworkElement
    {
        foreach (var child in CustomFieldsPanel.Children)
        {
            if (child is T direct
                && AutomationProperties.GetAutomationId(direct) == automationId)
            {
                return direct;
            }
            if (child is StackPanel stack)
            {
                foreach (var inner in stack.Children)
                {
                    if (inner is T nested
                        && AutomationProperties.GetAutomationId(nested) == automationId)
                    {
                        return nested;
                    }
                }
            }
        }
        return null;
    }

    /// <summary>当前自定义页的必填项是否已满足（决定下一步可用）。</summary>
    private bool CustomPageSatisfied()
    {
        if (_page != WizardPage.Custom
            || _customPageIndex < 0
            || _customPageIndex >= _customPages.Count)
        {
            return true;
        }
        var page = _customPages[_customPageIndex];
        if (!page.Required)
        {
            return true;
        }
        return page.Kind switch
        {
            "text" => FindCustomControl<TextBox>("CustomTextBox") is { } box
                && box.Text.Trim().Length > 0,
            "radio" => page.Options.Any(o =>
                FindCustomControl<RadioButton>($"CustomOption_{o.Id}")
                    is { IsChecked: true }),
            "checkbox" => page.Options.Any(o =>
                FindCustomControl<CheckBox>($"CustomOption_{o.Id}")
                    is { IsChecked: true }),
            _ => true,
        };
    }

    // ---------- 页面切换与页脚状态 ----------

    private void ShowPage(WizardPage page)
    {
        _page = page;
        LoadingPage.Visibility = VisibleIf(page == WizardPage.Loading);
        WelcomePage.Visibility = VisibleIf(page == WizardPage.Welcome);
        LicensePage.Visibility = VisibleIf(page == WizardPage.License);
        ScopePage.Visibility = VisibleIf(page == WizardPage.Scope);
        ComponentsPage.Visibility = VisibleIf(page == WizardPage.Components);
        CustomPage.Visibility = VisibleIf(page == WizardPage.Custom);
        DirectoryPage.Visibility = VisibleIf(page == WizardPage.Directory);
        ProgressPage.Visibility = VisibleIf(page == WizardPage.Progress);
        ResultPage.Visibility = VisibleIf(page == WizardPage.Result);
        ApplyStepStates();
        UpdateFooterState();

        // 主操作获得焦点，键盘 Enter 直接推进向导。
        var primary = page switch
        {
            WizardPage.Welcome when IsUninstall => UninstallButton,
            WizardPage.Welcome when IsRepair => RepairButton,
            WizardPage.Welcome when IsUpdate => UpdateButton,
            WizardPage.Welcome or WizardPage.License or WizardPage.Scope
                or WizardPage.Components or WizardPage.Custom => NextButton,
            WizardPage.Directory => InstallButton,
            WizardPage.Result => FinishButton,
            _ => null,
        };
        primary?.Focus(FocusState.Programmatic);
    }

    private static Visibility VisibleIf(bool visible) =>
        visible ? Visibility.Visible : Visibility.Collapsed;

    private void UpdateFooterState()
    {
        BackButton.Visibility = VisibleIf(
            _page is WizardPage.License or WizardPage.Scope or WizardPage.Components
                or WizardPage.Custom or WizardPage.Directory);
        NextButton.Visibility = VisibleIf(!IsUninstall && !IsUpdate && !IsRepair &&
            _page is WizardPage.Welcome or WizardPage.License or WizardPage.Scope
                or WizardPage.Components or WizardPage.Custom);
        InstallButton.Visibility = VisibleIf(_page == WizardPage.Directory);
        UninstallButton.Visibility = VisibleIf(
            IsUninstall && _page == WizardPage.Welcome);
        UpdateButton.Visibility = VisibleIf(
            IsUpdate && _page == WizardPage.Welcome);
        RepairButton.Visibility = VisibleIf(
            IsRepair && _page == WizardPage.Welcome);
        FinishButton.Visibility = VisibleIf(_page == WizardPage.Result);
        // 安装进行中与结果页不给取消：前者事务不打断，后者用完成/关闭收尾。
        CancelButton.Visibility = VisibleIf(
            _init is not { Passive: true }
            && _page is not WizardPage.Progress and not WizardPage.Result);

        NextButton.IsEnabled = (_page != WizardPage.License
            || AgreeCheckBox.IsChecked == true) && CustomPageSatisfied();
        InstallButton.IsEnabled = IsValidInstallDir(DirTextBox.Text);
        DirErrorText.Visibility = VisibleIf(
            _page == WizardPage.Directory && !IsValidInstallDir(DirTextBox.Text));
        DirErrorText.Text = _strings.Get("dir_invalid", _init?.App);
    }

    private static bool IsValidInstallDir(string? text)
    {
        var dir = text?.Trim() ?? "";
        if (dir.Length == 0 || dir.Contains('{') || dir.Contains('}'))
        {
            // 含 {ProgramFiles} 之类未展开占位符说明协调进程下发有误，
            // 在前端拦下并提示，比发给 worker 再失败好定位。
            return false;
        }

        if (dir.IndexOfAny(Path.GetInvalidPathChars()) >= 0 || !Path.IsPathRooted(dir))
        {
            return false;
        }

        // 不许装到盘符根目录（如 C:\）。
        var root = Path.GetPathRoot(dir) ?? "";
        return dir.TrimEnd('\\', '/').Length > root.TrimEnd('\\', '/').Length;
    }

    // ---------- 按钮动作 ----------

    private void OnNextClick(object sender, RoutedEventArgs e)
    {
        switch (_page)
        {
            case WizardPage.Welcome:
                ShowPage(WizardPage.License);
                break;
            case WizardPage.License:
                if (AgreeCheckBox.IsChecked == true)
                {
                    ShowPage(HasScopePage ? WizardPage.Scope : WizardPage.Components);
                }
                break;
            case WizardPage.Scope:
                // Directory follows the scope unless hand-edited.
                if (_init is not null)
                {
                    var from = ChosenScope == "user" ? _init.MachineDir : _init.UserDir;
                    var to = ChosenScope == "user" ? _init.UserDir : _init.MachineDir;
                    if (to.Length > 0
                        && (DirTextBox.Text == from || DirTextBox.Text == _init.DefaultDir))
                    {
                        DirTextBox.Text = to;
                    }
                }
                ShowPage(WizardPage.Components);
                break;
            case WizardPage.Components:
                // 自定义页插在组件页之后：有就先逐页走完，没有直达目录页
                //（与加自定义页之前完全一致）。
                if (_customPages.Count > 0)
                {
                    ShowCustomPage(0);
                }
                else
                {
                    ShowPage(WizardPage.Directory);
                }
                break;
            case WizardPage.Custom:
                CaptureCustomAnswer();
                if (_customPageIndex + 1 < _customPages.Count)
                {
                    ShowCustomPage(_customPageIndex + 1);
                }
                else
                {
                    ShowPage(WizardPage.Directory);
                }
                break;
        }
    }

    private void OnBackClick(object sender, RoutedEventArgs e)
    {
        switch (_page)
        {
            case WizardPage.License:
                ShowPage(WizardPage.Welcome);
                break;
            case WizardPage.Scope:
                ShowPage(WizardPage.License);
                break;
            case WizardPage.Components:
                ShowPage(HasScopePage ? WizardPage.Scope : WizardPage.License);
                break;
            case WizardPage.Custom:
                CaptureCustomAnswer();
                if (_customPageIndex > 0)
                {
                    ShowCustomPage(_customPageIndex - 1);
                }
                else
                {
                    ShowPage(WizardPage.Components);
                }
                break;
            case WizardPage.Directory:
                if (_customPages.Count > 0)
                {
                    ShowCustomPage(_customPages.Count - 1);
                }
                else
                {
                    ShowPage(WizardPage.Components);
                }
                break;
        }
    }

    private async void OnBrowseClick(object sender, RoutedEventArgs e)
    {
        // 前端不提权（app.manifest asInvoker），FolderPicker 在用户会话里
        // 正常工作；unpackaged 下必须用 InitializeWithWindow 绑窗口句柄，
        // 否则选择器弹不出来。提权写盘是 worker 的事，与选目录无关。
        try
        {
            var picker = new FolderPicker
            {
                SuggestedStartLocation = PickerLocationId.ComputerFolder,
            };
            picker.FileTypeFilter.Add("*");
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));

            var folder = await picker.PickSingleFolderAsync();
            if (folder is not null && !string.IsNullOrWhiteSpace(folder.Path))
            {
                // 就用用户选的路径本身，不擅自再拼一层应用名子目录，
                // 所见即所装，CI 断言也稳定。
                DirTextBox.Text = folder.Path;
            }
        }
        catch (Exception ex)
        {
            DirErrorText.Text = ex.Message;
            DirErrorText.Visibility = Visibility.Visible;
        }
    }

    private async void OnInstallClick(object sender, RoutedEventArgs e)
    {
        if (_init is null || !IsValidInstallDir(DirTextBox.Text))
        {
            return;
        }

        var options = new InstallOptions
        {
            Dir = DirTextBox.Text.Trim(),
            Components = _componentChecks
                .Where(c => c.Info.Required || c.Check.IsChecked == true)
                .Select(c => c.Info.Id)
                .ToList(),
            DesktopShortcut = DesktopShortcutCheckBox.IsChecked == true,
            StartMenuShortcut = StartMenuShortcutCheckBox.IsChecked == true,
            Answers = new Dictionary<string, object>(_answers),
            Scope = ChosenScope,
        };

        _installing = true;
        LogTextBox.Text = "";
        ResetProgressDisplay();
        ShowPage(WizardPage.Progress);
        StartProgressDisplay();

        if (_launch.IsPreview)
        {
            RunPreviewInstall(options);
            return;
        }

        try
        {
            await _client!.SendInstallAsync(options);
        }
        catch (Exception ex)
        {
            _installing = false;
            _finished = true;
            ShowErrorResult(
                _strings.Get("connection_lost_title"),
                _strings.Get("connection_lost_body"),
                detail: ex.Message,
                exitCode: null);
        }
    }

    private async void OnUninstallClick(object sender, RoutedEventArgs e)
    {
        if (_init is null || !IsUninstall)
        {
            return;
        }

        _installing = true;
        LogTextBox.Text = "";
        ResetProgressDisplay();
        ShowPage(WizardPage.Progress);
        StartProgressDisplay();
        try
        {
            await _client!.SendUninstallAsync(KeepDataCheckBox.IsChecked == true);
        }
        catch (Exception ex)
        {
            _installing = false;
            _finished = true;
            ShowErrorResult(
                _strings.Get("connection_lost_title"),
                _strings.Get("connection_lost_body"),
                detail: ex.Message,
                exitCode: null);
        }
    }

    private async void OnUpdateClick(object sender, RoutedEventArgs e)
    {
        if (_init is null || !IsUpdate)
        {
            return;
        }
        if (_init.Update is { UpToDate: true })
        {
            Close();
            return;
        }
        // 主程序运行中先提示关闭；关掉后再点即可继续（此处复查，
        // 不只看 init 时的状态）。
        if (MainProcessRunning())
        {
            var dialog = new ContentDialog
            {
                Title = _strings.Get("update_title", _init.App),
                Content = _strings.Get("update_running", _init.App),
                CloseButtonText = _strings.Get("close", _init.App),
                XamlRoot = RootGrid.XamlRoot,
            };
            await dialog.ShowAsync();
            return;
        }

        _installing = true;
        LogTextBox.Text = "";
        ResetProgressDisplay();
        ShowPage(WizardPage.Progress);
        StartProgressDisplay();
        try
        {
            await _client!.SendUpdateAsync();
        }
        catch (Exception ex)
        {
            _installing = false;
            _finished = true;
            ShowErrorResult(
                _strings.Get("connection_lost_title"),
                _strings.Get("connection_lost_body"),
                detail: ex.Message,
                exitCode: null);
        }
    }

    private async void OnRepairClick(object sender, RoutedEventArgs e)
    {
        if (_init is null || !IsRepair)
        {
            return;
        }
        _installing = true;
        LogTextBox.Text = "";
        ResetProgressDisplay();
        ShowPage(WizardPage.Progress);
        StartProgressDisplay();
        try
        {
            await _client!.SendRepairAsync();
        }
        catch (Exception ex)
        {
            _installing = false;
            _finished = true;
            ShowErrorResult(
                _strings.Get("connection_lost_title"),
                _strings.Get("connection_lost_body"),
                detail: ex.Message,
                exitCode: null);
        }
    }

    /// <summary>主程序是否正从安装目录运行（按进程映像路径比对，
    /// 查不到的进程跳过，不误拦）。</summary>
    private bool MainProcessRunning()
    {
        var mainExe = _init?.App.MainExe ?? "";
        var dir = _init?.DefaultDir ?? "";
        if (string.IsNullOrWhiteSpace(dir))
        {
            return false;
        }
        var target = string.IsNullOrWhiteSpace(mainExe)
            ? null
            : Path.GetFullPath(Path.Combine(dir, mainExe));
        foreach (var process in Process.GetProcesses())
        {
            try
            {
                if (process.Id == Environment.ProcessId)
                {
                    continue;
                }
                var image = process.MainModule?.FileName;
                if (string.IsNullOrWhiteSpace(image))
                {
                    continue;
                }
                if (target is not null)
                {
                    if (string.Equals(Path.GetFullPath(image), target,
                            StringComparison.OrdinalIgnoreCase))
                    {
                        return true;
                    }
                }
                else if (image.StartsWith(
                             Path.GetFullPath(dir).TrimEnd('\\') + "\\",
                             StringComparison.OrdinalIgnoreCase) &&
                         !image.EndsWith("\\uninstall.exe",
                             StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            catch
            {
                // 无权限查询的进程跳过。
            }
            finally
            {
                process.Dispose();
            }
        }
        return false;
    }

    private async void OnUpdateNotesClick(object sender, RoutedEventArgs e)
    {
        var url = _init?.Update?.NotesUrl;
        if (string.IsNullOrWhiteSpace(url))
        {
            return;
        }
        try
        {
            await Windows.System.Launcher.LaunchUriAsync(new Uri(url));
        }
        catch
        {
            // 打开失败不挡更新。
        }
    }

    /// <summary>预览模式假进度：只演版式与状态流转，不写任何文件。</summary>
    private void RunPreviewInstall(InstallOptions options)
    {
        _previewPercent = 0;
        AppendLog(_strings.IsChinese
            ? $"预览模式：目标目录 {options.Dir}，组件 {string.Join(", ", options.Components)}"
            : $"Preview mode: target {options.Dir}, components {string.Join(", ", options.Components)}");

        _previewTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(240) };
        _previewTimer.Tick += (_, _) =>
        {
            _previewPercent = Math.Min(100, _previewPercent + 10);
            UpdateProgress(_previewPercent,
                _strings.IsChinese ? "预览进度" : "Preview progress");
            AppendLog(_strings.IsChinese
                ? $"预览日志 {_previewPercent}%"
                : $"Preview log {_previewPercent}%");

            if (_previewPercent >= 100)
            {
                _previewTimer?.Stop();
                _previewTimer = null;
                _finished = true;
                _installedDir = options.Dir;
                _pendingResult = () =>
                {
                    _installing = false;
                    ShowResult(success: true, _strings.Get("done_title"),
                        _strings.Get("preview_done_body"), detail: options.Dir, exitCode: null);
                };
            }
        };
        _previewTimer.Start();
    }

    private void OnCancelClick(object sender, RoutedEventArgs e)
    {
        if (!_installing)
        {
            _ = CancelAndExitAsync();
        }
    }

    private async Task CancelAndExitAsync()
    {
        if (_cancelSent)
        {
            return;
        }

        _cancelSent = true;
        _previewTimer?.Stop();
        try
        {
            if (_client is not null)
            {
                await _client.SendCancelAsync();
            }
        }
        catch
        {
            // cancel 发不出去也照常退出：管道一断协调进程就知道前端没了。
        }

        _client?.Dispose();
        Application.Current.Exit();
    }

    private void OnFinishClick(object sender, RoutedEventArgs e)
    {
        // 勾了「完成后启动」就先拉起主程序再退出；启动失败不阻断退出，
        // 安装本身已经成功，不该因为拉不起程序把用户卡在完成页。
        if (LaunchCheckBox.Visibility == Visibility.Visible
            && LaunchCheckBox.IsChecked == true)
        {
            TryLaunchInstalledApp();
        }

        _client?.Dispose();
        Application.Current.Exit();
    }

    /// <summary>启动安装目录下的主程序（init.app.main_exe）。
    /// main_exe 必须是相对路径且不含 .. 段，拼出的完整路径必须仍在
    /// 安装目录内；任一校验不过或文件不存在就静默放弃。前端不提权，
    /// 拉起的是普通用户进程，与安装 worker 无关。</summary>
    private void TryLaunchInstalledApp()
    {
        try
        {
            var mainExe = _init?.App.MainExe.Trim() ?? "";
            if (mainExe.Length == 0 || string.IsNullOrWhiteSpace(_installedDir)
                || Path.IsPathRooted(mainExe))
            {
                return;
            }

            foreach (var segment in mainExe.Split('\\', '/'))
            {
                if (segment == "..")
                {
                    return;
                }
            }

            var installRoot = Path.GetFullPath(_installedDir);
            var exePath = Path.GetFullPath(Path.Combine(installRoot, mainExe));
            if (!exePath.StartsWith(
                    installRoot.TrimEnd('\\', '/') + Path.DirectorySeparatorChar,
                    StringComparison.OrdinalIgnoreCase)
                || !File.Exists(exePath))
            {
                return;
            }

            Process.Start(new ProcessStartInfo
            {
                FileName = exePath,
                WorkingDirectory = installRoot,
                UseShellExecute = true,
            });
        }
        catch
        {
            // 启动失败不阻断退出（见 OnFinishClick）。
        }
    }

    // ---------- 进度与结果 ----------

    /// <summary>真实进度事件只抬目标值并排队阶段文案；显示值由
    /// 50ms 定时器平滑推进（见 AdvanceProgressDisplay）。</summary>
    private void UpdateProgress(int percent, string stageText)
    {
        var clamped = Math.Clamp(percent, 0, 100);
        _targetPercent = Math.Max(_targetPercent, clamped);
        if (!string.IsNullOrWhiteSpace(stageText))
        {
            _stageQueue.Enqueue((clamped, stageText));
        }
    }

    private void ResetProgressDisplay()
    {
        _displayPercent = 0;
        _targetPercent = 0;
        _stageQueue.Clear();
        _pendingResult = null;
        InstallProgressBar.Value = 0;
        ProgressPercentText.Text = "0%";
        ProgressStageText.Text = "";
    }

    private void StartProgressDisplay()
    {
        _progressStart = DateTimeOffset.UtcNow;
        _progressTimer?.Stop();
        _progressTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(50) };
        _progressTimer.Tick += (_, _) => AdvanceProgressDisplay();
        _progressTimer.Start();
    }

    /// <summary>一帧平滑推进：显示百分比向真实目标递增，上限为
    /// 已用时/最短展示时长对应的百分比——小包约 min_progress_ms
    /// 扫完 0-100，阶段文案跟随显示百分比逐条亮出看得清；大包
    /// 真实进度慢于上限时以真实进度为准。终局（完成/错误）等
    /// 最短时长走完且成功时扫到 100 才切完成页。</summary>
    private void AdvanceProgressDisplay()
    {
        var minMs = _init?.MinProgressMs ?? 3500;
        var elapsedMs = (DateTimeOffset.UtcNow - _progressStart).TotalMilliseconds;
        var ceiling = minMs > 0 ? Math.Min(100, elapsedMs / minMs * 100) : 100;
        var cap = Math.Min(_targetPercent, ceiling);
        if (_displayPercent < cap)
        {
            var step = Math.Max(1.5, (cap - _displayPercent) * 0.35);
            _displayPercent = Math.Min(cap, _displayPercent + step);
        }

        InstallProgressBar.Value = _displayPercent;
        ProgressPercentText.Text = $"{(int)Math.Floor(_displayPercent)}%";

        string? stage = null;
        while (_stageQueue.Count > 0 && _stageQueue.Peek().Percent <= _displayPercent + 0.5)
        {
            stage = _stageQueue.Dequeue().Text;
        }

        if (stage is not null)
        {
            ProgressStageText.Text = stage;
        }

        if (_pendingResult is not null
            && elapsedMs >= minMs
            && (_targetPercent < 100 || _displayPercent >= 99.5))
        {
            var pending = _pendingResult;
            _pendingResult = null;
            _progressTimer?.Stop();
            _progressTimer = null;
            if (_targetPercent >= 100)
            {
                _displayPercent = 100;
                InstallProgressBar.Value = 100;
                ProgressPercentText.Text = "100%";
            }

            pending();
        }
    }

    private void AppendLog(string message)
    {
        if (string.IsNullOrWhiteSpace(message))
        {
            return;
        }

        var text = LogTextBox.Text + message.TrimEnd() + "\r\n";
        // 日志上限约 200K 字符，防长安装把 TextBox 拖卡；截头保留尾部。
        if (text.Length > 200_000)
        {
            text = text[^200_000..];
        }

        LogTextBox.Text = text;
        LogTextBox.SelectionStart = LogTextBox.Text.Length;
    }

    private void ShowErrorResult(string title, string body, string detail, int? exitCode)
    {
        ShowResult(success: false, title, body, detail, exitCode);
    }

    private void ShowResult(bool success, string title, string body, string detail, int? exitCode)
    {
        _resultSuccess = success;

        // 线性图标：成功对勾 / 错误徽章，Segoe Fluent Icons 码位，
        // 放在居中圆圈底衬里（中性层刷）。
        ResultIcon.Glyph = success ? "\uE73E" : "\uEA39";
        if (success)
        {
            ResultIcon.ClearValue(FontIcon.ForegroundProperty);
        }
        else
        {
            var dark = RootGrid.ActualTheme == ElementTheme.Dark;
            ResultIcon.Foreground = new SolidColorBrush(
                dark ? ColorHelper.FromArgb(255, 255, 153, 164)
                     : ColorHelper.FromArgb(255, 196, 43, 27));
        }

        ResultTitle.Text = title;
        ResultBody.Text = body;
        // 目录信息区：成功时 detail 是安装目录；错误时 detail 是错误
        // 信息文本，同样可选中复制，标签随之切换语义靠
        // ResultDirLabel 只在成功时显示，错误时卡片无标签。
        ResultDetail.Text = detail;
        ResultDirCard.Visibility = VisibleIf(!string.IsNullOrWhiteSpace(detail));
        ResultDirLabel.Visibility = VisibleIf(success);
        ResultCodeText.Text = exitCode is null
            ? ""
            : _strings.Get("error_code").Replace("{code}", exitCode.Value.ToString());
        ResultCodeText.Visibility = VisibleIf(exitCode is not null);
        // 「完成后启动」仅成功且协调进程下发了 main_exe 时显示，
        // 默认不勾；错误页不显示。
        LaunchCheckBox.IsChecked = false;
        LaunchCheckBox.Visibility = VisibleIf(
            success && !IsUninstall && !IsUpdate && !IsRepair
            && !string.IsNullOrWhiteSpace(_init?.App.MainExe));
        FinishButton.Content = success
            ? _strings.Get("finish", _init?.App)
            : _strings.Get("close", _init?.App);
        if (_init is { Passive: true })
        {
            // Passive mode has no finish page.
            _suppressCancelOnClose = true;
            Close();
            return;
        }
        ShowPage(WizardPage.Result);
    }
}
