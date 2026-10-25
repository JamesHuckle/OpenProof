<#
A stand-in for a hosted model (OpenAI-compatible /chat/completions) with
scripted, deterministic answers and a realistic delay, so the UI tests
exercise OpenProof's real code paths without depending on a model's mood.
Like a hosted model, it answers several requests at once.

Rules (JSON): { "delayMs": 1500,
                "fix":    { "teh": "the", ... },          word -> word, case-sensitive
                "clarity": { "substring": "rewritten sentence", ... },
                "rephrase": { "text": "reworded text", ... } }
Correction prompts get every "fix" applied to the sentence. Clarity
prompts get the rewrite whose substring the sentence contains, else "OK".
Passage prompts get the draft with every "fix" applied, and with an
author's instruction (rephrase) every "rephrase" replacement too.
Every request is appended to -Log as a JSON line (for latency checks).
#>
param([int]$Port = 38999, [string]$Rules, [string]$Log)
$ErrorActionPreference = 'Stop'
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
$listener.Start()
Write-Host "fake model on http://127.0.0.1:$Port/v1"

$handler = {
    param($client, $rulesPath, $log)
    try {
        $cfg = Get-Content $rulesPath -Raw | ConvertFrom-Json
        $stream = $client.GetStream()
        $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::UTF8, $false, 65536, $true)
        $null = $reader.ReadLine()
        $length = 0
        while (($line = $reader.ReadLine()) -ne '') {
            if ($line -match '^Content-Length:\s*(\d+)') { $length = [int]$Matches[1] }
        }
        $buf = New-Object char[] $length
        $read = 0
        # Content-Length counts UTF-8 bytes, not characters (curly quotes are 3).
        $bytes = 0
        while ($bytes -lt $length) { $n = $reader.Read($buf, $read, 1); if ($n -le 0) { break }; $bytes += [Text.Encoding]::UTF8.GetByteCount($buf, $read, 1); $read += $n }
        $body = (-join $buf[0..($read - 1)]) | ConvertFrom-Json
        $system = $body.messages[0].content
        $user = $body.messages[1].content
        $started = Get-Date
        $kind = if ($system -like 'You are a proofreader*') { 'fix' } elseif ($system -like 'You rewrite*') { 'rewrite' } elseif ($system -like 'You check*') { 'clarity' } else { 'passage' }
        $answer = $user
        if ($kind -eq 'passage' -and $user -match '(?s)Draft:\s*<<<\r?\n(.*)\r?\n>>>\s*$') { $answer = $Matches[1] }
        if ($kind -ne 'clarity') {
            foreach ($p in $cfg.fix.PSObject.Properties) {
                $answer = [regex]::Replace($answer, '(?<![\w''])' + [regex]::Escape($p.Name) + '(?![\w''])', $p.Value.Replace('$', '$$'))
            }
            if ($kind -eq 'passage' -and $system -like "*author's instruction*" -and $cfg.rephrase) {
                foreach ($p in $cfg.rephrase.PSObject.Properties) { $answer = $answer.Replace($p.Name, $p.Value) }
            }
        } else {
            $answer = 'OK'
            foreach ($p in $cfg.clarity.PSObject.Properties) { if ($user.Contains($p.Name)) { $answer = $p.Value; break } }
        }
        Start-Sleep -Milliseconds ([int]$cfg.delayMs)
        $json = @{ id = 'fake'; object = 'chat.completion'; choices = @(@{ index = 0; finish_reason = 'stop'; message = @{ role = 'assistant'; content = $answer } }) } | ConvertTo-Json -Depth 6 -Compress
        $bytes = [Text.Encoding]::UTF8.GetBytes($json)
        $head = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Type: application/json`r`nContent-Length: $($bytes.Length)`r`nConnection: close`r`n`r`n")
        $stream.Write($head, 0, $head.Length); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush()
        if ($log) {
            $entry = @{ at = $started.ToString('o'); ms = [int]((Get-Date) - $started).TotalMilliseconds; kind = $kind; user = $user; answer = $answer } | ConvertTo-Json -Compress
            $m = [Threading.Mutex]::new($false, 'OpenProofFakeLlmLog')
            [void]$m.WaitOne(); try { [IO.File]::AppendAllText($log, $entry + "`n") } finally { $m.ReleaseMutex() }
        }
    } catch {
        [Console]::Error.WriteLine("fake model error: $_")
    } finally {
        $client.Close()
    }
}

$pool = [RunspaceFactory]::CreateRunspacePool(1, 16)
$pool.Open()
$running = New-Object Collections.ArrayList
while ($true) {
    $client = $listener.AcceptTcpClient()
    $ps = [PowerShell]::Create()
    $ps.RunspacePool = $pool
    [void]$ps.AddScript($handler).AddArgument($client).AddArgument($Rules).AddArgument($Log)
    [void]$running.Add(@{ ps = $ps; handle = $ps.BeginInvoke() })
    foreach ($r in @($running)) { if ($r.handle.IsCompleted) { $r.ps.EndInvoke($r.handle); $r.ps.Dispose(); $running.Remove($r) } }
}
