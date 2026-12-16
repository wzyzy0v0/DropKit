# 配置 schema

打包配置是一份 TOML 文件，`dropkit build <config.toml>` 读它。`dropkit validate <config.toml>` 只检查不打包，`dropkit init` 生成一份带注释的模板。

路径约定：`[[files]]` 里的 `source` 相对配置文件所在目录解析，不相对当前工作目录。`dest` 相对安装目录。

## schema_version 与未知字段策略

配置文件顶层可写 `schema_version = 1`（不写默认 1）。高于当前打包工具支持的版本会明确报错，要求升级工具，不会半解析。将来 schema 演进靠它区分。

未知字段策略：除 `[extensions]` 外，TOML 配置里任何位置出现认不出的字段名都报错，防止把 `version` 拼成 `verison` 这类错误拖到安装时才发现。`[extensions]` 是预留的自由命名空间，里面可以放任意键值（供未来功能或第三方工具使用），不报错、原样进安装包 manifest。与之相对，包内 manifest 的未知字段被忽略：1.0 的 stub 能装 1.x 工具打出的包（新字段不生效但不报错），这是 v1.0 格式冻结承诺的一部分，见 [兼容承诺.md](兼容承诺.md)。manifest 新增字段一律可选带默认值。

## [app] 应用基本信息

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `name` | string | 是 | 应用显示名。用在卸载列表、快捷方式默认名，以及默认安装目录名 |
| `version` | string | 是 | 版本号，`x.y.z` 形式，如 `1.0.0`。注入 manifest、状态文件和 HKLM 卸载登记的 DisplayVersion；升级/降级判断也比它 |
| `publisher` | string | 否 | 发布者，写进卸载登记的 Publisher |
| `id` | string | 是 | 应用唯一标识，建议反域名写法，如 `com.example.hello-app`。用来定位已装版本和卸载登记，发布后不要改，改了会被当成另一个应用 |
| `install_dir` | string | 否 | 默认安装目录，支持 `{ProgramFiles}` 占位。缺省为 `{ProgramFiles}\<app name>`。用户用 `/dir=` 可以覆盖 |
| `main_exe` | string | 否 | 主程序相对安装目录的路径，如 `HelloApp.exe`。快捷方式和自启动没写 target 时可以参照它 |
| `icon` | string | 否 | 应用图标文件，`.ico` 或 `.png`，相对配置文件目录。打包时读入安装包：向导窗口与任务栏图标、头部图、卸载登记 `DisplayIcon` 都用它，图标文件装到 `<安装目录>\.dropkit\app.ico`（或 `app.png`）。欢迎页大图标取最大帧按显示尺寸与 DPI 渲染、原样无角标。Setup.exe 文件图标默认由它合成：右下角加下载线性角标（箭头入托盘）；uninstall.exe 同理加垃圾桶角标；角标为等粗圆头线条、无底无阴影，颜色按图标底色适配。图形打包器的软件图标字段写的是这一项；旧配置写在 `[extensions] icon` 的也认 |
| `installer_icon` | string | 否 | 自定义安装器文件图标（`.ico` / `.png`），原样使用、不加角标；缺省由 `icon` 合成下载角标 |
| `uninstaller_icon` | string | 否 | 自定义卸载器文件图标（`.ico` / `.png`），原样使用、不加角标；缺省由 `icon` 合成垃圾桶角标 |

## [[files]] 要装的文件

每个文件一条。打包时逐个 zstd 压缩进包，安装时逐个校验 sha256。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `source` | string | 是 | 源文件路径，相对配置文件所在目录 |
| `dest` | string | 是 | 装到安装目录下的相对路径，如 `bin\HelloApp.exe`。不许是绝对路径，不许带 `..` 跳出安装目录 |
| `component` | string | 否 | 所属组件 id。缺省属于核心文件，任何情况下都装；写了就跟随该组件装或不装 |

