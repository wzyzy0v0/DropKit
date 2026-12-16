using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;
using Windows.Storage;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace DropKit.Builder;

/// <summary>
/// DropKit 图形打包器：拖文件、填表单、预览欢迎页，一键生成单文件
/// 安装包。生成走现有 pack 引擎（dropkit.exe build），配置是同一份
/// TOML，与 CLI 互通。工具位置：--tools 指定目录，或打包器 exe 同
/// 目录下的 dropkit.exe / dropkit-stub.exe / ui 发布目录；找不到时
/// 界面明确提示改用 CLI。无 Windows App Runtime 时本程序起不来，
/// 同样用 CLI（dropkit build）打包，功能一致。
/// </summary>
public sealed partial class MainWindow : Window
{
    private sealed class FileItem
    {
        public required string Source { get; init; }
        public required string Dest { get; init; }
        public long Size { get; init; }
        public string Component { get; set; } = "core";
    }

    private readonly BuilderOptions _options;
    private readonly List<FileItem> _files = new();
    private string? _configDir;

    /// <summary>打开的原配置全文。重新保存时未建模段落
    /// （[[ui.pages]] 等）经 ConfigPreserve 逐字保留。</summary>
    private string? _originalToml;

    public MainWindow(BuilderOptions options)
    {
        _options = options;
        InitializeComponent();
        SetupWindowChrome();
        LoadLogo();
        WireEvents();
        if (options.Sample)
        {
            FillSample();
        }
        if (!string.IsNullOrWhiteSpace(options.ConfigPath))
        {
            _ = LoadConfigAsync(options.ConfigPath, options.BuildOutput);
        }
        RefreshPreview();
    }

    public void ShowError(string message) => StatusText.Text = message;

    private void SetupWindowChrome()
    {
        Title = "DropKit 打包器";
        try
        {
            ExtendsContentIntoTitleBar = true;
            SetTitleBar(TitleBarGrid);
            var titleBar = AppWindow.TitleBar;
            titleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
            titleBar.ButtonBackgroundColor = Microsoft.UI.Colors.Transparent;
            titleBar.ButtonInactiveBackgroundColor = Microsoft.UI.Colors.Transparent;
        }
        catch
        {
            try { ExtendsContentIntoTitleBar = false; } catch { }
        }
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
        AppWindow.Resize(new SizeInt32(1080, 720));
        RootGrid.Loaded += (_, _) =>
        {
            try
            {
                var scale = RootGrid.XamlRoot?.RasterizationScale ?? 1.0;
                var width = (int)Math.Round(1080 * scale);
                var height = (int)Math.Round(720 * scale);
                AppWindow.Resize(new SizeInt32(width, height));
                var area = DisplayArea.GetFromWindowId(
                    AppWindow.Id, DisplayAreaFallback.Primary);
                if (area is not null)
                {
                    var work = area.WorkArea;
                    AppWindow.Move(new PointInt32(
                        work.X + Math.Max(0, (work.Width - width) / 2),
                        work.Y + Math.Max(0, (work.Height - height) / 2)));
                }
            }
            catch { }
        };
    }

    private void LoadLogo()
    {
        try
        {
            var path = Path.Combine(AppContext.BaseDirectory, "Assets", "logo.png");
            if (File.Exists(path))
            {
                var image = new BitmapImage(new Uri(path));
                TitleBarIcon.Source = image;
                PreviewIcon.Source = image;
            }
        }
        catch { }
    }

