<div align="center">

<img src="assets/logo.png" width="96" alt="DropKit logo">

# DropKit

用一份 TOML 配置描述应用，一条命令打包成单个 Setup.exe —— WinUI 3 图形向导、静默安装与卸载都在一个文件里。

[![Release](https://img.shields.io/github/v/release/wzyzy0v0/DropKit?style=flat-square&color=0078D4)](https://github.com/wzyzy0v0/DropKit/releases)
![Windows 10/11](https://img.shields.io/badge/Windows-10%2F11-0078D4?style=flat-square)
[![License: MIT](https://img.shields.io/badge/License-MIT-0078D4?style=flat-square)](LICENSE)

</div>


## 界面预览

<p align="center"><img src="docs/screenshot-winui.png" width="840" alt="WinUI 向导欢迎页"></p>

| 组件选择 | 安装进度 |
| --- | --- |
| ![组件页](docs/screenshot-winui-components.png) | ![进度页](docs/screenshot-winui-progress.png) |
| **安装完成** | **深色模式** |
| ![完成页](docs/screenshot-winui-done.png) | ![深色模式](docs/screenshot-winui-dark.png) |
| **卸载确认** | **卸载进度** |
| ![卸载确认页](docs/screenshot-uninstall-confirm.png) | ![卸载进度页](docs/screenshot-uninstall-progress.png) |
| **卸载完成** | **原生回退向导** |
| ![卸载完成页](docs/screenshot-uninstall-done.png) | ![原生回退向导](docs/screenshot-fallback.png) |
| **自定义向导页** | **回退自定义页** |
| ![自定义页](docs/screenshot-winui-custom.png) | ![回退自定义页](docs/screenshot-fallback-custom.png) |

没有 Windows App Runtime 时自动切换为原生回退界面，版式与 WinUI 版一致，安装和卸载都可完成：

| 回退安装进度 | 回退卸载确认 |
| --- | --- |
| ![回退进度页](docs/screenshot-fallback-progress.png) | ![回退卸载确认页](docs/screenshot-fallback-uninstall.png) |

## 下载安装

[Releases](https://github.com/wzyzy0v0/DropKit/releases) 提供 v0.2.0 正式资产：

- `DropKit-Builder-v0.2.0-win-x64.zip`：图形打包器，解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit.exe`：打包命令行工具，配合安装器本体 `dropkit-stub.exe` 使用（打包器压缩包内含）；用法见「从源码构建」。
- `HelloSetup.exe`：带 WinUI 界面的示例安装包，直接运行即可体验完整安装与卸载向导。
- `SHA256SUMS`：以上资产的 SHA-256 校验值。

以上可执行文件使用自签证书（CN=wzyzy0v0 (self-signed)）做 Authenticode 签名。自签证书不受 Windows 信任，SmartScreen 仍可能提示，签名只表明文件自发布后未被改动；可用 SHA256SUMS 核对下载文件。


卸载可从 Windows 设置的「已安装的应用」进入，也可直接运行安装目录下的 `uninstall.exe`，确认页可勾选保留安装目录中的用户文件。

## 做了什么

### 打包

- 在 `installer.toml` 中声明应用信息、文件、组件、快捷方式、文件关联、URL 协议与自启动项，执行 `dropkit build` 生成单个 `Setup.exe`。
- 每个文件单独 zstd 压缩并校验 SHA-256，安装包损坏时在安装前明确报错。
- 安装器本体（stub）约 0.95 MiB，应用数据附加在文件尾部。带 WinUI
  界面的示例安装包约 2.77 MB：前端发布目录约 5.4 MiB（投影程序集
  发布时裁剪、去掉 PDB），压缩后随包分发。
- `dropkit init` 生成配置模板，`validate` 校验配置，`inspect` 查看包内容（支持 `--json`），`feed` 生成更新清单，`sign` 给已打好的包补签。
- 图形打包器 `DropKit.Builder.exe`：拖入文件或文件夹，应用类型、安装目录、组件、依赖、许可与更新来源都有预选可直接套用，软件/安装器/卸载器图标、许可、主程序与输出路径都有浏览按钮，右侧实时预览安装器欢迎页，一键生成安装包并显示大小与 SHA-256。配置可保存、打开 TOML，与命令行互通；重新保存已有配置时，界面未建模的段落（如 `[[ui.pages]]` 自定义页）逐字保留，不会丢失。打包器需要 Windows App Runtime 2.7 与 .NET 10 运行时；没有运行时用命令行打包，功能一致。

<p align="center"><img src="docs/screenshot-builder.png" width="840" alt="图形打包器"></p>

### 安装向导

- 图形界面优先使用 WinUI 3（Mica 材质、深浅色跟随系统），欢迎、许可协议、组件、目录、安装、完成六步走完。
- 没有 Windows App Runtime 2.7 或 .NET 10 运行时时，自动切换原生回退界面，流程完整，样式朴素一些。
- 进度平滑显示，小包不会一闪而过，最短展示 3.5 秒可配置，当前文件看得清；实际安装不拖慢。
- 界面本身不需要管理员权限，真正写入时才弹 UAC。
- 打开安装器和卸载器不会弹出终端窗口。
- 自定义向导页 `[[ui.pages]]`：文本、单行输入、多选、单选四种页，双前端渲染，答案写入状态文件，选项可关联组件决定装不装。
- 应用图标 `[app] icon`（`.ico` / `.png`）：欢迎页大图标原样显示，取最大帧按显示尺寸与 DPI 缩放，不模糊。安装器文件图标在软件图标右下角加下载线性角标（箭头入托盘），卸载器加垃圾桶角标，角标颜色按图标底色自动适配对比；也可配 `installer_icon` / `uninstaller_icon` 自定义图标原样使用。向导窗口、任务栏与卸载列表图标同源。

### 安装与卸载

- 默认安装到 `C:\Program Files\<应用名>`，并登记到 Windows「已安装的应用」列表，版本号取自配置。
- 安装过程记录事务日志，失败时自动回滚，不留半成品。
- 支持覆盖升级；降级默认拒绝，加 `/allow-downgrade` 后放行。检测到已有安装时自动定位旧安装位置：目录页默认填旧目录并显示已安装版本，静默升级无 `/dir` 也沿用旧目录。
- 卸载删除程序文件、快捷方式、注册表项与安装文件夹，开着文件夹卸载也能清理干净；勾选保留时仅删除程序文件，用户文件保留。
- 静默安装与静默卸载使用命令行参数，适合脚本和 CI；失败返回非零退出码。
- 依赖项安装前真检测：Windows App Runtime、.NET、WebView2、VC++ 运行库与自定义注册表/文件规则；缺失时可下载补装（验 SHA-256 后静默运行）、停下报错或警告继续，配置 `[[dependencies]]`。
- 增量更新：`dropkit feed` 生成更新清单并与文件一起发布，已安装应用 `/check-update` 查新版、`/update` 更新。大文件按 256 KiB 块级差分只下载改动块（逐块与整文件验 SHA-256，失败回滚）；旧版 feed 无块信息时自动整文件下载。图形向导内可检查更新：发现新版提示、查看更新说明、一键更新带进度，主程序运行中先提示关闭；静默参数行为不变。
- 代码签名：打包后调用外部 signtool 给整个安装包做 Authenticode 签名（证书自备，配置 `[signing]` 或打包参数/环境变量），签名包安装卸载与未签名一致。本仓库 Release 资产为自签证书签名，非受信任证书。

### 还没做的（规划中）

- 仅支持系统目录安装与管理员提权，不支持当前用户免提权安装；系统要求 Windows 10 1809 及以上、x64。

## 从源码构建

需要 Rust stable 工具链；构建 WinUI 前端还需要 .NET 10 SDK。

```powershell
cargo build --release
```

产物在 `target\release\` 下：`dropkit.exe` 是打包工具，`dropkit-stub.exe` 是安装器本体。给自己的应用写一份 `installer.toml`（字段说明见 [docs/配置schema.md](docs/配置schema.md)，现成例子在 [examples/hello-app](examples/hello-app)），然后：

```powershell
.\target\release\dropkit.exe validate examples\hello-app\installer.toml
.\target\release\dropkit.exe build examples\hello-app\installer.toml --stub target\release\dropkit-stub.exe --out HelloSetup.exe
```

图形打包器：发布后把 `dropkit.exe`、`dropkit-stub.exe` 与前端发布目录（改名为 `ui`）放到打包器 exe 同目录，直接运行即可拖文件打包：

```powershell
dotnet publish ui\DropKit.Builder\DropKit.Builder.csproj -c Release -r win-x64 --self-contained false -o ui\builder-publish
```

带 WinUI 界面打包：先发布前端，再加 `--ui-dir`（细节见 [ui/README.md](ui/README.md)）：

```powershell
dotnet publish ui\DropKit.UI\DropKit.UI.csproj -c Release -r win-x64 --self-contained false -o ui\publish
.\target\release\dropkit.exe build examples\hello-app\installer.toml --stub target\release\dropkit-stub.exe --ui-dir ui\publish --out HelloSetup.exe
```

不加 `--ui-dir` 就是纯静默包，双击走原生回退向导。界面模式、许可协议文本、进度最短展示时长在配置 `[ui]` 段里定；前端与引擎的通信协议见 [docs/前端协议.md](docs/前端协议.md)。

安装器参数（`/` 与 `--` 前缀等价）：

| 参数 | 作用 |
| --- | --- |
| `/silent`、`/verysilent` | 静默安装，不弹界面 |
| `/dir=PATH` | 指定安装目录 |
| `/log=PATH` | 把安装日志写到指定文件 |
| `/components=a,b` | 只装列出的组件（必填组件始终会装） |
| `/uninstall` | 卸载；加 `/silent` 为静默卸载，不加进卸载向导 |
| `/allow-downgrade` | 允许降级安装，默认拒绝 |
| `/check-update` | 查更新 feed 并报告，不改动、不提权 |
| `/update` | 下载并应用最新增量更新 |
| `/feed=URL_OR_PATH` | 指定更新 feed 来源，覆盖配置 |
| `/help` | 显示参数说明 |

退出码：0 成功，1 通用失败，2 参数或配置错误，3 提权失败，4 安装包数据损坏，5 安装或卸载失败已回滚，6 降级被拒绝，7 依赖不满足，3010 成功但需要重启。

跑测试：`cargo test`（Linux 上也能跑引擎测试）；真正的打包、安装、卸载、GUI 自动化验证在 GitHub Actions 的 Windows 流程里。

## 致谢

- 架构设计参考了 FluentSetup、Bach、NativeInstaller 等同类安装器项目。
- [windows-rs](https://github.com/microsoft/windows-rs)：Rust 调 Win32 API。
- [Windows App SDK](https://github.com/microsoft/WindowsAppSDK) 与 WinUI 3：图形向导界面。
- zstd、serde、toml 等 Rust 生态的开源库。

## License

MIT，版权归 wzyzy0v0，见 [LICENSE](LICENSE)。
