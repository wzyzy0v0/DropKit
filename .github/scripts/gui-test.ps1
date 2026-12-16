# DropKit GUI 端到端自动化：启动带界面的 HelloSetup.exe，用 UI Automation
# 按 AutomationId（WinUI）或控件 ID（原生回退）走完向导，每步截图留档。
# 失败时抛错，workflow 会把截图目录作为 artifact 上传。
param(
  [Parameter(Mandatory = $true)][string]$SetupExe,
  [Parameter(Mandatory = $true)][string]$InstallDir,
  [Parameter(Mandatory = $true)][ValidateSet("winui", "fallback", "uninstall-winui", "uninstall-fallback", "update-winui", "update-fallback", "existing-winui", "existing-fallback")][string]$Mode,
  [Parameter(Mandatory = $true)][string]$ScreenshotDir,
  [string]$ShotPrefix = "",
  [switch]$KeepUserData,
  # example: 示例配置的一张勾选页（取消说明文档）；
  # variant: 勾选 + 必填文本 + 单选三页；none: 无自定义页。
  [ValidateSet("example", "variant", "none")][string]$CustomFlow = "example",
  [string[]]$ExtraArgs = @(),
  [string]$RunningProcessName = "",
  # 安装后应存在、卸载后应消失的标志文件（相对安装目录）。
  [string]$VerifyFile = "hello.txt"
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $ScreenshotDir | Out-Null

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class DropKitMouse {
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
  public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  public static void Click(int x, int y) {
    SetCursorPos(x, y);
    System.Threading.Thread.Sleep(150);
    mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
    System.Threading.Thread.Sleep(80);
    mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
  }
}
"@

$script:shotIndex = 0
$script:installerProc = $null
function Save-Screenshot([string]$Name) {
  $script:shotIndex++
  # 优先只截安装器窗口本身（文档截图干净、能看清版式），
  # 拿不到窗口矩形时退回全屏。
  $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $crop = $null
  # WinUI 窗口在子进程里，协调进程的 MainWindowHandle 指不到它；
  # 先用 UIA 按窗口标题找顶层窗口矩形。
  try {
    $winCond = New-Object System.Windows.Automation.PropertyCondition(
      [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
      [System.Windows.Automation.ControlType]::Window)
    $wins = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $winCond)
    foreach ($win in $wins) {
      $winName = $win.Current.Name
      if ($winName -match "Hello App|Setup|Uninstall|Update|安装|卸载|更新") {
        $r = $win.Current.BoundingRectangle
        if ($r.Width -gt 200 -and $r.Height -gt 200) {
          $crop = New-Object System.Drawing.Rectangle(
            [int]$r.X, [int]$r.Y, [int]$r.Width, [int]$r.Height)
          break
        }
      }
    }
  } catch { $crop = $null }
  if (-not $crop -and $script:installerProc) {
    try {
      $script:installerProc.Refresh()
      $handle = $script:installerProc.MainWindowHandle
      if ($handle -ne [IntPtr]::Zero) {
        [void][DropKitMouse]::SetForegroundWindow($handle)
        Start-Sleep -Milliseconds 250
        $rect = New-Object DropKitMouse+RECT
        if ([DropKitMouse]::GetWindowRect($handle, [ref]$rect)) {
          $w = $rect.Right - $rect.Left; $h = $rect.Bottom - $rect.Top
          if ($w -gt 200 -and $h -gt 200) {
            $crop = New-Object System.Drawing.Rectangle($rect.Left, $rect.Top, $w, $h)
          }
        }
      }
    } catch { $crop = $null }
  }
  $region = if ($crop) { $crop } else { $bounds }
  if ($crop) {
    # 窗口矩形含 DWM 阴影，内缩一圈裁掉黑边/桌面边缘，只留窗口本身
    $inset = 8
    $region = New-Object System.Drawing.Rectangle(
      ($region.X + $inset), ($region.Y + $inset),
      ($region.Width - 2 * $inset), ($region.Height - 2 * $inset))
  }
  $raw = New-Object System.Drawing.Bitmap($region.Width, $region.Height)
  $gfx = [System.Drawing.Graphics]::FromImage($raw)
  try {
    $gfx.CopyFromScreen($region.Location, [System.Drawing.Point]::Empty, $region.Size)
  } finally { $gfx.Dispose() }
  # 所有截图统一输出 840x600（WinUI 窗口原生尺寸），高质量缩放，
  # README/docs 里多张图并排时大小一致、不糊。
  $bmp = New-Object System.Drawing.Bitmap(840, 600)
  $gfx = [System.Drawing.Graphics]::FromImage($bmp)
  try {
    $gfx.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $gfx.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $gfx.DrawImage($raw, 0, 0, 840, 600)
    $path = Join-Path $ScreenshotDir ("{0}{1:D2}-{2}-{3}.png" -f $ShotPrefix, $script:shotIndex, $Mode, $Name)
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    Write-Host "截图: $path (840x600)"
  } finally {
    $gfx.Dispose(); $bmp.Dispose(); $raw.Dispose()
  }
}

function Find-ByAutomationId([string]$Id, [int]$TimeoutSec = 60) {
  $deadline = (Get-Date).AddSeconds($TimeoutSec)
  $cond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
  while ((Get-Date) -lt $deadline) {
    $el = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
      [System.Windows.Automation.TreeScope]::Descendants, $cond)
    if ($el -and -not $el.Current.IsOffscreen) { return $el }
    Start-Sleep -Milliseconds 500
  }
  Save-Screenshot "not-found-$Id"
  throw "找不到控件 AutomationId=$Id（模式 $Mode），已截图"
}

