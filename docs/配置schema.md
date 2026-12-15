# 配置 schema

打包配置是一份 TOML 文件，`dropkit build <config.toml>` 读它。`dropkit validate <config.toml>` 只检查不打包，`dropkit init` 生成一份带注释的模板。

路径约定：`[[files]]` 里的 `source` 相对配置文件所在目录解析，不相对当前工作目录。`dest` 相对安装目录。

## schema_version 与未知字段策略

配置文件顶层可写 `schema_version = 1`（不写默认 1）。高于当前打包工具支持的版本会明确报错，要求升级工具，不会半解析。将来 schema 演进靠它区分。

未知字段策略：除 `[extensions]` 外，任何位置出现认不出的字段名都报错，防止把 `version` 拼成 `verison` 这类错误拖到安装时才发现。`[extensions]` 是预留的自由命名空间，里面可以放任意键值（供未来功能或第三方工具使用），不报错、原样进安装包 manifest。manifest 里新增的字段一律带默认值，旧包能被新 stub 读、新字段不破坏旧包。

## [app] 应用基本信息

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `name` | string | 是 | 应用显示名。用在卸载列表、快捷方式默认名，以及默认安装目录名 |
| `version` | string | 是 | 版本号，`x.y.z` 形式，如 `1.0.0`。注入 manifest、状态文件和 HKLM 卸载登记的 DisplayVersion；升级/降级判断也比它 |
| `publisher` | string | 否 | 发布者，写进卸载登记的 Publisher |
| `id` | string | 是 | 应用唯一标识，建议反域名写法，如 `com.example.hello-app`。用来定位已装版本和卸载登记，发布后不要改，改了会被当成另一个应用 |
| `install_dir` | string | 否 | 默认安装目录，支持 `{ProgramFiles}` 占位。缺省为 `{ProgramFiles}\<app name>`。用户用 `/dir=` 可以覆盖 |
| `main_exe` | string | 否 | 主程序相对安装目录的路径，如 `HelloApp.exe`。快捷方式和自启动没写 target 时可以参照它 |
| `icon` | string | 否 | 应用图标文件，`.ico` 或 `.png`，相对配置文件目录。打包时读入安装包：向导窗口与任务栏图标、头部图、卸载登记 `DisplayIcon` 都用它，图标文件装到 `<安装目录>\.dropkit\app.ico`（或 `app.png`）。`.ico` 还会在打包时替换安装器本体的 PE 图标资源，Setup.exe 与 uninstall.exe 的文件图标随之生效；`.png` 只用于向导界面与卸载列表，文件图标不变。图形打包器的图标字段写的是这一项；旧配置写在 `[extensions] icon` 的也认 |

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

## [[dependencies]] 依赖项（仅 schema 占位）

字段先定下来，目前只解析和校验，不会真的检测或安装依赖。写了依赖也不会拦安装；依赖不满足的退出码 7 是给后续阶段留的。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `id` | string | 是 | 依赖标识 |
| `name` | string | 是 | 显示名，如「Microsoft Edge WebView2 Runtime」 |
| `url` | string | 否 | 依赖安装包下载地址 |
| `silent_args` | string | 否 | 依赖安装包的静默参数 |
| `sha256` | string | 否 | 依赖安装包的 sha256，64 位十六进制。后续阶段下载后先验哈希再运行 |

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

## [update] 更新 feed（预留，暂不生效）

字段先定下来，现在只解析校验，不联网、不检查更新。更新 feed 清单结构（版本、文件块哈希等）定义在 engine 的 `update` 模块，挂钩点就是这里的 `feed_url`。

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `feed_url` | string | 否 | 更新 feed 清单的 HTTPS 地址 |
| `channel` | string | 否 | 发布通道，如 `stable`（默认口径）、`beta` |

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
- `[app] icon` 必须是安全的相对路径、`.ico` 或 `.png`，文件存在且格式可解析（`.ico` 目录与图片范围、`.png` 签名），大小上限 2 MiB。`.ico` 打包时还要能替换 stub 的 PE 图标资源：stub 必须是带资源节的 PE、无签名与 overlay，图标须装得进资源节的虚拟地址空间，否则打包报错，不静默跳过。
- `[[ui.pages]]` 页 `id` 不许重复；`info`/`text` 页不许声明选项，`checkbox`/`radio` 页至少一个选项；选项 `component` 必须指向已声明组件；`radio` 的 `default` 必须是其选项之一、默认选项最多一个。
- `[[shortcuts]]` 的 `location` 只接受 `desktop` 或 `start_menu`；`target` 必须是相对路径。
- `[[associations]]` 的 `extension` 必须以点开头、只含字母数字；`prog_id` 非空。同一扩展名不许重复声明。
- `[[protocols]]` 的 `scheme` 必须小写字母开头，只含小写字母、数字、`+`、`-`、`.`；不许和已有协议重复声明。
- `[autostart]` 启用时 `name` 和 `target` 必填，`target` 必须是相对路径。
- `[[dependencies]]` 的 `sha256` 如果写了，必须是 64 位十六进制字符串；`url` 如果写了，必须是 `https://` 开头。
- 认不出的字段名报错，不默默忽略，免得拼写错误（比如把 `version` 写成 `verison`）到安装时才发现。唯一例外是 `[extensions]` 命名空间，里面任意键值都接受并原样进 manifest。