    private void WireEvents()
    {
        foreach (var box in new[]
                 {
                     AppNameBox, VersionBox, PublisherBox, AppIdBox,
                     MainExeBox, InstallDirBox, IconBox,
                 })
        {
            box.TextChanged += (_, _) => RefreshPreview();
        }
        DropCard.DragOver += (_, e) =>
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "添加文件";
        };
        DropCard.Drop += async (_, e) =>
        {
            if (e.DataView.Contains(StandardDataFormats.StorageItems))
            {
                var items = await e.DataView.GetStorageItemsAsync();
                foreach (var item in items)
                {
                    AddPath(item.Path);
                }
            }
        };
        AddFilesButton.Click += async (_, _) =>
        {
            var picker = new FileOpenPicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeFilter.Add("*");
            foreach (var file in await picker.PickMultipleFilesAsync())
            {
                AddPath(file.Path);
            }
        };
        AddFolderButton.Click += async (_, _) =>
        {
            var picker = new FolderPicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeFilter.Add("*");
            var folder = await picker.PickSingleFolderAsync();
            if (folder is not null)
            {
                AddPath(folder.Path);
            }
        };
        OpenConfigButton.Click += async (_, _) =>
        {
            var picker = new FileOpenPicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeFilter.Add(".toml");
            var file = await picker.PickSingleFileAsync();
            if (file is not null)
            {
                await LoadConfigAsync(file.Path, null);
            }
        };
        SaveConfigButton.Click += async (_, _) =>
        {
            var picker = new FileSavePicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeChoices.Add("TOML 配置", new List<string> { ".toml" });
            picker.SuggestedFileName = "installer";
            var file = await picker.PickSaveFileAsync();
            if (file is not null)
            {
                await File.WriteAllTextAsync(file.Path, BuildToml(Path.GetDirectoryName(file.Path)));
                _configDir = Path.GetDirectoryName(file.Path);
                StatusText.Text = $"配置已保存：{file.Path}";
            }
        };
        BuildButton.Click += async (_, _) => await BuildAsync(null);
        InstallerIconBox.IsEnabled = false;
        InstallerIconBrowseButton.IsEnabled = false;
        UninstallerIconBox.IsEnabled = false;
        UninstallerIconBrowseButton.IsEnabled = false;
        WirePresetsAndBrowse();
    }

    private async Task<string?> PickFileAsync(params string[] extensions)
    {
        var picker = new FileOpenPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        foreach (var ext in extensions)
        {
            picker.FileTypeFilter.Add(ext);
        }
        var file = await picker.PickSingleFileAsync();
        return file?.Path;
    }

    private void WirePresetsAndBrowse()
    {
        TemplateBox.SelectionChanged += (_, _) => ApplyTemplate(TemplateBox.SelectedIndex);
        InstallDirPresetBox.SelectionChanged += (_, _) => ApplyInstallDirPreset();
        LicensePresetBox.SelectionChanged += async (_, _) =>
        {
            if (LicensePresetBox.SelectedIndex == 1)
            {
                var dir = Path.Combine(Path.GetTempPath(), "DropKitBuilder");
                Directory.CreateDirectory(dir);
                var path = Path.Combine(dir, "license.txt");
                var holder = string.IsNullOrWhiteSpace(PublisherBox.Text)
                    ? AppNameBox.Text.Trim() : PublisherBox.Text.Trim();
                await File.WriteAllTextAsync(path, MitLicenseText(holder));
                LicenseBox.Text = path;
                StatusText.Text = "已生成 MIT 许可文本。";
            }
            else if (LicensePresetBox.SelectedIndex == 0)
            {
                LicenseBox.Text = "";
            }
            else
            {
                var path = await PickFileAsync(".txt", ".md", "*");
                if (path is not null) LicenseBox.Text = path;
            }
        };
        ComponentPresetBox.SelectionChanged += (_, _) => ApplyComponentPreset();
        FeedPresetBox.SelectionChanged += (_, _) =>
        {
            FeedUrlBox.Text = FeedPresetBox.SelectedIndex switch
            {
                1 => "https://github.com/owner/repo/releases/latest/download/feed.json",
                2 => FeedUrlBox.Text,
                _ => "",
            };
        };
        MainExeBrowseButton.Click += async (_, _) =>
        {
            var path = await PickFileAsync(".exe", "*");
            if (path is null) return;
            if (!_files.Any(f => f.Source.Equals(path, StringComparison.OrdinalIgnoreCase)))
            {
                AddPath(path);
            }
            MainExeBox.Text = Path.GetFileName(path);
            RefreshPreview();
        };
        IconBrowseButton.Click += async (_, _) =>
        {
            var path = await PickFileAsync(".ico", ".png");
            if (path is not null)
            {
                IconBox.Text = path;
                RefreshPreview();
            }
        };
        InstallerIconBrowseButton.Click += async (_, _) =>
        {
            var path = await PickFileAsync(".ico", ".png");
            if (path is not null)
            {
                InstallerIconBox.Text = path;
                InstallerIconPresetBox.SelectedIndex = 1;
            }
        };
        UninstallerIconBrowseButton.Click += async (_, _) =>
        {
            var path = await PickFileAsync(".ico", ".png");
            if (path is not null)
            {
                UninstallerIconBox.Text = path;
                UninstallerIconPresetBox.SelectedIndex = 1;
            }
        };
        InstallerIconPresetBox.SelectionChanged += (_, _) =>
        {
            if (InstallerIconPresetBox.SelectedIndex == 0)
            {
                InstallerIconBox.Text = "";
            }
            InstallerIconBox.IsEnabled = InstallerIconPresetBox.SelectedIndex == 1;
            InstallerIconBrowseButton.IsEnabled =
                InstallerIconPresetBox.SelectedIndex == 1;
        };
        UninstallerIconPresetBox.SelectionChanged += (_, _) =>
        {
            if (UninstallerIconPresetBox.SelectedIndex == 0)
            {
                UninstallerIconBox.Text = "";
            }
            UninstallerIconBox.IsEnabled = UninstallerIconPresetBox.SelectedIndex == 1;
            UninstallerIconBrowseButton.IsEnabled =
                UninstallerIconPresetBox.SelectedIndex == 1;
        };
        LicenseBrowseButton.Click += async (_, _) =>
        {
            var path = await PickFileAsync(".txt", ".md", "*");
            if (path is not null)
            {
                LicenseBox.Text = path;
                LicensePresetBox.SelectedIndex = 2;
            }
        };
        OutputBrowseButton.Click += async (_, _) =>
        {
            var picker = new FileSavePicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeChoices.Add("安装包", new List<string> { ".exe" });
            picker.SuggestedFileName =
                $"{(string.IsNullOrWhiteSpace(AppNameBox.Text) ? "My App" : AppNameBox.Text.Trim())}-Setup";
            var file = await picker.PickSaveFileAsync();
            if (file is not null) OutputBox.Text = file.Path;
        };
    }

    private static string MitLicenseText(string holder) =>
        $"MIT License\n\nCopyright (c) {DateTime.Now.Year} {holder}\n\n" +
        "Permission is hereby granted, free of charge, to any person obtaining a copy\n" +
        "of this software and associated documentation files (the \"Software\"), to deal\n" +
        "in the Software without restriction, including without limitation the rights\n" +
        "to use, copy, modify, merge, publish, distribute, sublicense, and/or sell\n" +
        "copies of the Software, and to permit persons to whom the Software is\n" +
        "furnished to do so, subject to the following conditions:\n\n" +
        "The above copyright notice and this permission notice shall be included in all\n" +
        "copies or substantial portions of the Software.\n\n" +
        "THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR\n" +
        "IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,\n" +
        "FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE\n" +
        "AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER\n" +
        "LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,\n" +
        "OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE\n" +
        "SOFTWARE.\n";

    private string AppSlug()
    {
        var raw = string.IsNullOrWhiteSpace(AppNameBox.Text) ? "my-app" : AppNameBox.Text.Trim();
        var slug = Regex.Replace(raw.ToLowerInvariant(), "[^a-z0-9]+", "-").Trim('-');
        return slug.Length == 0 ? "my-app" : slug;
    }

    private void ApplyTemplate(int index)
    {
        var slug = AppSlug();
        var pascal = string.Concat(slug.Split('-')
            .Select(w => w.Length == 0 ? "" : char.ToUpperInvariant(w[0]) + w[1..]));
        DesktopShortcutCheck.IsChecked = true;
        StartMenuShortcutCheck.IsChecked = true;
        AutostartCheck.IsChecked = index is 1 or 5;
        if (index is 2 or 5)
        {
            AssocExtBox.Text = "." + slug.Replace("-", "");
            AssocProgIdBox.Text = pascal + ".Document";
        }
        if (index == 5)
        {
            ProtocolBox.Text = slug.Replace("-", "");
        }
        DepWarCheck.IsChecked = index == 3;
        DepDotnetCheck.IsChecked = index == 3;
        DepWebView2Check.IsChecked = index == 4;
        if (index != 3 && index != 4)
        {
            DepVcCheck.IsChecked = false;
        }
        ApplyInstallDirPreset();
        StatusText.Text = "已套用模板，选项可再改。";
    }

    private void ApplyInstallDirPreset()
    {
        var name = string.IsNullOrWhiteSpace(AppNameBox.Text) ? "My App" : AppNameBox.Text.Trim();
        var publisher = string.IsNullOrWhiteSpace(PublisherBox.Text)
            ? "Publisher" : PublisherBox.Text.Trim();
        InstallDirBox.Text = InstallDirPresetBox.SelectedIndex switch
        {
            1 => $@"{{ProgramFiles}}\{publisher}\{name}",
            2 => $@"C:\Program Files (x86)\{name}",
            _ => $@"{{ProgramFiles}}\{name}",
        };
        RefreshPreview();
    }

    private void ApplyComponentPreset()
    {
        foreach (var file in _files)
        {
            file.Component = ComponentPresetBox.SelectedIndex == 1
                ? "core"
                : file.Dest.EndsWith(".md", StringComparison.OrdinalIgnoreCase) ||
                  file.Dest.EndsWith(".txt", StringComparison.OrdinalIgnoreCase) ||
                  file.Dest.EndsWith(".pdf", StringComparison.OrdinalIgnoreCase) ||
                  file.Dest.StartsWith("docs/", StringComparison.OrdinalIgnoreCase)
                    ? "docs" : "core";
        }
        RenderFileList();
        RefreshPreview();
    }

    private void FillSample()
    {
        AppNameBox.Text = "Hello App";
        VersionBox.Text = "1.0.0";
        PublisherBox.Text = "Example";
        AppIdBox.Text = "com.example.hello-app";
        MainExeBox.Text = "hello.txt";
        DesktopShortcutCheck.IsChecked = true;
        StartMenuShortcutCheck.IsChecked = true;
        AssocExtBox.Text = ".hello";
        AssocProgIdBox.Text = "HelloApp.Document";
        ProtocolBox.Text = "helloapp";
        TemplateBox.SelectedIndex = 5;
        DepWarCheck.IsChecked = true;
        DepDotnetCheck.IsChecked = true;
        FeedPresetBox.SelectedIndex = 1;
        FeedUrlBox.Text =
            "https://github.com/example/hello-app/releases/latest/download/feed.json";
        OutputBox.Text = @"C:\Users\Public\Desktop\Hello App-Setup.exe";
        InstallDirBox.Text = @"{ProgramFiles}\Hello App";
        _files.Add(new FileItem { Source = "app/hello.txt", Dest = "hello.txt", Size = 616 });
        _files.Add(new FileItem
        {
            Source = "app/hello.txt", Dest = "docs/hello.txt", Size = 616, Component = "docs",
        });
        RenderFileList();
    }

    private void AddPath(string path)
    {
        if (Directory.Exists(path))
        {
            var root = Directory.GetParent(path)?.FullName ?? path;
            foreach (var file in Directory.EnumerateFiles(path, "*", SearchOption.AllDirectories))
            {
                AddFile(file, Path.GetRelativePath(root, file).Replace('\\', '/'));
            }
        }
        else if (File.Exists(path))
        {
            AddFile(path, Path.GetFileName(path));
        }
        RenderFileList();
        RefreshPreview();
    }

    private void AddFile(string source, string dest)
    {
        if (_files.Any(f => f.Dest.Equals(dest, StringComparison.OrdinalIgnoreCase)))
        {
            return;
        }
        _files.Add(new FileItem
        {
            Source = source,
            Dest = dest,
            Size = new FileInfo(source).Length,
        });
        if (string.IsNullOrWhiteSpace(MainExeBox.Text) &&
            dest.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
        {
            MainExeBox.Text = dest;
        }
    }

    private void RenderFileList()
    {
        FileListPanel.Children.Clear();
        foreach (var item in _files)
        {
            var grid = new Grid { Padding = new Thickness(0, 7, 0, 7) };
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            var name = new TextBlock
            {
                Text = item.Dest,
                Style = (Style)Application.Current.Resources["BodyTextStyle"],
                VerticalAlignment = VerticalAlignment.Center,
            };
            var size = new TextBlock
            {
                Text = FormatSize(item.Size),
                Margin = new Thickness(12, 0, 12, 0),
                Style = (Style)Application.Current.Resources["SecondaryTextStyle"],
                VerticalAlignment = VerticalAlignment.Center,
            };
            var component = new Button
            {
                Content = item.Component == "core" ? "核心" : "文档",
                MinWidth = 64,
            };
            component.Click += (_, _) =>
            {
                item.Component = item.Component == "core" ? "docs" : "core";
                RenderFileList();
            };
            var remove = new Button { Content = "移除", Margin = new Thickness(8, 0, 0, 0) };
            remove.Click += (_, _) =>
            {
                _files.Remove(item);
                RenderFileList();
                RefreshPreview();
            };
            Grid.SetColumn(name, 0);
            Grid.SetColumn(size, 1);
            Grid.SetColumn(component, 2);
            Grid.SetColumn(remove, 3);
            grid.Children.Add(name);
            grid.Children.Add(size);
            grid.Children.Add(component);
            grid.Children.Add(remove);
            FileListPanel.Children.Add(new Border
            {
                Style = (Style)Application.Current.Resources["ComponentRowStyle"],
                Child = grid,
            });
        }
        FileSummaryText.Text = _files.Count == 0
            ? "还没有文件。"
            : $"{_files.Count} 个文件，共 {FormatSize(_files.Sum(f => f.Size))}。";
    }

    private void RefreshPreview()
    {
        var name = string.IsNullOrWhiteSpace(AppNameBox.Text) ? "My App" : AppNameBox.Text.Trim();
        PreviewName.Text = name;
        PreviewMeta.Text = $"{VersionBox.Text.Trim()} · {PublisherBox.Text.Trim()}";
        PreviewVersion.Text = VersionBox.Text.Trim();
        PreviewPublisher.Text = PublisherBox.Text.Trim();
        PreviewSize.Text = FormatSize(_files.Sum(f => f.Size));
        PreviewDir.Text = string.IsNullOrWhiteSpace(InstallDirBox.Text)
            ? $@"C:\Program Files\{name}"
            : InstallDirBox.Text.Trim().Replace("{ProgramFiles}", @"C:\Program Files");
        var icon = IconBox.Text.Trim();
        if (!string.IsNullOrWhiteSpace(icon) && File.Exists(icon) &&
            (icon.EndsWith(".png", StringComparison.OrdinalIgnoreCase) ||
             icon.EndsWith(".ico", StringComparison.OrdinalIgnoreCase)))
        {
            try { PreviewIcon.Source = new BitmapImage(new Uri(icon)); } catch { }
        }
    }

    private static string FormatSize(long bytes)
    {
        if (bytes < 1024) return $"{bytes} B";
        if (bytes < 1024 * 1024) return $"{bytes / 1024.0:0.#} KB";
        return $"{bytes / 1024.0 / 1024.0:0.#} MB";
    }

    private static string Q(string value) =>
        "\"" + value.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\"";

    private string BuildToml(string? baseDir)
    {
        string Rel(string path)
        {
            if (baseDir is not null && Path.IsPathRooted(path))
            {
                return Path.GetRelativePath(baseDir, path).Replace('\\', '/');
            }
            return path.Replace('\\', '/');
        }

        var name = AppNameBox.Text.Trim();
        var sb = new StringBuilder();
        sb.AppendLine("schema_version = 1");
        sb.AppendLine();
        sb.AppendLine("[app]");
        sb.AppendLine($"name = {Q(name)}");
        sb.AppendLine($"version = {Q(VersionBox.Text.Trim())}");
        sb.AppendLine($"publisher = {Q(PublisherBox.Text.Trim())}");
        sb.AppendLine($"id = {Q(AppIdBox.Text.Trim())}");
        if (!string.IsNullOrWhiteSpace(InstallDirBox.Text))
        {
            sb.AppendLine($"install_dir = {Q(InstallDirBox.Text.Trim())}");
        }
        if (!string.IsNullOrWhiteSpace(MainExeBox.Text))
        {
            sb.AppendLine($"main_exe = {Q(MainExeBox.Text.Trim())}");
        }
        var scope = ScopeBox.SelectedIndex switch
        {
            1 => "user",
            2 => "both",
            _ => "machine",
        };
        if (scope != "machine")
        {
            sb.AppendLine($"scope = {Q(scope)}");
            if (scope == "both")
            {
                sb.AppendLine("default_scope = \"user\"");
            }
        }
        var arch = ArchBox.SelectedIndex switch
        {
            1 => "arm64",
            2 => "any",
            _ => "x64",
        };
        if (arch != "x64")
        {
            sb.AppendLine($"arch = {Q(arch)}");
        }
        if (!string.IsNullOrWhiteSpace(IconBox.Text))
        {
            sb.AppendLine($"icon = {Q(Rel(IconBox.Text.Trim()))}");
        }
        if (!string.IsNullOrWhiteSpace(InstallerIconBox.Text))
        {
            sb.AppendLine($"installer_icon = {Q(Rel(InstallerIconBox.Text.Trim()))}");
        }
        if (!string.IsNullOrWhiteSpace(UninstallerIconBox.Text))
        {
            sb.AppendLine($"uninstaller_icon = {Q(Rel(UninstallerIconBox.Text.Trim()))}");
        }
        sb.AppendLine();
        sb.AppendLine("[[components]]");
        sb.AppendLine("id = \"core\"");
        sb.AppendLine("title = \"核心文件\"");
        sb.AppendLine("required = true");
        sb.AppendLine("default = true");
        if (_files.Any(f => f.Component == "docs"))
        {
            sb.AppendLine();
            sb.AppendLine("[[components]]");
            sb.AppendLine("id = \"docs\"");
            sb.AppendLine("title = \"说明文档\"");
            sb.AppendLine("required = false");
            sb.AppendLine("default = true");
            sb.AppendLine("depends_on = [\"core\"]");
        }
        foreach (var file in _files)
        {
            sb.AppendLine();
            sb.AppendLine("[[files]]");
            sb.AppendLine($"source = {Q(Rel(file.Source))}");
            sb.AppendLine($"dest = {Q(file.Dest)}");
            sb.AppendLine($"component = {Q(file.Component)}");
        }
        if (DesktopShortcutCheck.IsChecked == true && !string.IsNullOrWhiteSpace(MainExeBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[[shortcuts]]");
            sb.AppendLine($"name = {Q(name)}");
            sb.AppendLine($"target = {Q(MainExeBox.Text.Trim())}");
            sb.AppendLine("location = \"desktop\"");
        }
        if (StartMenuShortcutCheck.IsChecked == true && !string.IsNullOrWhiteSpace(MainExeBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[[shortcuts]]");
            sb.AppendLine($"name = {Q(name)}");
            sb.AppendLine($"target = {Q(MainExeBox.Text.Trim())}");
            sb.AppendLine("location = \"start_menu\"");
        }
        if (!string.IsNullOrWhiteSpace(AssocExtBox.Text) &&
            !string.IsNullOrWhiteSpace(AssocProgIdBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[[associations]]");
            sb.AppendLine($"extension = {Q(AssocExtBox.Text.Trim())}");
            sb.AppendLine($"prog_id = {Q(AssocProgIdBox.Text.Trim())}");
            sb.AppendLine($"description = {Q(name + " 文档")}");
        }
        if (!string.IsNullOrWhiteSpace(ProtocolBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[[protocols]]");
            sb.AppendLine($"scheme = {Q(ProtocolBox.Text.Trim())}");
            sb.AppendLine($"description = {Q(name + " 协议")}");
        }
        if (AutostartCheck.IsChecked == true && !string.IsNullOrWhiteSpace(MainExeBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[autostart]");
            sb.AppendLine("enabled = true");
            sb.AppendLine($"name = {Q(name)}");
            sb.AppendLine($"target = {Q(MainExeBox.Text.Trim())}");
        }
        void Dependency(string id, string depName, string kind, string? minVersion)
        {
            sb.AppendLine();
            sb.AppendLine("[[dependencies]]");
            sb.AppendLine($"id = {Q(id)}");
            sb.AppendLine($"name = {Q(depName)}");
            sb.AppendLine($"kind = {Q(kind)}");
            if (minVersion is not null)
            {
                sb.AppendLine($"min_version = {Q(minVersion)}");
            }
            sb.AppendLine("action = \"prompt\"");
        }
        if (DepWarCheck.IsChecked == true)
            Dependency("windows-app-runtime", "Windows App Runtime", "windows-app-runtime", "2.7");
        if (DepDotnetCheck.IsChecked == true)
            Dependency("dotnet", ".NET Runtime", "dotnet", "10.0");
        if (DepWebView2Check.IsChecked == true)
            Dependency("webview2", "Microsoft Edge WebView2 Runtime", "webview2", null);
        if (DepVcCheck.IsChecked == true)
            Dependency("vcredist", "Microsoft Visual C++ Redistributable", "vcredist", "14.0");
        if (!string.IsNullOrWhiteSpace(FeedUrlBox.Text))
        {
            sb.AppendLine();
            sb.AppendLine("[update]");
            sb.AppendLine($"feed_url = {Q(FeedUrlBox.Text.Trim())}");
            sb.AppendLine($"channel = {Q(ChannelBox.SelectedIndex == 1 ? "beta" : "stable")}");
            if (!string.IsNullOrWhiteSpace(PublicKeyBox.Text))
            {
                sb.AppendLine($"public_key = {Q(PublicKeyBox.Text.Trim())}");
                sb.AppendLine("require_signature = true");
            }
        }
        sb.AppendLine();
        sb.AppendLine("[ui]");
        sb.AppendLine("mode = \"auto\"");
        if (!string.IsNullOrWhiteSpace(LicenseBox.Text))
        {
            sb.AppendLine($"license = {Q(Rel(LicenseBox.Text.Trim()))}");
        }
        // 未建模段落（[[ui.pages]] 等）往返保存逐字保留。
        return ConfigPreserve.Merge(sb.ToString(), _originalToml);
    }

    private async Task LoadConfigAsync(string path, string? buildOutput)
    {
        try
        {
            var text = await File.ReadAllTextAsync(path);
            _originalToml = text;
            _configDir = Path.GetDirectoryName(Path.GetFullPath(path));
            string Get(string key)
            {
                var m = Regex.Match(text, $@"(?m)^{key}\s*=\s*""([^""]*)""");
                return m.Success ? m.Groups[1].Value.Replace("\\\\", "\\") : "";
            }
            AppNameBox.Text = Get("name");
            VersionBox.Text = Get("version");
            PublisherBox.Text = Get("publisher");
            AppIdBox.Text = Get("id");
            InstallDirBox.Text = Get("install_dir");
            MainExeBox.Text = Get("main_exe");
            LicenseBox.Text = Get("license");
            IconBox.Text = Get("icon");
            InstallerIconBox.Text = Get("installer_icon");
            InstallerIconPresetBox.SelectedIndex =
                InstallerIconBox.Text.Length > 0 ? 1 : 0;
            UninstallerIconBox.Text = Get("uninstaller_icon");
            UninstallerIconPresetBox.SelectedIndex =
                UninstallerIconBox.Text.Length > 0 ? 1 : 0;
            DesktopShortcutCheck.IsChecked = text.Contains("location = \"desktop\"");
            StartMenuShortcutCheck.IsChecked = text.Contains("location = \"start_menu\"");
            AutostartCheck.IsChecked =
                Regex.IsMatch(text, @"(?s)\[autostart\].*?enabled\s*=\s*true");
            DepWarCheck.IsChecked = text.Contains("windows-app-runtime");
            DepDotnetCheck.IsChecked = Regex.IsMatch(text, @"id\s*=\s*""dotnet""");
            DepWebView2Check.IsChecked = text.Contains("webview2");
            DepVcCheck.IsChecked = text.Contains("vcredist");
            FeedUrlBox.Text = Get("feed_url");
            FeedPresetBox.SelectedIndex = FeedUrlBox.Text.Length == 0 ? 0
                : FeedUrlBox.Text.Contains("github.com") ? 1 : 2;
            ChannelBox.SelectedIndex = Get("channel") == "beta" ? 1 : 0;
            PublicKeyBox.Text = Get("public_key");
            ScopeBox.SelectedIndex = Get("scope") switch
            {
                "user" => 1,
                "both" => 2,
                _ => 0,
            };
            ArchBox.SelectedIndex = Get("arch") switch
            {
                "arm64" => 1,
                "any" => 2,
                _ => 0,
            };
            AssocExtBox.Text = Get("extension");
            AssocProgIdBox.Text = Get("prog_id");
            ProtocolBox.Text = Get("scheme");
            _files.Clear();
            foreach (Match m in Regex.Matches(text,
                         @"(?s)\[\[files\]\]\s*source\s*=\s*""([^""]*)""(?:\s*dest\s*=\s*""([^""]*)"")?(?:\s*component\s*=\s*""([^""]*)"")?"))
            {
                var source = m.Groups[1].Value;
                var dest = m.Groups[2].Success && m.Groups[2].Value.Length > 0
                    ? m.Groups[2].Value
                    : Path.GetFileName(source);
                var full = Path.IsPathRooted(source) || _configDir is null
                    ? source
                    : Path.Combine(_configDir, source);
                _files.Add(new FileItem
                {
                    Source = source,
                    Dest = dest,
                    Size = File.Exists(full) ? new FileInfo(full).Length : 0,
                    Component = m.Groups[3].Success && m.Groups[3].Value.Length > 0
                        ? m.Groups[3].Value
                        : "core",
                });
            }
            RenderFileList();
            RefreshPreview();
            StatusText.Text = $"已打开配置：{path}";
            if (!string.IsNullOrWhiteSpace(buildOutput))
            {
                await BuildAsync(buildOutput);
                Close();
            }
        }
        catch (Exception ex)
        {
            StatusText.Text = $"打开配置失败：{ex.Message}";
            if (!string.IsNullOrWhiteSpace(buildOutput))
            {
                Environment.Exit(1);
            }
        }
    }

    private (string? Dropkit, string? Stub, string? UiDir) FindTools()
    {
        var candidates = new List<string>();
        if (!string.IsNullOrWhiteSpace(_options.ToolsDir)) candidates.Add(_options.ToolsDir);
        candidates.Add(AppContext.BaseDirectory);
        candidates.Add(Directory.GetCurrentDirectory());
        candidates.Add(Path.Combine(Directory.GetCurrentDirectory(), "target", "release"));
        string? dropkit = null, stub = null, uiDir = null;
        foreach (var dir in candidates)
        {
            dropkit ??= Existing(Path.Combine(dir, "dropkit.exe"));
            stub ??= Existing(Path.Combine(dir, "dropkit-stub.exe"));
            uiDir ??= ExistingDir(Path.Combine(dir, "ui"));
            uiDir ??= ExistingDir(Path.Combine(dir, "ui", "publish"));
            if (Directory.Exists(Path.Combine(dir, "DropKit.UI.exe")) ||
                File.Exists(Path.Combine(dir, "DropKit.UI.exe")))
            {
                uiDir ??= dir;
            }
        }
        return (dropkit, stub, uiDir);

        static string? Existing(string path) => File.Exists(path) ? path : null;
        static string? ExistingDir(string path) =>
            File.Exists(Path.Combine(path, "DropKit.UI.exe")) ? path : null;
    }

    private async Task BuildAsync(string? outputPath)
    {
        var (dropkit, stub, uiDir) = FindTools();
        if (dropkit is null || stub is null)
        {
            StatusText.Text =
                "找不到 dropkit.exe / dropkit-stub.exe。把打包器与这两个文件放在同一目录，或改用命令行：dropkit build installer.toml --stub dropkit-stub.exe --out Setup.exe";
            if (outputPath is not null) Environment.Exit(1);
            return;
        }
        if (_files.Count == 0 || string.IsNullOrWhiteSpace(AppNameBox.Text))
        {
            StatusText.Text = "先填应用名并添加文件。";
            if (outputPath is not null) Environment.Exit(1);
            return;
        }
        try
        {
            BuildButton.IsEnabled = false;
            StatusText.Text = "正在生成…";
            var workDir = _configDir ?? Path.Combine(Path.GetTempPath(), "DropKitBuilder");
            Directory.CreateDirectory(workDir);
            var configPath = Path.Combine(workDir, "installer.toml");
            await File.WriteAllTextAsync(configPath, BuildToml(workDir));
            var outPath = outputPath ??
                (!string.IsNullOrWhiteSpace(OutputBox.Text)
                    ? OutputBox.Text.Trim()
                    : Path.Combine(
                        Environment.GetFolderPath(Environment.SpecialFolder.Desktop),
                        $"{AppNameBox.Text.Trim()}-Setup.exe"));
            var args = $"build \"{configPath}\" --stub \"{stub}\" --out \"{outPath}\"";
            if (uiDir is not null)
            {
                args += $" --ui-dir \"{uiDir}\"";
            }
            var start = new ProcessStartInfo(dropkit, args)
            {
                UseShellExecute = false,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                CreateNoWindow = true,
                WorkingDirectory = workDir,
            };
            using var process = Process.Start(start)
                ?? throw new InvalidOperationException("无法启动 dropkit.exe");
            var stdout = await process.StandardOutput.ReadToEndAsync();
            var stderr = await process.StandardError.ReadToEndAsync();
            await process.WaitForExitAsync();
            if (process.ExitCode != 0)
            {
                StatusText.Text = $"生成失败：{stderr.Trim()} {stdout.Trim()}".Trim();
                if (outputPath is not null) Environment.Exit(process.ExitCode);
                return;
            }
            var info = new FileInfo(outPath);
            var hash = Convert.ToHexString(
                SHA256.HashData(await File.ReadAllBytesAsync(outPath))).ToLowerInvariant();
            StatusText.Text =
                $"已生成：{outPath}\n大小 {FormatSize(info.Length)}（{info.Length} 字节）\nSHA256 {hash}";
        }
        catch (Exception ex)
        {
            StatusText.Text = $"生成失败：{ex.Message}";
            if (outputPath is not null) Environment.Exit(1);
        }
        finally
        {
            BuildButton.IsEnabled = true;
        }
    }
}
