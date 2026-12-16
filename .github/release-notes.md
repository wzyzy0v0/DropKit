DropKit v1.0.0。

1.0 收尾版：中断恢复、格式冻结与兼容承诺、测试矩阵补齐，并以 Melo-Music 与 HaloLite 最新版完成重新打包真机验证。

- 中断恢复：安装、更新、修复中途进程被杀、崩溃或断电后，下一次运行自动回放事务日志恢复到事务前状态（升级中断恢复旧版本，新装中断完整移除），也可显式 `/recover`。journal 原子写入并带事务头，旧版 journal 照常恢复。
- 格式冻结：包格式、配置 schema、更新 feed、状态文件与前端协议自 1.0 冻结，1.x 内旧包可装、新包可被 1.0 安装器装、旧配置与旧状态照常工作。细则见仓库 docs/兼容承诺.md。
- 双架构（x64 / ARM64）、双前端（WinUI 3 / 原生回退）、双范围（系统 / 当前用户免提权）、静默与 GUI、升级/降级/修复/卸载全矩阵真机验证。

发布资产使用自签证书签名（CN=wzyzy0v0 (self-signed)，CI 内生成、私钥不入仓库）。自签证书不受 Windows 信任，SmartScreen 仍可能提示；签名只表明文件自发布后未被改动，可用 `SHA256SUMS` 核对下载文件。打包器压缩包内的安装器本体 `dropkit-stub.exe` 保持未签名，供打包使用。

用一份 TOML 配置描述应用，或用图形打包器拖入文件，一条命令生成单个 Setup.exe。安装向导优先使用 WinUI 3（居中卡片骨架、Mica 材质、深浅色跟随系统），没有 Windows App Runtime 2.7 或 .NET 10 运行时时自动切换原生回退向导；卸载、更新、修复为同骨架界面。支持 Windows 10 1809 及以上，x64 与 ARM64。

## 下载

- `DropKit-Builder-v1.0.0-win-x64.zip` / `DropKit-Builder-v1.0.0-win-arm64.zip`：图形打包器（已自签），解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit-win-x64.exe` / `dropkit-win-arm64.exe`：打包命令行工具（已自签），配合对应架构安装器本体使用（打包器压缩包内含）。
- `HelloSetup-win-x64.exe` / `HelloSetup-win-arm64.exe`：带 WinUI 界面的示例安装包（已自签），直接运行体验完整安装与卸载向导。
- `SHA256SUMS`：以上资产的 SHA-256 校验值。

配置字段、包格式、前端协议、兼容承诺与企业部署见仓库 `docs/`，示例配置见 `examples/hello-app` 与 `examples/enterprise-app`。
