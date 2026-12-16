# DropKit WinUI 3 前端（ui/）

图形界面的 WinUI 3 前端。双击安装包时协调进程（Rust stub，
不提权）把本前端解到临时目录拉起，前端经命名管道 JSON 行协议与协调
进程通信，提权安装由 worker 执行。协议定版见 `docs/前端协议.md`，
本目录只实现前端一侧，不碰包格式与注册表。

```text
ui/
  README.md            本文件
  DropKit.UI/          C# WinUI 3 工程，产物 DropKit.UI.exe
    DropKit.UI.csproj
    app.manifest       asInvoker（不提权）+ PerMonitorV2 DPI
    App.xaml(.cs)      启动参数解析、强调色与样式档位
    MainWindow.xaml(.cs)  六页向导：欢迎/许可/组件/目录/进度/完成，
                          组件页后可插入自定义页（custom_pages）
    Strings.cs         文案：init.strings 覆盖 + 内置中英默认
    PreviewData.cs     无管道参数时的预览示例数据
    Protocol/
      Models.cs        init 数据模型与容错解析、能力清单、自定义页模型
      ProtocolClient.cs 命名管道 JSON 行客户端（hello/install/cancel）
```

## 版本选择理由

| 项 | 选择 | 理由 |
| --- | --- | --- |
| .NET | 10（`net10.0-windows10.0.19041.0`） | 当前 LTS 线，与 Windows App SDK 2.7 支持矩阵对齐；19041 是编译期 API 面，最低运行版本由 `TargetPlatformMinVersion 10.0.17763.0` 保证 Win10 1809+ 定版口径 |
| Windows App SDK | 2.7.2（NuGet 当前稳定，2026-12-15 核实） | 跟稳定版，不用预览版；目标机需 Windows App Runtime 2.7 框架包 |
| 部署 | unpackaged（`WindowsPackageType=None`）+ framework-dependent（`WindowsAppSDKSelfContained=false`、`SelfContained=false`） | 自包含约 72MB，与单文件小体积定版口径冲突；框架依赖体积小，运行时缺失时协调进程回退原生界面（双前端策略） |
| 架构 | x64 / ARM64（`Platforms=x64;ARM64`，RID 由 `-r` 指定） | 与 stub / 安装包架构口径一致 |
| 发布形态 | 整目录，不单文件；发布后 ILLink partial 裁投影程序集，不带 PDB | `PublishTrimmed` 要求自包含、与框架依赖冲突，改发布后手动 ILLink：只裁标记可裁剪的 SDK/WinUI 投影库，应用本体作根完整保留；协议序列化手写 JsonObject 不依赖反射。产物目录由 `dropkit build --ui-dir` 整目录打进安装包，GUI 自动化覆盖裁剪后前端 |

## 构建与发布

需要 Windows + .NET 10 SDK（WinUI 3 工程不能在 Linux 上编译）。

```powershell
# 还原 + 构建（开发调试）
dotnet build ui\DropKit.UI\DropKit.UI.csproj -c Release

# 发布（CI 与正式打包用这一条）
dotnet publish ui\DropKit.UI\DropKit.UI.csproj -c Release -r win-x64 --self-contained false -o ui\publish
```

产物口径：`ui\publish\` 整目录即前端发布目录，含 `DropKit.UI.exe`、
`DropKit.UI.dll`、WinUI 相关 dll 与 `Assets\logo.png`（csproj 从仓库
`assets/logo.png` 引用复制）。打包时整目录交给打包 CLI：

```powershell
.\target\release\dropkit.exe build examples\hello-app\installer.toml `
  --stub target\release\dropkit-stub.exe `
  --ui-dir ui\publish `
  --out HelloSetup.exe
```

`--ui-exe` 默认 `DropKit.UI.exe`，与本工程 `AssemblyName` 一致，不用改。
不带 `--ui-dir` 打出来的是纯静默包，双击走原生回退向导。

## 运行时依赖与回退

目标机需要两样运行时，缺任何一样前端都起不来：