function Assert-AgreeGate([string]$AgreeId, [string]$NextId) {
  # 长许可回归：同意勾选必须在窗口内可见（曾被 Auto 行高的文本框
  # 挤出卡片），勾选前下一步禁用、勾选后启用。
  $agree = Find-ByAutomationId $AgreeId
  $r = $agree.Current.BoundingRectangle
  if ($r.Width -le 0 -or $r.Height -le 0) { throw "同意勾选不可见: $AgreeId rect=$r" }
  $next = Find-ByAutomationId $NextId
  if ($next.Current.IsEnabled) { throw "未勾选同意时下一步不应可用" }
  $toggle = $null
  if ($agree.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$toggle)) {
    if ($toggle.Current.ToggleState -ne [System.Windows.Automation.ToggleState]::On) { $toggle.Toggle() }
  } else { Invoke-Element $agree }
  Start-Sleep -Milliseconds 500
  $next = Find-ByAutomationId $NextId
  if (-not $next.Current.IsEnabled) { throw "勾选同意后下一步仍不可用" }
}

function Invoke-Element($El) {
  $pattern = $null
  if ($El.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) {
    try {
      $pattern.Invoke()
      return
    } catch {
      # UIA Invoke 偶发 Unrecognized error（完成页窗口正在关闭时
      # 尤其常见）；等一拍后退回真实鼠标点击，元素已消失则视为
      # 窗口已关、点击已生效。
      Start-Sleep -Milliseconds 800
      try {
        $rect = $El.Current.BoundingRectangle
        if ($rect.Width -gt 0 -and $rect.Height -gt 0) {
          [DropKitMouse]::Click([int]($rect.X + $rect.Width / 2), [int]($rect.Y + $rect.Height / 2))
        }
        return
      } catch {
        Write-Host "Invoke 失败且元素已消失，按窗口关闭处理: $_"
        return
      }
    }
  }
  $rect = $El.Current.BoundingRectangle
  [DropKitMouse]::Click([int]($rect.X + $rect.Width / 2), [int]($rect.Y + $rect.Height / 2))
}

function Wait-Enabled([string]$Id, [int]$TimeoutSec = 60) {
  # 进度页最短展示期间完成按钮存在但禁用（回退向导）或未出现
  # （WinUI）；等它真正可用再点，避免 Invoke 抛错。
  $deadline = (Get-Date).AddSeconds($TimeoutSec)
  while ((Get-Date) -lt $deadline) {
    try {
      $el = Find-ByAutomationId $Id 5
      if ($el.Current.IsEnabled) { return $el }
    } catch {
      # 控件还没出现（大包进度页停留久）：继续等到总超时，
      # Find 的 5 秒小超时不是最终失败。
    }
    Start-Sleep -Milliseconds 500
  }
  throw "控件 AutomationId=$Id 在 $TimeoutSec 秒内未启用（模式 $Mode）"
}

