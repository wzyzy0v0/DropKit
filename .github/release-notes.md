DropKit v0.5.0。

本版大合集：安装范围可选（系统目录 / 当前用户免提权 / 两者并存）、ARM64 双架构、更新 feed Ed25519 签名与通道/灰度/强制更新、winget 清单生成、企业静默参数（passive、result-json、answers、norestart 等）、系统集成（环境变量、Windows 服务、防火墙记账管理）、repair/verify、多语言机制、审计日志与受限 hook。旧配置不写新字段行为不变。

发布资产使用自签证书签名（CN=wzyzy0v0 (self-signed)，CI 内生成、私钥不入仓库）。自签证书不受 Windows 信任，SmartScreen 仍可能提示；签名只表明文件自发布后未被改动，可用 `SHA256SUMS` 核对下载文件。打包器压缩包内的安装器本体 `dropkit-stub.exe` 保持未签名，供打包使用。

用一份 TOML 配置描述应用，或用图形打包器拖入文件，一条命令生成单个 Setup.exe。安装向导优先使用 WinUI 3（居中卡片骨架、Mica 材质、深浅色跟随系统），没有 Windows App Runtime 2.7 或 .NET 10 运行时时自动切换原生回退向导；卸载、更新、修复为同骨架界面。支持 Windows 10 1809 及以上，x64 与 ARM64。

## 下载

- `DropKit-Builder-v0.5.0-win-x64.zip` / `DropKit-Builder-v0.5.0-win-arm64.zip`：图形打包器（已自签），解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit-win-x64.exe` / `dropkit-win-arm64.exe`：打包命令行工具（已自签），配合对应架构安装器本体使用（打包器压缩包内含）。
- `HelloSetup-win-x64.exe` / `HelloSetup-win-arm64.exe`：带 WinUI 界面的示例安装包（已自签），直接运行体验完整安装与卸载向导。
- `SHA256SUMS`：以上资产的 SHA-256 校验值。

配置字段、包格式、前端协议与企业部署见仓库 `docs/`，示例配置见 `examples/hello-app` 与 `examples/enterprise-app`。
