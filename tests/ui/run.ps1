<#
UI robustness test: drives OpenProof the way a person does, with the mouse,
in a real text box, and measures what they would notice.

  1. Starts a scripted stand-in model (fake-llm.ps1) with a realistic delay,
     OpenProof with its own settings folder, and a text box holding a draft
     with known mistakes (Chrome textarea, Chrome contenteditable or WPF).
  2. Waits for the underlines, then for each mistake: hovers it, waits for
     the card, clicks Accept and times how long until the text box really
     changes and the underline goes, noting any flicker (the badge going
     back to "checking", other underlines vanishing and coming back).
  3. Checks the final text exactly, and writes result.json, events.jsonl,
     screenshots and OpenProof's log to -Out.

It sends real mouse and keyboard input: run it on a desktop nobody is
using (the cloud test VM), never on your own.
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Out,
    [ValidateSet('chrome-textarea', 'chrome-editable', 'wpf')][string]$Target = 'chrome-textarea',
    [ValidateSet('accept-each', 'accept-while-busy', 'type-then-accept', 'chunk-accept', 'duplicates')][string]$Scenario = 'accept-each',
    [int]$DelayMs = 1500,
    [int]$TimeoutSec = 90
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices;
public class UiTest {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  public static void Click(int x, int y) { SetCursorPos(x, y); System.Threading.Thread.Sleep(60); mouse_event(2, 0, 0, 0, UIntPtr.Zero); mouse_event(4, 0, 0, 0, UIntPtr.Zero); }
}
'@
[UiTest]::SetProcessDPIAware() | Out-Null
New-Item -ItemType Directory -Force $Out, (Join-Path $Out 'shots') | Out-Null
$clock = [Diagnostics.Stopwatch]::StartNew()
$eventsFile = Join-Path $Out 'events.jsonl'
function Note([string]$what, $data = $null) {
    $line = @{ t = $clock.ElapsedMilliseconds; what = $what; data = $data } | ConvertTo-Json -Compress -Depth 6
    Add-Content $eventsFile $line
    Write-Host "[$($clock.ElapsedMilliseconds) ms] $what $(if ($data) { $data | ConvertTo-Json -Compress -Depth 4 })"
}
$shotN = 0
function Shot([string]$name) {
    $script:shotN++
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path $Out ('shots\{0:00}-{1}.png' -f $script:shotN, $name)), [Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}

# --- The draft and what accepting each suggestion should do ----------------
$draft = "Hi Sam, I recieved teh report yesterday. Of course we can meet on Friday. Their going to send the slides later. The thing we talked about is sorted."
$rules = @{
    delayMs = $DelayMs
    fix = @{ 'recieved' = 'received'; 'teh' = 'the'; 'Their' = "They're"; 'tomorow' = 'tomorrow'; 'wich' = 'which' }
    # A comma-only "rewrite" must never become a suggestion; a real one must.
    polish = @{ 'Of course we can meet' = 'Of course, we can meet on Friday.'; 'The thing we talked about' = 'The thing we discussed is sorted now.' }
}
# (underlined text, its replacement), in the order they are accepted.
$steps = @(
    @('teh', 'the'),
    @('Their', "They're"),
    @('recieved', 'received'),
    @('The thing we talked about is sorted.', 'The thing we discussed is sorted now.')
)

if ($Scenario -eq 'duplicates') {
    # The same mistake twice: accepting the second must not fix the first.
    $draft = "I saw teh cat at noon. Then teh dog barked at it."
    $rules.polish = @{}
    $steps = @(, @('teh', 'the', 1))
}
if ($Scenario -eq 'accept-while-busy') {
    # A longer draft: accept the first fix while the rest is still checking.
    $draft = $draft + " We should look at the numbers again before the call. I will bring the printed copies with me. Let me know if anything else comes up. Thanks again for all your help this week."
}

