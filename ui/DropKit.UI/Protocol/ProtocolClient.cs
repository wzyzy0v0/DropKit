using System;
using System.IO;
using System.Linq;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;

namespace DropKit.UI.Protocol;

/// <summary>协调进程发来的消息（已按 type 分好类）。</summary>
public abstract record CoordinatorMessage
{
    public sealed record Init(InitData Data) : CoordinatorMessage;
    public sealed record Progress(int Percent, string Stage, string Message) : CoordinatorMessage;
    public sealed record Log(string Message) : CoordinatorMessage;
    public sealed record Done(int ExitCode, string InstalledDir) : CoordinatorMessage;
    public sealed record Error(int ExitCode, string Message) : CoordinatorMessage;

    /// <summary>init 里 protocol 与前端不一致。</summary>
    public sealed record ProtocolMismatch(int RemoteVersion) : CoordinatorMessage;
}

/// <summary>
/// 命名管道 JSON 行协议客户端（docs/前端协议.md）。
/// 一条消息一行 UTF-8 JSON。前端只发 hello / install / cancel 三种。
///
/// 线程模型：ConnectAsync 后起一个后台读循环，消息经事件回调；
/// 回调在后台线程触发，订阅方（MainWindow）负责切回 UI 线程。
/// 发送用信号量串行化，避免 cancel 与 install 交错写坏一行。
/// </summary>
public sealed class ProtocolClient : IDisposable
{
    /// <summary>连接超时。协调进程等 hello 的窗口是 8 秒，
    /// 前端必须在那之前连上并发出 hello，所以连接超时压到 5 秒，
    /// 连不上就明确报错，不拖到被协调进程杀掉回退还一脸茫然。</summary>
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(5);

    private readonly string _pipeName;
    private readonly string _token;
    private readonly SemaphoreSlim _writeLock = new(1, 1);
    private readonly CancellationTokenSource _shutdown = new();

    private NamedPipeClientStream? _pipe;
    private StreamReader? _reader;
    private StreamWriter? _writer;
    private Task? _readLoop;
    private int _disposed;

    public event Action<CoordinatorMessage>? MessageReceived;

    /// <summary>管道断开（协调进程退出/崩溃/主动断开）。参数为原因说明，
    /// 正常 done 后断开也会触发，订阅方按当前状态决定是否当错误处理。</summary>
    public event Action<string>? Disconnected;

    public ProtocolClient(string pipeName, string? token)
    {
        _pipeName = NormalizePipeName(pipeName);
        _token = token ?? "";
    }