## [[components]] 可选组件

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `id` | string | 是 | 组件标识，`/components=a,b` 里用的就是它 |
| `title` | string | 是 | 显示名，界面勾选列表里用 |
| `description` | string | 否 | 组件说明 |
| `required` | bool | 否 | 是否必填。必填组件不许取消勾选，`/components=` 没写它也会装。缺省 `false` |
| `default` | bool | 否 | 默认是否勾选。缺省 `true` |
| `depends_on` | string[] | 否 | 依赖的组件 id 列表。勾选本组件时自动带上依赖（传递闭包）；引用不存在的 id、依赖自己、循环依赖都报错 |
| `condition` | string | 否 | 条件安装预留字段，只支持简单判断：`arch=x64`、`arch=arm64`、`os=windows`。不匹配的机器上该组件不装（哪怕勾选了或必填）；更复杂的表达式以后再说 |

没有写任何组件时，所有文件都按核心文件装。

## [[shortcuts]] 快捷方式

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `name` | string | 是 | 快捷方式显示名（不带 `.lnk`） |
| `target` | string | 是 | 指向的文件，相对安装目录的路径 |
| `location` | string | 是 | `desktop`（公共桌面）或 `start_menu`（公共开始菜单程序组）。per-machine 安装走公共目录，所有用户可见 |
| `args` | string | 否 | 启动参数 |

## [[associations]] 文件关联

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `extension` | string | 是 | 扩展名，带点，如 `.hello` |
| `prog_id` | string | 是 | ProgID，如 `HelloApp.Document`。注册表里关联指向它，打开命令指向主程序 |
| `description` | string | 否 | 文件类型说明，如「Hello 文档」 |

## [[protocols]] URL 协议

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `scheme` | string | 是 | 协议名，小写字母开头，如 `helloapp`，之后浏览器里 `helloapp://...` 会唤起主程序 |
| `description` | string | 否 | 协议说明 |

## [autostart] 开机自启动

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `enabled` | bool | 否 | 是否启用。缺省 `false`，不写整个 `[autostart]` 段也等于不启用 |
| `name` | string | 启用时是 | 自启动项名，写进注册表 Run 键的值名 |
| `target` | string | 启用时是 | 启动的文件，相对安装目录的路径 |
| `args` | string | 否 | 启动参数 |

per-machine 安装写的是 HKLM 的 Run 键，所有用户登录都会启动。慎用。

## [[dependencies]] 依赖项

