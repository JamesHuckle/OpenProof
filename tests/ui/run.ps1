<#
UI robustness test: drives OpenProof the way a person does, with the mouse,
in a real text box, and measures what they would notice.

  1. Starts a scripted stand-in model (fake-llm.ps1) with a realistic delay,
     OpenProof with its own settings folder, and a text box holding a draft
     with known mistakes (Chrome textarea, Chrome contenteditable, a
     Gmail-style reply box in a long thread, or WPF).
  2. Waits for the underlines, then for each mistake: right-clicks it, waits
     for the card, clicks Accept and times how long until the text box really
     changes and the underline goes, noting any flicker (the badge going
     back to "checking", other underlines vanishing and coming back).
  3. Checks the final text exactly, and writes result.json, events.jsonl,
     screenshots and OpenProof's log to -Out. Exits 0 only on PASS.

It sends real mouse and keyboard input: run it on a desktop nobody is
using (the cloud test VM), never on your own.
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Out,
    # Add "+flaky" to make OpenProof see the field the way Chrome has at its
    # worst (character offsets off by one, selections never reported), so
    # Accept must use its fallbacks.
    [ValidatePattern('^(chrome-textarea|chrome-editable|chrome-gmail|chrome-gmail-pasted|chrome-long|wpf)(\+flaky)?$')][string]$Target = 'chrome-textarea',
    [ValidateSet('accept-each', 'accept-while-busy', 'type-then-accept', 'chunk-accept', 'duplicates', 'accept-all', 'typing', 'email', 'ignore-all', 'rephrase', 'proofread-ignore-all', 'badge-drag', 'long')][string]$Scenario = 'accept-each',
    [int]$DelayMs = 1500,
    # gemini: the real hosted model, set up as James runs it; the key comes
    # from the environment variable named by -KeyEnv (never from a file).
    [ValidateSet('fake', 'gemini')][string]$Model = 'fake',
    [string]$KeyEnv = 'OPENPROOF_TEST_KEY',
    [int]$TimeoutSec = 90
)
$ErrorActionPreference = 'Stop'
$Flaky = $Target.EndsWith('+flaky')
$Target = $Target -replace '\+flaky$', ''
if ($Scenario -eq 'long' -and $Target -ne 'chrome-long') { throw "-Scenario long needs -Target chrome-long, not $Target" }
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
  public static void RightClick(int x, int y) { SetCursorPos(x, y); System.Threading.Thread.Sleep(60); mouse_event(8, 0, 0, 0, UIntPtr.Zero); mouse_event(16, 0, 0, 0, UIntPtr.Zero); }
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
    fix = @{ 'recieved' = 'received'; 'teh' = 'the'; 'Their' = "They're"; 'tomorow' = 'tomorrow'; 'wich' = 'which'; 'agian' = 'again' }
    # Wording rewrites the model would offer if asked: OpenProof flags mistakes
    # only, so neither may become an underline.
    clarity = @{ 'Of course we can meet' = 'Of course, we can meet on Friday.'; 'The thing we talked about' = 'The thing we discussed is sorted now.' }
    # How the model rephrases a passage when asked to (a right-click on the badge).
    rephrase = @{ 'The thing we talked about is sorted.' = 'What we discussed is all sorted now.' }
}
# (underlined text, its replacement), in the order they are accepted.
$steps = @(
    @('teh', 'the'),
    @('Their', "They're"),
    @('recieved', 'received')
)

