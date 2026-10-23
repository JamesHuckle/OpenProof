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
    [switch]$Prefill
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public class OpenProofIdle { [StructLayout(LayoutKind.Sequential)] struct LII { public uint cbSize; public uint dwTime; }
[DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LII p);
public static uint Seconds() { LII l = new LII(); l.cbSize = 8; GetLastInputInfo(ref l); return ((uint)Environment.TickCount - l.dwTime) / 1000; } }
"@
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
Add-Type -AssemblyName PresentationFramework
`$w = New-Object Windows.Window
`$w.Title = 'OpenProof E2E target'; `$w.Width = 720; `$w.Height = 220; `$w.Topmost = `$true
`$w.WindowStartupLocation = 'Manual'; `$w.Left = 200; `$w.Top = 200
`$t = New-Object Windows.Controls.TextBox
`$t.AcceptsReturn = `$true; `$t.FontSize = 18; `$t.TextWrapping = 'Wrap'
`$w.Content = `$t
`$timer = New-Object Windows.Threading.DispatcherTimer
`$timer.Interval = [TimeSpan]::FromMilliseconds(150)
`$timer.Add_Tick({ [IO.File]::WriteAllText('$dump', `$t.Text) })
`$timer.Start()
`$w.Add_ContentRendered({ `$w.Activate(); `$t.Focus() | Out-Null })
`$w.ShowDialog() | Out-Null
"@ | Set-Content -Path $targetScript -Encoding UTF8
} else {
@"
Add-Type -AssemblyName System.Windows.Forms
`$f = New-Object Windows.Forms.Form
`$f.Text = 'OpenProof E2E target'
`$f.Width = 720; `$f.Height = 220; `$f.TopMost = `$true
`$f.StartPosition = 'Manual'; `$f.Left = 200; `$f.Top = 200
`$t = New-Object Windows.Forms.$Control
`$t.Multiline = `$true; `$t.Dock = 'Fill'; `$t.Font = New-Object Drawing.Font('Segoe UI', 14)
`$t.Text = '$(if ($Prefill) { $Text.Replace("'", "''") })'
`$t.SelectionStart = `$t.Text.Length
`$f.Controls.Add(`$t)
`$timer = New-Object Windows.Forms.Timer
`$timer.Interval = 150
`$timer.Add_Tick({ [IO.File]::WriteAllText('$dump', `$t.Text) })
`$timer.Start()
`$f.Add_Shown({ `$f.Activate(); `$t.Focus() })
[Windows.Forms.Application]::Run(`$f)
"@ | Set-Content -Path $targetScript -Encoding UTF8
}

# Isolated settings and dictionary; reuse the installed model and runtime.
$realHome = Join-Path $env:LOCALAPPDATA 'OpenProof'
$testHome = Join-Path $work 'home'
New-Item -ItemType Directory -Path $testHome | Out-Null
$model = (Join-Path $realHome 'models\gemma-4-E2B-it-Q4_K_M.gguf').Replace('\', '/')
$server = (Join-Path $realHome 'runtime\cpu\llama-server.exe').Replace('\', '/')
@"
auto_check = true
hotkey = "Ctrl+Alt+Shift+F9"
app = []

[llm]
mode = "local"
model = "$model"
server = "$server"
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
    Assert-TargetInFront
    if (-not $Prefill) { [Windows.Forms.SendKeys]::SendWait($Text) }

    # Check-as-you-type: the badge should report issues after the pause.
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    $badge = ''
    while ((Get-Date) -lt $deadline) {
        $badge = (Invoke-RestMethod "$api/v1/status" -TimeoutSec 5).badge
        if ($badge -like 'Issues*') { break }
        Start-Sleep -Milliseconds 250
    }
    Write-Host "badge after typing: $badge"
    if ($badge -notlike 'Issues*') { throw "auto-check did not flag issues (badge=$badge)" }

    # Shortcut -> review window -> Enter accepts all. Only if our window is in front.
    Assert-TargetInFront
    [Windows.Forms.SendKeys]::SendWait('^%+{F9}')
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
    $clip = [Windows.Forms.Clipboard]::GetText()
    if ($Expected -notcontains $final) { throw "unexpected text: '$final'" }
    if ($clip -ne $sentinel) { throw "clipboard not restored: '$clip'" }
    $result = 'PASS'
}
finally {
    foreach ($p in @(Get-Process openproof -ErrorAction SilentlyContinue | Where-Object { $_.Id -ne $app.Id -and $_.StartTime -gt $app.StartTime })) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    foreach ($p in $started) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
    Start-Sleep -Milliseconds 500
    # Only the test's own model server; yours keeps running.
    $leftover = Get-Process llama-server -ErrorAction SilentlyContinue | Where-Object { $_.Path -like '*OpenProof*' -and $app -and $_.StartTime -gt $app.StartTime }
    if ($leftover) { Write-Host "llama-server still running: $($leftover.Id)"; $result = 'FAIL' } else { Write-Host 'llama-server stopped with the app' }
    $log = Join-Path $testHome 'logs\openproof.log'
    if (Test-Path $log) { Get-Content $log | ForEach-Object { Write-Host "log: $_" } }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    Write-Host "E2E: $result"
}
if ($result -ne 'PASS') { exit 1 }