$work = Join-Path $env:TEMP ('openproof-ui-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$home_ = Join-Path $work 'home'
New-Item -ItemType Directory -Force $home_ | Out-Null
$rulesFile = Join-Path $work 'rules.json'
$rules | ConvertTo-Json -Depth 4 | Set-Content $rulesFile -Encoding UTF8
$port = Get-Random -Minimum 39000 -Maximum 39900
@"
auto_check = true
hotkey = "Ctrl+Alt+Shift+F9"
clarity = true
suggestions = "helpful"
highlighting = "$(if ($Scenario -eq 'chunk-accept') { 'chunk' } else { 'word' })"
app = []

[llm]
mode = "remote"
endpoint = "http://127.0.0.1:$port/v1"
remote_model = "fake"
api_key_env = ""
offline_fallback = false
"@ | Set-Content (Join-Path $home_ 'config.toml') -Encoding ASCII
$cardFile = Join-Path $work 'card.json'

$started = @()
$result = [ordered]@{ target = $Target; scenario = $Scenario; delayMs = $DelayMs; pass = $false; steps = @(); problems = @() }
function Problem([string]$m) { $script:result.problems += $m; Note 'PROBLEM' $m }

try {
    $fake = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'fake-llm.ps1'), '-Port', $port, '-Rules', $rulesFile, '-Log', (Join-Path $Out 'model-requests.jsonl') -WindowStyle Hidden -PassThru
    $started += $fake

    # --- The text box --------------------------------------------------------
    $chromeProfile = Join-Path $work 'chrome'
    if ($Target -like 'chrome-*') {
        $kind = if ($Target -eq 'chrome-textarea') { 'textarea' } else { 'editable' }
        $url = ([Uri](Join-Path $PSScriptRoot 'page.html')).AbsoluteUri + "?kind=$kind&text=" + [Uri]::EscapeDataString($draft)
        $chrome = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
        $b = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
        $box = Start-Process $chrome -ArgumentList "--user-data-dir=`"$chromeProfile`"", '--no-first-run', '--no-default-browser-check', '--disable-features=Translate', "--window-position=0,0", "--window-size=$([Math]::Min(1100, $b.Width)),$([Math]::Min(700, $b.Height))", '--new-window', "`"$url`"" -PassThru
        $started += $box
        function Read-Text {
            $w = Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -like 'OPT|*' } | Select-Object -First 1
            if (-not $w) { return $null }
            ($w.MainWindowTitle -replace '^OPT\|', '' -replace ' - Google Chrome$', '').Replace('\n', "`n")
        }
        function Box-Window { (Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -like 'OPT|*' } | Select-Object -First 1) }
    } else {
        $dump = Join-Path $work 'box.txt'
        $wpf = Join-Path $work 'box.ps1'
        @"
Add-Type 'using System; using System.Runtime.InteropServices; public class Dpi { [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr c); }'
[Dpi]::SetProcessDpiAwarenessContext([IntPtr]-4) | Out-Null
Add-Type -AssemblyName PresentationFramework
`$w = New-Object Windows.Window
`$w.Title = 'OPT|wpf'; `$w.Width = 900; `$w.Height = 400; `$w.WindowStartupLocation = 'Manual'; `$w.Left = 20; `$w.Top = 20
`$t = New-Object Windows.Controls.TextBox
`$t.AcceptsReturn = `$true; `$t.FontSize = 18; `$t.TextWrapping = 'Wrap'; `$t.VerticalScrollBarVisibility = 'Auto'
`$t.Text = '$($draft.Replace("'", "''"))'
`$w.Content = `$t
`$timer = New-Object Windows.Threading.DispatcherTimer
`$timer.Interval = [TimeSpan]::FromMilliseconds(50)
`$timer.Add_Tick({ [IO.File]::WriteAllText('$dump', `$t.Text) })
`$timer.Start()
`$w.Add_ContentRendered({ `$w.Activate(); `$t.Focus() | Out-Null; `$t.CaretIndex = `$t.Text.Length })
`$w.ShowDialog() | Out-Null
"@ | Set-Content $wpf -Encoding UTF8
        $box = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-WindowStyle', 'Hidden', '-File', $wpf -PassThru
        $started += $box
        function Read-Text { if (Test-Path $dump) { try { [IO.File]::ReadAllText($dump) } catch { $null } } }
        function Box-Window { Get-Process powershell -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq 'OPT|wpf' } | Select-Object -First 1 }
    }
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Box-Window) -or $null -eq (Read-Text)) { if ((Get-Date) -gt $deadline) { throw 'the text box did not open' }; Start-Sleep -Milliseconds 200 }
    Start-Sleep -Milliseconds 800
    if ((Read-Text) -ne $draft) { throw "the text box holds '$(Read-Text)', not the draft" }
    Note 'box ready'

    # --- OpenProof -----------------------------------------------------------
    $env:OPENPROOF_HOME = $home_
    $env:OPENPROOF_ACCEPT_INJECTED = '1'
    $env:OPENPROOF_CARD_DEBUG_FILE = $cardFile
    $app = Start-Process $Exe -PassThru
    $started += $app
    Remove-Item Env:\OPENPROOF_HOME, Env:\OPENPROOF_ACCEPT_INJECTED, Env:\OPENPROOF_CARD_DEBUG_FILE
    $portFile = Join-Path $home_ 'api-port.txt'
    $deadline = (Get-Date).AddSeconds(20)
    while ($true) {
        if (Test-Path $portFile) {
            $api = "http://127.0.0.1:$((Get-Content $portFile).Trim())"
            try { Invoke-RestMethod "$api/health" -TimeoutSec 2 | Out-Null; break } catch { }
        }
        if ((Get-Date) -gt $deadline) { throw 'openproof did not start' }
        Start-Sleep -Milliseconds 200
    }
    Note 'openproof ready'

    # Sampling: every wait below records each change in the badge and underlines.
    $script:lastSeen = ''
    function Sample {
        $s = try { Invoke-RestMethod "$api/v1/status" -TimeoutSec 3 } catch { $null }
        $u = try { @(Invoke-RestMethod "$api/v1/underlines" -TimeoutSec 3) } catch { @() }
        $u = @($u | Where-Object { $_.original })
        $key = "$($s.badge)|" + (($u | ForEach-Object { $_.original }) -join '|')
        if ($key -ne $script:lastSeen) {
            $script:lastSeen = $key
            Note 'screen' @{ badge = "$($s.badge)"; underlines = @($u | ForEach-Object { $_.original }) }
        }
        [pscustomobject]@{ badge = "$($s.badge)"; underlines = $u; at = $clock.ElapsedMilliseconds }
    }
    function Wait-For([scriptblock]$cond, [int]$ms, [string]$what) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt $ms) {
            $s = Sample
            if (& $cond $s) { return $sw.ElapsedMilliseconds }
            Start-Sleep -Milliseconds 40
        }
        throw "timed out after $ms ms waiting for $what"
    }
    # Rests the mouse on an underline until its card shows (after ~0.2 s);
    # returns where the card's Accept button is.
    function Open-Card($mark, [string]$shotName) {
        $rect = $mark.rects[0]
        Remove-Item $cardFile -ErrorAction SilentlyContinue
        $card = $null
        foreach ($try in 1..4) {
            [UiTest]::SetCursorPos([int](($rect[0] + $rect[2]) / 2) + $try, [int]$rect[3] - 3) | Out-Null
            $sw = [Diagnostics.Stopwatch]::StartNew()
            while ($sw.ElapsedMilliseconds -lt 2500 -and -not $card) {
                if (Test-Path $cardFile) { try { $card = Get-Content $cardFile -Raw | ConvertFrom-Json } catch { } }
                Start-Sleep -Milliseconds 50
            }
            if ($card) { break }
        }
        if (-not $card) { throw "no card appeared over '$($mark.original)'" }
        Start-Sleep -Milliseconds 250
        Shot $shotName
        $card
    }
    function Assert-BoxInFront {
        $w = Box-Window
        $fgPid = 0; [UiTest]::GetWindowThreadProcessId([UiTest]::GetForegroundWindow(), [ref]$fgPid) | Out-Null
        $owner = Get-Process -Id $fgPid -ErrorAction SilentlyContinue
        if (-not $w -or ($owner.ProcessName -ne $w.ProcessName)) { throw "the text box is not in front ($($owner.ProcessName) is)" }
    }

    # Focus the box the way a person does: close any shell flyout, then click
    # into the box below its text (the caret goes to the end).
    [Windows.Forms.SendKeys]::SendWait('{ESC}')
    Start-Sleep -Milliseconds 300
    $w = Box-Window
    $wr = New-Object UiTest+RECT
    [UiTest]::GetWindowRect($w.MainWindowHandle, [ref]$wr) | Out-Null
    [UiTest]::Click([int]($wr.Left + ($wr.Right - $wr.Left) * 0.85), [int]($wr.Top + ($wr.Bottom - $wr.Top) * 0.45))
    Start-Sleep -Milliseconds 400
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $focused = [Windows.Automation.AutomationElement]::FocusedElement
    Note 'focused element' @{ type = $focused.Current.ControlType.ProgrammaticName; rect = "$($focused.Current.BoundingRectangle)" }
    Assert-BoxInFront

    $expectN = $steps.Count
    $ms = Wait-For { param($s) $s.underlines.Count -ge 1 } ($TimeoutSec * 1000) 'the first underline'
    $result.firstUnderlineMs = $ms
    if ($Scenario -notin 'accept-while-busy', 'chunk-accept') {
        $ms2 = Wait-For { param($s) $s.underlines.Count -ge $expectN } ($TimeoutSec * 1000) "$expectN underlines"
        $result.allUnderlinesMs = $ms + $ms2
    }
    Shot 'underlined'
    $s = Sample
    $extra = @($s.underlines | Where-Object { $o = $_.original; -not ($steps | Where-Object { $_[0] -eq $o }) })
    if ($extra -and $Scenario -ne 'chunk-accept') { Problem "unexpected underlines: $(($extra | ForEach-Object { $_.original }) -join ' | ')" }

    if ($Scenario -eq 'type-then-accept') {
        # Keep typing at the end while the first checks are still coming in.
        Assert-BoxInFront
        [Windows.Forms.SendKeys]::SendWait(' Let me know wich day suits.')
        $steps = @(, @('wich', 'which')) + $steps
        Note 'typed a new sentence'
    }

    if ($Scenario -eq 'chunk-accept') {
        # Passage marks: let the whole-passage proofread land, then accept
        # each passage until none is left.
        Start-Sleep -Seconds 8
        Shot 'passages'
        foreach ($round in 1..4) {
            $m = @((Sample).underlines) | Select-Object -First 1
            if (-not $m) { break }
            Assert-BoxInFront
            $card = Open-Card $m "passage-$round"
            $before = Read-Text
            [UiTest]::Click([int]$card.accept[0], [int]$card.accept[1])
            Note 'clicked Accept on a passage' @{ original = $m.original }
            $stepResult = [ordered]@{ original = $m.original }
            try { $stepResult.textChangedMs = Wait-For { param($s) (Read-Text) -ne $before } 20000 'the passage to change' }
            catch { Problem "accepting the passage never changed the text" }
            Start-Sleep -Milliseconds 2500
            $stepResult.after = Read-Text
            $result.steps += [pscustomobject]$stepResult
            Note 'passage done' $stepResult
        }
        $steps = @()
    }

    $expected = Read-Text
    foreach ($step in $steps) {
        $orig, $repl, $nth = $step
        if ($null -eq $nth) { $nth = 0 }
        $stepResult = [ordered]@{ original = $orig; replacement = $repl }
        Assert-BoxInFront
        $mark = $null
        Wait-For { param($s) $script:mark = @($s.underlines | Where-Object { $_.original -eq $orig } | Sort-Object { $_.rects[0][1] }, { $_.rects[0][0] })[$nth]; $null -ne $script:mark } ($TimeoutSec * 1000) "an underline on '$orig' (#$nth)" | Out-Null
        $card = Open-Card $mark "card-$($repl -replace '[^\w]', '')"
        $before = Read-Text
        $at = -1; foreach ($i in 0..$nth) { $at = $before.IndexOf($orig, $at + 1) }
        $expected = $before.Substring(0, $at) + $repl + $before.Substring($at + $orig.Length)
        $visibleAtClick = @((Sample).underlines | ForEach-Object { $_.original })
        $clickAt = $clock.ElapsedMilliseconds
        [UiTest]::Click([int]$card.accept[0], [int]$card.accept[1])
        Note 'clicked Accept' @{ original = $orig; card = $card.category }
        $stepResult.cardCategory = $card.category
        # The text box changes...
        try {
            $stepResult.textChangedMs = Wait-For { param($s) (Read-Text) -ne $before } 20000 "the text to change after accepting '$orig'"
        } catch { Problem "accepting '$orig' never changed the text"; $stepResult.textChangedMs = $null }
        Start-Sleep -Milliseconds 300
        $now = Read-Text
        $stepResult.textOk = ($now -eq $expected)
        if (-not $stepResult.textOk) { Problem "after accepting '$orig' the text is '$now', expected '$expected'" }
        # ...and its underline goes, the others stay where they are.
        # (Those already on screen when Accept was clicked.)
        $remaining = @($steps | Select-Object -Skip ([array]::IndexOf($steps, $step) + 1) | ForEach-Object { $_[0] } | Where-Object { $visibleAtClick -contains $_ })
        $sameLeft = @($visibleAtClick | Where-Object { $_ -eq $orig }).Count - 1
        $flicker = @()
        try {
            $stepResult.settledMs = Wait-For {
                param($s)
                $have = @($s.underlines | ForEach-Object { $_.original })
                if ($s.badge -like 'Checking*') { $script:flicker += "checking@$($s.at)" }
                $missing = @($remaining | Where-Object { $have -notcontains $_ })
                if ($missing) { $script:flicker += "missing:$($missing -join ',')@$($s.at)" }
                (@($have | Where-Object { $_ -eq $orig }).Count -le $sameLeft) -and -not $missing
            } 20000 "the underline on '$orig' to go"
        } catch { Problem "the underline on '$orig' did not go (or others vanished) within 20 s" }
        # Watch a little longer for a late reload.
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 2500) {
            $s = Sample
            $have = @($s.underlines | ForEach-Object { $_.original })
            if (@($have | Where-Object { $_ -eq $orig }).Count -gt $sameLeft) { $flicker += "reappeared@$($s.at)" }
            if ($s.badge -like 'Checking*') { $flicker += "checking@$($s.at)" }
            Start-Sleep -Milliseconds 60
        }
        $stepResult.flicker = @($flicker | Select-Object -Unique)
        $stepResult.clickToSettledMs = $clock.ElapsedMilliseconds - $clickAt - 2500
        $result.steps += [pscustomobject]$stepResult
        Note 'step done' $stepResult
    }
    Shot 'done'
    $final = Read-Text
    $result.finalText = $final
    $want = $draft
    foreach ($step in $steps) { $want = $want.Replace($step[0], $step[1]) }
    if ($Scenario -eq 'duplicates') { $want = "I saw teh cat at noon. Then the dog barked at it." }
    if ($Scenario -eq 'type-then-accept') { $want = $want + ' Let me know which day suits.' }
    $result.expectedText = $want
    if ($Scenario -eq 'chunk-accept') {
        foreach ($bad in 'recieved', 'teh ', 'Their going') { if ($final.Contains($bad)) { Problem "'$bad' is still in the text" } }
        if (@((Sample).underlines).Count) { Problem 'passages are still marked after accepting them all' }
    } elseif ($final -ne $want) { Problem "final text differs" }
    $result.pass = ($result.problems.Count -eq 0)
} catch {
    Problem "$_"
    try { Shot 'failure' } catch { }
} finally {
    foreach ($p in @(Get-Process openproof -ErrorAction SilentlyContinue)) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    foreach ($p in $started) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
    Get-CimInstance Win32_Process -Filter "Name='chrome.exe'" -ErrorAction SilentlyContinue | Where-Object { $_.CommandLine -like "*$chromeProfile*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 500
    $log = Join-Path $home_ 'logs\openproof.log'
    if (Test-Path $log) { Copy-Item $log (Join-Path $Out 'openproof.log') }
    $result | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $Out 'result.json') -Encoding UTF8
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    Write-Host "UI TEST $Target/$Scenario : $(if ($result.pass) { 'PASS' } else { 'FAIL' })"
}
