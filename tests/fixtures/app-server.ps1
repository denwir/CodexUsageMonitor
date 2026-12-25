$ErrorActionPreference = 'Stop'
$mode = $env:CODEX_USAGE_M2_FIXTURE_MODE
$trace = $env:CODEX_USAGE_M2_FIXTURE_TRACE
$accountReads = 0
$initialized = $false

function Send-Frame($frame) {
    [Console]::Out.WriteLine(($frame | ConvertTo-Json -Compress -Depth 8))
    [Console]::Out.Flush()
}

while ($null -ne ($line = [Console]::ReadLine())) {
    $request = $line | ConvertFrom-Json
    switch ($request.method) {
        'initialize' {
            if ($request.clientInfo -or !$request.params.clientInfo.name) { exit 96 }
            Send-Frame @{ id = $request.id; result = @{ userAgent = 'synthetic fixture' } }
        }
        'initialized' {
            if ($request.id) { exit 96 }
            $initialized = $true
            if ($mode -eq 'routing') {
                Send-Frame @{ method = 'account/updated'; params = @{
                    authMode = 'chatgpt'; planType = 'plus'; reason = 'workspaceRoutingReady'
                } }
            }
        }
        'account/read' {
            if (!$initialized -or $request.params.refreshToken -ne $false) { exit 96 }
            $accountReads++
            if ($mode -eq 'logout' -and $accountReads -gt 1) {
                Send-Frame @{ id = $request.id; result = @{ account = $null } }
                continue
            }
            $name = if ($mode -eq 'switch' -and $accountReads -gt 1) { 'second' } else { 'first' }
            $result = @{
                account = @{ type = 'chatgpt'; email = "$name@example.invalid"; planType = 'plus' }
            }
            if ($mode -in 'history', 'mismatch') { $result.workspaceRouting = @{ chatgptAccountId = 'synthetic-workspace' } }
            Send-Frame @{ id = $request.id; result = $result }
        }
        'account/rateLimits/read' {
            if ($trace) { [IO.File]::AppendAllText($trace, "read`n") }
            if ($mode -eq 'exit') { exit 23 }
            if ($mode -eq 'hang') { Start-Sleep -Seconds 30 }
            if ($mode -eq 'wait' -and $accountReads -eq 1) {
                while (![IO.File]::Exists("$trace.go")) { Start-Sleep -Milliseconds 30 }
            }
            if ($mode -eq 'switch' -and $accountReads -gt 1) {
                Send-Frame @{ id = $request.id; error = @{ code = -32603; message = 'synthetic failure' } }
                continue
            }
            if ($mode -eq 'notify-switch' -and $accountReads -gt 1) {
                Send-Frame @{ method = 'account/updated'; params = @{
                    authMode = 'chatgpt'; planType = 'plus'; reason = $null
                } }
            }
            $result = @{ rateLimits = @{
                limitId = 'codex'
                primary = @{ windowDurationMins = 300; usedPercent = 27 }
                secondary = @{ windowDurationMins = 10080; usedPercent = 44 }
            } }
            if ($mode -eq 'mismatch') {
                $result.accountId = if ($accountReads -eq 1) { 'synthetic-workspace' } else { 'other-workspace' }
            }
            if ($mode -eq 'history') {
                $result.accountId = 'synthetic-workspace'
                $result.rateLimits.primary.resetsAt = 4102449800
                $result.rateLimits.secondary.resetsAt = 4102544800
            }
            Send-Frame @{ id = $request.id; result = $result }
            if ($accountReads -eq 1 -and $mode -in 'routing', 'logout') {
                while (![IO.File]::Exists("$trace.go")) { Start-Sleep -Milliseconds 30 }
                if ($mode -eq 'routing') {
                    Send-Frame @{ method = 'account/updated'; params = @{
                        authMode = 'chatgpt'; planType = 'plus'; reason = 'workspaceRoutingReady'
                    } }
                    [IO.File]::AppendAllText($trace, "routing`n")
                } else {
                    Send-Frame @{ method = 'account/updated'; params = @{
                        authMode = $null; planType = $null; reason = $null
                    } }
                }
            }
            if ($mode -eq 'event' -and $accountReads -eq 1) {
                Send-Frame @{ method = 'account/rateLimits/updated'; params = @{} }
                Start-Sleep -Milliseconds 5350
                Send-Frame @{ method = 'account/rateLimits/updated'; params = @{} }
            }
        }
        default { exit 97 }
    }
}
if ($trace) { [IO.File]::AppendAllText($trace, "eof`n") }
