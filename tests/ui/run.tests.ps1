<#
Tests how run.ps1 reports its outcome, without a desktop: every Windows call
it makes (mouse, windows, screenshots, processes, OpenProof's API) is replaced
by a stand-in, so it runs anywhere, PowerShell 7 on Linux included:
  pwsh -NoProfile -File tests/ui/run.tests.ps1
#>
$ErrorActionPreference = 'Stop'
$work = Join-Path ([IO.Path]::GetTempPath()) ('openproof-run-tests-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $work | Out-Null
$savedTemp = $env:TEMP
$env:TEMP = $work
$env:OPENPROOF_NO_KEY = ''

# --- Stand-ins for Windows --------------------------------------------------
Microsoft.PowerShell.Utility\Add-Type @'
using System;
public class UiTest {
  public struct RECT { public int Left, Top, Right, Bottom; }
  public static bool SetProcessDPIAware() { return true; }
  public static bool SetCursorPos(int x, int y) { return true; }
  public static void mouse_event(uint f, int x, int y, uint d, UIntPtr e) { }
  public static IntPtr GetForegroundWindow() { return IntPtr.Zero; }
  public static uint GetWindowThreadProcessId(IntPtr h, out uint pid) { pid = 1; return 0; }
  public static bool GetWindowRect(IntPtr h, out RECT r) { r = new RECT(); return true; }
  public static Action OnClick;
  public static void Click(int x, int y) { if (OnClick != null) OnClick(); }
  public static void RightClick(int x, int y) { }
}
namespace System.Windows.Forms {
  public class SendKeys { public static System.Action<string> OnSend; public static void SendWait(string s) { if (OnSend != null) OnSend(s); } }
  public class Area { public int Width = 1200, Height = 800; }
  public class Screen { public static Screen PrimaryScreen = new Screen(); public Area WorkingArea = new Area(); }
}
namespace System.Windows.Automation {
  public class TextPattern { public static readonly object Pattern = new object(); }
  public class ControlTypeInfo { public string ProgrammaticName = "Edit"; }
  public class Info { public ControlTypeInfo ControlType = new ControlTypeInfo(); public string BoundingRectangle = ""; }
  public class AutomationElement {
    public static AutomationElement FocusedElement { get { return new AutomationElement(); } }
    public Info Current = new Info();
    public bool TryGetCurrentPattern(object pattern, out object found) { found = null; return false; }
  }
}
'@
$box = [pscustomobject]@{ Id = 1; ProcessName = 'powershell'; MainWindowTitle = 'OPT|wpf'; MainWindowHandle = [IntPtr]::Zero; HasExited = $true }
function Add-Type { }
function Skip { }
Set-Alias Shot Skip
Set-Alias Stop-Process Skip
Set-Alias Get-CimInstance Skip
# The long scenario reads the page's own layout: only its dispatch is tested here.
Set-Alias Run-Long Invoke-StandInLong
function Invoke-StandInLong { if ($longProblem) { Problem $longProblem } }
function Test-Path {
    param($Path, $LiteralPath, $PathType)
    if ("$LiteralPath" -like '*chrome.exe') { return $chromeThere }
    Microsoft.PowerShell.Management\Test-Path @PSBoundParameters
}
function Start-Sleep { }
# No OpenProof or Chrome to clean up; the text box is the only window.
function Get-Process { param($Name, $Id) if ($Name -in 'powershell', 'chrome' -or $Id) { $box } }
# Reads run.ps1's own variables: opening the text box writes its draft out,
# opening OpenProof writes its API port.
function Start-Process {
    param($FilePath, $ArgumentList, $WindowStyle, [switch]$PassThru)
    $opened.Add($FilePath)
    if ("$ArgumentList" -like '*box.ps1') { [IO.File]::WriteAllText($dump, $draft) }
    if ($FilePath -eq $Exe) { Set-Content (Join-Path $home_ 'api-port.txt') '1' }
    $box
}
function Invoke-RestMethod {
    param($Uri, $TimeoutSec)
    if ($Uri -like '*/v1/status') { return $api_.status }
    if ($Uri -like '*/v1/underlines') { return $api_.underlines }
}
# Typed characters land in the text box.
[Windows.Forms.SendKeys]::OnSend = {
    param($keys)
    if ($keys -eq '{ENTER}') { $keys = "`n" } elseif ($keys -match '^\{(.)\}$') { $keys = $Matches[1] }
    if ($keys.Length -eq 1) { [IO.File]::AppendAllText($dump, $keys) }
}
# The card, and what clicking its Accept does: the fix goes in, the underline goes.
$card_ = @{ mark = $null }
Set-Alias Open-Card Open-StandInCard
function Open-StandInCard($mark) { $card_.mark = $mark; [pscustomobject]@{ accept = @(0, 0); category = 'spelling' } }
[UiTest]::OnClick = {
    if (-not $card_.mark) { return }
    $text = [IO.File]::ReadAllText($dump)
    $at = -1
    foreach ($i in 0..$card_.mark.nth) { $at = $text.IndexOf($card_.mark.original, $at + 1) }
    [IO.File]::WriteAllText($dump, $text.Substring(0, $at) + $rules.fix[$card_.mark.original] + $text.Substring($at + $card_.mark.original.Length))
    $api_.underlines = @($api_.underlines | Where-Object { $_ -ne $card_.mark })
    $card_.mark = $null
}

# --- The tests --------------------------------------------------------------
$failed = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    Write-Host "$(if ($ok) { 'ok  ' } else { 'FAIL' }) $name$(if (-not $ok) { " ($detail)" })"
    if (-not $ok) { $script:failed++ }
}
$exe = Join-Path $work 'openproof.exe'
Set-Content $exe ''
# Runs run.ps1: what it wrote to result.json, its exit code (an uncaught
# error is 1, as with -File) and what it started.
function Invoke-Run([hashtable]$parameters, [string]$badge = '', [string[]]$marked = @(), [bool]$chromeThere = $true, [string]$longProblem = '') {
    $out = Join-Path $work ([guid]::NewGuid().ToString('N'))
    $card_.mark = $null
    $seen = @{}
    $marks = foreach ($m in $marked) { [pscustomobject]@{ original = $m; nth = [int]$seen[$m]; rects = @(, @([int]$seen[$m], 0, 10, 10)) }; $seen[$m]++ }
    $api_ = @{ status = [pscustomobject]@{ badge = $badge; rect = $null }; underlines = @($marks) }
    $opened = New-Object Collections.Generic.List[string]
    $all = @{ Exe = $exe; Out = $out; Target = 'wpf'; DelayMs = 1; TimeoutSec = 1 }
    foreach ($k in $parameters.Keys) { $all[$k] = $parameters[$k] }
    $global:LASTEXITCODE = 0
    $thrown = ''
    try { & (Join-Path $PSScriptRoot 'run.ps1') @all 6>$null | Out-Null } catch { $thrown = "$_"; $global:LASTEXITCODE = 1 }
    $file = Join-Path $out 'result.json'
    [pscustomobject]@{ exit = $LASTEXITCODE; thrown = $thrown; opened = $opened; result = $(if (Test-Path $file) { Get-Content $file -Raw | ConvertFrom-Json }) }
}
function Check-Run([string]$name, $run, [bool]$pass, [string]$problem = '') {
    $problems = @($run.result.problems) -join ' | '
    $wantExit = if ($pass) { 0 } else { 1 }
    Check "$name reports $(if ($pass) { 'PASS' } else { 'FAIL' })" ($run.result.pass -eq $pass -and $run.exit -eq $wantExit -and $problems -like "*$problem*") "exit=$($run.exit) pass=$($run.result.pass) thrown='$($run.thrown)' problems: $problems"
}

try {
    Check-Run 'missing key' (Invoke-Run @{ Model = 'gemini'; KeyEnv = 'OPENPROOF_NO_KEY' }) $false 'no API key'
    Check-Run 'accept-each, nothing underlined' (Invoke-Run @{}) $false 'timed out'
    Check-Run 'accept-each, all accepted' (Invoke-Run @{} -marked 'teh', 'Their', 'recieved') $true
    Check-Run 'accept-each, an extra underline' (Invoke-Run @{} -marked 'teh', 'Their', 'recieved', 'sorted') $false 'unexpected underlines: sorted'
    Check-Run 'duplicates, second accepted' (Invoke-Run @{ Scenario = 'duplicates' } -marked 'teh', 'teh') $true
    Check-Run 'typing, all underlined' (Invoke-Run @{ Scenario = 'typing' } -marked 'recieved', 'teh', 'Their are', 'wich') $true
    Check-Run 'email, problems after the typing' (Invoke-Run @{ Scenario = 'email' } -marked "robotsss in our lab at King's Cross?", 'teh slides') $false "'teh' is not underlined before the delete test"
    foreach ($s in 'ignore-all', 'rephrase', 'proofread-ignore-all', 'badge-drag') {
        Check-Run "$s, nothing underlined" (Invoke-Run @{ Scenario = $s }) $false 'timed out'
    }
    # These give up with a plain return after noting the problem.
    Check-Run 'badge-drag, no badge' (Invoke-Run @{ Scenario = 'badge-drag' } 'Issues(3)') $false 'no badge on screen'
    foreach ($s in 'rephrase', 'proofread-ignore-all') {
        Check-Run "$s, no badge" (Invoke-Run @{ Scenario = $s } 'Issues(3)' 'teh', 'Their', 'recieved') $false 'no badge to right-click'
    }
    # chrome-long brings its scenario with it; asking for it by name is fine too.
    foreach ($p in @{ Target = 'chrome-long' }, @{ Target = 'chrome-long+flaky'; Scenario = 'long' }) {
        Check-Run "$($p.Target) $($p.Scenario)" (Invoke-Run $p) $true
    }
    Check-Run 'chrome-long, a problem' (Invoke-Run @{ Target = 'chrome-long' } -longProblem 'a key was slow') $false 'a key was slow'
    # Refused before anything is opened.
    foreach ($target in 'wpf', 'chrome-gmail+flaky') {
        $run = Invoke-Run @{ Target = $target; Scenario = 'long' }
        Check "long on $target is refused" ($run.exit -eq 1 -and $run.thrown -like '*-Scenario long needs -Target chrome-long*' -and -not $run.opened.Count) "exit=$($run.exit) thrown='$($run.thrown)' opened: $($run.opened)"
    }
    $run = Invoke-Run @{ Exe = (Join-Path $work 'missing.exe') }
    Check-Run 'missing OpenProof' $run $false 'no OpenProof at'
    Check 'missing OpenProof opens nothing' (-not $run.opened.Count) "$($run.opened)"
    $run = Invoke-Run @{ Target = 'chrome-textarea' } -chromeThere $false
    Check-Run 'missing Chrome' $run $false 'no Chrome at'
    Check 'missing Chrome opens nothing' (-not $run.opened.Count) "$($run.opened)"
} finally {
    $env:TEMP = $savedTemp
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host "$failed failed"; exit 1 }
Write-Host 'all passed'