安装前逐项真检测；缺失时按 `action` 处理。检测不到（自定义依赖没写检测规则等）只警告、不拦安装。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `id` | string | 是 | 依赖标识。写已知别名（`webview2`、`dotnet`、`windows-app-runtime`、`vcredist`）时可省略 `kind` |
| `name` | string | 是 | 显示名，如「Microsoft Edge WebView2 Runtime」 |
| `kind` | string | 否 | `windows-app-runtime`（框架包登记）、`dotnet`（共享框架目录+注册表）、`webview2`（EdgeUpdate 客户端键版本）、`vcredist`（VC 运行库注册表+System32 DLL）、`custom`（默认，靠下面两项规则） |
| `min_version` | string | 否 | 最低版本，如 `2.7`、`10.0`、`14.40`。不写表示装了任意版本即可。Windows App Runtime 按 major.minor 匹配框架包 |
| `action` | string | 否 | 缺失动作：`install` 下载补装、`prompt` 停下报错（退出码 7，点名缺什么）、`warn` 警告后继续。缺省：同时写了 `url` 与 `sha256` 时 `install`，否则 `prompt` |
| `required` | bool | 否 | 缺省 `true`。`false` 时缺失只警告 |
| `url` | string | 否 | 依赖安装包来源：`https://`、`file://` 或本地路径。`http://` 拒绝 |
| `silent_args` | string | 否 | 依赖安装包的静默参数（`.msi` 自动走 `msiexec /i`） |
| `sha256` | string | 否 | 依赖安装包的 sha256，64 位十六进制。下载后先验哈希再运行；`action = "install"` 时必填 |
| `framework` | string | 否 | `kind = "dotnet"` 的共享框架名，如 `Microsoft.WindowsDesktop.App`，缺省 `Microsoft.NETCore.App` |
| `registry_key` | string | 否 | `custom` 检测：注册表键，可带 `HKLM\` / `HKCU\` 前缀（缺省 HKLM） |
| `registry_value_name` | string | 否 | `custom` 检测：值名，缺省为键的默认值 |
| `registry_value_contains` | string | 否 | `custom` 检测：注册表值须包含的子串。写了 `min_version` 时值还须是够新的版本号 |
| `file_path` | string | 否 | `custom` 检测：须存在的文件，支持 `%VAR%` 与 `{ProgramFiles}` 展开 |

补装在安装事务开始前进行（提权进程内）：下载到临时目录、验 sha256、带静默参数运行（退出码 0 或 3010 算成功）、再检测一次，仍不满足则退出码 7 且不装应用。HTTPS 下载走系统 `curl`（Windows 10 1803+ 自带）。

```toml
[[dependencies]]
id = "webview2"
name = "Microsoft Edge WebView2 Runtime"
kind = "webview2"
action = "install"
url = "https://example.com/webview2-setup.exe"
silent_args = "/silent /install"
sha256 = "<安装包的 sha256>"
```

## [ui] 图形向导

双击安装包（无 `/silent`）时显示哪个界面。从 Windows 设置/控制面板点卸载、或双击安装目录里的 `uninstall.exe`，同样进这个界面的卸载流程（确认 → 进度 → 完成，可勾选保留安装目录中的用户文件）；`/uninstall /silent` 静默卸载无界面、退出码不变。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `mode` | string | 否 | `auto`（默认）：包里带了 WinUI 前端（打包时 `--ui-dir`）且机器上有 Windows App Runtime 就用 WinUI 界面，否则原生回退向导；`fallback`：永远原生回退向导；`none`：无界面，双击等同控制台安装 |
| `license` | string | 否 | 许可协议文本文件，相对配置文件目录。打包时读入 manifest 供向导许可页显示；文件不存在打包直接报错。向导在安装前取消退出码 0、不动磁盘 |
| `min_progress_ms` | integer | 否 | 进度页最短展示时长（毫秒），默认 `3500`，`0` 关闭，上限 `30000`。小包真实安装一闪而过时，界面百分比平滑扫完这段时间、阶段文案逐条亮出，再进完成页；大包真实耗时超过它时不额外等待。只影响 GUI 呈现层，不拖慢引擎实际安装，静默模式不受影响、退出码不变 |

前端怎么打包、协调进程/worker 协议见 `docs/前端协议.md`。测试开关：环境变量 `DROPKIT_FORCE_FALLBACK=1` 强制回退界面，只供 CI 验证。

### [[ui.pages]] 自定义向导页

组件页之后、目录页之前按声明顺序显示，双前端（WinUI 与原生回退）都渲染。最多 16 页，每页最多 6 个选项。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `id` | string | 是 | 页标识，答案以它为键。只允许小写字母、数字、连字符、下划线、点，不许重复 |
| `kind` | string | 否 | `info` 纯文本（默认）、`text` 单行输入、`checkbox` 多选、`radio` 单选 |
| `title` / `body` | string | 否 | 页标题与说明文字。标题缺省用 `id` |
| `required` | bool | 否 | `text` 必须非空、`radio` 必须选中、`checkbox` 至少选一项，否则向导不让继续，静默安装直接报错（退出码 2） |
| `placeholder` | string | 否 | `text` 页输入框占位文字 |
| `default` | string | 否 | `text` 页默认值，或 `radio` 页默认选项 `id` |
| `options` | array | checkbox/radio 是 | 选项列表，写成 `[[ui.pages.options]]`，见下表 |

`[[ui.pages.options]]` 字段：`id`（必填，页内不许重复）、`label` 显示名（缺省用 `id`）、`description` 说明、`default` 是否默认选中（`radio` 最多一个）、`component` 关联组件 id。选项关联组件时以答案为准：任一关联选项被选中就装该组件，全部未选就不装（必填组件除外；别的组件 `depends_on` 它时仍会带上）。

答案经前端协议 `install.options.answers` 回传，键为页 `id`：`text`/`radio` 是字符串，`checkbox` 是选中选项 `id` 数组。安装后答案写入 `<安装目录>\.dropkit\answers.json` 与 `state.json` 的 `answers` 字段。静默安装没有向导答案，用各页默认值。答案里出现未知页、未知选项或类型不对，安装直接报错，不默默忽略。

```toml
[[ui.pages]]
id = "extras"
kind = "checkbox"
title = "可选内容"
body = "选择要安装的附加内容。"