function Get-ConsoleWindowIds {
  # 顶层控制台窗口（ConsoleWindowClass）的句柄集合。GUI 全程不许
  # 新增：stub 是 windows 子系统，协调/worker/前端/清理助手都不
  # 应闪现或常驻黑色终端。
  $ids = @()
  $wins = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
    [System.Windows.Automation.TreeScope]::Children,
    [System.Windows.Automation.Condition]::TrueCondition)
  foreach ($win in $wins) {
    if ($win.Current.ClassName -eq "ConsoleWindowClass") {
      $ids += $win.Current.NativeWindowHandle
    }
  }
  return $ids
}

function Assert-NoNewConsole($Before, [string]$When) {
  # 瞬时控制台窗口（清理助手等短命进程）给 5 秒宽限：只对
  # 持续存在的控制台窗口报错，常驻黑框才是要拦的。
  $deadline = (Get-Date).AddSeconds(5)
  $new = @()
  while ($true) {
    $now = Get-ConsoleWindowIds
    $new = @($now | Where-Object { $Before -notcontains $_ })
    if ($new.Count -eq 0 -or (Get-Date) -ge $deadline) { break }
    Start-Sleep -Milliseconds 500
  }
  if ($new.Count -gt 0) {
    Save-Screenshot "console-window-$When"
    throw "GUI $When 出现了新的控制台窗口（句柄 $($new -join ',')），模式 $Mode"
  }
  Write-Host "无控制台窗口断言 OK（$When，模式 $Mode）"
}

function Click-Id([string]$Id, [string]$Shot, [int]$TimeoutSec = 60) {
  $el = Find-ByAutomationId $Id $TimeoutSec
  Save-Screenshot $Shot
  Invoke-Element $el
  Start-Sleep -Milliseconds 800
}

function Set-TextBox([string]$Id, [string]$Value) {
  $el = Find-ByAutomationId $Id
  $pattern = $null
  if ($el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$pattern)) {
    $pattern.SetValue($Value)
  } else {
    $el.SetFocus()
    [System.Windows.Forms.SendKeys]::SendWait("^a")
    [System.Windows.Forms.SendKeys]::SendWait($Value)
  }
  Start-Sleep -Milliseconds 400
}

function Assert-WindowIcon([string]$When) {
  # 向导窗口必须带应用图标（WM_GETICON 大图标句柄非空）。
  $winCond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
    [System.Windows.Automation.ControlType]::Window)
  foreach ($win in [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $winCond)) {
    if ($win.Current.Name -match "Hello App") {
      $handle = [IntPtr]$win.Current.NativeWindowHandle
      $icon = [DropKitMouse]::SendMessage($handle, 0x007F, [IntPtr]1, [IntPtr]::Zero)
      if ($icon -eq [IntPtr]::Zero) {
        throw "向导窗口无大图标句柄（$When，模式 $Mode）"
      }
      Write-Host "窗口图标断言 OK（$When，模式 $Mode，句柄 $icon）"
      return
    }
  }
  throw "找不到向导窗口做图标断言（$When，模式 $Mode）"
}

function Toggle-Id([string]$Id) {
  $el = Find-ByAutomationId $Id
  $toggle = $null
  if ($el.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$toggle)) {
    $toggle.Toggle()
  } else {
    Invoke-Element $el
  }
  Start-Sleep -Milliseconds 400
}

# 自定义页流程（组件页之后、目录页之前）。示例包一张勾选页：
# 取消说明文档，验证答案影响组件。变体包再加必填文本与单选页。
function Invoke-CustomPagesWinUI {
  if ($CustomFlow -eq "none") { return }
  Find-ByAutomationId "CustomOption_docs" | Out-Null
  Assert-WindowIcon "custom"
  Save-Screenshot "custom"
  Toggle-Id "CustomOption_docs"
  Invoke-Element (Find-ByAutomationId "NextButton")
  Start-Sleep -Milliseconds 800
  if ($CustomFlow -eq "variant") {
    Set-TextBox "CustomTextBox" "CI User"
    Save-Screenshot "custom-text"
    Invoke-Element (Find-ByAutomationId "NextButton")
    Start-Sleep -Milliseconds 800
    Invoke-Element (Find-ByAutomationId "CustomOption_with-docs")
    Save-Screenshot "custom-radio"
    Invoke-Element (Find-ByAutomationId "NextButton")
    Start-Sleep -Milliseconds 800
  }
}

