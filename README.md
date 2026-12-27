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

[Releases](https://github.com/wzyzy0v0/DropKit/releases) 提供 v1.0.0 正式资产，x64 与 ARM64 双架构：

- `DropKit-Builder-v1.0.0-win-x64.zip` / `DropKit-Builder-v1.0.0-win-arm64.zip`：图形打包器，解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit-win-x64.exe` / `dropkit-win-arm64.exe`：打包命令行工具，配合对应架构的安装器本体 `dropkit-stub-win-x64.exe` / `dropkit-stub-win-arm64.exe` 使用（打包器压缩包内含）；用法见「从源码构建」。
- `HelloSetup-win-x64.exe` / `HelloSetup-win-arm64.exe`：带 WinUI 界面的示例安装包，直接运行即可体验完整安装与卸载向导。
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
- `dropkit init` 生成配置模板，`validate` 校验配置（含语言覆盖率，`--strict-i18n` 缺键报错），`inspect` 查看包内容或已装应用状态与审计（`--installed`），`feed` 生成更新清单，`keygen` 生成更新签名钥匙，`verify-feed` 验 feed，`winget` 生成 winget 清单，`sign` 给已打好的包补签。
- 图形打包器 `DropKit.Builder.exe`：拖入文件或文件夹，应用类型、安装范围、架构、安装目录、组件、依赖、许可、更新来源与签名公钥都有预选可直接套用，软件/安装器/卸载器图标、许可、主程序与输出路径都有浏览按钮，右侧实时预览安装器欢迎页，一键生成安装包并显示大小与 SHA-256。配置可保存、打开 TOML，与命令行互通；重新保存已有配置时，界面未建模的段落（如 `[[ui.pages]]` 自定义页）逐字保留，不会丢失。打包器需要 Windows App Runtime 2.7 与 .NET 10 运行时；没有运行时用命令行打包，功能一致。

<p align="center"><img src="docs/screenshot-builder.png" width="840" alt="图形打包器"></p>

### 安装向导

- 图形界面优先使用 WinUI 3（Mica 材质、深浅色跟随系统），欢迎、许可协议、组件、目录、安装、完成六步走完。
- 没有 Windows App Runtime 2.7 或 .NET 10 运行时时，自动切换原生回退界面，流程完整，样式朴素一些。
- 进度平滑显示，小包不会一闪而过，最短展示 3.5 秒可配置，当前文件看得清；实际安装不拖慢。
- 界面本身不需要管理员权限；系统范围安装真正写入时才弹 UAC，用户范围全程不提权。双范围包向导有范围选择页（仅当前用户 / 所有用户），目录随选择切换。
- 多语言：内置中文与英文，配置可随包带更多语言（`locales/` 文件或 `[strings.<lang>]`），向导语言按 `/lang=`、已装状态、系统语言、配置默认的顺序选，RTL 语言镜像布局。
- 打开安装器和卸载器不会弹出终端窗口。
- 自定义向导页 `[[ui.pages]]`：文本、单行输入、多选、单选四种页，双前端渲染，答案写入状态文件，选项可关联组件决定装不装。
- 应用图标 `[app] icon`（`.ico` / `.png`）：欢迎页大图标原样显示，取最大帧按显示尺寸与 DPI 缩放，不模糊。安装器文件图标在软件图标右下角加下载线性角标（箭头入托盘），卸载器加垃圾桶角标，角标颜色按图标底色自动适配对比；也可配 `installer_icon` / `uninstaller_icon` 自定义图标原样使用。向导窗口、任务栏与卸载列表图标同源。

### 安装与卸载

- 安装范围可配：系统范围装到 `C:\Program Files\<应用名>`（HKLM、公共桌面/开始菜单、管理员提权），用户范围装到 `%LocalAppData%\Programs\<应用名>`（HKCU、用户桌面/开始菜单、免提权），也可两者可选并存。登记到 Windows「已安装的应用」列表对应范围，版本号取自配置；设置里「修改」进入修复向导。支持 x64 与 ARM64。
- 安装过程记录事务日志，失败时自动回滚，不留半成品。安装、更新或修复中途进程被杀、崩溃或断电，下一次运行（或显式 `/recover`）会先回放事务日志恢复到事务前状态：升级中断恢复旧版本，新装中断完整移除，恢复可重复执行。
- 支持覆盖升级；降级默认拒绝，加 `/allow-downgrade` 后放行。检测到已有安装时自动定位旧安装位置：目录页默认填旧目录并显示已安装版本，静默升级无 `/dir` 也沿用旧目录。
- 卸载删除程序文件、快捷方式、注册表项与安装文件夹，开着文件夹卸载也能清理干净；勾选保留时仅删除程序文件，用户文件保留。
- 静默安装与静默卸载使用命令行参数，适合脚本和 CI；失败返回非零退出码。企业参数齐全：`/passive` 只显进度、`/quiet`、`/scope=`、`/result-json=` 结构化结果、`/answers=` 答案文件、`/keep-user-data`、`/lang=`、`/norestart` / `/forcerestart`（需重启返回 3010），默认日志落 `%TEMP%\DropKit\`。Intune 部署与检测规则见 [docs/企业部署.md](docs/企业部署.md)。
- 系统集成记账管理：`[[environment]]` 环境变量段、`[[services]]` Windows 服务、`[[firewall_rules]]` 防火墙规则进事务日志，升级增删、卸载只摘自己登记的，第三方改动不覆盖。受限 hook（`[[hooks]]`）只跑安装目录内的打包程序或写白名单注册表键，带超时与审计。
- 修复与校验：`/repair` 按状态记账恢复缺失/损坏文件与集成，`/verify` 只读报告漂移（有漂移退出码 8）。操作审计日志 JSON Lines 落 ProgramData / LocalAppData，可选哈希链。
- 依赖项安装前真检测：Windows App Runtime、.NET、WebView2、VC++ 运行库与自定义注册表/文件规则；缺失时可下载补装（验 SHA-256 后静默运行）、停下报错或警告继续，配置 `[[dependencies]]`。
- 增量更新：`dropkit feed` 生成更新清单并与文件一起发布，已安装应用 `/check-update` 查新版、`/update` 更新。大文件按 256 KiB 块级差分只下载改动块（逐块与整文件验 SHA-256，失败回滚）；旧版 feed 无块信息时自动整文件下载。图形向导内可检查更新：发现新版提示、查看更新说明、一键更新带进度，主程序运行中先提示关闭；静默参数行为不变。feed 可用 Ed25519 签名（`dropkit keygen` 生成钥匙，公钥进配置，验签不过不下载），支持更新通道（`/channel=`）、按架构分发、百分比灰度与强制更新。`dropkit winget` 生成 winget 三份清单供提交 winget-pkgs。
- 代码签名：打包后调用外部 signtool 给整个安装包做 Authenticode 签名（证书自备，配置 `[signing]` 或打包参数/环境变量），签名包安装卸载与未签名一致。本仓库 Release 资产为自签证书签名，非受信任证书。

### 兼容承诺

v1.0 起包格式、配置 schema、更新 feed、状态文件与前端协议冻结：1.x 内旧包可装、新包可被 1.0 安装器装、旧配置与旧状态文件照常工作，退出码与参数不变义。细则见 [docs/兼容承诺.md](docs/兼容承诺.md)，CI 以旧版正式资产与中断恢复用例持续验证。

### 还没做的（规划中）

- 受信任代码签名证书未定：Release 资产仍为自签（见上），签名接口已齐，换证书即可。系统要求 Windows 10 1809 及以上，x64 / ARM64。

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
| `/silent`、`/verysilent`、`/quiet` | 静默安装，不弹界面 |
| `/passive` | 只显示进度，不可交互、无完成页 |
| `/scope=user\|machine` | 安装范围（双范围包） |
| `/dir=PATH` | 指定安装目录 |
| `/log=PATH`、`/log-append` | 日志文件（默认 `%TEMP%\DropKit\`）与追加模式 |
| `/result-json=PATH` | 结构化操作结果，成功失败都写 |
| `/lang=xx-YY` | 向导语言 |
| `/components=a,b` | 只装列出的组件（必填组件始终会装） |
| `/answers=PATH` | 自定义页答案 JSON 文件 |
| `/uninstall` | 卸载；加 `/silent` 为静默卸载，不加进卸载向导 |
| `/keep-user-data` | 静默卸载保留安装目录中的用户文件 |
| `/repair` / `/verify` | 修复已装应用 / 只读校验漂移 |
| `/recover` | 回滚中断的安装/更新事务（下一次安装、更新、修复、卸载也会自动先恢复） |
| `/allow-downgrade` | 允许降级安装，默认拒绝 |
| `/check-update` | 查更新 feed 并报告，不改动、不提权 |
| `/update` | 下载并应用最新增量更新 |
| `/feed=URL_OR_PATH` | 指定更新 feed 来源，覆盖配置 |
| `/channel=NAME`、`/ignore-rollout` | 更新通道 / 绕过灰度分桶 |
| `/norestart`、`/forcerestart` | 不重启（返回 3010）/ 成功后重启 |
| `/disable-hooks` | 跳过配置 hook（required hook 被跳过退出 9） |
| `/help` | 显示参数说明 |

退出码：0 成功，1 通用失败，2 参数或配置错误，3 提权失败，4 安装包或 feed 数据损坏（含验签失败），5 安装或卸载失败已回滚，6 降级被拒绝，7 依赖不满足，8 校验漂移，9 hook 失败，10 系统集成失败，3010 成功但需要重启。

跑测试：`cargo test`（Linux 上也能跑引擎测试）；真正的打包、安装、卸载、GUI 自动化验证在 GitHub Actions 的 Windows 流程里。

## 致谢

- 架构设计参考了 FluentSetup、Bach、NativeInstaller 等同类安装器项目。
- [windows-rs](https://github.com/microsoft/windows-rs)：Rust 调 Win32 API。
- [Windows App SDK](https://github.com/microsoft/WindowsAppSDK) 与 WinUI 3：图形向导界面。
- zstd、serde、toml 等 Rust 生态的开源库。

## 免责声明与隐私说明

> 版本日期：2026 年 12 月 27 日。本节结合《个人信息保护法》《著作权法》《网络安全法》《民法典》格式条款规则与本项目实际功能编写，重要免责条款已加粗提示。

### 一、非官方声明与商标

DropKit 是个人开发的开源打包与安装工具，与 Microsoft 等厂商无隶属、合作、授权或背书关系。文中名称与商标归其权利方所有，仅用于说明兼容的系统与格式。

### 二、隐私说明（最小必要、本地优先）

本项目不设开发者服务器，不收集、不上传个人信息，不含统计、广告与追踪。

| 信息类别 | 来源与用途 | 存储位置与期限 | 是否上传开发者 |
|---|---|---|---|
| 安装记录与配置 | 安装、卸载、修复、回滚 | 本机，删除数据即清除 | 否 |
| 打包配置与签名信息 | 打包者自行填写 | 打包者本机，请妥善保管私钥 | 否 |
| 更新 feed 地址 | 检查更新（仅配置时访问） | 本机配置，访问适用 feed 方政策 | 否 |
| 日志 | 排查安装问题 | 本机，不含密码 | 否 |

不处理敏感个人信息。签名私钥、证书请勿提交到公开仓库或分享给他人，泄露风险由持有者承担。

### 三、第三方服务清单

| 第三方 | 用途 | 适用规则 |
|---|---|---|
| 更新 feed 服务器 | 版本检查与下载更新包 | feed 提供方政策 |
| 代码签名证书机构 | 签名验证 | 机构规则 |
| 被打包软件的来源 | 安装包内容 | 该软件许可证与权利方规则 |

### 四、打包者与分发者责任

使用 DropKit 打包、分发软件的人，**应确保对所打包内容拥有合法权利**，并对安装包内容、更新 feed、签名、说明文档与合规审查负责；本项目不审核、不担保第三方安装包的安全性与合法性。**不得用于打包传播恶意软件、侵权软件或绕过安全机制**，违反法律法规的后果由打包/分发者承担。最终用户请仅安装可信来源的安装包，并核对签名与哈希。

### 五、系统写入使用风险

安装、卸载、修复与回滚会写入系统目录、注册表与快捷方式等位置。**重要操作前请自行备份数据与系统还原点**；因安装包内容、配置错误、权限不足、中断、杀毒软件拦截造成的一般损失，开发者不承担责任。请勿在生产环境未经测试直接批量部署。

### 六、无担保与责任限制

本项目按「现状」提供，**不保证无故障、不保证适用于特定用途**（许可证条款以英文原文为准）。因使用产生的一般损失，开发者不承担责任；不排除法律规定不得排除的责任。

### 未成年人保护

未满 14 周岁的未成年人请在监护人指导下使用；14 周岁以上未成年人请在监护人知情并同意后使用。如监护人认为本项目处理了未成年人的个人信息，可通过 GitHub Issues 联系，核实后及时删除相关本地数据处理说明并协助清理。

### 权利联系与投诉

如权利方认为本项目侵犯其合法权益（包括商标、著作权、隐私等），请通过本仓库 GitHub Issues 联系，并提供权利证明与具体位置，开发者将及时核实并处理。个人信息权利（查阅、更正、删除、撤回同意）同样可通过 Issues 提出；因数据主要存于你本机，多数权利可通过删除应用数据、退出登录、清除缓存直接行使，开发者将在合理期限内回复。

### 说明的变更与效力

本说明随功能与法律变化更新，更新后随仓库 README 发布并注明版本日期，重大变更会在仓库显著位置提示。继续使用即视为知悉更新后的说明；不同意更新内容的，请停止使用并删除本地数据。本说明与开源许可证不一致时，许可证的无担保与责任限制以英文原文为准，其余以本说明对实际数据处理的描述为准。本说明不构成法律意见。

## License

MIT，版权归 wzyzy0v0，见 [LICENSE](LICENSE)。