[[ui.pages.options]]
id = "docs"
label = "说明文档"
default = true
component = "docs"
```

## [update] 增量更新

feed 是 JSON 清单：`app_id`、`channel`、`releases[]`，每个 release 有 `version` 与完整文件列表（`path`、`size`、`sha256`、`url`）。发布用打包工具生成：

```powershell
dropkit feed installer.toml --out feed.json --base-url https://example.com/my-app/files --copy-to upload\files
```

把 `feed.json` 与文件一起上传即可。文件 `url` 可以是绝对地址，也可以相对 feed 位置（如 `--base-url files` 表示文件在 feed 同目录的 `files/` 下）。

已安装的应用用安装包（或安装目录里的 `uninstall.exe`）更新：

```powershell
.\HelloSetup.exe /check-update            # 只查不改，不提权
.\HelloSetup.exe /update /silent          # 下载改动文件并应用，提权
.\HelloSetup.exe /update /feed=D:\mirror\feed.json   # 临时换 feed 源
```

更新只下载与已安装 `state.json` 哈希对比有改动或新增的文件；大文件进一步按 256 KiB 块级差分，只下载与已安装副本不同的块（feed 的 `chunks` 块哈希由 `dropkit feed` 自动生成，HTTPS 用 Range 请求、本地源定位读），逐块与整文件验 sha256（验不过整单中止、安装原样不动），然后走 journal 事务应用：写改动、删已移除文件、同步 `state.json` 与卸载登记版本，失败全量回滚。没有新版时 `/update` 直接成功退出。feed 向后兼容：旧 feed 无 `chunks` 时整文件下载，旧客户端读新 feed 忽略 `chunks` 整文件下载；`notes_url` 为更新说明链接（`dropkit feed --notes-url` 写入）。

图形向导内更新：已有安装时打开安装器会自动限时检查 feed，发现新版进入更新向导（显示已安装/新版本、查看更新说明、一键更新带进度）；`/update` 非静默同样进向导，主程序运行中先提示关闭。静默参数行为不变。另：安装时自动检测已有安装位置（卸载登记 `InstallLocation`，校验状态文件），目录页默认填旧目录、显示已安装版本，静默升级无 `/dir` 沿用旧目录；降级默认拒绝不变。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `enabled` | bool | 否 | 总开关，缺省 `true`。`false` 时 `/check-update`、`/update` 直接报错 |
| `feed_url` | string | 否 | feed 来源：`https://`、`file://` 或本地路径。`http://` 拒绝 |
| `channel` | string | 否 | 发布通道，如 `stable`（默认）、`beta`。feed 的 `channel` 与它不一致时拒绝 |

## [signing] 代码签名（打包时）

打包后调用外部 signtool 给整个 Setup.exe 做 Authenticode 签名，证书由发布者自备。配置、打包参数、环境变量三处可写，优先级参数 > 环境变量 > 配置。这一段只在打包时用，不进安装包 manifest。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `enabled` | bool | 否 | 写了证书时缺省 `true`。`enabled = true` 却没配证书时打包直接报错，不静默出未签名包 |
| `signtool` | string | 否 | signtool.exe 路径，缺省找 PATH |
| `cert_thumbprint` | string | 否 | 当前用户证书库里代码签名证书的 SHA-1 指纹（40 位十六进制） |
| `cert_file` | string | 否 | `.pfx` 证书文件，相对配置文件目录。密码只读环境变量 `DROPKIT_CERT_PASSWORD`，不写进配置 |
| `timestamp_url` | string | 否 | RFC 3161 时间戳服务 `https://` 地址 |

