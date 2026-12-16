# AGENTS.md

给在这个仓库里干活的人和 agent 看的项目说明。项目正式名 DropKit（2026-12-15 定版，原代号 FluentPack）；命令和文件名小写用 `dropkit`。Logo 在 `assets/`：`logo.svg` 是源文件，`logo.png` / `logo-<尺寸>.png` 是多尺寸渲染，`dropkit.ico` 是 stub 的 Windows 图标（构建时由 winres 嵌入）。

## 项目状态

- 引擎与静默安装已完成：Rust 引擎地基 + 静默安装，Windows 真机全绿。
- 双前端图形界面已完成，Actions Windows 真机 GUI 自动化双路径全绿（截图 artifact 留档）。C# WinUI 3 前端（`ui/DropKit.UI`，unpackaged、
  framework-dependent）在 `ui/`，原生回退向导在 stub 里；界面不提权，经命名管道
  JSON 行协议和协调进程通信，提权 worker 执行安装。协议规格见 `docs/前端协议.md`。
- 定版口径，不要擅自改：安装范围可配（系统目录走管理员提权 / 当前用户免提权 / 两者可选并存，旧配置默认系统范围）；单文件小体积；打包用 CLI、安装器用参数；支持 Windows 10 1809+ x64 与 ARM64；MIT 许可，版权 wzyzy0v0。
- 规格以本文件和 `docs/` 下文档为准：配置字段见 `docs/配置schema.md`，包布局见 `docs/包格式.md`。改规格先改文档，再改代码，两边对不上算没做完。

## 目录结构

```text
crates/
  engine/    核心库。配置解析与校验、包格式读写、安装/升级/卸载、journal 事务与回滚、
             注册表登记。对外暴露 InstallerSpec API，stub 和将来的 WinUI 界面都走它。
  stub/      Setup.exe 本体薄壳，构建产物名 dropkit-stub.exe。只负责读自身尾部的
             payload、解析参数、调 engine，不写业务逻辑，体积要压住。
  pack/      打包 CLI，构建产物名 dropkit（Windows 下 dropkit.exe）。
             子命令 init / validate / build / inspect / feed / keygen /
             verify-feed / winget / sign。
assets/      logo.svg 源文件、多尺寸 PNG、dropkit.ico（stub 图标）。
ui/          WinUI 3 前端（C#，DropKit.UI）与图形打包器（DropKit.Builder）。构建见 ui/README.md。
docs/        配置 schema、包格式、前端协议说明。
examples/    示例应用，hello-app 是最小可打包例子，CI 也拿它做端到端测试。
.github/workflows/
  ci.yml             ubuntu 上 cargo test + fmt/clippy + stub 体积报告。
  windows-test.yml   windows-latest 上打包、静默安装、升级、降级拒绝、卸载、回滚的端到端验证。
  release.yml        手动触发：构建正式资产并上传 GitHub Release（说明见 .github/release-notes.md）。
```

安装到用户机器上的东西：

- 状态文件 `<安装目录>\.dropkit\state.json`，记装了什么、什么版本、哪些文件和注册表项归它管。
- 事务日志 `<安装目录>\.dropkit\journal.json`。
- 卸载器是安装目录下的 `uninstall.exe`（stub 的副本），卸载项按安装范围登记 HKLM 或 HKCU，DisplayVersion 取配置里的版本号，ModifyPath 指向 `/repair`。

## 约定与红线

- **不复制 audit/ 里三个参考项目的代码，只借架构。** 那三个项目是立项调研时看的同类安装器，思路可以学（事务日志、双前端之类），代码一行不许抄进来。写新功能前先想清楚是借的哪条思路，汇报时说清来源和取舍。
- **静默失败必须非零退出。** `/silent`、`/verysilent` 下任何失败都要返回对应退出码（见 README 退出码表），不许吞错误、不许失败了还返回 0。脚本和 CI 全靠这个判断成败。
- **版本号禁止写死。** 应用版本只来自打包配置，注入 manifest、状态文件和 HKLM 卸载登记的 DisplayVersion；引擎和 stub 自己的版本走 Cargo workspace。代码里出现写死的应用版本号就是 bug。
- **依赖的 license 必须 MIT 兼容。** 新增 crate 前看它的 license，GPL 之类传染性的不许进。拿不准就先问，别先加了再说。
- 事务口径：先记 journal 再动手，失败全量回滚；覆盖升级允许，降级默认拒绝（退出码 6），`/allow-downgrade` 才放行。
- 包里每个文件单独 zstd 压缩、独立校验 sha256，不做固实压缩，理由见 `docs/包格式.md`。
- stub 是薄壳：业务逻辑进 engine，stub 只做参数解析和调用。stub 体积是硬指标，往里加东西先想想能不能放 engine 或 pack。
- 改配置字段或包格式属于改规格：同步更新 `docs/` 文档和 `examples/`，并考虑旧包还能不能被新 stub 读（footer 里有 format_version，就是干这个的）。

## 常用命令

```powershell
cargo test                                   # 单元测试（Linux 上也能跑）
cargo build --release                        # 产物 target\release\dropkit.exe 和 dropkit-stub.exe
cargo fmt --check
cargo clippy --all-targets -- -D warnings

.\target\release\dropkit.exe init
.\target\release\dropkit.exe validate examples\hello-app\installer.toml
.\target\release\dropkit.exe build examples\hello-app\installer.toml --stub target\release\dropkit-stub.exe --out HelloSetup.exe
.\target\release\dropkit.exe inspect HelloSetup.exe --json

.\HelloSetup.exe /silent /log=install.log    # 静默安装（需管理员）
.\HelloSetup.exe /help                       # 参数说明
```

