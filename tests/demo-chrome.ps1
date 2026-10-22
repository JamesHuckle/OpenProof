<#
Visible demo and end-to-end test in a real browser text box.

  1. Opens a throwaway Chrome window (temporary profile, never your own) with
     a plain message box.
  2. Starts openproof.exe with isolated settings, types a message with
     mistakes sentence by sentence, and waits for the badge after each one.
  3. Hovers two underlined mistakes and clicks Accept on their cards, then
     opens the review panel (the test's own shortcut) and accepts the rest.
  4. Asserts the message box holds the corrected text, optionally records the
     whole thing to an MP4 (ffmpeg), then closes everything it started.

It sends real keystrokes, so run it while you are not typing:
  powershell -ExecutionPolicy Bypass -File tests\demo-chrome.ps1 -OutDir C:\temp\openproof-demo
#>
param(
    [string]$Exe = "$PSScriptRoot\..\target\release\openproof.exe",
    [string]$Model = 'gemma-4-E2B-it-Q4_K_M.gguf',
    [string[]]$Sentences = @(
        'hi Sarah, i recieved you''re email about the padel tournament. ',
        'Me and Tom was planning to come but we has a problem with the booking. ',
        'Could you let me know weather their is still space? ',
        'Is it possible for you to me call back when free you are? '
    ),
    [string[]]$Expected = @(
        'Hi Sarah, I received your email about the padel tournament. Tom and I were planning to come, but we have a problem with the booking. Could you let me know whether there is still space?',
        'Hi Sarah, I received your email about the padel tournament. Tom and I were planning to come but we have a problem with the booking. Could you let me know whether there is still space?',
        'Hi Sarah, I received your email about the padel tournament. Tom and I were planning to come, but we had a problem with the booking. Could you let me know whether there is still space?',
        'Hi Sarah, I received your email about the padel tournament. Tom and I were planning to come but we had a problem with the booking. Could you let me know whether there is still space?'
    ),
    [string]$OutDir = '',
    [int]$TimeoutSec = 90
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, UIAutomationClient, UIAutomationTypes, Microsoft.VisualBasic
Add-Type @"
using System; using System.Runtime.InteropServices;
public class OpenProofDemo {
  [StructLayout(LayoutKind.Sequential)] struct LII { public uint cbSize; public uint dwTime; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LII p);
  public static uint IdleSeconds() { LII l = new LII(); l.cbSize = 8; GetLastInputInfo(ref l); return ((uint)Environment.TickCount - l.dwTime) / 1000; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(IntPtr c, string t);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  public static void Click(int x, int y) { SetCursorPos(x, y); System.Threading.Thread.Sleep(150); mouse_event(2,0,0,0,IntPtr.Zero); mouse_event(4,0,0,0,IntPtr.Zero); }
}
"@
[OpenProofDemo]::SetProcessDPIAware() | Out-Null

$idleDeadline = (Get-Date).AddMinutes(3)
while ([OpenProofDemo]::IdleSeconds() -lt 15) {
    if ((Get-Date) -gt $idleDeadline) { Write-Host 'You are typing; not sending keystrokes. Try again when idle.'; exit 2 }
    Start-Sleep -Milliseconds 500
}

$work = Join-Path $env:TEMP ("openproof-demo-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
if ($OutDir) { New-Item -ItemType Directory -Force -Path $OutDir | Out-Null }
$page = Join-Path $work 'demo.html'
@'
<!doctype html><html><head><meta charset="utf-8"><title>New message</title>
<style>
 body{margin:0;font:16px "Segoe UI",system-ui,sans-serif;background:#f5f5f7;color:#1d1d1f}
 .card{margin:28px auto;width:760px;background:#fff;border-radius:14px;box-shadow:0 2px 14px rgba(0,0,0,.08);padding:22px 26px}
 .row{color:#86868b;font-size:14px;border-bottom:1px solid #eee;padding:8px 0}
 .row b{color:#1d1d1f;font-weight:500}
 textarea{width:100%;height:170px;border:0;outline:0;resize:none;font:18px/1.5 "Segoe UI",system-ui,sans-serif;margin-top:12px}
</style></head><body><div class="card">
 <div class="row">To <b>Sarah Jones</b></div><div class="row">Subject <b>Padel tournament</b></div>
 <textarea id="msg" aria-label="Message" autofocus spellcheck="false"></textarea>
</div></body></html>
'@ | Set-Content -Path $page -Encoding UTF8

$realHome = Join-Path $env:LOCALAPPDATA 'OpenProof'
$testHome = Join-Path $work 'home'
New-Item -ItemType Directory -Path $testHome | Out-Null
$modelPath = (Join-Path $realHome "models\$Model").Replace('\', '/')
$server = (Join-Path $realHome 'runtime\cpu\llama-server.exe').Replace('\', '/')
@"
auto_check = true
hotkey = "Ctrl+Alt+Shift+F9"
app = []

[llm]
mode = "local"
model = "$modelPath"
server = "$server"
"@ | Set-Content -Path (Join-Path $testHome 'config.toml') -Encoding ASCII

function Get-MessageBox($hwnd) {
    $root = [Windows.Automation.AutomationElement]::FromHandle($hwnd)
    $cond = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::NameProperty, 'Message')
    $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $cond)
}
function Get-MessageText($hwnd) {
    $e = Get-MessageBox $hwnd
    if (-not $e) { return '' }
    $e.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
}
function Save-Shot($name, $r) {
    if (-not $OutDir) { return }
    $bmp = New-Object Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $OutDir $name), [Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}

$started = @()
$chrome = $null; $ffmpeg = $null
$result = 'FAIL'
try {
    $chromeExe = "${env:ProgramFiles}\Google\Chrome\Application\chrome.exe"
    $chrome = Start-Process $chromeExe -ArgumentList "--user-data-dir=`"$work\chrome`"", '--no-first-run', '--no-default-browser-check',
        '--disable-features=Translate', '--window-position=120,80', '--window-size=900,720', "--app=file:///$($page.Replace('\','/'))" -PassThru
    $deadline = (Get-Date).AddSeconds(20)
    $hwnd = [IntPtr]::Zero
    while ($hwnd -eq [IntPtr]::Zero) {
        if ((Get-Date) -gt $deadline) { throw 'demo window did not open' }
        Start-Sleep -Milliseconds 300
        $w = Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq 'New message' } | Select-Object -First 1
        if ($w) { $hwnd = $w.MainWindowHandle; $chromePid = $w.Id }
    }
    while (-not (Get-MessageBox $hwnd)) { if ((Get-Date) -gt $deadline) { throw 'message box not accessible' }; Start-Sleep -Milliseconds 300 }

    $env:OPENPROOF_ACCEPT_INJECTED = '1'
    $env:OPENPROOF_HOME = $testHome
    $cardFile = Join-Path $work 'card.json'
    $env:OPENPROOF_CARD_DEBUG_FILE = $cardFile
    $app = Start-Process $Exe -PassThru
    $started += $app
    Remove-Item Env:\OPENPROOF_ACCEPT_INJECTED
    Remove-Item Env:\OPENPROOF_HOME
    Remove-Item Env:\OPENPROOF_CARD_DEBUG_FILE
    $portFile = Join-Path $testHome 'api-port.txt'
    while ($true) {
        if (Test-Path $portFile) {
            $api = "http://127.0.0.1:$((Get-Content $portFile).Trim())"
            try { Invoke-RestMethod "$api/health" -TimeoutSec 2 | Out-Null; break } catch { }
        }
        if ((Get-Date) -gt $deadline) { throw 'openproof did not start' }
        Start-Sleep -Milliseconds 200
    }

    # Recording area: the demo window plus room below it for the review panel.
    $r = New-Object OpenProofDemo+RECT
    [OpenProofDemo]::GetWindowRect($hwnd, [ref]$r) | Out-Null
    $r.Bottom = [Math]::Min($r.Bottom + 200, [Windows.Forms.SystemInformation]::VirtualScreen.Bottom)
    $r.Right = $r.Left + [int](($r.Right - $r.Left) / 2) * 2; $r.Bottom = $r.Top + [int](($r.Bottom - $r.Top) / 2) * 2
    $ff = (Get-Command ffmpeg -ErrorAction SilentlyContinue).Source
    if ($OutDir -and $ff) {
        $psi = New-Object Diagnostics.ProcessStartInfo $ff
        $psi.Arguments = "-y -loglevel error -f gdigrab -framerate 15 -offset_x $($r.Left) -offset_y $($r.Top) -video_size $($r.Right - $r.Left)x$($r.Bottom - $r.Top) -draw_mouse 1 -i desktop -vf scale=trunc(iw/2/2)*2:-2 -c:v libx264 -preset veryfast -crf 26 -pix_fmt yuv420p `"$(Join-Path $OutDir 'openproof-demo.mp4')`""
        $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.CreateNoWindow = $true
        $ffmpeg = [Diagnostics.Process]::Start($psi)
        Start-Sleep -Milliseconds 800
    }

    # Never send keys anywhere but the demo window.
    function Assert-DemoInFront {
        $fg = [OpenProofDemo]::GetForegroundWindow()
        if ($fg -ne $hwnd) {
            $fgPid = 0; [OpenProofDemo]::GetWindowThreadProcessId($fg, [ref]$fgPid) | Out-Null
            $who = Get-Process -Id $fgPid -ErrorAction SilentlyContinue
            throw "the demo window is not in front ($($who.ProcessName): '$($who.MainWindowTitle)' is); stopping before sending keys"
        }
    }
    [Microsoft.VisualBasic.Interaction]::AppActivate($chromePid) | Out-Null
    Start-Sleep -Milliseconds 500
    $n = 0
    foreach ($s in $Sentences) {
        [Microsoft.VisualBasic.Interaction]::AppActivate($chromePid) | Out-Null
        Start-Sleep -Milliseconds 300
        Assert-DemoInFront
        $typed = 0
        foreach ($ch in $s.ToCharArray()) {
            if (($typed++ % 6) -eq 0) { Assert-DemoInFront }
            $k = [string]$ch
            if ('+^%~(){}[]'.Contains($k)) { $k = "{$k}" }
            [Windows.Forms.SendKeys]::SendWait($k)
            Start-Sleep -Milliseconds 35
        }
        $n++
        # Each finished sentence is checked after a short pause; wait for the badge.
        $deadline = (Get-Date).AddSeconds($TimeoutSec)
        Start-Sleep -Milliseconds 1300
        do {
            Start-Sleep -Milliseconds 300
            $st = Invoke-RestMethod "$api/v1/status" -TimeoutSec 5
            $settled = $st -and ($st.badge -like 'Issues*' -or $st.badge -eq 'Clean' -or $st.badge -eq 'Error')
        } while (-not $settled -and (Get-Date) -lt $deadline)
        Start-Sleep -Milliseconds 900
        Write-Host "after sentence ${n}: badge $($st.badge)"
        Save-Shot "1-typed-$n.png" $r
    }
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Invoke-RestMethod "$api/v1/status" -TimeoutSec 5).badge -notlike 'Issues*' -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300 }

    # Hover an underlined mistake, then click Accept on its card.
    # The garbled last sentence gets a whole-sentence rewrite: hover its
    # words until the clarity card (not a word's own card) appears.
    function Accept-Clarity {
        $tp = (Get-MessageBox $hwnd).GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
        $range = $tp.DocumentRange.FindText('Is it possible', $false, $false)
        if (-not $range) { Write-Host 'garbled sentence not found'; return $false }
        $rr = $range.GetBoundingRectangles()[0]
        foreach ($fx in 0.1, 0.5, 0.9) {
            Remove-Item $cardFile -ErrorAction SilentlyContinue
            [OpenProofDemo]::SetCursorPos([int]($rr.Left + $rr.Width * $fx), [int]($rr.Bottom - 2)) | Out-Null
            $deadline = (Get-Date).AddSeconds(2)
            while (-not (Test-Path $cardFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
            if (-not (Test-Path $cardFile)) { continue }
            Start-Sleep -Milliseconds 500
            $card = Get-Content $cardFile -Raw | ConvertFrom-Json
            if ($card.category -ne 'Clarity') {
                # A word's own card; move away so it closes, then try further along.
                [OpenProofDemo]::SetCursorPos($r.Left + 10, $r.Top + 10) | Out-Null
                Start-Sleep -Milliseconds 700
                continue
            }
            Save-Shot '2-card-clarity.png' $r
            Assert-DemoInFront
            $before = Get-MessageText $hwnd
            [OpenProofDemo]::Click([int]$card.accept[0], [int]$card.accept[1])
            $deadline = (Get-Date).AddSeconds(10)
            while ((Get-MessageText $hwnd) -eq $before -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
            Start-Sleep -Milliseconds 2500
            Write-Host "accepted the clarity rewrite: $((Get-MessageText $hwnd).Trim())"
            return $true
        }
        Write-Host 'no clarity card appeared for the garbled sentence'
        return $false
    }

    function Accept-ByHover($needle) {
        $tp = (Get-MessageBox $hwnd).GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
        $range = $tp.DocumentRange.FindText($needle, $false, $false)
        if (-not $range) { throw "'$needle' not found in the message box" }
        $rr = $range.GetBoundingRectangles()[0]
        Remove-Item $cardFile -ErrorAction SilentlyContinue
        [OpenProofDemo]::SetCursorPos([int]($rr.Left + $rr.Width / 2), [int]($rr.Bottom - 3)) | Out-Null
        # The card reports where its Accept button is once it is on screen.
        $deadline = (Get-Date).AddSeconds(5)
        while (-not (Test-Path $cardFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
        if (-not (Test-Path $cardFile)) { throw "no card appeared over '$needle'" }
        Start-Sleep -Milliseconds 600
        $card = Get-Content $cardFile -Raw | ConvertFrom-Json
        Save-Shot "2-card-$($needle -replace '\W','').png" $r
        Assert-DemoInFront
        $before = Get-MessageText $hwnd
        [OpenProofDemo]::Click([int]$card.accept[0], [int]$card.accept[1])
        $deadline = (Get-Date).AddSeconds(10)
        while ((Get-MessageText $hwnd) -eq $before -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
        Start-Sleep -Milliseconds 2500
        Write-Host "accepted '$needle' from its card: $((Get-MessageText $hwnd).Trim())"
        Assert-DemoInFront
    }
    Start-Sleep -Milliseconds 1200
    Save-Shot '1-underlines.png' $r
    Accept-ByHover 'recieved'
    Accept-ByHover 'Me and'
    $clarity = Accept-Clarity
    [OpenProofDemo]::SetCursorPos($r.Left + 10, $r.Top + 10) | Out-Null

    Assert-DemoInFront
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
        if ((Get-Date) -gt $deadline) { throw 'review panel did not open' }
        Start-Sleep -Milliseconds 100
    }
    Start-Sleep -Milliseconds 3500
    Save-Shot '3-review.png' $r
    if (-not (Test-ReviewInFront)) { throw 'the review panel is not in front; not pressing Enter' }
    [Windows.Forms.SendKeys]::SendWait('{ENTER}')

    $deadline = (Get-Date).AddSeconds(20)
    $final = ''
    while ((Get-Date) -lt $deadline) {
        $final = (Get-MessageText $hwnd).Trim()
        if ($Expected | Where-Object { $final.StartsWith($_) }) { break }
        Start-Sleep -Milliseconds 300
    }
    Start-Sleep -Milliseconds 2500
    Save-Shot '4-corrected.png' $r
    Write-Host "message box now: '$final'"
    $head = ($Expected | Where-Object { $final.StartsWith($_) } | Select-Object -First 1)
    if (-not $head) { throw "unexpected text: '$final'" }
    if ($clarity -and $final.EndsWith('Is it possible for you to me call back when free you are?')) { throw 'the clarity rewrite was not applied' }
    $result = 'PASS'
}
finally {
    if ($ffmpeg -and -not $ffmpeg.HasExited) { $ffmpeg.StandardInput.Write('q'); $ffmpeg.StandardInput.Close(); $ffmpeg.WaitForExit(15000) | Out-Null }
    foreach ($p in @(Get-Process openproof -ErrorAction SilentlyContinue | Where-Object { $app -and $_.Id -ne $app.Id -and $_.StartTime -gt $app.StartTime })) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    foreach ($p in $started) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
    # Close only the Chrome processes that use this run's throwaway profile.
    $mine = Get-CimInstance Win32_Process -Filter "Name='chrome.exe'" | Where-Object { $_.CommandLine -like "*$work*" }
    foreach ($p in $mine) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    $deadline = (Get-Date).AddSeconds(5)
    do {
        Start-Sleep -Milliseconds 500
        $leftover = Get-CimInstance Win32_Process -Filter "Name='chrome.exe'" | Where-Object { $_.CommandLine -like "*$work*" }
    } while ($leftover -and (Get-Date) -lt $deadline)
    if ($leftover) { Write-Host "demo Chrome still running: $($leftover.ProcessId)"; $result = 'FAIL' } else { Write-Host 'demo Chrome closed' }
    $log = Join-Path $testHome 'logs\openproof.log'
    if (Test-Path $log) { Get-Content $log | ForEach-Object { Write-Host "log: $_" } }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    Write-Host "DEMO: $result"
}
if ($result -ne 'PASS') { exit 1 }
