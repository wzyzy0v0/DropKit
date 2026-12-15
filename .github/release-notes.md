DropKit v0.1.0 首个正式版本。

用一份 TOML 配置描述应用，或用图形打包器拖入文件，一条命令生成单个 Setup.exe。安装向导优先使用 WinUI 3（居中卡片骨架、Mica 材质、深浅色跟随系统），没有 Windows App Runtime 2.7 或 .NET 10 运行时时自动切换原生回退向导；卸载为同骨架界面，可勾选保留用户文件。

本版包含：自定义向导页 `[[ui.pages]]`、增量更新（feed 清单、只下载改动文件、逐文件校验、失败回滚）、依赖检测与补装、Authenticode 代码签名兼容、应用图标注入。安装器本体约 0.95 MiB，带 WinUI 界面的示例安装包约 2.77 MB。支持 Windows 10 1809 及以上 x64，只安装到系统目录并走管理员提权。

## 下载

- `DropKit-Builder-v0.1.0-win-x64.zip`：图形打包器，解压后运行 `DropKit.Builder.exe`（同目录已带打包 CLI、安装器本体与 WinUI 前端）。需要 Windows App Runtime 2.7 与 .NET 10 运行时。
- `dropkit.exe`：打包命令行工具，配合安装器本体 `dropkit-stub.exe` 使用（打包器压缩包内含）。
- `HelloSetup.exe`：带 WinUI 界面的示例安装包，直接运行体验完整安装与卸载向导。
- `SHA256SUMS`：以上资产的 SHA-256 校验值。

配置字段、包格式与前端协议见仓库 `docs/`，示例配置见 `examples/hello-app`。