- Windows App Runtime 2.7（框架包）
- .NET 10 运行时（x64，Desktop Runtime）

协调进程先查注册表探 Windows App Runtime，查不到直接回退原生界面；
查到了才拉前端，前端 8 秒内没发 `hello`（运行时版本对不上、.NET
缺失、崩溃）就杀掉回退。所以运行时缺失的用户看到的是原生向导，
不是报错或没反应。细节见 `docs/前端协议.md`「Windows App Runtime 探测」。

## 协议实现要点

- 启动参数 `--pipe <管道名> --token <令牌>`（也认 `--pipe=<值>`）；
  管道名裸名与 `\\.\pipe\` 全路径都认。
- 连上立刻发 `hello{protocol:1, token, frontend:"winui",
  capabilities:["license","components","shortcuts","custom-pages"]}`；
  连接超时 5 秒（赶在协调进程 8 秒 hello 窗口内），连不上/15 秒无
  `init`/协议大版本不符/管道中途断开都在界面上明确报错，不假死。
- `init` 下发应用信息、许可文本、组件、默认目录与文案后填向导；
  用户确认发 `install{options:{dir, components, desktop_shortcut,
  start_menu_shortcut}}`；`progress`/`log` 更新进度页，
  `done`/`error` 显示结果页（退出码 0/3010 为成功，3010 提示重启）。
- 取消：安装开始前点取消/Esc/关窗都发 `cancel` 后退出；安装开始后
  不提供取消，关窗被拦下（事务要么完成要么回滚）。
- 文案按协议键表取 `init.strings`（扁平与按语言分段两种形状都认），
  缺键用内置中英默认，按系统 UI 语言选 zh/en；`{app}`、`{version}`、
  `{publisher}`、`{dir}` 占位符运行时替换。
- 选目录用 `FolderPicker` + `InitializeWithWindow` 绑窗口句柄。
  关键前提是前端不提权（manifest `asInvoker`）：选择器在用户会话里
  正常工作，避开提权进程弹系统选择器的坑。选中的路径原样用作安装
  目录，不擅自拼应用名子目录。
- CI 自动化：主要控件带 `AutomationProperties.AutomationId`
  （`NextButton`/`BackButton`/`InstallButton`/`FinishButton`/
  `CancelButton`/`BrowseButton`/`AgreeCheckBox`，另有 `DirTextBox`、
  `LicenseTextBox`、`InstallProgressBar`、`LogTextBox`、快捷方式勾选
  与 `ComponentCheckBox_<组件id>`），窗口标题含应用名。

## 扩展接口

接口预留的定版口径见 `docs/前端协议.md`「能力协商与扩展点」，前端
一侧的落地方式如下。加新功能时先想清楚走哪条扩展点，不要另开协议。

### 能力协商

- `hello` 与 `init` 都带 `capabilities` 字符串数组。前端在 hello 里
  声明自己支持的能力（`license`、`components`、`shortcuts`、
  `custom-pages`，定义在 `Protocol/Models.cs` 的
  `FrontendCapabilities`）；协调进程在 init 里声明它这一侧支持的。
- 双方只用交集里的能力。不认识的能力名、消息 `type`、JSON 字段
  一律忽略，不许因为对方版本新就断开或崩溃：未知 type 在
  `ProtocolClient.ParseMessage` 直接跳过，未知字段解析时不读，
  未知能力名保留原样但进不了交集（`InitData.HasNegotiatedCapability`
  同时要求前端支持且 init 声明）。
- init 完全不带 `capabilities`（旧协调进程）时按旧行为工作，核心页
  照常显示；init 带了数组却没声明某能力时，该能力不用，哪怕对应
  数据字段同时下发了（例如没声明 `custom-pages` 就不渲染
  `custom_pages`）。
- 新增能力：先在前端真正实现，再把名字加进
  `FrontendCapabilities.All` 声明出去。不许先声明后实现，协调进程
  会按声明下发对应数据。

### 自定义向导页

- init 可带 `custom_pages` 数组，每项 `{id, title, body, kind}`。
  前端在组件页之后、目录页之前按数组顺序依次插入；上一步/下一步
  沿同一条链走（目录页上一步回到最后一张自定义页，第一张自定义页
  上一步回到组件页），页脚按钮与 `AutomationId`
  （`NextButton`/`BackButton`）和其它页共用同一组。
- `kind` 先支持 `info`：标题 + 正文（可滚动、可选文本）+ 上一步/
  下一步，复用现有页面容器与样式（`MainWindow.xaml` 的
  `CustomPage`，多页共用一个容器逐页填内容，标题/正文的
  `AutomationId` 为 `CustomPageTitle`/`CustomPageBody`）。
  不认识的 `kind` 跳过该页，不报错、不占位；字段缺失或类型不对
  按空字符串容错，标题为空时退到页 `id`。
- 无 `custom_pages`（或全部 kind 不认识）时向导流程与加此功能前
  完全一致，预览模式也不带自定义页。
- 配置侧将来用 `[[ui.pages]]` 声明（随打包工具一起定），
  前端只认协议字段，不认配置格式。将来加新 kind（如表单页）时：
  `CustomPageInfo` 扩字段、`IsSupportedKind` 放行、MainWindow 加
  渲染，并按需给 hello 加对应能力名。

### 协议版本策略

- `protocol` 是大版本号（当前 1）：大版本不同才断开并明确报错
  （协调进程侧回退原生界面），同大版本内只加字段/能力/消息 type，
  不改已有语义、不删字段。靠上一节的「不认识就忽略」保证新旧
  前端与 worker 混搭时旧的一方按自己认识的子集工作。
- 因此加字段不需要升 `protocol`；只有改语义、删字段、改消息
  方向这类破坏性变更才升大版本，并同步改 `docs/前端协议.md` 与
  协调进程/worker 两侧。

## 预览模式

不带 `--pipe` 直接运行 `DropKit.UI.exe` 进入预览模式：内置示例数据
（示例应用、三个组件、占位许可文本）走完六页，进度是模拟的，界面
顶部有提示条明确标注不会真正安装。供开发调试与版式验收，不连管道、
不写磁盘。

## 界面规范落实

中性色底与文字（主题资源，深浅色跟随系统）、主操作靠明暗对比 +
Azure `#0078D4` 强调色（只给主按钮/进度/勾选等系统控件）、禁渐变
发光、固定间距与圆角档位（页边距 32/24、圆角 6）、同类元素左对齐、
线性图标（Segoe Fluent Icons）、界面无 emoji/感叹号/装饰徽章。
Mica 材质（`MicaBackdrop`），Win10 不支持时回退系统纯色。