    /// <summary>协调进程传的可能是裸名字，也可能是 \\.\pipe\ 全路径，两种都认。</summary>
    internal static string NormalizePipeName(string pipeName)
    {
        const string prefix = @"\\.\pipe\";
        var name = pipeName.Trim();
        return name.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)
            ? name[prefix.Length..]
            : name;
    }

    /// <summary>连管道并发 hello。失败抛异常，由界面显示明确错误，不假死。</summary>
    public async Task ConnectAsync()
    {
        _pipe = new NamedPipeClientStream(
            ".",
            _pipeName,
            PipeDirection.InOut,
            PipeOptions.Asynchronous);

        using var timeout = new CancellationTokenSource(ConnectTimeout);
        await _pipe.ConnectAsync(timeout.Token).ConfigureAwait(false);

        // UTF-8 无 BOM，与协调进程的 JSON 行约定一致。
        var utf8NoBom = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
        _reader = new StreamReader(_pipe, utf8NoBom, detectEncodingFromByteOrderMarks: false,
            bufferSize: 4096, leaveOpen: true);
        _writer = new StreamWriter(_pipe, utf8NoBom, bufferSize: 4096, leaveOpen: true)
        {
            NewLine = "\n",
            AutoFlush = false,
        };

        // hello 是连上后的第一条，带协议版本与会话令牌防冒充，
        // 并声明本前端支持的能力（capabilities），协调进程只下发
        // 交集里能力对应的数据；旧协调进程不认识此字段会直接忽略。
        var capabilities = new JsonArray(
            FrontendCapabilities.All
                .Select(capability => (JsonNode?)JsonValue.Create(capability))
                .ToArray());
        await SendJsonAsync(new JsonObject
        {
            ["type"] = "hello",
            ["protocol"] = ProtocolVersion.Current,
            ["token"] = _token,
            ["frontend"] = "winui",
            ["capabilities"] = capabilities,
        }).ConfigureAwait(false);

        _readLoop = Task.Run(ReadLoopAsync);
    }

    public Task SendInstallAsync(InstallOptions options)
    {
        var components = new JsonArray(
            options.Components
                .Select(component => (JsonNode?)JsonValue.Create(component))
                .ToArray());
        var answers = new JsonObject();
        foreach (var (pageId, value) in options.Answers)
        {
            answers[pageId] = value switch
            {
                string text => JsonValue.Create(text),
                string[] choices => ChoicesArray(choices),
                _ => JsonValue.Create(value.ToString() ?? ""),
            };
        }
        return SendJsonAsync(new JsonObject
        {
            ["type"] = "install",
            ["options"] = new JsonObject
            {
                ["dir"] = options.Dir,
                ["components"] = components,
                ["desktop_shortcut"] = options.DesktopShortcut,
                ["start_menu_shortcut"] = options.StartMenuShortcut,
                ["answers"] = answers,
                ["scope"] = options.Scope,
            },
        });

        static JsonArray ChoicesArray(string[] choices)
        {
            return new JsonArray(
                choices
                    .Select(choice => (JsonNode?)JsonValue.Create(choice))
                    .ToArray());
        }
    }

    public Task SendUninstallAsync(bool keepUserData)
    {
        return SendJsonAsync(new JsonObject
        {
            ["type"] = "uninstall",
            ["keep_user_data"] = keepUserData,
        });
    }

    public Task SendUpdateAsync()
    {
        return SendJsonAsync(new JsonObject { ["type"] = "update" });
    }

    public Task SendRepairAsync()
    {
        return SendJsonAsync(new JsonObject { ["type"] = "repair" });
    }

    public Task SendCancelAsync()
    {
        return SendJsonAsync(new JsonObject { ["type"] = "cancel" });
    }

    /// <summary>
    /// 同步尽力发送 cancel，供窗口关闭事件用（关闭事件里没法 await）。
    /// 消息只有十几字节，管道正常时同步写立刻返回；写失败直接放弃，
    /// 协调进程靠管道断开也能判定前端已退出。
    /// </summary>
    public void TrySendCancelSync()
    {
        try
        {
            if (_writer is null || _pipe is null || !_pipe.IsConnected)
            {
                return;
            }

            if (!_writeLock.Wait(TimeSpan.FromMilliseconds(500)))
            {
                return;
            }

            try
            {
                _writer.WriteLine("{\"type\":\"cancel\"}");
                _writer.Flush();
            }
            finally
            {
                _writeLock.Release();
            }
        }
        catch
        {
            // 尽力而为，见方法注释。
        }
    }

    // 手写 JsonObject 而不是反射序列化匿名类型：发布裁剪后
    // 反射序列化不可靠，JsonNode 不依赖反射。
    private async Task SendJsonAsync(JsonObject payload)
    {
        if (_writer is null)
        {
            throw new InvalidOperationException("Pipe is not connected.");
        }

        var line = payload.ToJsonString();
        await _writeLock.WaitAsync(_shutdown.Token).ConfigureAwait(false);
        try
        {
            await _writer.WriteLineAsync(line).ConfigureAwait(false);
            await _writer.FlushAsync().ConfigureAwait(false);
        }
        finally
        {
            _writeLock.Release();
        }
    }

    private async Task ReadLoopAsync()
    {
        var reason = "pipe closed";
        try
        {
            while (!_shutdown.IsCancellationRequested)
            {
                var line = await _reader!.ReadLineAsync(_shutdown.Token).ConfigureAwait(false);
                if (line is null)
                {
                    break; // 对端关闭
                }

                if (string.IsNullOrWhiteSpace(line))
                {
                    continue;
                }

                CoordinatorMessage? message;
                try
                {
                    message = ParseMessage(line);
                }
                catch (JsonException)
                {
                    // 一行坏 JSON 不该拖垮整个向导：跳过，继续读下一行。
                    // 真出问题时协调进程的 done/error 仍能到达界面。
                    continue;
                }

                if (message is not null)
                {
                    MessageReceived?.Invoke(message);
                }
            }
        }
        catch (OperationCanceledException)
        {
            reason = "client disposed";
        }
        catch (Exception ex) when (ex is IOException or ObjectDisposedException)
        {
            reason = ex.Message;
        }
        catch (Exception ex)
        {
            reason = ex.Message;
        }

        if (Volatile.Read(ref _disposed) == 0)
        {
            Disconnected?.Invoke(reason);
        }
    }

    private static CoordinatorMessage? ParseMessage(string line)
    {
        using var doc = JsonDocument.Parse(line);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object)
        {
            return null;
        }

        var type = InitData.GetString(root, "type");
        switch (type)
        {
            case "init":
            {
                var remote = InitData.GetInt(root, "protocol", fallback: -1);
                if (remote != ProtocolVersion.Current)
                {
                    return new CoordinatorMessage.ProtocolMismatch(remote);
                }

                return new CoordinatorMessage.Init(InitData.Parse(root));
            }
            case "progress":
                return new CoordinatorMessage.Progress(
                    Math.Clamp(InitData.GetInt(root, "percent", fallback: 0), 0, 100),
                    InitData.GetString(root, "stage"),
                    InitData.GetString(root, "message"));
            case "log":
                return new CoordinatorMessage.Log(InitData.GetString(root, "message"));
            case "done":
                return new CoordinatorMessage.Done(
                    InitData.GetInt(root, "exit_code", fallback: 0),
                    InitData.GetString(root, "installed_dir"));
            case "error":
                return new CoordinatorMessage.Error(
                    InitData.GetInt(root, "exit_code", fallback: 1),
                    InitData.GetString(root, "message"));
            default:
                // 未知 type 忽略：同大版本内协议加新消息时旧前端不崩，
                // 与未知字段、未知能力名同一口径（能力协商与扩展点）。
                return null;
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        _shutdown.Cancel();
        try { _writer?.Dispose(); } catch { /* 关闭路径不抛 */ }
        try { _reader?.Dispose(); } catch { /* 同上 */ }
        try { _pipe?.Dispose(); } catch { /* 同上 */ }
        _writeLock.Dispose();
        _shutdown.Dispose();
    }
}
