<#
End-to-end test of the Windows desktop app against a throwaway text box.

  1. Opens a small WinForms window with a text box (never touches your own apps).
  2. Starts openproof.exe, types a sentence with mistakes, waits for the
     check-as-you-type badge to report issues.
  3. Presses the shortcut (Ctrl+Alt+Q), accepts everything with Enter.
  4. Asserts the text box now holds the corrected sentence and the clipboard
     was restored, then closes everything it started.

It sends real keystrokes, so run it while you are not typing:
  powershell -ExecutionPolicy Bypass -File tests\e2e-windows.ps1
#>
param(
    [string]$Exe = "$PSScriptRoot\..\target\release\openproof.exe",
    [string]$Text = "i recieved you're email yesterday. ",
    [string[]]$Expected = @("I received your email yesterday."),
    [int]$TimeoutSec = 60,
    # TextBox exercises SetValue; RichTextBox exercises TextPattern selection (like Word and browsers).
    [ValidateSet('TextBox', 'RichTextBox', 'Wpf')][string]$Control = 'TextBox',
    # Pretend the app hides its text, so fixes go back through the typed-text path.
    [switch]$ForceTyped,
    # Start with the text already in the box and type nothing: the check must
    # fire on focus alone (editing an existing draft).
    [switch]$Prefill,
    # A tall text box in a scrolled panel, like a reply box in a web page:
    # the badge must sit inside the part of the box you can see.
    [switch]$Tall,
    # Open the review by clicking the badge instead of the shortcut.
    [switch]$ClickBadge,
    # A long prefilled WPF text box (TextPattern, so it gets underlines)
    # scrolled line by line by the box itself, with no input: the underline
    # must stay on its word. Skips the review step.
    [switch]$Scroll,
    # Chunk-level highlighting: one mark per passage (needs -Control Wpf
    # for underlines), reviewed and applied from the Proofread tab.
    [switch]$Chunk,
    # Typing a correct text whose last sentence has no full stop: the green
    # tick must not show until the unfinished sentence is checked too.
    # Skips the review step.
    [switch]$NoEarlyTick
)
if ($NoEarlyTick) {
    $Text = 'The meeting is on Thursday at the office. Please bring the signed contract with you'
}
if ($Scroll) {
    $Control = 'Wpf'; $Prefill = [switch]$true
    $Text = ((1..5) + @('i recieved you''re email yesterday.') + (7..30)) -join "`n"
    $Word = 'recieved'
}
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public class OpenProofIdle { [StructLayout(LayoutKind.Sequential)] struct LII { public uint cbSize; public uint dwTime; }
[DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LII p);
public static uint Seconds() { LII l = new LII(); l.cbSize = 8; GetLastInputInfo(ref l); return ((uint)Environment.TickCount - l.dwTime) / 1000; }
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; } }
"@
[OpenProofIdle]::SetProcessDPIAware() | Out-Null
# Wait (up to 2 minutes) until nobody has touched the keyboard or mouse for 15 s.
$idleDeadline = (Get-Date).AddMinutes(2)
while ([OpenProofIdle]::Seconds() -lt 15) {
    if ((Get-Date) -gt $idleDeadline) { Write-Host 'You are typing; not sending keystrokes. Try again when idle.'; exit 2 }
    Start-Sleep -Milliseconds 500
}
Add-Type -AssemblyName Microsoft.VisualBasic