## 未验证边界

本工程在 Linux 上编写，**未经 Windows 编译与运行验证**，以下都待
CI（windows-latest）与真机确认，CI 首次构建若有编译错误按报错修：

- XAML 编译、命名空间与 API 用法（`MicaBackdrop`、`FolderPicker`、
  `NamedPipeClientStream` 均为成熟 API，但未实编）。
- Windows App SDK 2.7.2 与 .NET 10 的包还原、Bootstrapper 自动
  初始化（unpackaged 框架依赖的标准路径）是否开箱即通。
- 发布产物目录的实际文件清单与体积；`Assets\logo.png` 是否如期落到
  发布目录（csproj 已设 CopyToPublishDirectory）。
- 与协调进程的端到端联调：hello/init/install/progress/done 全链路、
  取消语义、回退触发（运行时缺失、hello 超时）。
- 扩展接口：hello 的 capabilities 声明、init 的 capabilities/
  custom_pages 解析与自定义 info 页插入渲染（多页顺序、未知 kind
  跳过、未声明 custom-pages 时不渲染），均只做了静态自查。
- Mica 在 Win11 的实际呈现、Win10 1809 纯色回退、深浅色切换、
  多屏 DPI 下固定尺寸窗口的居中与清晰度。
- FolderPicker 在 unpackaged + 不提权下的真实弹出与路径回填。