function Invoke-CustomPagesFallback {
  if ($CustomFlow -eq "none") { return }
  # 回退向导自定义页控件 ID：选项 1300 起，文本框 1078。
  Find-ByAutomationId "1300" | Out-Null
  Assert-WindowIcon "custom"
  Save-Screenshot "custom"
  Toggle-Id "1300"
  Invoke-Element (Find-ByAutomationId "1002")
  Start-Sleep -Milliseconds 800
  if ($CustomFlow -eq "variant") {
    Set-TextBox "1078" "CI User"
    Save-Screenshot "custom-text"
    Invoke-Element (Find-ByAutomationId "1002")
    Start-Sleep -Milliseconds 800
    Invoke-Element (Find-ByAutomationId "1301")
    Save-Screenshot "custom-radio"
    Invoke-Element (Find-ByAutomationId "1002")
    Start-Sleep -Milliseconds 800
  }
}

function Get-Value([string]$Id) {
  $el = Find-ByAutomationId $Id
  $pattern = $null
  if ($el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$pattern)) {
    return $pattern.Current.Value
  }
  return $el.Current.Name
}



function Click-UpdateButtonWinUI([string]$Shot) {
  # 更新按钮 AutomationId 在部分 UIA 树里报 Offscreen，按名称兜底。
  $el = $null
  $cond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::AutomationIdProperty, "UpdateButton")
  $el = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
    [System.Windows.Automation.TreeScope]::Descendants, $cond)
  if (-not $el) {
    foreach ($name in @("Update now", "立即更新", "Finish", "完成")) {
      $nameCond = New-Object System.Windows.Automation.AndCondition(
        (New-Object System.Windows.Automation.PropertyCondition(
          [System.Windows.Automation.AutomationElement]::NameProperty, $name)),
        (New-Object System.Windows.Automation.PropertyCondition(
          [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
          [System.Windows.Automation.ControlType]::Button)))
      $el = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
        [System.Windows.Automation.TreeScope]::Descendants, $nameCond)
      if ($el) { break }
    }
  }
  if (-not $el) { Save-Screenshot "not-found-UpdateButton"; throw "找不到更新按钮" }
  Save-Screenshot $Shot
  Invoke-Element $el
  Start-Sleep -Milliseconds 800
}

function Invoke-RunningPrompt([string]$UpdateButtonId) {
  # 主程序运行中点更新应先弹提示关闭；确认提示后杀掉主程序，
  # 再点更新应能继续。
  if ($UpdateButtonId -eq "UpdateButton") {
    Click-UpdateButtonWinUI "update-running-confirm"
  } else {
    Click-Id $UpdateButtonId "update-running-confirm" 90
  }
  Start-Sleep -Milliseconds 1200
  Save-Screenshot "update-running-prompt"
  $ok = $null
  foreach ($name in @("OK", "确定")) {
    $cond = New-Object System.Windows.Automation.PropertyCondition(
      [System.Windows.Automation.AutomationElement]::NameProperty, $name)
    $ok = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
      [System.Windows.Automation.TreeScope]::Descendants, $cond)
    if ($ok) { break }
  }
  if (-not $ok) { throw "主程序运行中点更新未出现关闭提示" }
  Write-Host "运行中提示 OK"
  Invoke-Element $ok
  Start-Sleep -Milliseconds 600
  if ($RunningProcessName) {
    Get-Process $RunningProcessName -ErrorAction SilentlyContinue |
      Stop-Process -Force
    Start-Sleep -Milliseconds 800
  }
  if ($UpdateButtonId -eq "UpdateButton") {
    Click-UpdateButtonWinUI "update-after-close"
  } else {
    Click-Id $UpdateButtonId "update-after-close" 30
  }
}

# 启动安装包/卸载器。fallback 模式靠环境变量强制（仅测试用，见 docs/前端协议.md）。
if ($Mode -like "*fallback") { $env:DROPKIT_FORCE_FALLBACK = "1" }
$consoleBefore = Get-ConsoleWindowIds
$logPath = Join-Path $ScreenshotDir "gui-$Mode.log"
$proc = Start-Process -FilePath $SetupExe -PassThru -ArgumentList (@("/log=$logPath") + $ExtraArgs)
$script:installerProc = $proc
Write-Host "已启动 $SetupExe（PID $($proc.Id)，模式 $Mode）"