## 预留接口（用户要求：记得留好接口）

先定签名、能空实现就空实现，不提前做功能。清单：

| 接口 | 位置 | 状态 |
| --- | --- | --- |
| 进度/日志回调 | `engine::hooks` 的 `ProgressCallback`/`LogCallback` | 已用 |
| 自定义安装动作 hook | `engine::hooks::InstallHook`（pre/post install/uninstall，默认空实现） | 调用点已埋，默认零行为变化 |
| 配置受限 hook | `[[hooks]]` 八阶段，run 打包程序 / registry 白名单键，见 docs/配置schema.md | 已实现，失败退出 9 |
| 安装范围 | `[app] scope` machine/user/both，`/scope=`，双份并存 | 已实现，用户范围免提权 |
| 系统集成 | `[[environment]]` / `[[services]]` / `[[firewall_rules]]` 记账进事务与 state | 已实现，冲突退出 10 |
| repair/verify | `/repair`、`/verify`、ModifyPath | 已实现，漂移退出 8 |
| feed 签名/通道/灰度 | Ed25519、`dropkit keygen`、`{channel}`/`{arch}`、rollout/mandatory | 已实现 |
| winget | `dropkit winget` 三清单生成 | 已实现 |
| 审计日志 | JSON Lines 按范围落盘、轮转、可选哈希链 | 已实现 |
| 前端协议版本+能力协商 | `engine::protocol`，hello/init 带 `capabilities` 取交集，未知能力/消息/字段忽略 | 已实现 |
| 自定义向导页 | 协议 `custom_pages` + 配置 `[[ui.pages]]` | 已实现 |
| 配置 schema 扩展 | `schema_version` + `[extensions]` 任意键命名空间；其余未知字段仍报错防拼写错误 | 已实现 |
| 更新 feed | `[update]` 配置 + `engine::update`（检查/diff/下载校验/journal 应用）+ `dropkit feed` 生成清单 | 已实现，`/check-update`、`/update`、`/feed=` 入口 |
| 签名 | `engine::signing::Signer` + `SigntoolSigner`（外部 signtool）+ footer 按安全目录定位 | 已实现，证书自备；自签证书 CI 验证兼容 |
| 依赖检测 | `engine::dependencies` + 平台真检测（WAR/.NET/WebView2/VC++/custom）+ 下载补装 | 已实现，`[[dependencies]]` 的 kind/min_version/action |
| 组件依赖/条件 | `depends_on`（闭包+循环检测）、`condition`（arch/os 简单求值） | 已实现 |
| 多语言 strings | `[strings.<lang>]` 键名定版，见 `docs/前端协议.md` | 已用 |
| 代码嵌入 | `InstallerSpec` + `install_with_hooks` | 保持 |

## 下一步

- v0.2.0：块级差分增量更新、向导内更新提示、打包器保配置、图标角标与自定义图标、欢迎页高清图标、已有安装自动定位旧目录，均已落地。
- v0.5.0：安装范围（user 免提权/both 并存）、ARM64、feed Ed25519 签名与通道/灰度/强制更新、winget 清单、企业静默参数、系统集成（PATH/服务/防火墙）、repair/verify、多语言机制、审计日志、受限 hook，均已落地。待拍板默认：both 默认 user、静默双份无 /scope 退出 2、退出码 8/9/10、审计哈希链默认关、hook run_as 默认 elevated、服务密码只经环境变量、内置语言只发 zh-CN/en-US、/passive 不可取消。签名路线未选，继续自签；feed 签名与 Authenticode 接口做齐。
- v1.0.0：中断恢复（journal 原子写入 + 事务头 journal_schema 2，下一次安装/更新/修复/卸载自动回放恢复，`/recover` 显式入口，CI 以 DROPKIT_TEST_CRASH_AFTER_STEPS 杀进程验证）；格式冻结与兼容承诺（docs/兼容承诺.md，manifest 未知字段忽略、TOML 配置仍严格校验未知键，CI 以 v0.1.2/v0.5.0 正式资产做旧包回归）；测试矩阵双架构双前端补齐；Melo/HaloLite 最新版重打包真机装卸验证。签名路线仍未选，继续自签。
- 注意：带图标时 `uninstall.exe` 由卸载 stub 变体加 payload 在安装时组装，不带 Authenticode 签名（无图标时复制 setup 本体、保留签名）；原生回退向导无 DPI awareness，高缩放下由 Windows 整体缩放。

## 已知的坑

- **WinUI 运行时与双前端（已落地）。** 前端 framework-dependent，目标机需 Windows
  App Runtime 2.7 + .NET 10 运行时；协调进程先查注册表框架包、再靠 hello 超时兜底，
  任一不满足就回退 stub 内原生向导。自包含约 72MB，与小体积口径冲突，不要改自包含。
- **提权进程里的 FolderPicker 不好用（已绕开）。** 前端进程不提权，FolderPicker
  在前端里弹是安全的；提权 worker 不碰任何界面。不要把界面挪进提权进程。
- **Authenticode 签名已兼容。** stub 按 PE 安全目录定位证书表、从其起始处往前找 footer（容忍对齐填充），签名包可正常安装；打包后签名入口与证书配置见 `docs/包格式.md`。已签名的 stub 不能再拿来打包。
- 提权后当前目录、用户配置目录等路径会变，涉及用户级路径（桌面、开始菜单）时要明确用的是公共目录还是当前用户目录；按安装范围选：machine 走公共目录，user 走当前用户目录，写代码时别想当然。双范围并存时卸载清理必须先验证登记指向本次安装目录，不许误删另一份。