对应打包参数：`--signtool`、`--cert-thumbprint`、`--cert-file`、`--timestamp-url`、`--no-sign`；环境变量：`DROPKIT_SIGNTOOL`、`DROPKIT_CERT_THUMBPRINT`、`DROPKIT_CERT_FILE`、`DROPKIT_CERT_PASSWORD`、`DROPKIT_TIMESTAMP_URL`。已打好的包可用 `dropkit sign <setup.exe> --cert-thumbprint <指纹>` 补签；`dropkit inspect` 会报是否已签名。签名与包格式的兼容方式见 [包格式.md](包格式.md)。

## [extensions] 扩展命名空间

任意键值表，供未来功能/第三方扩展。见上文「未知字段策略」。

## [strings.<lang>] 多语言文案

向导界面文案按语言分段，如 `[strings.zh-CN]`、`[strings.en-US]`，键名已定版：`welcome_title`、`welcome_body`、`license_title`、`components_title`、`dir_title`、`installing_title`、`done_title`、`done_body`、`back`、`next`、`install`、`finish`、`cancel`、`browse`，卸载另有 `uninstall_title`、`uninstall_body`、`uninstall`、`keep_user_data`、`uninstalling_title`、`uninstall_done_title`、`uninstall_done_body`、`uninstall_failed_title`。缺键时界面用内置中英默认文案、按系统语言选。文案里可用 `{app}`、`{version}`、`{dir}` 占位符，显示时替换。写定版键名之外的键不会报错，但界面不取用。

## 完整示例

见 [examples/hello-app/installer.toml](../examples/hello-app/installer.toml)，带注释，可以直接打包。

```toml
[app]
name = "Hello App"
version = "1.0.0"
publisher = "Example"
id = "com.example.hello-app"
install_dir = "{ProgramFiles}\\Hello App"
main_exe = "hello.txt"
icon = "hello.ico"

[[components]]
id = "core"
title = "核心文件"
required = true
default = true

[[components]]
id = "docs"
title = "说明文档"
required = false
default = true

[[files]]
source = "app/hello.txt"
dest = "hello.txt"
component = "core"

[[files]]
source = "app/hello.txt"
dest = "docs/hello.txt"
component = "docs"

[[shortcuts]]
name = "Hello App"
target = "hello.txt"
location = "desktop"

[[associations]]
extension = ".hello"
prog_id = "HelloApp.Document"
description = "Hello 文档"

[[protocols]]
scheme = "helloapp"
description = "Hello App 协议"

[autostart]
enabled = false
name = "Hello App"
target = "hello.txt"

[ui]
mode = "auto"
license = "license.txt"
```

带前端打包：`dropkit build installer.toml --stub dropkit-stub.exe --out HelloSetup.exe --ui-dir <前端发布目录>`（可选 `--ui-exe` 指定前端 exe 名，默认 `DropKit.UI.exe`）；不加 `--ui-dir` 就是纯静默包，双击走原生回退向导。`dropkit inspect` 会报包里有没有前端及前端体积。

## 校验规则

`dropkit validate` 和 `build` 都会跑同一套校验，不合格直接报错退出（打包侧非零退出，安装侧对应退出码 2），不带病打包：