if ($Target -eq 'chrome-gmail-pasted' -and $Scenario -eq 'accept-each') {
    # James's Gmail draft of 2026-10-24 as Gmail holds it (pasted paragraphs,
    # curly and straight apostrophes), with mistakes after the first
    # paragraph, where Chrome's character offsets used to drift. Other
    # scenarios keep their own drafts, laid out the same way.
    $q = [char]0x2019
    $draft = "Thanks for the intro, Rohin.`n`nAnkush and Rajan, it${q}s a plesure. I'm looking forward to chatting and learning more about what your working on. Please let me know a few times that work for you to connect, or feel free to send over a calender link.`n`nBest regards,`n`nJames"
    $rules.fix = @{ 'plesure' = 'pleasure'; 'your working' = "you're working"; 'calender' = 'calendar' }
    $rules.clarity = @{}
    $steps = @(@('calender', 'calendar'), @('your', "you're"), @('plesure', 'pleasure'))
}
if ($Scenario -eq 'duplicates') {
    # The same mistake twice: accepting the second must not fix the first.
    $draft = "I saw teh cat at noon. Then teh dog barked at it."
    $rules.clarity = @{}
    $steps = @(, @('teh', 'the', 1))
}
if ($Scenario -in 'accept-all', 'typing') {
    # A real email: accept whatever the model suggests (accept-all), or type
    # it at a person's pace and time each sentence's underlines (typing).
    $draft = "Hi Sam, thanks for sending the report over. I recieved it yesterday and had a quick look at teh numbers. Their are a few figures I want to check with you before Friday. Could you let me know wich version is the latest one? Of course we can still meet on Thursday if that suits you better."
    $rules.fix['Their are'] = 'There are'
    $mistakes = @('recieved', 'teh ', 'Their are', 'wich')
    $steps = @()
}
if ($Scenario -eq 'email') {
    # James's reply from 2026-10-24, typed into the Gmail-style box. Gemini
    # turns the "?" after "robotsss" into "." while fixing the word, which
    # used to make OpenProof drop the whole fix. The P.S. line is for the
    # delete test: its underline must go as soon as the word is deleted.
    $draft = "Thanks for the intro, Rohin!`n`nGreat to meet you, Chris.`n`nIf you want to learn more about the capabilities of state-of-the-art humanoids in London, you are more than welcome to meet our robotsss in our lab at King's Cross? A video call also works if that's easier.`n`nBest,`nJames`n`nP.S. I have attached teh slides from the demo."
    $rules.fix['robotsss in our lab at King''s Cross?'] = "robots in our lab at King's Cross."
    $mistakes = @('robotsss', 'teh')
    $steps = @()
}
$typed = $null
if ($Target -eq 'chrome-long') {
    # A long document (see page.html), which brings its own text.
    $Scenario = 'long'
    $draft = ''
    $rules.fix = @{ 'recieved' = 'received'; 'recieve' = 'receive'; 'wich' = 'which'; 'agian' = 'again'; 'seperate' = 'separate'; 'teh' = 'the' }
    $rules.clarity = @{}
    $steps = @(@('recieved', 'received'), @('recieve', 'receive'), @('wich', 'which'), @('agian', 'again'))
}
if ($Scenario -in 'typing', 'email') { $typed = $draft; $draft = '' }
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
$llm = if ($Model -eq 'gemini') {
    @('endpoint = "https://generativelanguage.googleapis.com/v1beta/openai"', 'remote_model = "gemini-flash-latest"', 'reasoning_effort = "low"', "api_key_env = `"$KeyEnv`"") -join "`n"
} else {
    @("endpoint = `"http://127.0.0.1:$port/v1`"", 'remote_model = "fake"', 'api_key_env = ""', 'reasoning_effort = ""') -join "`n"
}
@"
auto_check = true
hotkey = "Ctrl+Alt+Shift+F9"
show_fixes = "right_click"
clarity = true
highlighting = "$(if ($Scenario -eq 'chunk-accept') { 'chunk' } else { 'word' })"
$(if ($Target -like 'chrome-gmail*') { "[[app]]`nprocess = `"chrome`"`ntitle_contains = `"Gmail`"`nstyle = `"Professional email. Clear, warm and concise.`"`n" } else { 'app = []' })

[llm]
mode = "remote"
$llm
"@ | Set-Content (Join-Path $home_ 'config.toml') -Encoding ASCII
$cardFile = Join-Path $work 'card.json'
$chromeProfile = Join-Path $work 'chrome'
$chrome = 'C:\Program Files\Google\Chrome\Application\chrome.exe'

$started = @()
$result = [ordered]@{ target = $Target; flaky = $Flaky; scenario = $Scenario; model = $Model; delayMs = $DelayMs; pass = $false; steps = @(); problems = @() }
function Problem([string]$m) { $script:result.problems += $m; Note 'PROBLEM' $m }

try {
    if ($Model -eq 'gemini' -and -not [Environment]::GetEnvironmentVariable($KeyEnv)) { throw "no API key in `$env:$KeyEnv" }
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf) -and -not (Get-Command $Exe -CommandType Application -ErrorAction SilentlyContinue)) { throw "no OpenProof at $Exe" }
    if ($Target -like 'chrome-*' -and -not (Test-Path -LiteralPath $chrome -PathType Leaf)) { throw "no Chrome at $chrome" }
    if ($Model -eq 'fake') { $fake = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'fake-llm.ps1'), '-Port', $port, '-Rules', $rulesFile, '-Log', (Join-Path $Out 'model-requests.jsonl') -WindowStyle Hidden -PassThru
    $started += $fake }

    # --- The text box --------------------------------------------------------
    if ($Target -like 'chrome-*') {
        $kind = @{ 'chrome-textarea' = 'textarea'; 'chrome-editable' = 'editable'; 'chrome-gmail' = 'gmail'; 'chrome-gmail-pasted' = 'gmail-pasted'; 'chrome-long' = 'long' }[$Target]
        $url = ([Uri](Join-Path $PSScriptRoot 'page.html')).AbsoluteUri + "?kind=$kind&text=" + [Uri]::EscapeDataString($draft)
        $b = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
        $box = Start-Process $chrome -ArgumentList "--user-data-dir=`"$chromeProfile`"", '--no-first-run', '--no-default-browser-check', '--disable-features=Translate', "--window-position=0,0", "--window-size=$([Math]::Min(1100, $b.Width)),$([Math]::Min(700, $b.Height))", '--new-window', "`"$url`"" -PassThru
        $started += $box
        function Read-Text {
            $w = Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -like 'OPT|*' } | Select-Object -First 1
            if (-not $w) { return $null }
            ($w.MainWindowTitle -replace '^OPT\|', '' -replace ' - Google Chrome$', '' -replace ' - Gmail$', '').Replace('\n', "`n")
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
    if ($draft -and (Read-Text) -ne $draft) { throw "the text box holds '$(Read-Text)', not the draft" }
    Note 'box ready'

    # --- OpenProof -----------------------------------------------------------
    $env:OPENPROOF_HOME = $home_
    $env:OPENPROOF_ACCEPT_INJECTED = '1'
    $env:OPENPROOF_CARD_DEBUG_FILE = $cardFile
    $env:OPENPROOF_TRACE_FILE = Join-Path $Out 'model-calls.jsonl'
    if ($Flaky) { $env:OPENPROOF_TEST_FLAKY_UIA = '1' }
    $app = Start-Process $Exe -PassThru
    $started += $app
    Remove-Item Env:\OPENPROOF_HOME, Env:\OPENPROOF_ACCEPT_INJECTED, Env:\OPENPROOF_CARD_DEBUG_FILE, Env:\OPENPROOF_TRACE_FILE, Env:\OPENPROOF_TEST_FLAKY_UIA -ErrorAction SilentlyContinue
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
    # Right-clicks an underline until its card shows; returns where the
    # card's Accept (and Ignore all) buttons are.
    function Open-Card($mark, [string]$shotName) {
        $rect = $mark.rects[0]
        Remove-Item $cardFile -ErrorAction SilentlyContinue
        $card = $null
        foreach ($try in 1..4) {
            [UiTest]::RightClick([int](($rect[0] + $rect[2]) / 2) + $try, [int]$rect[3] - 3)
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
    # Waits until checking is over: no "checking" badge and the same
    # underlines for 3 s. Returns ms from now until the last change.
    function Wait-Settled([int]$ms) {
        $sw = [Diagnostics.Stopwatch]::StartNew(); $key = $null; $since = 0
        while ($sw.ElapsedMilliseconds -lt $ms) {
            $s = Sample
            $k = "$($s.badge)|" + (@($s.underlines | ForEach-Object { $_.original }) -join '|')
            if ($k -ne $key) { $key = $k; $since = $sw.ElapsedMilliseconds }
            if ($s.badge -notlike 'Checking*' -and $sw.ElapsedMilliseconds - $since -ge 3000) { return $since }
            Start-Sleep -Milliseconds 80
        }
        throw "checking did not settle within $ms ms"
    }
    # Accepts whatever is underlined, top to bottom, until nothing is.
    function Run-AcceptAll {
        $script:result.settledMs = $script:result.firstUnderlineMs + (Wait-Settled 60000)
        Shot 'settled'
        $script:result.suggested = @((Sample).underlines | ForEach-Object { $_.original })
        Note 'suggestions' @{ n = $script:result.suggested.Count; them = $script:result.suggested }
        foreach ($round in 1..15) {
            $marks = @((Sample).underlines | Sort-Object { $_.rects[0][1] }, { $_.rects[0][0] })
            if (-not $marks) { break }
            $m = $marks[0]
            Assert-BoxInFront
            $card = Open-Card $m "card-$round"
            $before = Read-Text
            [UiTest]::Click([int]$card.accept[0], [int]$card.accept[1])
            $step = [ordered]@{ original = $m.original; category = $card.category }
            try { $step.textChangedMs = Wait-For { param($s) (Read-Text) -ne $before } 20000 'the text to change' }
            catch { Problem "accepting '$($m.original)' never changed the text"; $step.textChangedMs = $null }
            # Anything left re-checks; the next card should not wait long.
            try { $step.settledMs = Wait-Settled 30000 } catch { Problem "no settling after accepting '$($m.original)'" }
            $step.after = Read-Text
            $step.stillMarked = [bool](@((Sample).underlines | Where-Object { $_.original -eq $m.original }).Count)
            $script:result.steps += [pscustomobject]$step
            Note 'accepted' $step
        }
    }
    # Types the draft at a person's pace and notes, for each finished
    # sentence, how long until its mistakes are underlined.
    function Run-Typing {
        $watch = @{}
        foreach ($w in $mistakes) { $watch[$w.Trim() -replace ' .*$', ''] = $null }
        $ends = @{}
        $look = {
            $s = Sample
            foreach ($w in @($watch.Keys)) {
                if (-not $watch[$w] -and ($s.underlines | Where-Object { $_.original -like "*$w*" })) { $watch[$w] = $clock.ElapsedMilliseconds }
            }
        }
        $chars = $typed.ToCharArray()
        for ($i = 0; $i -lt $chars.Count; $i++) {
            if ($i % 20 -eq 0) { Assert-BoxInFront }
            $c = [string]$chars[$i]
            [Windows.Forms.SendKeys]::SendWait($(if ($c -eq "`n") { '{ENTER}' } elseif ('+^%~(){}[]'.Contains($c)) { "{$c}" } else { $c }))
            if ('.?!'.Contains($c)) { $ends[$i] = $clock.ElapsedMilliseconds }
            if ($i % 4 -eq 0) { & $look }
            Start-Sleep -Milliseconds 45   # with SendWait, about 6-8 characters a second
        }
        $doneTyping = $clock.ElapsedMilliseconds
        $deadline = $doneTyping + 60000
        while (@($watch.Values | Where-Object { -not $_ }).Count -and $clock.ElapsedMilliseconds -lt $deadline) {
            & $look
            Start-Sleep -Milliseconds 80
        }
        Shot 'typed'
        # Each mistake: from the end of its sentence to its underline.
        foreach ($w in @($watch.Keys)) {
            $at = $typed.IndexOf($w)
            $end = $ends.Keys | Where-Object { $_ -ge $at } | Sort-Object | Select-Object -First 1
            $sentenceAt = if ($null -ne $end) { $ends[$end] } else { $doneTyping }
            $script:result.steps += [pscustomobject]@{
                mistake = $w; sentenceEndMs = $sentenceAt; underlinedMs = $watch[$w]
                afterSentenceMs = $(if ($watch[$w]) { $watch[$w] - $sentenceAt } else { $null })
                afterTypingMs = $(if ($watch[$w]) { $watch[$w] - $doneTyping } else { $null })
            }
            if (-not $watch[$w]) { Problem "'$w' was never underlined" }
        }
        $script:result.typingMs = $doneTyping
        try { $script:result.settledAfterTypingMs = Wait-Settled 60000 } catch { Problem "$_" }
        $script:result.finalText = Read-Text
    }
    # James's email: "robotsss" must be underlined and fixed with its "?"
    # kept; the right-click must open the card, not Chrome's menu; deleting
    # a flagged word must take its underline away at once.
    function Run-Email {
        Run-Typing
        $marks = @((Sample).underlines)
        $robots = $marks | Where-Object { $_.original -like '*robotsss*' } | Select-Object -First 1
        if ($robots) {
            Assert-BoxInFront
            $card = Open-Card $robots 'card-robots'
            $before = Read-Text
            [UiTest]::Click([int]$card.accept[0], [int]$card.accept[1])
            try { Wait-For { param($s) (Read-Text) -ne $before } 20000 'the text to change' | Out-Null } catch { Problem 'accepting robotsss never changed the text' }
            Start-Sleep -Milliseconds 400
            $now = Read-Text
            $script:result.afterAccept = $now
            if (-not $now.Contains("meet our robots in our lab at King's Cross?")) { Problem "after accepting, the sentence reads wrong: $now" }
            # Chrome's own context menu must not have opened over the card.
            Assert-BoxInFront
        }
        Start-Sleep -Milliseconds 1500
        $teh = @((Sample).underlines) | Where-Object { $_.original -eq 'teh' } | Select-Object -First 1
        if (-not $teh) { Problem "'teh' is not underlined before the delete test"; return }
        # Click just inside the end of "teh" (caret after it), then delete it.
        Assert-BoxInFront
        [UiTest]::Click([int]$teh.rects[0][2] - 1, [int](($teh.rects[0][1] + $teh.rects[0][3]) / 2))
        Start-Sleep -Milliseconds 300
        $before = Read-Text
        [Windows.Forms.SendKeys]::SendWait('{BACKSPACE}{BACKSPACE}{BACKSPACE}')
        $deletedAt = $clock.ElapsedMilliseconds
        try { Wait-For { param($s) (Read-Text) -ne $before } 5000 'the word to be deleted' | Out-Null } catch { Problem 'Backspace did not change the text' }
        try {
            Wait-For { param($s) -not ($s.underlines | Where-Object { $_.original -eq 'teh' }) } 10000 "the underline on 'teh' to go" | Out-Null
            $script:result.underlineGoneAfterDeleteMs = $clock.ElapsedMilliseconds - $deletedAt
        } catch { Problem "the underline on 'teh' stayed after deleting the word" }
        Note 'delete test' @{ goneMs = $script:result.underlineGoneAfterDeleteMs; text = (Read-Text) }
        Shot 'deleted'
        $script:result.finalText = Read-Text
    }
    # Ignore all: the card's link hides every underline at once, the text
    # stays as it is and the badge shows clean.
    function Run-IgnoreAll {
        $ms = Wait-For { param($s) $s.underlines.Count -ge $steps.Count } ($TimeoutSec * 1000) "$($steps.Count) underlines"
        $script:result.allUnderlinesMs = $ms
        $m = @((Sample).underlines)[0]
        Assert-BoxInFront
        $card = Open-Card $m 'card-ignore-all'
        if (-not $card.ignore_all) { Problem 'the card has no Ignore all button'; return }
        $before = Read-Text
        [UiTest]::Click([int]$card.ignore_all[0], [int]$card.ignore_all[1])
        $at = $clock.ElapsedMilliseconds
        try { Wait-For { param($s) $s.underlines.Count -eq 0 } 10000 'every underline to go' | Out-Null; $script:result.ignoreAllMs = $clock.ElapsedMilliseconds - $at } catch { Problem 'underlines stayed after Ignore all' }
        Start-Sleep -Milliseconds 3000
        $s = Sample
        if ($s.underlines.Count) { Problem "underlines came back: $(@($s.underlines | ForEach-Object { $_.original }) -join ', ')" }
        if ((Read-Text) -ne $before) { Problem 'Ignore all changed the text' }
        Shot 'ignored'
        # A new mistake afterwards is still flagged.
        Assert-BoxInFront
        [Windows.Forms.SendKeys]::SendWait(' Let me know wich day suits.')
        try { Wait-For { param($s) $s.underlines | Where-Object { $_.original -eq 'wich' } } 30000 "an underline on 'wich'" | Out-Null } catch { Problem "'wich' was not flagged after Ignore all" }
        $script:result.finalText = Read-Text
    }
    # Rephrase: a right-click on the badge opens the panel on the Proofread
    # tab with the whole text reworded; Enter applies it. It ignores nothing,
    # and checking carries on afterwards (James, 2026-10-25: a right-click on
    # the badge used to "Ignore all", which looked like OpenProof had stopped).
    function Run-Rephrase {
        Wait-For { param($s) $s.underlines.Count -ge $steps.Count -and $s.badge -like 'Issues*' } ($TimeoutSec * 1000) "$($steps.Count) underlines and the red badge" | Out-Null
        Start-Sleep -Milliseconds 300
        $st = Invoke-RestMethod "$api/v1/status" -TimeoutSec 3
        if (-not $st.rect) { Problem 'no badge to right-click'; return }
        $ignoredFile = Join-Path $home_ 'ignored.txt'
        [UiTest]::RightClick([int](($st.rect[0] + $st.rect[2]) / 2), [int](($st.rect[1] + $st.rect[3]) / 2))
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-ReviewOpen) -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 100 }
        if (-not (Test-ReviewOpen)) { Problem 'a right-click on the badge did not open the rephrase panel'; return }
        $script:result.panelMs = $sw.ElapsedMilliseconds
        if ((Test-Path $ignoredFile) -and (Get-Content $ignoredFile | Where-Object { $_.Trim() })) { Problem 'the right-click ignored suggestions' }
        # The fake model answers each passage after -DelayMs; give it time.
        Start-Sleep -Milliseconds ([Math]::Max(4000, $DelayMs * 3))
        Shot 'rephrase-panel'
        $before = Read-Text
        [Windows.Forms.SendKeys]::SendWait('{ENTER}')
        # The panel's text goes in a sentence at a time: wait for all of it.
        try { Wait-For { param($s) (Read-Text).Contains('What we discussed is all sorted now.') } 15000 'the rephrased text' | Out-Null } catch { }
        Start-Sleep -Milliseconds 500
        $now = Read-Text
        $script:result.afterRephrase = $now
        if (-not $now.Contains('What we discussed is all sorted now.')) { Problem "the text was not rephrased: $now" }
        foreach ($bad in 'recieved', 'teh ', 'Their going') { if ($now.Contains($bad)) { Problem "'$bad' is still in the rephrased text" } }
        Shot 'rephrased'
        # Checking carries on: a new mistake is flagged.
        $deadline = (Get-Date).AddSeconds(5)
        while ((Get-Date) -lt $deadline) { try { Assert-BoxInFront; break } catch { Start-Sleep -Milliseconds 200 } }
        Assert-BoxInFront
        [Windows.Forms.SendKeys]::SendWait(' Thanks agian for the help.')
        try { Wait-For { param($s) $s.underlines | Where-Object { $_.original -eq 'agian' } } 30000 "an underline on 'agian'" | Out-Null } catch { Problem "'agian' was not flagged after rephrasing" }
        Shot 'checking-again'
        $script:result.finalText = Read-Text
    }
    # Ignore all in the Proofread view (right-click on the badge, then
    # Delete, as the panel's Ignore all button does): the text stays as it
    # is, every underline goes for good, and new mistakes are still flagged.
    function Run-ProofreadIgnoreAll {
        Wait-For { param($s) $s.underlines.Count -ge $steps.Count -and $s.badge -like 'Issues*' } ($TimeoutSec * 1000) "$($steps.Count) underlines and the red badge" | Out-Null
        Start-Sleep -Milliseconds 300
        $st = Invoke-RestMethod "$api/v1/status" -TimeoutSec 3
        if (-not $st.rect) { Problem 'no badge to right-click'; return }
        $before = Read-Text
        [UiTest]::RightClick([int](($st.rect[0] + $st.rect[2]) / 2), [int](($st.rect[1] + $st.rect[3]) / 2))
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-ReviewOpen) -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 100 }
        if (-not (Test-ReviewOpen)) { Problem 'a right-click on the badge did not open the Proofread view'; return }
        Start-Sleep -Milliseconds ([Math]::Max(3000, $DelayMs * 2))
        Shot 'proofread-view'
        [Windows.Forms.SendKeys]::SendWait('{DELETE}')
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ((Test-ReviewOpen) -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 100 }
        if (Test-ReviewOpen) { Problem 'Ignore all did not close the panel'; return }
        $at = $clock.ElapsedMilliseconds
        try { Wait-For { param($s) $s.underlines.Count -eq 0 } 15000 'every underline to go' | Out-Null; $script:result.ignoreAllMs = $clock.ElapsedMilliseconds - $at } catch { Problem 'underlines stayed after Ignore all' }
        Start-Sleep -Milliseconds 3000
        $s = Sample
        if ($s.underlines.Count) { Problem "underlines came back: $(@($s.underlines | ForEach-Object { $_.original }) -join ', ')" }
        if ($s.badge -like 'Issues*') { Problem "the badge still shows $($s.badge)" }
        if ((Read-Text) -ne $before) { Problem "Ignore all changed the text: $(Read-Text)" }
        $ignoredFile = Join-Path $home_ 'ignored.txt'
        $n = if (Test-Path $ignoredFile) { @(Get-Content $ignoredFile | Where-Object { $_.Trim() }).Count } else { 0 }
        $script:result.ignored = $n
        if ($n -lt $steps.Count) { Problem "only $n suggestion(s) were ignored" }
        Shot 'ignored'
        $deadline = (Get-Date).AddSeconds(5)
        while ((Get-Date) -lt $deadline) { try { Assert-BoxInFront; break } catch { Start-Sleep -Milliseconds 200 } }
        Assert-BoxInFront
        [Windows.Forms.SendKeys]::SendWait(' Thanks agian for the help.')
        try { Wait-For { param($s) $s.underlines | Where-Object { $_.original -eq 'agian' } } 30000 "an underline on 'agian'" | Out-Null } catch { Problem "'agian' was not flagged after Ignore all" }
        $script:result.finalText = Read-Text
    }
    # Badge drag: the badge moves with the mouse and stays where it is dropped
    # (saved for this app in badge-position.txt) while the field is edited and re-checked;
    # a drag is not a click (no review), but a click still opens the review.
    function Test-ReviewOpen { [bool](Get-CimInstance Win32_Process -Filter "Name='openproof.exe'" | Where-Object { $_.CommandLine -like '*openproof*review*' }) }
    function Run-BadgeDrag {
        Wait-For { param($s) $s.badge -like 'Issues*' } ($TimeoutSec * 1000) 'the red badge' | Out-Null
        Start-Sleep -Milliseconds 500
        $st = Invoke-RestMethod "$api/v1/status" -TimeoutSec 3
        if (-not $st.rect) { Problem 'no badge on screen'; return }
        $script:result.badgeSize = $st.rect[2] - $st.rect[0]
        Shot 'badge-before'
        $cx = [int](($st.rect[0] + $st.rect[2]) / 2); $cy = [int](($st.rect[1] + $st.rect[3]) / 2)
        $dx = -360; $dy = -140
        [UiTest]::SetCursorPos($cx, $cy) | Out-Null; Start-Sleep -Milliseconds 200
        [UiTest]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
        foreach ($k in 1..20) { [UiTest]::SetCursorPos($cx + [int]($dx * $k / 20), $cy + [int]($dy * $k / 20)) | Out-Null; Start-Sleep -Milliseconds 25 }
        [UiTest]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 300
        [UiTest]::SetCursorPos(5, 5) | Out-Null   # off the badge: back to see-through
        Start-Sleep -Milliseconds 500
        Shot 'badge-dropped'
        $want = @(($st.rect[0] + $dx), ($st.rect[1] + $dy))
        $script:result.badgeFrom = @($st.rect[0], $st.rect[1]); $script:result.badgeWant = $want
        $moved = Invoke-RestMethod "$api/v1/status" -TimeoutSec 3
        Note 'dragged' @{ from = $st.rect; to = $moved.rect; want = $want }
        if ([Math]::Abs($moved.rect[0] - $want[0]) -gt 3 -or [Math]::Abs($moved.rect[1] - $want[1]) -gt 3) { Problem "the badge is at $($moved.rect -join ',') after the drag, not $($want -join ',')" }
        $pin = Join-Path $home_ 'badge-position.txt'
        $boxApp = (Box-Window).ProcessName.ToLower()
        if (-not (Test-Path $pin)) { Problem 'the dropped position was not saved' }
        else {
            $script:result.savedPosition = (Get-Content $pin -Raw).Trim()
            # Each app keeps its own spot.
            if (-not ((Get-Content $pin) | Where-Object { $_ -like "$boxApp`t*" })) { Problem "the saved position is not for $boxApp`: $($script:result.savedPosition)" }
        }
        if (Test-ReviewOpen) { Problem 'dragging the badge opened the review' }
        # Edit the field (it is re-checked and the tracker moves the badge
        # on): the badge must stay where it was dropped.
        Assert-BoxInFront
        [Windows.Forms.SendKeys]::SendWait(' Thanks.')
        Start-Sleep -Milliseconds 2500
        $later = Invoke-RestMethod "$api/v1/status" -TimeoutSec 3
        if ($later.rect -and ([Math]::Abs($later.rect[0] - $moved.rect[0]) -gt 1 -or [Math]::Abs($later.rect[1] - $moved.rect[1]) -gt 1)) { Problem "the badge went back to $($later.rect -join ',') after an edit" }
        Shot 'badge-after-edit'
        # A plain click on the moved badge still opens the review.
        Wait-For { param($s) $s.badge -like 'Issues*' } 30000 'the red badge again' | Out-Null
        $r = (Invoke-RestMethod "$api/v1/status" -TimeoutSec 3).rect
        [UiTest]::Click([int](($r[0] + $r[2]) / 2), [int](($r[1] + $r[3]) / 2))
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-ReviewOpen) -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 100 }
        if (Test-ReviewOpen) { Start-Sleep -Milliseconds 800; Shot 'review'; [Windows.Forms.SendKeys]::SendWait('{ESC}') } else { Problem 'clicking the moved badge did not open the review' }
        $script:result.finalText = Read-Text
    }
    # Long: a 27,000-character document with 25 mistakes. Types in
    # it while everything is underlined (the keys must land promptly and
    # OpenProof must not freeze), then accepts the planted mistakes, the last
    # past 20,000 characters. The clipboard holds something else throughout:
    # it must never end up in the document (James, 2026-11-30).
    function Run-Long {
        $old = 'OLD CLIPBOARD CONTENT'
        [Windows.Forms.Clipboard]::SetText($old)
        # The badge counts every mistake in the document, seen or not.
        $want = 25
        try { $script:result.allFoundMs = Wait-For { param($s) $s.badge -eq "Issues($want)" } ($TimeoutSec * 1000) "Issues($want)" }
        catch { Problem "the badge shows $((Sample).badge), not Issues($want)" }
        $plant = @((Read-Text) -split '~')
        $script:result.start = $plant
        Shot 'long-start'
        # Type beside the first mistake; time each key until the page has it.
        Assert-BoxInFront
        $lags = @()
        foreach ($c in ' The kit was sent on time and each shop wrote back within a week.'.ToCharArray()) {
            $before = Read-Text
            $sw = [Diagnostics.Stopwatch]::StartNew()
            [Windows.Forms.SendKeys]::SendWait([string]$c)
            while ((Read-Text) -eq $before -and $sw.ElapsedMilliseconds -lt 20000) { Start-Sleep -Milliseconds 5 }
            $lags += $sw.ElapsedMilliseconds
            Start-Sleep -Milliseconds 90
        }
        $sorted = @($lags | Sort-Object)
        $script:result.keyLagMedianMs = $sorted[[int]($sorted.Count / 2)]
        $script:result.keyLagWorstMs = $sorted[-1]
        Note 'typing' @{ median = $sorted[[int]($sorted.Count / 2)]; worst = $sorted[-1] }
        if ($sorted[-1] -gt 2000) { Problem "a key took $($sorted[-1]) ms to show" }
        $tp = $focused.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
        foreach ($step in $steps) {
            $orig, $repl = $step
            $one = [ordered]@{ original = $orig; replacement = $repl }
            # Scroll down to it with the mouse wheel (each is below the last).
            $found = $tp.DocumentRange.FindText("$orig ", $false, $false)
            if (-not $found) { Problem "'$orig' is not in the document"; continue }
            $at = { @($found.GetBoundingRectangles())[0] }
            [UiTest]::SetCursorPos([int]($wr.Left + 300), [int]($wr.Top + 400)) | Out-Null
            foreach ($try in 1..80) {
                $box = & $at
                if ($box -and $box.Top -gt 120 -and $box.Bottom -lt $wr.Bottom - 60) { break }
                [UiTest]::mouse_event(0x800, 0, 0, [uint32]([BitConverter]::ToUInt32([BitConverter]::GetBytes([int]-360), 0)), [UIntPtr]::Zero)
                Start-Sleep -Milliseconds 350
            }
            Start-Sleep -Milliseconds 600
            $one.top = [int](& $at).Top
            try { $one.underlinedMs = Wait-For { param($s) $script:mark = @($s.underlines | Where-Object { $_.original -eq $orig })[0]; $null -ne $script:mark } 60000 "an underline on '$orig'" }
            catch { Problem "'$orig' was never underlined"; Shot "missing-$orig"; $script:result.steps += [pscustomobject]$one; continue }
            Assert-BoxInFront
            $before = Read-Text
            $n = [regex]::Matches($before, "\b$orig\b").Count
            if ($n -ne 1) { Problem "'$orig' is in the planted text $n times"; continue }
            $expected = [regex]::Replace($before, "\b$orig\b", $repl)
            $card = Open-Card $script:mark "long-$repl"
            $clicked = $clock.ElapsedMilliseconds
            [UiTest]::Click([int]$card.accept[0], [int]$card.accept[1])
            try { Wait-For { param($s) (Read-Text) -ne $before } 20000 'the text to change' | Out-Null; $one.textChangedMs = $clock.ElapsedMilliseconds - $clicked }
            catch { Problem "accepting '$orig' never changed the text" }
            # Anything wrong (a retry, a late paste) comes within a few seconds.
            Start-Sleep -Milliseconds 5000
            $now = Read-Text
            $one.textOk = ($now -eq $expected)
            if (-not $one.textOk) { Problem "after accepting '$orig' the document is '$now', expected '$expected'" }
            $one.clipboardOk = ([Windows.Forms.Clipboard]::GetText() -eq $old)
            if (-not $one.clipboardOk) { Problem "the clipboard holds '$([Windows.Forms.Clipboard]::GetText())' after accepting '$orig'" }
            # The page must not jump away from the fix (to the caret, say).
            $fixed = $tp.DocumentRange.FindText("$repl ", $false, $false)
            $box = if ($fixed) { @($fixed.GetBoundingRectangles())[0] }
            $one.topAfter = if ($box) { [int]$box.Top } else { 'out of view' }
            if ($repl -ne 'receive' -and "$($one.topAfter)" -ne "$($one.top)") { Problem "accepting '$orig' scrolled the page: it was at $($one.top), now $($one.topAfter)" }
            $one.error = [bool]((Sample).badge -like 'Error*')
            if ($one.error) { Problem "OpenProof reported an error after accepting '$orig'" }
            Shot "long-after-$repl"
            $script:result.steps += [pscustomobject]$one
            Note 'long step' $one
        }
        # Writing the whole text through UI Automation: does it keep the layout?
        $flat = Read-Text
        $vp = $null
        if ($focused.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) {
            try { $vp.SetValue($tp.DocumentRange.GetText(-1)); Start-Sleep -Milliseconds 1500; $script:result.setValueKeepsLayout = ((Read-Text) -eq $flat) } catch { $script:result.setValueKeepsLayout = "$_" }
        }
        $log = Join-Path $home_ 'logs\openproof.log'
        $lines = if (Test-Path $log) { @(Get-Content $log) } else { @() }
        $script:result.freezes = @($lines | Where-Object { $_ -match 'not responded' }).Count
        $script:result.failedAccepts = @($lines | Where-Object { $_ -match 'accept: |replace: ' }).Count
        if ($script:result.freezes) { Problem "OpenProof froze and restarted $($script:result.freezes) time(s)" }
        if ($script:result.failedAccepts) { Problem "$($script:result.failedAccepts) line(s) about a failed accept in the log" }
        $script:result.finalText = Read-Text
    }
    function Assert-BoxInFront {
        $w = Box-Window
        $fgPid = 0; [UiTest]::GetWindowThreadProcessId([UiTest]::GetForegroundWindow(), [ref]$fgPid) | Out-Null
        $owner = Get-Process -Id $fgPid -ErrorAction SilentlyContinue
        if (-not $w -or ($owner.ProcessName -ne $w.ProcessName)) { throw "the text box is not in front ($($owner.ProcessName) is)" }
    }

    # Focus the box the way a person does: close any shell flyout, then click
    # into the box below its text (the caret goes to the end). The Gmail box
    # keeps the caret the page put before the signature: click the empty tab
    # strip to bring the window forward instead.
    [Windows.Forms.SendKeys]::SendWait('{ESC}')
    Start-Sleep -Milliseconds 300
    $w = Box-Window
    $wr = New-Object UiTest+RECT
    [UiTest]::GetWindowRect($w.MainWindowHandle, [ref]$wr) | Out-Null
    if ($Target -like 'chrome-gmail*' -or $Scenario -eq 'long') { [UiTest]::Click([int]($wr.Left + ($wr.Right - $wr.Left) * 0.6), [int]($wr.Top + 14)) }
    else { [UiTest]::Click([int]($wr.Left + ($wr.Right - $wr.Left) * 0.85), [int]($wr.Top + ($wr.Bottom - $wr.Top) * 0.45)) }
    Start-Sleep -Milliseconds 400
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $focused = [Windows.Automation.AutomationElement]::FocusedElement
    Note 'focused element' @{ type = $focused.Current.ControlType.ProgrammaticName; rect = "$($focused.Current.BoundingRectangle)" }
    # Do the field's character offsets reach the text it reports? (Chrome
    # has counted line breaks between blocks differently.)
    $tpat = $null
    if ($Scenario -ne 'long' -and $focused.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern, [ref]$tpat)) {
        $doc = $tpat.DocumentRange; $all = $doc.GetText(20000); $drift = $null
        for ($k = 1; $k -le $all.Length; $k++) {
            $r = $doc.Clone()
            $r.MoveEndpointByRange([Windows.Automation.Text.TextPatternRangeEndpoint]::End, $r, [Windows.Automation.Text.TextPatternRangeEndpoint]::Start)
            [void]$r.MoveEndpointByUnit([Windows.Automation.Text.TextPatternRangeEndpoint]::End, [Windows.Automation.Text.TextUnit]::Character, $k)
            if ($r.GetText(20000) -ne $all.Substring(0, $k)) { $drift = $k; break }
        }
        Note 'offsets' @{ text = $all; driftAt = $drift }
    }
    Assert-BoxInFront

    $expectN = $steps.Count
    switch ($Scenario) {
        'typing' { Run-Typing }
        'email' { Run-Email }
        'ignore-all' { Run-IgnoreAll }
        'rephrase' { Run-Rephrase }
        'proofread-ignore-all' { Run-ProofreadIgnoreAll }
        'badge-drag' { Run-BadgeDrag }
        'long' { Run-Long }
        default {
            $ms = Wait-For { param($s) $s.underlines.Count -ge 1 } ($TimeoutSec * 1000) 'the first underline'
            $result.firstUnderlineMs = $ms
            if ($Scenario -notin 'accept-while-busy', 'chunk-accept', 'accept-all') {
                $ms2 = Wait-For { param($s) $s.underlines.Count -ge $expectN } ($TimeoutSec * 1000) "$expectN underlines"
                $result.allUnderlinesMs = $ms + $ms2
            }
            Shot 'underlined'
            $s = Sample
            $extra = @($s.underlines | Where-Object { $o = $_.original; -not ($steps | Where-Object { $_[0] -eq $o }) })
            if ($extra -and $Scenario -notin 'chunk-accept', 'accept-all') { Problem "unexpected underlines: $(($extra | ForEach-Object { $_.original }) -join ' | ')" }

            if ($Scenario -eq 'type-then-accept') {
                # Keep typing at the end while the first checks are still coming in.
                Assert-BoxInFront
                [Windows.Forms.SendKeys]::SendWait(' Let me know wich day suits.')
                $steps = @(, @('wich', 'which')) + $steps
                Note 'typed a new sentence'
            }

            if ($Scenario -eq 'accept-all') { Run-AcceptAll; $steps = @() }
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
            if ($Scenario -eq 'accept-all') {
                foreach ($bad in $mistakes) { if ($final.Contains($bad)) { Problem "'$bad' is still in the text" } }
            } elseif ($Scenario -eq 'chunk-accept') {
                foreach ($bad in 'recieved', 'teh ', 'Their going', 'Their are', 'wich') { if ($final.Contains($bad)) { Problem "'$bad' is still in the text" } }
                if (@((Sample).underlines).Count) { Problem 'passages are still marked after accepting them all' }
            } elseif ($final -ne $want) { Problem "final text differs" }
        }
    }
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
if (-not $result.pass) { exit 1 }
