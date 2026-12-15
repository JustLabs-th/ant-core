# Developer/CI smoke only. Uses the normal desktop binary and existing local-mode configuration.
# No production credentials, inference calls, installer execution, or release.
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$runtime = Join-Path $root "app/src-tauri"
$appExe = Join-Path $root "target/debug/ant-app.exe"
$codex = Join-Path $runtime "codex/bin/codex.exe"
$required = @($appExe, $codex,
    (Join-Path $runtime "codex/models.json"),
    (Join-Path $runtime "codex/codex-package.json"),
    (Join-Path $runtime "git/cmd/git.exe"),
    (Join-Path $runtime "certs/srt-ai-platform-root-ca.cer"))
foreach ($file in $required) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing smoke/runtime resource: $file" }
}
$manifest = Get-Content (Join-Path $runtime "codex/codex-package.json") -Raw | ConvertFrom-Json
if ($manifest.version -ne "0.175.0" -or $manifest.target -ne "x86_64-pc-windows-msvc") { throw "Unexpected Codex package" }
$base = Get-Content (Join-Path $runtime "tauri.conf.json") -Raw | ConvertFrom-Json
$overlay = Get-Content (Join-Path $runtime "tauri.codex.conf.json") -Raw | ConvertFrom-Json
if ($base.bundle.resources.'git/' -ne 'git/' -or $base.bundle.resources.'certs/' -ne 'certs/' -or $overlay.bundle.resources.'codex/' -ne 'codex/') {
    throw "Installer runtime resource mappings changed"
}
$temp = Join-Path ([IO.Path]::GetTempPath()) ("ant-desktop-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $temp | Out-Null
$desktop = $null
$vite = $null
$enginePids = @()
$names = @("ANT_HOME","ANT_CODEX_HOME","ANT_CODEX_BIN","ANT_COMPANY_GATEWAY","WEBVIEW2_USER_DATA_FOLDER","WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS","ANT_SMOKE_CDP_PORT","ANT_SMOKE_WORKSPACE","ANT_SMOKE_STARTED_AT")
$previous = @{}
foreach ($name in $names) { $previous[$name] = [Environment]::GetEnvironmentVariable($name, "Process") }
try {
    $env:ANT_HOME = Join-Path $temp "ant"
    $env:ANT_CODEX_HOME = Join-Path $temp "codex"
    $env:ANT_CODEX_BIN = $codex
    $env:ANT_COMPANY_GATEWAY = "http://127.0.0.1:1/v1"
    $env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $temp "webview"
    $env:ANT_SMOKE_WORKSPACE = Join-Path $temp "workspace"
    New-Item -ItemType Directory -Path $env:ANT_HOME,$env:ANT_CODEX_HOME,$env:ANT_SMOKE_WORKSPACE | Out-Null
    Set-Content -LiteralPath (Join-Path $env:ANT_CODEX_HOME "config.toml") -Value 'approval_policy = "on-request"'
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    $env:ANT_SMOKE_CDP_PORT = [string]$port
    # Only this disposable process receives the debugger flags. No production app setting changes.
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$port --remote-debugging-address=127.0.0.1"
    $node = (Get-Command node.exe).Source
    $vite = Start-Process -FilePath $node -ArgumentList @("node_modules/vite/bin/vite.js","--host","127.0.0.1","--port","5173","--strictPort") -WorkingDirectory (Join-Path $root "app") -RedirectStandardOutput (Join-Path $temp "vite.log") -RedirectStandardError (Join-Path $temp "vite-error.log") -PassThru
    $ready = $false
    for ($i = 0; $i -lt 60; $i++) {
        $vite.Refresh()
        if ($vite.HasExited) { throw "Vite exited before desktop startup" }
        try {
            $response = Invoke-WebRequest "http://127.0.0.1:5173/" -TimeoutSec 2 -UseBasicParsing
            if ($response.StatusCode -eq 200) { $ready = $true; break }
        } catch { Start-Sleep -Milliseconds 500 }
    }
    if (-not $ready) { throw "Local Vite server did not start" }
    $env:ANT_SMOKE_STARTED_AT = [string][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $desktop = Start-Process -FilePath $appExe -WorkingDirectory $temp -RedirectStandardOutput (Join-Path $temp "desktop.log") -RedirectStandardError (Join-Path $temp "desktop-error.log") -PassThru
    & $node (Join-Path $PSScriptRoot "desktop-smoke.mjs")
    if ($LASTEXITCODE -ne 0) { throw "Desktop IPC smoke failed" }
    $enginePids = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($desktop.Id)" | Where-Object { $_.Name -eq "codex.exe" -and $_.ExecutablePath -eq $codex } | Select-Object -ExpandProperty ProcessId)
    if ($enginePids.Count -lt 1) { throw "No live Codex child process after reconnect" }
    $desktop.Refresh()
    if ($env:ANT_DESKTOP_BENCHMARK_OUTPUT) {
        $report = Get-Content -LiteralPath $env:ANT_DESKTOP_BENCHMARK_OUTPUT -Raw | ConvertFrom-Json -AsHashtable
        $engine = @(Get-Process -Id $enginePids)
        $report["process_snapshot"] = @{
            app_working_set_bytes = $desktop.WorkingSet64
            app_cpu_seconds_since_start = $desktop.TotalProcessorTime.TotalSeconds
            direct_codex_working_set_bytes = ($engine | Measure-Object WorkingSet64 -Sum).Sum
            direct_codex_cpu_seconds_since_start = (($engine | ForEach-Object { $_.TotalProcessorTime.TotalSeconds }) | Measure-Object -Sum).Sum
            direct_codex_processes = $engine.Count
        }
        $report | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $env:ANT_DESKTOP_BENCHMARK_OUTPUT -Encoding utf8
    }
    if (-not $desktop.CloseMainWindow()) { throw "Could not close the desktop window gracefully" }
    if (-not $desktop.WaitForExit(15000)) { throw "Desktop did not exit after window close" }
    if ($desktop.ExitCode -ne 0) { throw "Desktop exited with code $($desktop.ExitCode)" }
    foreach ($id in $enginePids) {
        $child = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($child -and -not $child.WaitForExit(10000)) { throw "Codex child survived desktop shutdown" }
    }
    Write-Host "PASS: pinned resources present; desktop and Codex child closed cleanly"
} finally {
    if ($desktop) {
        $desktop.Refresh()
        if (-not $desktop.HasExited) {
            # Capture only children of the exact app launched for this test.
            $enginePids += @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($desktop.Id)" | Where-Object { $_.Name -eq "codex.exe" -and $_.ExecutablePath -eq $codex } | Select-Object -ExpandProperty ProcessId)
            Stop-Process -Id $desktop.Id -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($id in $enginePids) {
        $child = Get-CimInstance Win32_Process -Filter "ProcessId = $id" -ErrorAction SilentlyContinue
        if ($child -and $child.ExecutablePath -eq $codex) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    }
    if ($vite) { $vite.Refresh(); if (-not $vite.HasExited) { Stop-Process -Id $vite.Id -Force -ErrorAction SilentlyContinue } }
    foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $previous[$name], "Process") }
    # Keep only disposable test files, never print application logs or user content.
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