$work = Join-Path $env:TEMP ("openproof-e2e-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
$dump = Join-Path $work 'textbox.txt'
$targetScript = Join-Path $work 'target.ps1'
if ($Control -eq 'Wpf') {
@"
# Per-monitor DPI aware, like browsers: otherwise, on a scaled display, WPF
# reports text positions to UI Automation at 100% inside a scaled window.
Add-Type 'using System; using System.Runtime.InteropServices; public class Dpi { [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr c); }'
[Dpi]::SetProcessDpiAwarenessContext([IntPtr]-4) | Out-Null
Add-Type -AssemblyName PresentationFramework
`$w = New-Object Windows.Window
`$w.Title = 'OpenProof E2E target'; `$w.Width = 720; `$w.Height = $(if ($Scroll) { 420 } else { 220 }); `$w.Topmost = `$true
`$w.WindowStartupLocation = 'Manual'; `$w.Left = 200; `$w.Top = 200
`$t = New-Object Windows.Controls.TextBox
`$t.AcceptsReturn = `$true; `$t.FontSize = 18; `$t.TextWrapping = 'Wrap'; `$t.VerticalScrollBarVisibility = 'Auto'
`$t.Text = '$(if ($Prefill) { $Text.Replace("'", "''") })'
`$w.Content = `$t
`$timer = New-Object Windows.Threading.DispatcherTimer
`$timer.Interval = [TimeSpan]::FromMilliseconds($(if ($Scroll) { 30 } else { 150 }))
`$timer.Add_Tick({
    [IO.File]::WriteAllText('$dump', `$t.Text)
    `$a = `$t.PointToScreen((New-Object Windows.Point 0, 0)); `$b = `$t.PointToScreen((New-Object Windows.Point `$t.ActualWidth, `$t.ActualHeight))
    [IO.File]::WriteAllText('$dump.rect', ('{0},{1},{2},{3}' -f [int]`$a.X, [int]`$a.Y, [int]`$b.X, [int]`$b.Y))
    if ('$Scroll' -eq 'True') {
        # The test asks for one line of scrolling at a time.
        if (Test-Path '$dump.scroll') { Remove-Item '$dump.scroll'; `$t.LineDown() }
        # Where the misspelt word is on screen now, in physical pixels.
        `$r = `$t.GetRectFromCharacterIndex(`$t.Text.IndexOf('$Word'))
        `$p = `$t.PointToScreen(`$r.TopLeft)
        [IO.File]::WriteAllText('$dump.pos', ('{0},{1}' -f [int]`$p.X, [int]`$p.Y))
    }
})
`$timer.Start()
`$w.Add_ContentRendered({ `$w.Activate(); `$t.Focus() | Out-Null })
`$w.ShowDialog() | Out-Null
"@ | Set-Content -Path $targetScript -Encoding UTF8
} else {
@"
Add-Type 'using System.Runtime.InteropServices; public class Dpi { [DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }'
[Dpi]::SetProcessDPIAware() | Out-Null
Add-Type -AssemblyName System.Windows.Forms
`$f = New-Object Windows.Forms.Form
`$f.Text = 'OpenProof E2E target'
`$f.Width = 720; `$f.Height = 220; `$f.TopMost = `$true
`$f.StartPosition = 'Manual'; `$f.Left = 200; `$f.Top = 200
`$t = New-Object Windows.Forms.$Control
`$t.Multiline = `$true; `$t.Dock = 'Fill'; `$t.Font = New-Object Drawing.Font('Segoe UI', 14)
`$t.Text = '$(if ($Prefill) { $Text.Replace("'", "''") })'
`$t.SelectionStart = `$t.Text.Length
if ('$Tall' -eq 'True') {
    `$p = New-Object Windows.Forms.Panel
    `$p.Dock = 'Fill'; `$p.AutoScroll = `$true
    `$t.Dock = 'None'; `$t.Location = New-Object Drawing.Point(0, 0); `$t.Size = New-Object Drawing.Size(640, 1200)
    `$p.Controls.Add(`$t); `$f.Controls.Add(`$p); `$clip = `$p
} else { `$f.Controls.Add(`$t); `$clip = `$t }
`$timer = New-Object Windows.Forms.Timer
`$timer.Interval = 150
`$timer.Add_Tick({
    [IO.File]::WriteAllText('$dump', `$t.Text)
    # The part of the text box on screen: its box clipped by the panel.
    `$a = `$t.RectangleToScreen(`$t.ClientRectangle); `$b = `$clip.RectangleToScreen(`$clip.ClientRectangle)
    `$v = [Drawing.Rectangle]::Intersect(`$a, `$b)
    [IO.File]::WriteAllText('$dump.rect', ('{0},{1},{2},{3}' -f `$v.Left, `$v.Top, `$v.Right, `$v.Bottom))
})
`$timer.Start()
`$f.Add_Shown({ `$f.Activate(); `$t.Focus() })
[Windows.Forms.Application]::Run(`$f)
"@ | Set-Content -Path $targetScript -Encoding UTF8
}

