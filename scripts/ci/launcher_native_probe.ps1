# Native fixture only. The Windows runner is disposable and owns the desktop.
param(
    [Parameter(Mandatory = $true)][string]$Binary,
    [Parameter(Mandatory = $true)][string]$Output
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows') {
    throw 'This probe is for the isolated GitHub-hosted Windows runner only.'
}
$Binary = (Resolve-Path -LiteralPath $Binary).Path
New-Item -ItemType Directory -Path $Output -Force | Out-Null
$Output = (Resolve-Path -LiteralPath $Output).Path
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Drawing,System.Windows.Forms
Add-Type @'
using System;
using System.Collections.Generic;
using System.Text;
using System.Runtime.InteropServices;
public static class LauncherProbe {
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder title, int max);
    private delegate bool WindowCallback(IntPtr h, IntPtr data);
    [DllImport("user32.dll")] private static extern bool EnumWindows(WindowCallback cb, IntPtr data);
    public static IntPtr FindLauncher(int pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, _) => {
            uint owner; GetWindowThreadProcessId(h, out owner);
            if (owner != (uint)pid || !IsWindowVisible(h)) return true;
            var title = new StringBuilder(512);
            GetWindowText(h, title, title.Capacity);
            Rect client;
            if (title.ToString() == "Griffr" && GetClientRect(h, out client) &&
                client.Right-client.Left >= 600 && client.Bottom-client.Top >= 400) {
                found = h; return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static string[] DescribeOwned(int pid) {
        var rows = new List<string>();
        EnumWindows((h, _) => {
            uint owner; GetWindowThreadProcessId(h, out owner);
            if (owner != (uint)pid) return true;
            var title = new StringBuilder(512);
            GetWindowText(h,title,title.Capacity);
            Rect r; GetClientRect(h,out r);
            rows.Add(String.Format("HWND={0} title={1} visible={2} client={3}x{4}",h,title,IsWindowVisible(h),r.Right-r.Left,r.Bottom-r.Top));
            return true;
        },IntPtr.Zero);
        return rows.ToArray();
    }
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr z, int x, int y, int w, int ht, uint flags);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr wp, IntPtr lp, uint flags, uint ms, out IntPtr res);
}
'@
function Wait-For([scriptblock]$Condition, [string]$Description) {
    for ($i = 0; $i -lt 50; ++$i) {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 200
    }
    throw "Timeout: $Description"
}
function Assert-True([bool]$Value, [string]$Description) {
    if (!$Value) { throw $Description }
    Write-Host "PASS: $Description"
}
# Ignore inherited fixture media/icon settings: no CLI or game file access.
foreach ($name in 'GRIFFR_FIXTURE_MEDIA_DIR','GRIFFR_FIXTURE_ICON_CLI','GRIFFR_FIXTURE_ICON_CACHE') {
    Remove-Item "Env:$name" -ErrorAction SilentlyContinue
}
$env:GRIFFR_FIXTURE_INSPECT_DELAY_MS = '5000'
$started = Get-Date
$p = Start-Process -FilePath $Binary -ArgumentList '--fixture' -PassThru -RedirectStandardError (Join-Path $Output 'fixture-stderr.txt') -RedirectStandardOutput (Join-Path $Output 'fixture-stdout.txt')
# Retain the actual process handle while it is alive; do not infer clean exit
# from a managed Process.ExitCode property that can be unavailable after exit.
$processHandle = $p.Handle
$h = [IntPtr]::Zero
try {
    # Process.MainWindowHandle can return a tiny Winit internal owner window.
    # Only the actual visible, titled launcher HWND is an acceptance target.
    for ($i = 0; $i -lt 60; ++$i) {
        $p.Refresh()
        if ($p.HasExited) { throw "Fixture exited prematurely: $($p.ExitCode)" }
        $h = [LauncherProbe]::FindLauncher($p.Id)
        if ($h -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 500
    }
    [LauncherProbe]::DescribeOwned($p.Id) | Write-Host
    if ($h -eq [IntPtr]::Zero) { throw 'No visible Griffr launcher HWND after 30 seconds' }
    $r = New-Object LauncherProbe+Rect
    [LauncherProbe]::GetWindowRect($h, [ref]$r) | Out-Null
    Write-Host "Session=$($p.SessionId) Interactive=$([Environment]::UserInteractive) HWND=$h DPI=$([LauncherProbe]::GetDpiForWindow($h)) window=$($r.Right-$r.Left)x$($r.Bottom-$r.Top)"
    Assert-True ([LauncherProbe]::GetDpiForWindow($h) -gt 0) 'DPI is available for native window'
    $workspace = [System.Windows.Forms.Screen]::FromHandle($h).WorkingArea
    $w = [Math]::Min($r.Right - $r.Left, $workspace.Width)
    $height = [Math]::Min($r.Bottom - $r.Top, $workspace.Height)
    [LauncherProbe]::SetWindowPos($h, [IntPtr]::Zero, $workspace.X, $workspace.Y, $w, $height, 0x0004) | Out-Null
    [LauncherProbe]::SetForegroundWindow($h) | Out-Null
    Wait-For { [LauncherProbe]::GetForegroundWindow() -eq $h } 'fixture owns foreground'
    function Get-Elements {
        $root = [Windows.Automation.AutomationElement]::FromHandle($h)
        return $root.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
    }
    function Find-Name([string]$Name, [bool]$Chrome = $false, [bool]$Button = $false) {
        $elements = Get-Elements
        $wr = New-Object LauncherProbe+Rect
        [LauncherProbe]::GetWindowRect($h, [ref]$wr) | Out-Null
        foreach ($el in $elements) {
            $c = $el.Current
            $rect = $c.BoundingRectangle
            if ($c.Name -ne $Name -or $rect.IsEmpty -or !$c.IsEnabled) { continue }
            if ($Button -and $c.ControlType -ne [Windows.Automation.ControlType]::Button) { continue }
            if ($Chrome -and ($rect.Top -gt ($wr.Top + 80) -or $rect.Left -lt ($wr.Right - 250))) { continue }
            return $el
        }
        return $null
    }
    function Wait-Name([string]$Name, [bool]$Chrome = $false, [bool]$Button = $false) {
        Wait-For { $null -ne (Find-Name $Name $Chrome $Button) } "accessible element $Name"
        return Find-Name $Name $Chrome $Button
    }
    function Wait-Button([string]$Name) {
        $el = Wait-Name $Name $false $true
        Assert-True ($el.Current.ControlType -eq [Windows.Automation.ControlType]::Button) "accessible button $Name"
        return $el
    }
    function Wait-Channel([string]$Game, [string]$Publisher) {
        $find = {
            @(Get-Elements | Where-Object {
                $c=$_.Current
                $c.IsEnabled -and !$c.BoundingRectangle.IsEmpty -and
                $c.ControlType -eq [Windows.Automation.ControlType]::Button -and
                $c.Name.Contains($Game) -and $c.Name.Contains($Publisher)
            })
        }
        Wait-For { @(& $find).Count -eq 1 } "unique channel button $Game $Publisher"
        return @(& $find)[0]
    }
    function Select-Channel([string]$Game, [string]$Publisher) {
        Activate-Element (Wait-Channel $Game $Publisher)
    }
    function Open-ChannelDetails([string]$Game, [string]$Publisher, [string]$Channel, [bool]$Secondary = $false) {
        $rail = Wait-Channel $Game $Publisher
        $railRect = $rail.Current.BoundingRectangle
        Activate-Element $rail $Secondary
        $header = Wait-Name "$Game · 渠道資訊"
        $detail = Wait-Name $Channel
        $headerRect = $header.Current.BoundingRectangle
        $detailRect = $detail.Current.BoundingRectangle
        $dpiScale = [LauncherProbe]::GetDpiForWindow($h) / 96.0
        Assert-True ($headerRect.Left -gt $railRect.Right -and $detailRect.Left -gt $railRect.Right -and
            [Math]::Abs($headerRect.Top-$railRect.Top) -lt 96*$dpiScale) 'channel details anchors beside the exact channel button'
        Assert-True (!$header.Current.IsOffscreen -and !$detail.Current.IsOffscreen) 'channel details are not clipped by the rail'
    }
    function Capture-Accessibility([string]$Name) {
        $elements = Get-Elements
        $items = foreach($el in $elements) {
            try {
                $c = $el.Current
                if ($c.Name -or $c.ControlType -eq [Windows.Automation.ControlType]::Button) {
                    [pscustomobject]@{ Name=$c.Name; Type=$c.ControlType.ProgrammaticName; Enabled=$c.IsEnabled; IsOffscreen=$c.IsOffscreen; Rect=$c.BoundingRectangle.ToString() }
                }
            } catch [Windows.Automation.ElementNotAvailableException] { }
        }
        $items | ConvertTo-Json -Depth 3 | Out-File (Join-Path $Output "$Name.json") -Encoding utf8
    }
    function Button-Owner($el) {
        $walker = [Windows.Automation.TreeWalker]::RawViewWalker
        $target = $el
        for ($i = 0; $i -lt 6 -and $target; ++$i) {
            if ($target.Current.ControlType -eq [Windows.Automation.ControlType]::Button) { return $target }
            $target = $walker.GetParent($target)
        }
        throw "No Button owner for $($el.Current.Name)"
    }
    function Assert-ActionCluster($primary, $settings, [string]$Description) {
        $pb = (Button-Owner $primary).Current.BoundingRectangle
        $sb = (Button-Owner $settings).Current.BoundingRectangle
        $dpiScale = [LauncherProbe]::GetDpiForWindow($h) / 96.0
        $gap = $pb.Left - $sb.Right
        $centerDelta = [Math]::Abs(($sb.Top+$sb.Height/2)-($pb.Top+$pb.Height/2))
        Assert-True ($gap -ge 0 -and $gap -le 24*$dpiScale -and $centerDelta -le 6*$dpiScale) $Description
    }
    function Assert-ChromeGeometry([string]$Description) {
        Wait-For {
            $wr = New-Object LauncherProbe+Rect
            [LauncherProbe]::GetWindowRect($h,[ref]$wr) | Out-Null
            $scale = [LauncherProbe]::GetDpiForWindow($h) / 96.0
            $names = @('關閉','最大化','最小化','啟動器設定')
            for ($i = 0; $i -lt $names.Count; ++$i) {
                $el = Find-Name $names[$i] $false $true
                if (!$el -or $el.Current.IsOffscreen) { return $false }
                $rect = $el.Current.BoundingRectangle
                # The native chrome metrics place 40px buttons 12px apart,
                # with a 28px inset from the right and top edges.
                $expectedRight = $wr.Right - (28 + 52*$i)*$scale
                if ([Math]::Abs($rect.Right-$expectedRight) -gt 3*$scale -or
                    [Math]::Abs($rect.Top-$wr.Top-28*$scale) -gt 3*$scale) { return $false }
            }
            return $true
        } $Description
        Write-Host "PASS: $Description"
    }
    function Open-UpdateInfo([string]$Status, [string]$Description) {
        $trigger = Wait-Name '更新與下載資訊'
        $triggerRect = (Button-Owner $trigger).Current.BoundingRectangle
        Activate-Element $trigger
        $statusElement = Wait-Name $Status
        $details = Wait-Name $Description
        $statusRect = $statusElement.Current.BoundingRectangle
        $detailsRect = $details.Current.BoundingRectangle
        Assert-True ($statusRect.Bottom -lt $triggerRect.Top -and $detailsRect.Bottom -lt $triggerRect.Top) 'update information opens above its footer trigger'
    }
    function Activate-Element($el, [bool]$Secondary = $false) {
        # Click the semantic Button owner, rather than an individual text or
        # image child inside its changing layout.
        $target = Button-Owner $el
        if (!$target.Current.IsEnabled) { throw "Disabled Button owner for $($el.Current.Name)" }
        $rect = $target.Current.BoundingRectangle
        Write-Host "Activate $($el.Current.Name) owner=$($target.Current.Name) rect=$rect"
        $x = [int]($rect.Left + $rect.Width / 2)
        $y = [int]($rect.Top + $rect.Height / 2)
        # Click the actual accessible target in the foreground fixture, not an
        # unrelated desktop application and not a fake button callback.
        Assert-True ([LauncherProbe]::GetForegroundWindow() -eq $h) 'fixture still owns foreground before click'
        [LauncherProbe]::SetCursorPos($x, $y) | Out-Null
        Start-Sleep -Milliseconds 100
        $down = if ($Secondary) { 8 } else { 2 }
        $up = if ($Secondary) { 16 } else { 4 }
        [LauncherProbe]::mouse_event($down,0,0,0,[UIntPtr]::Zero)
        Start-Sleep -Milliseconds 80
        [LauncherProbe]::mouse_event($up,0,0,0,[UIntPtr]::Zero)
    }
    function Capture([string]$Name) {
        Start-Sleep -Milliseconds 250
        Assert-True ([LauncherProbe]::GetForegroundWindow() -eq $h) 'fixture owns foreground before capture'
        $wr = New-Object LauncherProbe+Rect
        [LauncherProbe]::GetWindowRect($h, [ref]$wr) | Out-Null
        $rect = [System.Drawing.Rectangle]::Intersect([System.Drawing.Rectangle]::FromLTRB($wr.Left,$wr.Top,$wr.Right,$wr.Bottom),[System.Windows.Forms.SystemInformation]::VirtualScreen)
        if ($rect.IsEmpty) { throw 'Fixture is not visible' }
        $bmp = New-Object System.Drawing.Bitmap $rect.Width,$rect.Height
        $graphics = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $graphics.CopyFromScreen($rect.Location,[System.Drawing.Point]::Empty,$rect.Size)
            $bmp.Save((Join-Path $Output "$Name.png"),[System.Drawing.Imaging.ImageFormat]::Png)
            $colors = New-Object 'System.Collections.Generic.HashSet[int]'
            for ($y = 0; $y -lt $bmp.Height; $y += 11) {
                for ($x = 0; $x -lt $bmp.Width; $x += 11) { $null = $colors.Add($bmp.GetPixel($x,$y).ToArgb()) }
            }
            Assert-True ($colors.Count -gt 8) "$Name capture contains varied pixels"
            Write-Host "Capture=$Name size=$($rect.Width)x$($rect.Height) sampledColors=$($colors.Count)"
        } finally { $graphics.Dispose(); $bmp.Dispose() }
    }
    Start-Sleep -Seconds 2
    Capture 'library'
    $covered = New-Object LauncherProbe+Rect
    [LauncherProbe]::GetWindowRect($h,[ref]$covered) | Out-Null
    $scale=[LauncherProbe]::GetDpiForWindow($h)/96.0
    $modalX=[int]($covered.Right-78*$scale)
    $modalY=[int]($covered.Top+33*$scale)
    $modalPoint=[IntPtr](($modalX -band 0xffff) -bor (($modalY -band 0xffff) -shl 16))
    $modalHit=[IntPtr]::Zero
    if ([LauncherProbe]::SendMessageTimeout($h,0x84,[IntPtr]::Zero,$modalPoint,2,2000,[ref]$modalHit) -eq 0) { throw 'modal WM_NCHITTEST timed out' }
    Assert-True ($modalHit.ToInt64() -ne 9) 'modal disables native maximize hit target behind backdrop'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Start-Sleep -Milliseconds 250
    Capture-Accessibility 'accessibility'
    $max = Wait-Name '最大化' $true $true
    $null = Wait-Name '最小化' $true $true
    $null = Wait-Name '關閉' $true $true
    $null = Wait-Name '明日方舟'
    $null = Wait-Name '明日方舟：終末地'
    # WM_NCHITTEST observes native Windows Snap affordance. HTMAXBUTTON=9.
    $rect = $max.Current.BoundingRectangle
    $x = [int]($rect.Left+$rect.Width/2); $y = [int]($rect.Top+$rect.Height/2)
    $lp = [IntPtr](($x -band 0xffff) -bor (($y -band 0xffff) -shl 16))
    $hit = [IntPtr]::Zero
    if ([LauncherProbe]::SendMessageTimeout($h,0x84,[IntPtr]::Zero,$lp,2,2000,[ref]$hit) -eq 0) { throw 'WM_NCHITTEST timed out' }
    Assert-True ($hit.ToInt64() -eq 9) 'native maximize hit target returns HTMAXBUTTON'
    # Press then drag outside the caption target. Release must cancel, not
    # maximize. Exercise the real Win32 capture path on the isolated desktop.
    [LauncherProbe]::SetCursorPos($x,$y) | Out-Null
    Start-Sleep -Milliseconds 100
    [LauncherProbe]::mouse_event(2,0,0,0,[UIntPtr]::Zero)
    Start-Sleep -Milliseconds 100
    [LauncherProbe]::SetCursorPos(($x-100),($y+70)) | Out-Null
    Start-Sleep -Milliseconds 100
    [LauncherProbe]::mouse_event(4,0,0,0,[UIntPtr]::Zero)
    Start-Sleep -Milliseconds 300
    Assert-True (![LauncherProbe]::IsZoomed($h)) 'release outside maximize cancels the press'
    Activate-Element $max
    Wait-For { [LauncherProbe]::IsZoomed($h) } 'custom maximize'
    Assert-True ([LauncherProbe]::IsZoomed($h)) 'custom maximize changed native HWND state'
    $restore = Wait-Name '還原' $true $true
    Capture 'maximized'
    Activate-Element $restore
    Wait-For { ![LauncherProbe]::IsZoomed($h) } 'custom restore'
    Assert-True (![LauncherProbe]::IsZoomed($h)) 'custom restore changed native HWND state'
    $min = Wait-Name '最小化' $true $true
    Activate-Element $min
    Wait-For { [LauncherProbe]::IsIconic($h) } 'custom minimize'
    Assert-True ([LauncherProbe]::IsIconic($h)) 'custom minimize changed native HWND state'
    [LauncherProbe]::ShowWindow($h,9) | Out-Null
    [LauncherProbe]::SetForegroundWindow($h) | Out-Null
    Wait-For { ![LauncherProbe]::IsIconic($h) -and [LauncherProbe]::GetForegroundWindow() -eq $h } 'restore after minimize'
    $railButtons=@(
        (Wait-Channel '明日方舟' 'Bilibili'),
        (Wait-Channel '明日方舟' 'Yostar'),
        (Wait-Channel '明日方舟：終末地' 'Gryphline'),
        (Wait-Channel '明日方舟：終末地' 'Hypergryph')
    )
    $railRects=@($railButtons | ForEach-Object {$_.Current.BoundingRectangle})
    Assert-True (($railRects | ForEach-Object {$_.Left} | Select-Object -Unique).Count -eq 1) 'publisher tiles form one vertical rail'
    Assert-True (($railRects | ForEach-Object {$_.Top} | Select-Object -Unique).Count -eq 4) 'each channel receives its own tile'
    Capture 'publisher-rail'
    Capture-Accessibility 'publisher-rail'
    Select-Channel '明日方舟' 'Bilibili'
    Assert-True (!(Find-Name '明日方舟 · 渠道資訊')) 'first channel click selects directly'
    $primary = Wait-Name '開始遊戲'
    Open-ChannelDetails '明日方舟' 'Bilibili' 'CN · Bilibili'
    Capture 'arknights-bilibili-details'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Wait-For { !(Find-Name '明日方舟 · 渠道資訊') } 'Escape dismisses channel details'
    $primary = Wait-Name '開始遊戲'
    $settings = Wait-Name '遊戲設定'
    Assert-ActionCluster $primary $settings 'game settings sits left of the bottom primary action'
    Activate-Element $settings
    $null = Wait-Name '管理遊戲'
    Capture 'game-settings'
    $popupHit=[IntPtr]::Zero
    if ([LauncherProbe]::SendMessageTimeout($h,0x84,[IntPtr]::Zero,$lp,2,2000,[ref]$popupHit) -eq 0) { throw 'popover WM_NCHITTEST timed out' }
    Assert-True ($popupHit.ToInt64() -ne 9) 'popover disables native caption target behind dismiss layer'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Wait-For { !(Find-Name '管理遊戲') } 'Escape dismisses settings'
    Open-UpdateInfo '已就緒' '已核對發行渠道版本'
    Capture 'ready-update-info'
    Capture-Accessibility 'ready-update-info'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Wait-For { !(Find-Name '已核對發行渠道版本') } 'Escape dismisses update information'
    $null = Wait-Button '開始遊戲'
    Capture 'ready'
    [LauncherProbe]::keybd_event(113,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(113,0,2,[UIntPtr]::Zero)
    $null = Wait-Name '開啟時回到上次遊戲'
    Capture 'launcher-settings'
    Capture-Accessibility 'launcher-settings'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    $null = Wait-Name '開始遊戲'
    Activate-Element (Wait-Name '所有遊戲')
    $null = Wait-Name '管理遊戲庫／加入安裝'
    Capture 'library-overlay'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    $null = Wait-Name '開始遊戲'
    $saved = New-Object LauncherProbe+Rect
    [LauncherProbe]::GetWindowRect($h,[ref]$saved) | Out-Null
    [LauncherProbe]::SetWindowPos($h,[IntPtr]::Zero,10,10,820,620,4) | Out-Null
    Start-Sleep -Milliseconds 350
    Assert-ActionCluster (Wait-Name '開始遊戲') (Wait-Name '遊戲設定') 'narrow action cluster stays coherent'
    Assert-ChromeGeometry 'accessible chrome follows narrow window bounds'
    Capture 'ready-narrow'
    # A secondary click shows each exact installation's information without
    # switching the one being inspected, even for the lowermost rail tile.
    Open-ChannelDetails '明日方舟' 'Yostar' 'EN · Yostar' $true
    Activate-Element (Wait-Name '關閉渠道資訊')
    Open-ChannelDetails '明日方舟：終末地' 'Gryphline' 'Global · Gryphline' $true
    Activate-Element (Wait-Name '關閉渠道資訊')
    Open-ChannelDetails '明日方舟：終末地' 'Hypergryph' 'CN · Hypergryph' $true
    Capture 'endfield-hypergryph-details-narrow'
    Activate-Element (Wait-Name '關閉渠道資訊')
    $null = Wait-Name '開始遊戲'
    $null = Wait-Name 'CN · Bilibili · 80.0.0'
    [LauncherProbe]::SetWindowPos($h,[IntPtr]::Zero,$saved.Left,$saved.Top,($saved.Right-$saved.Left),($saved.Bottom-$saved.Top),4) | Out-Null
    Assert-ChromeGeometry 'accessible chrome follows restored window bounds'
    Capture-Accessibility 'ready-restored'
    Select-Channel '明日方舟：終末地' 'Gryphline'
    # Slow read-only inspection must not lock the shell; deliberate native
    # navigation supersedes the old request while the action is still disabled.
    Wait-For { @(Get-Elements | Where-Object { $_.Current.Name -eq '正在檢查安裝' }).Count -gt 0 } 'checking state visible'
    Capture 'checking'
    # Verify the persistent semantic chrome Button after resize/restore and
    # repeated channel popovers, then exercise it while inspection is active.
    Activate-Element (Wait-Name '啟動器設定' $true $true)
    $null = Wait-Name '開啟時回到上次遊戲'
    Capture 'checking-settings'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Select-Channel '明日方舟' 'Bilibili'
    $null = Wait-Name '開始遊戲'
    Start-Sleep -Milliseconds 5200
    $null = Wait-Name '開始遊戲'
    Assert-True (!(Find-Name '更新遊戲')) 'superseded inspection cannot replace selected game'
    Select-Channel '明日方舟：終末地' 'Gryphline'

    $null = Wait-Name '更新遊戲'
    Capture 'update'
    Open-UpdateInfo '有新版本' '可更新至 1.7.2'
    Capture 'update-info'
    Capture-Accessibility 'update-info'
    [LauncherProbe]::keybd_event(27,0,0,[UIntPtr]::Zero)
    [LauncherProbe]::keybd_event(27,0,2,[UIntPtr]::Zero)
    Wait-For { !(Find-Name '可更新至 1.7.2') } 'Escape dismisses update information for pending update'
    $null = Wait-Button '更新遊戲'
    # Preview is entirely synthetic and never commits any file changes.
    Activate-Element (Wait-Name '更新遊戲')
    $null = Wait-Name '確認更新'
    Capture 'update-preview'
    Activate-Element (Wait-Name '取消')
    $null = Wait-Name '更新遊戲'
    $close = Wait-Name '關閉' $true $true
    Activate-Element $close
    Assert-True ($p.WaitForExit(10000)) 'custom close exits fixture'
    $exitCode = [uint32]::MaxValue
    Assert-True ([LauncherProbe]::GetExitCodeProcess($processHandle,[ref]$exitCode)) 'read native exit code from retained process handle'
    $hex = '0x{0:X8}' -f $exitCode
    $managed = try { $p.ExitCode } catch { "unavailable" }
    Write-Host "Native exit code=$hex; managed ExitCode=$managed"
    $hex | Out-File (Join-Path $Output 'fixture-exit-code.txt') -Encoding utf8
    if ($exitCode -ne 0) {
        Start-Sleep -Milliseconds 750
        Get-WinEvent -FilterHashtable @{LogName='Application';Id=1000,1001,1026;StartTime=$started} -ErrorAction SilentlyContinue |
            Where-Object { $_.Message -match 'griffr-gui\.exe' } |
            Select-Object -First 3 TimeCreated,Id,ProviderName,Message |
            Format-List | Out-File (Join-Path $Output 'fixture-exit-events.txt') -Encoding utf8
    }
    Assert-True ($exitCode -eq 0) 'fixture exits cleanly'
} catch {
    if (!$p.HasExited -and $h -ne [IntPtr]::Zero) {
        try { Capture-Accessibility 'failure' } catch { Write-Host "Failure accessibility unavailable: $_" }
        try { Capture 'failure' } catch { Write-Host "Failure capture unavailable: $_" }
    }
    throw
} finally {
    if (!$p.HasExited) {
        if ($h -ne [IntPtr]::Zero) {
            $result = [IntPtr]::Zero
            [LauncherProbe]::SendMessageTimeout($h,0x10,[IntPtr]::Zero,[IntPtr]::Zero,2,2000,[ref]$result) | Out-Null
        }
        if (!$p.WaitForExit(5000)) { Stop-Process -Id $p.Id }
    }
}