- `[app]` 的 `name`、`version`、`id` 必填且非空；`version` 必须是 `x.y.z` 形式的数字版本（每段非负整数），升级/降级就按它逐段比大小。
- `id` 只允许字母、数字、点、连字符、下划线，且不能以点开头或结尾。
- `install_dir` 里的占位符目前只认 `{ProgramFiles}`，写了别的占位符报错；展开后必须是绝对路径。
- `[[files]]` 至少一条；每条 `source` 在打包时必须存在且是文件；`dest` 必须是相对路径、不带 `..`、不重复（两条文件不能装到同一个 dest）。
- `[[files]]` 的 `component` 如果写了，必须能在 `[[components]]` 里找到对应 id；组件 id 不许重复。
- `required = true` 的组件，其 `default` 视为始终勾选；安装时 `/components=` 传了不存在的组件 id 直接报错（退出码 2），不许默默忽略。`depends_on` 引用的 id 必须存在、不许自依赖、不许循环；`condition` 只接受 `arch=...` / `os=...` 形式。
- `schema_version` 高于工具支持版本报错；`[ui] mode` 只接受 `auto` / `fallback` / `none`；`[ui] license` 必须是安全的相对路径且文件存在；`[update] feed_url` 必须是 `https://` 开头。
- `[app] icon` / `installer_icon` / `uninstaller_icon` 必须是安全的相对路径、`.ico` 或 `.png`，文件存在且可真正解码，大小上限 2 MiB。带图标打包时要替换 stub 的 PE 图标资源：stub 必须是带资源节的 PE、无签名与 overlay，图标须装得进资源节的虚拟地址空间，否则打包报错，不静默跳过。
- `[[ui.pages]]` 页 `id` 不许重复；`info`/`text` 页不许声明选项，`checkbox`/`radio` 页至少一个选项；选项 `component` 必须指向已声明组件；`radio` 的 `default` 必须是其选项之一、默认选项最多一个。
- `[[shortcuts]]` 的 `location` 只接受 `desktop` 或 `start_menu`；`target` 必须是相对路径。
- `[[associations]]` 的 `extension` 必须以点开头、只含字母数字；`prog_id` 非空。同一扩展名不许重复声明。
- `[[protocols]]` 的 `scheme` 必须小写字母开头，只含小写字母、数字、`+`、`-`、`.`；不许和已有协议重复声明。
- `[autostart]` 启用时 `name` 和 `target` 必填，`target` 必须是相对路径。
- `[[dependencies]]` 的 `sha256` 如果写了，必须是 64 位十六进制字符串；`action = "install"` 必须同时写 `url` 与 `sha256`；`min_version` 必须是点分数字版本；依赖 `id` 不许重复。
- 认不出的字段名报错，不默默忽略，免得拼写错误（比如把 `version` 写成 `verison`）到安装时才发现。唯一例外是 `[extensions]` 命名空间，里面任意键值都接受并原样进 manifest。


## v0.5 新增字段

### 安装范围与架构（[app]）

- `scope = "machine" | "user" | "both"`：安装范围。`machine` 装到系统目录（Program Files、HKLM、公共桌面/开始菜单，需要管理员）；`user` 装到当前用户（`%LocalAppData%\Programs\<name>`、HKCU、用户桌面/开始菜单，不需要管理员）；`both` 两者可选，向导出现范围选择页，命令行用 `/scope=user|machine`。不写默认 `machine`（旧配置行为不变）。
- `default_scope = "user" | "machine"`：`scope = "both"` 时的默认选择，不写默认 `user`。两份都已安装且静默运行未给 `/scope` 时退出码 2，不猜。
- `user_install_dir`：用户范围默认目录，支持 `{LocalAppData}` / `{AppData}` 占位符；`install_dir` 支持 `{ProgramFiles}`。两个占位符不能混用。
- `arch = "x64" | "arm64" | "any"`：包架构。打包时校验 stub 与前端 exe 的 PE 架构一致（`any` 豁免）；更新 feed 按架构分发。
- `url`：产品主页，写入卸载登记 `URLInfoAbout` / `HelpLink`。
- `audit_required = true`：审计日志写失败时操作失败（默认只警告）。
- `audit_hash_chain = true`：审计日志启用 `prev_hash` 哈希链（默认关）。

本地化文本：组件 `title`/`description`、自定义页 `title`/`body`/`placeholder`、选项 `label`/`description`、快捷方式 `name`、关联/协议 `description`、依赖 `name`、服务 `display_name`/`description`、防火墙 `name` 都可写成内联表，如 `title = { "zh-CN" = "核心", "en-US" = "Core" }`。快捷方式另有可选 `component` 与 `condition`。

### 系统集成

```toml
[[environment]]
name = "PATH"          # 环境变量名
action = "append"      # append / prepend / set（set 会覆盖并在 validate 警告）
value = "{install_dir}"
scope = "machine"      # 可选；默认跟随安装范围，用户安装写 machine 段会跳过并警告

[[services]]           # 仅 machine 范围
name = "MyAppService"
binary = "service.exe" # 必须是打包文件
args = ["--service"]
start = "auto"         # auto / delayed-auto / manual / disabled
account = "LocalService"  # 可选；自定义账户经 /service-account 注入，密码只经环境变量
depends_on = ["Tcpip"]
failure_restart_ms = 5000
start_after_install = true
stop_timeout_ms = 10000
component = "core"     # 可选
condition = "arch=x64" # 可选

[[firewall_rules]]     # 仅 machine 范围，注册名 DropKit:<app-id>:<name>
name = "My App"
direction = "in"       # in / out
action = "allow"       # allow / block
protocol = "tcp"       # tcp / udp / any
local_ports = "8080"   # 与 program 至少给一个
program = "app.exe"    # 必须是打包文件
profile = "private"    # domain / private / public / any
enabled = true
```