# Isolated settings and dictionary; the default model (Gemini, key in
# GEMINI_API_KEY).
$testHome = Join-Path $work 'home'
New-Item -ItemType Directory -Path $testHome | Out-Null
@"
auto_check = true
hotkey = "Ctrl+Alt+Shift+F9"
highlighting = "$(if ($Chunk) { 'chunk' } else { 'word' })"
app = []
"@ | Set-Content -Path (Join-Path $testHome 'config.toml') -Encoding ASCII

$started = @()
$result = 'FAIL'
try {
    $target = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-WindowStyle', 'Hidden', '-File', $targetScript -PassThru
    $started += $target
    $env:OPENPROOF_ACCEPT_INJECTED = '1'
    $env:OPENPROOF_HOME = $testHome
    if ($ForceTyped) { $env:OPENPROOF_FORCE_TYPED = '1' }
    $app = Start-Process $Exe -PassThru
    $started += $app
    Remove-Item Env:\OPENPROOF_ACCEPT_INJECTED
    Remove-Item Env:\OPENPROOF_HOME
    Remove-Item Env:\OPENPROOF_FORCE_TYPED -ErrorAction SilentlyContinue

    # Wait for both to be ready.
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Test-Path $dump)) { if ((Get-Date) -gt $deadline) { throw 'target window did not start' }; Start-Sleep -Milliseconds 100 }
    $portFile = Join-Path $testHome 'api-port.txt'
    while ($true) {
        if (Test-Path $portFile) {
            $api = "http://127.0.0.1:$((Get-Content $portFile).Trim())"
            try { Invoke-RestMethod "$api/health" -TimeoutSec 2 | Out-Null; break } catch { }
        }
        if ((Get-Date) -gt $deadline) { throw 'openproof did not start' }
        Start-Sleep -Milliseconds 200
    }

    $sentinel = 'openproof-e2e-clipboard-' + (Get-Random)
    [Windows.Forms.Clipboard]::SetText($sentinel)

    Add-Type -Namespace OpenProofE2E -Name W -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow(); [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);'
    function Assert-TargetInFront {
        $fgPid = 0; [OpenProofE2E.W]::GetWindowThreadProcessId([OpenProofE2E.W]::GetForegroundWindow(), [ref]$fgPid) | Out-Null
        if ($fgPid -ne $target.Id) { throw 'the test window is not in front (something else took focus); stopping before sending keys' }
    }
    [Microsoft.VisualBasic.Interaction]::AppActivate($target.Id) | Out-Null
    Start-Sleep -Milliseconds 400
    # Windows refuses the foreground to a window started from a background
    # job (the test VM's): click its title bar, as a person would.
    $fgPid = 0; [OpenProofE2E.W]::GetWindowThreadProcessId([OpenProofE2E.W]::GetForegroundWindow(), [ref]$fgPid) | Out-Null
    if ($fgPid -ne $target.Id) {
        Add-Type -Namespace OpenProofE2E -Name R -MemberDefinition '[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; } [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);'
        $wr = New-Object OpenProofE2E.R+RECT
        if ([OpenProofE2E.R]::GetWindowRect((Get-Process -Id $target.Id).MainWindowHandle, [ref]$wr)) {
            [OpenProofIdle]::SetCursorPos([int](($wr.L + $wr.R) / 2), $wr.T + 12) | Out-Null
            Start-Sleep -Milliseconds 60
            [OpenProofIdle]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [OpenProofIdle]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
            Start-Sleep -Milliseconds 400
        }
    }
    Assert-TargetInFront
    if (-not $Prefill) { [Windows.Forms.SendKeys]::SendWait($Text) }

    # Check-as-you-type: the badge should report issues after the pause.
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    $badge = ''
    $seen = ''
    $states = @()
    $settledSince = $null
    while ((Get-Date) -lt $deadline) {
        $badge = (Invoke-RestMethod "$api/v1/status" -TimeoutSec 5).badge
        if ($badge -ne $seen) { Write-Host "badge: $badge"; $seen = $badge; $states += $badge; $settledSince = Get-Date }
        # Nothing is typed meanwhile, so a tick followed by more checking was a false promise.
        if ($states -contains 'Clean' -and $badge -eq 'Checking') { throw "the badge showed a tick, then went on checking ($($states -join ' -> '))" }
        if ($NoEarlyTick) {
            # Wait until the checking is over and the badge has kept still for 6 s.
            if ($badge -and $badge -ne 'Checking' -and $states.Count -gt 0 -and ((Get-Date) - $settledSince).TotalSeconds -ge 6) { break }
        } elseif ($badge -like 'Issues*') { break }
        Start-Sleep -Milliseconds 100
    }
    Write-Host "badge after typing: $badge ($($states -join ' -> '))"
    if ($NoEarlyTick) {
        if ($badge -eq 'Checking' -or $badge -eq 'Error') { throw "checking did not finish (badge=$badge)" }
        $result = 'PASS'
        return
    }
    if ($badge -notlike 'Issues*') { throw "auto-check did not flag issues (badge=$badge)" }
    if ($Chunk -and $Control -eq 'Wpf') {
        # One mark for the whole sentence, not one per word.
        $deadline = (Get-Date).AddSeconds(10)
        while ($true) {
            # (An empty answer until the first marks are drawn.)
            $marks = @(Invoke-RestMethod "$api/v1/underlines" -TimeoutSec 5 | Where-Object { $_.original })
            if ($marks.Count -eq 1 -and $marks[0].original.Trim() -eq $Text.Trim()) { break }
            if ((Get-Date) -gt $deadline) { throw "expected one passage mark over the sentence, got: $(($marks | ForEach-Object { $_.original }) -join ' | ')" }
            Start-Sleep -Milliseconds 200
        }
        Write-Host "one passage mark: '$($marks[0].original)'"
    }

    # The badge sits inside the visible part of the text box.
    Start-Sleep -Milliseconds 300
    $r = (Invoke-RestMethod "$api/v1/status" -TimeoutSec 5).rect
    $v = (Get-Content "$dump.rect").Split(',') | ForEach-Object { [int]$_ }
    Write-Host "badge at $($r -join ','); visible text box $($v -join ',')"
    if (-not $r -or $r[0] -lt $v[0] - 2 -or $r[1] -lt $v[1] - 2 -or $r[2] -gt $v[2] + 2 -or $r[3] -gt $v[3] + 2) { throw 'the badge is not inside the visible text box' }

    if ($Scroll) {
        # The underline is on the word, and stays on it as the box scrolls.
        function Get-UnderlineTop { @((Invoke-RestMethod "$api/v1/underlines" -TimeoutSec 5) | Where-Object { $_.original -like "*$Word*" }) | ForEach-Object { $_.rects[0][1] } | Select-Object -First 1 }
        # Where the box says the word is (to see that it scrolled). The box
        # rewrites the file every 30 ms; skip a read that lands mid-write.
        function Get-BoxWordTop {
            for ($i = 0; $i -lt 50; $i++) {
                $s = try { [IO.File]::ReadAllText("$dump.pos") } catch { '' }
                if ($s -match '^-?\d+,(-?\d+)$') { return [int]$Matches[1] }
                Start-Sleep -Milliseconds 10
            }
            throw 'the test box did not report where the word is'
        }
        # Where UI Automation says the word is right now: what a fresh
        # measurement by OpenProof would find. (WPF's own coordinates differ
        # from its UI Automation ones on a scaled display.)
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        Assert-TargetInFront
        $textPattern = [Windows.Automation.AutomationElement]::FocusedElement.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
        function Get-WordTop { [int]$textPattern.DocumentRange.FindText($Word, $false, $false).GetBoundingRectangles()[0].Top }
        function Wait-OnWord([int]$ms) {
            $sw = [Diagnostics.Stopwatch]::StartNew()
            while ($sw.ElapsedMilliseconds -lt $ms) {
                $u = Get-UnderlineTop
                if ($null -ne $u -and [Math]::Abs($u - (Get-WordTop)) -le 6) { return $sw.ElapsedMilliseconds }
                Start-Sleep -Milliseconds 20
            }
            throw "underline not on '$Word' within $ms ms (underline top $(Get-UnderlineTop), word top $(Get-WordTop))"
        }
        Wait-OnWord ($TimeoutSec * 1000) | Out-Null
        $before = Get-BoxWordTop
        foreach ($step in 1..3) {
            Assert-TargetInFront
            New-Item -ItemType File "$dump.scroll" | Out-Null
            while (Test-Path "$dump.scroll") { Start-Sleep -Milliseconds 10 }
            Start-Sleep -Milliseconds 70
        }
        Start-Sleep -Milliseconds 40 # the box reports its new position
        $after = Get-BoxWordTop
        if ($after -ge $before) { throw "the box did not scroll (word top $before -> $after)" }
        $ms = Wait-OnWord 400
        Write-Host "scrolled $($before - $after) px; underline on the word again after $ms ms"
        $badge = (Invoke-RestMethod "$api/v1/status" -TimeoutSec 5).badge
        if ($badge -notlike 'Issues*') { throw "scrolling changed the badge to $badge" }
        $result = 'PASS'
        return
    }

    # Review (badge click or shortcut) -> Enter accepts all. Only if our window is in front.
    Assert-TargetInFront
    if ($ClickBadge) {
        $was = New-Object OpenProofIdle+POINT; [OpenProofIdle]::GetCursorPos([ref]$was) | Out-Null
        [OpenProofIdle]::SetCursorPos([int](($r[0] + $r[2]) / 2), [int](($r[1] + $r[3]) / 2)) | Out-Null
        Start-Sleep -Milliseconds 100
        [OpenProofIdle]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [OpenProofIdle]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 100
        [OpenProofIdle]::SetCursorPos($was.X, $was.Y) | Out-Null
    } else {
        [Windows.Forms.SendKeys]::SendWait('^%+{F9}')
    }
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    # The review panel is an `openproof review ...` process in the foreground.
    Add-Type -Namespace OpenProofFg -Name W -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow(); [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);'
    function Test-ReviewInFront {
        $fgPid = 0; [OpenProofFg.W]::GetWindowThreadProcessId([OpenProofFg.W]::GetForegroundWindow(), [ref]$fgPid) | Out-Null
        $cl = (Get-CimInstance Win32_Process -Filter "ProcessId=$fgPid" -ErrorAction SilentlyContinue).CommandLine
        return [bool]($cl -and $cl -like '*openproof*review*')
    }
    while (-not (Test-ReviewInFront)) {
        if ((Get-Date) -gt $deadline) { throw 'review window did not open' }
        Start-Sleep -Milliseconds 100
    }
    Start-Sleep -Milliseconds 1200
    if (-not (Test-ReviewInFront)) { throw 'the review window is not in front; not pressing Enter' }
    [Windows.Forms.SendKeys]::SendWait('{ENTER}')

    $deadline = (Get-Date).AddSeconds(15)
    $final = ''
    while ((Get-Date) -lt $deadline) {
        try { $final = [IO.File]::ReadAllText($dump).Trim() } catch { }
        if ($Expected -contains $final) { break }
        Start-Sleep -Milliseconds 200
    }
    Write-Host "text box now: '$final'"
    # Pasted fixes put the clipboard back a moment after the paste.
    $clipDeadline = (Get-Date).AddSeconds(2)
    do { $clip = [Windows.Forms.Clipboard]::GetText(); if ($clip -eq $sentinel) { break }; Start-Sleep -Milliseconds 100 } while ((Get-Date) -lt $clipDeadline)
    if ($Expected -notcontains $final) { throw "unexpected text: '$final'" }
    if ($clip -ne $sentinel) { throw "clipboard not restored: '$clip'" }
    $result = 'PASS'
}
finally {
    foreach ($p in @(Get-Process openproof -ErrorAction SilentlyContinue | Where-Object { $_.Id -ne $app.Id -and $_.StartTime -gt $app.StartTime })) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    foreach ($p in $started) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
    Start-Sleep -Milliseconds 500
    $log = Join-Path $testHome 'logs\openproof.log'
    if (Test-Path $log) { Get-Content $log | ForEach-Object { Write-Host "log: $_" } }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    Write-Host "E2E: $result"
}
if ($result -ne 'PASS') { exit 1 }
