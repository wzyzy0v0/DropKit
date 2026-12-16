DropKit v0.2.0。

本版新增块级差分增量更新（大文件只下载改动块，旧 feed 兼容）、向导内更新提示（发现新版、查看更新说明、一键更新带进度，主程序运行中先提示关闭）、图形打包器保配置（重新保存不丢 `[[ui.pages]]` 等未建模段落）、安装器/卸载器图标角标与自定义图标（欢迎页图标原样高清显示），以及自动检测原有软件位置（升级默认沿用旧目录）。

发布资产使用自签证书签名：`HelloSetup.exe`、`dropkit.exe` 与图形打包器 `DropKit.Builder.exe` 使用自签证书（CN=wzyzy0v0 (self-signed)）做 Authenticode 签名，证书在 CI 内生成、私钥不入仓库。自签证书不受 Windows 信任，SmartScreen 仍可能提示；签名只表明文件自发布后未被改动，可用 `SHA256SUMS` 核对下载文件。打包器压缩包内的安装器本体 `dropkit-stub.exe` 保持未签名，供打包使用。

用一份 TOML 配置描述应用，或用图形打包器拖入文件，一条命令生成单个 Setup.exe。安装向导优先使用 WinUI 3（居中卡片骨架、Mica 材质、深浅色跟随系统），没有 Windows App Runtime 2.7 或 .NET 10 运行时时自动切换原生回退向导；卸载为同骨架界面，可勾选保留用户文件。包含自定义向导页、增量更新、依赖检测与补装、Authenticode 代码签名兼容、应用图标注入。支持 Windows 10 1809 及以上 x64，只安装到系统目录并走管理员提权。

## 下载

- `DropKit-Builder-v0.2.0-win-x64.zip`：图形打包器（已自签），解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit.exe`：打包命令行工具（已自签），配合安装器本体 `dropkit-stub.exe` 使用（打包器压缩包内含）。
- `HelloSetup.exe`：带 WinUI 界面的示例安装包（已自签），直接运行体验完整安装与卸载向导。
- `SHA256SUMS`：以上资产的 SHA-256 校验值。

配置字段、包格式与前端协议见仓库 `docs/`，示例配置见 `examples/hello-app`。