try {
  if ($Mode -eq "uninstall-winui") {
    Start-Sleep -Milliseconds 1500
    Assert-NoNewConsole $consoleBefore "uninstall-confirm"
    if ($KeepUserData) {
      $keep = Find-ByAutomationId "KeepDataCheckBox"
      $toggle = $null
      if ($keep.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$toggle)) {
        if ($toggle.Current.ToggleState -ne [System.Windows.Automation.ToggleState]::On) { $toggle.Toggle() }
      } else { Invoke-Element $keep }
      Start-Sleep -Milliseconds 400
    }
    Click-Id "UninstallButton" "uninstall-confirm" 90   # 确认 -> 进度
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "uninstall-progress"
    Assert-NoNewConsole $consoleBefore "uninstall-progress"
    Start-Sleep -Milliseconds 1000
    Save-Screenshot "uninstall-progress-2"
    Wait-Enabled "FinishButton" 240 | Out-Null
    Click-Id "FinishButton" "uninstall-done" 60         # 完成
  } elseif ($Mode -eq "uninstall-fallback") {
    Start-Sleep -Milliseconds 1500
    Assert-NoNewConsole $consoleBefore "uninstall-confirm"
    if ($KeepUserData) {
      Invoke-Element (Find-ByAutomationId "1076")
      Start-Sleep -Milliseconds 400
    }
    Click-Id "1002" "uninstall-confirm" 90              # 确认 -> 进度
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "uninstall-progress"
    Assert-NoNewConsole $consoleBefore "uninstall-progress"
    Start-Sleep -Milliseconds 1000
    Save-Screenshot "uninstall-progress-2"
    Wait-Enabled "1002" 240 | Out-Null
    Click-Id "1002" "uninstall-done" 60                 # 完成
  } elseif ($Mode -eq "update-winui") {
    Start-Sleep -Milliseconds 1500
    Assert-NoNewConsole $consoleBefore "update-confirm"
    if ($RunningProcessName) {
      Invoke-RunningPrompt "UpdateButton"
    } else {
      Click-UpdateButtonWinUI "update-confirm"
    }
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "update-progress"
    # 完成按钮与更新按钮同属页脚主按钮组，UIA 可能报 Offscreen，
    # 按名称兜底等待并点击。
    $deadline = (Get-Date).AddSeconds(60)
    $finish = $null
    while ((Get-Date) -lt $deadline -and -not $finish) {
      foreach ($name in @("Finish", "完成")) {
        $nameCond = New-Object System.Windows.Automation.AndCondition(
          (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::NameProperty, $name)),
          (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::Button)))
        $candidate = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
          [System.Windows.Automation.TreeScope]::Descendants, $nameCond)
        if ($candidate -and $candidate.Current.IsEnabled) { $finish = $candidate; break }
      }
      if (-not $finish) { Start-Sleep -Milliseconds 500 }
    }
    if (-not $finish) { Save-Screenshot "not-found-FinishButton"; throw "找不到完成按钮" }
    Save-Screenshot "update-done"
    Invoke-Element $finish
    Start-Sleep -Milliseconds 800
  } elseif ($Mode -eq "update-fallback") {
    Start-Sleep -Milliseconds 1500
    Assert-NoNewConsole $consoleBefore "update-confirm"
    if ($RunningProcessName) {
      Invoke-RunningPrompt "1002"
    } else {
      Click-Id "1002" "update-confirm" 90
    }
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "update-progress"
    Wait-Enabled "1002" 240 | Out-Null
    Click-Id "1002" "update-done" 60
  } elseif ($Mode -eq "existing-winui") {
    # 无许可/自定义页的包：欢迎 -> 组件 -> 目录，目录应自动定位旧位置
    Start-Sleep -Milliseconds 1000
    Click-Id "NextButton" "existing-welcome" 90
    Assert-AgreeGate "AgreeCheckBox" "NextButton"
    Click-Id "NextButton" "existing-license"
    Click-Id "NextButton" "existing-components"
    $dirValue = Get-Value "DirTextBox"
    Save-Screenshot "existing-dir"
    if ($dirValue -ne $InstallDir) {
      throw "目录页未自动定位旧安装位置: 期望 $InstallDir，实际 $dirValue"
    }
    Write-Host "自动定位旧安装位置 OK: $dirValue"
    Invoke-Element (Find-ByAutomationId "InstallButton")
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "existing-progress"
    Wait-Enabled "FinishButton" 240 | Out-Null
    Click-Id "FinishButton" "existing-done" 60
  } elseif ($Mode -eq "existing-fallback") {
    Start-Sleep -Milliseconds 1000
    # 回退向导无许可文本时跳过许可页
    Click-Id "1002" "existing-welcome" 90
    Click-Id "1002" "existing-components"
    $dirValue = Get-Value "1005"
    Save-Screenshot "existing-dir"
    if ($dirValue -ne $InstallDir) {
      throw "回退向导目录页未自动定位旧安装位置: 期望 $InstallDir，实际 $dirValue"
    }
    Write-Host "回退向导自动定位旧安装位置 OK: $dirValue"
    Invoke-Element (Find-ByAutomationId "1002")
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "existing-progress"
    Wait-Enabled "1002" 240 | Out-Null
    Click-Id "1002" "existing-done" 60
  } elseif ($Mode -eq "winui") {
    Start-Sleep -Milliseconds 1000
    Assert-NoNewConsole $consoleBefore "welcome"
    Click-Id "NextButton" "welcome" 90          # 欢迎 -> 许可
    Save-Screenshot "license"
    Assert-AgreeGate "AgreeCheckBox" "NextButton"
    Click-Id "NextButton" "license-agreed"      # 许可 -> 组件
    Click-Id "NextButton" "components"          # 组件 -> 自定义页
    Invoke-CustomPagesWinUI                     # 自定义页 -> 目录
    Set-TextBox "DirTextBox" $InstallDir
    Save-Screenshot "dir"
    Invoke-Element (Find-ByAutomationId "InstallButton")   # 开始安装
    # 进度页截图：示例包 min_progress_ms=4000，进度平滑走约 4 秒；
    # 1.5 秒时约 37%、再过 1 秒约 62%，两帧都应是中间百分比
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "progress"
    Start-Sleep -Milliseconds 1000
    Save-Screenshot "progress-2"
    Wait-Enabled "FinishButton" 240 | Out-Null
    Click-Id "FinishButton" "done" 60           # 完成
  } else {
    # 原生回退向导控件 ID：Next/Install/Finish=1002，目录框=1005
    Start-Sleep -Milliseconds 1000
    Assert-NoNewConsole $consoleBefore "welcome"
    Click-Id "1002" "welcome" 90                # 欢迎 -> 许可
    Save-Screenshot "license"
    Assert-AgreeGate "1079" "1002"
    Click-Id "1002" "license"                   # 许可 -> 组件
    Click-Id "1002" "components"                # 组件 -> 自定义页
    Invoke-CustomPagesFallback                  # 自定义页 -> 目录
    Set-TextBox "1005" $InstallDir
    Save-Screenshot "dir"
    Invoke-Element (Find-ByAutomationId "1002")            # 开始安装
    Start-Sleep -Milliseconds 1500
    Save-Screenshot "progress"
    Start-Sleep -Milliseconds 1000
    Save-Screenshot "progress-2"
    Wait-Enabled "1002" 240 | Out-Null
    Click-Id "1002" "done" 60                   # 完成
  }
} catch {
  Save-Screenshot "failure"
  throw
}

if (-not $proc.WaitForExit(60000)) {
  Save-Screenshot "exit-timeout"
  throw "安装包进程 60 秒内未退出"
}
Write-Host "安装包退出码: $($proc.ExitCode)"
if ($proc.ExitCode -ne 0) { throw "GUI 安装退出码应为 0，实际 $($proc.ExitCode)" }

$hello = Join-Path $InstallDir $VerifyFile
if ($Mode -like "uninstall-*") {
  if (Test-Path $hello) { throw "GUI 卸载后文件残留: $hello" }
  Write-Host "GUI 卸载验证 OK: $hello 已删除"
} else {
  if (-not (Test-Path $hello)) { throw "GUI 安装后缺失文件: $hello" }
  Write-Host "GUI 安装验证 OK: $hello 存在"
}