集成全部记账进 `state.json` 并进事务日志：升级时按新配置增删，卸载只摘自己加的环境变量段、只删自己登记的服务与防火墙规则；第三方改动不覆盖。同名服务已存在且非本应用登记时报错（退出码 10），`/force-adopt-service=NAME` 可接管并记审计。

### 受限 hook

```toml
[[hooks]]
id = "init-db"
phase = "post_install"  # pre_install / post_install / pre_uninstall / post_uninstall
                        # pre_update / post_update / pre_repair / post_repair
action = "run"          # run / registry_set / registry_delete
program = "init.exe"    # run：必须是安装目录内的打包文件，不走 shell
args = ["--init", "{install_dir}"]
timeout_ms = 30000
run_as = "elevated"     # elevated（默认）/ user
required = true         # /disable-hooks 跳过 required hook 时退出码 9
ignore_failure = false
# action = "registry_set" 时用 key / value_name / value / value_type
# （string / expand / dword / qword），范围限本应用的 Classes 与
# Software\<publisher>\<app> 等白名单键，记账后卸载还原。
```

占位符：`{install_dir}`、`{app_id}`、`{version}`、`{previous_version}`、`{answer:<页id>}`、`{component:<id>}`。hook 输出捕获上限 64 KiB，超时杀进程树。`run_as = "user"` 在提权进程中会跳过并警告（无法降到交互用户令牌），非提权运行时正常执行。

### 更新签名、通道与灰度（[update]）

```toml
[update]
feed_url = "https://example.com/my-app/{channel}/{arch}/feed.json"
channel = "stable"
public_key = "<dropkit keygen 打印的 64 位十六进制公钥>"
require_signature = true
# 多把钥匙与通道绑定（轮换/分通道）：
# [[update.keys]]
# public_key = "<...>"
# channels = ["beta"]
```

`feed_url` 支持 `{channel}` 与 `{arch}` 占位符。签名 feed（schema 2）带 `sequence`（单调递增，防回放）、`issued_at`、`expires_at` 与 Ed25519 `signatures`；验签在信任任何字段之前，失败退出码 4 且不下载。release 可带 `arch`、`rollout_percent`（按 install_id 稳定分桶灰度）、`mandatory`、`min_supported_version`（强制更新无视灰度）。旧客户端忽略新字段会直接更新到最高版，灰度只对新客户端生效。

### 多语言（[ui]）

- `default_language = "zh-CN"`：向导默认语言。选择顺序：`/lang=` > 已装状态语言 > 系统语言 > `default_language` > en-US。
- `languages = ["fr-FR"]`：随包语言，从配置旁 `locales/<lang>.json` 读取；`locale_files = ["i18n/fr.json"]` 显式指定文件。zh-CN / en-US 内置，不用文件。
- `license` 可写内联表按语言给许可文件：`license = { "zh-CN" = "license-zh.txt", "en-US" = "license.txt" }`。
- `dropkit validate` 输出各语言文案覆盖率与缺键，`--strict-i18n` 缺键报错。缺键逐键回退 en-US。

### [winget]

```toml
[winget]
package_identifier = "Publisher.MyApp"
license = "MIT"
short_description = "My App"
description = "..."
tags = ["utility"]
# package_name / publisher / author / moniker / homepage /
# license_url / copyright / release_notes_url 等可选
# [[winget.dependencies]]
# package_identifier = "Microsoft.VCRedist.2022.x64"
```

`dropkit winget` 据此生成 version / installer / defaultLocale 三份清单。`[winget]` 与 `[signing]` 一样在打包时从 manifest 剥离。
