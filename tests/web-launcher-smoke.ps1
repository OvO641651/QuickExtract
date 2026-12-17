# Run after building QuickExtract-Web.exe, runtime/web/quickextract-api.exe,
# runtime/web/quickextract-worker.exe and runtime/web/web/index.html.
# Requires an isolated unpacked copy: the launcher writes data and .work under its install root.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$runtime = if (Test-Path -LiteralPath (Join-Path $root 'runtime\web\quickextract-api.exe')) { Join-Path $root 'runtime\web' } elseif (Test-Path -LiteralPath (Join-Path $root 'release\Web\quickextract-api.exe')) { Join-Path $root 'release\Web' } else { $root }
$launcher = if (Test-Path -LiteralPath (Join-Path $root 'QuickExtract-Web.exe')) { Join-Path $root 'QuickExtract-Web.exe' } else { Join-Path $runtime 'Start-Web.exe' }
foreach ($path in @($launcher, (Join-Path $runtime 'quickextract-api.exe'), (Join-Path $runtime 'quickextract-worker.exe'), (Join-Path $runtime 'web\index.html'))) {
    if (-not (Test-Path -LiteralPath $path)) { throw "Missing smoke prerequisite: $path" }
}
$smoke = Join-Path $root ('.work\smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $smoke -Force | Out-Null
$stateFile = Join-Path $smoke 'state.json'
$stopFile = Join-Path $smoke 'stop'
$browserEvents = Join-Path $smoke 'browser-events.txt'
$env:QUICKEXTRACT_TEST_STATE_FILE = $stateFile
$env:QUICKEXTRACT_TEST_STOP_FILE = $stopFile
$env:QUICKEXTRACT_TEST_BROWSER_EVENTS_FILE = $browserEvents
$env:QUICKEXTRACT_NO_BROWSER = '1'
# Occupy the preferred port to force the API itself to bind to 127.0.0.1:0.
$occupied = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 18787)
$ownsPreferredPort = $false
try { $occupied.Start(); $ownsPreferredPort = $true }
catch [System.Net.Sockets.SocketException] { Write-Host 'Preferred port is already occupied; testing fallback against existing listener.' }
$first = $null
$second = $null
try {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($launcher)
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $runtime
    $first = [System.Diagnostics.Process]::Start($psi)
    $state = $null
    for ($i = 0; $i -lt 150; $i++) {
        if ($first.HasExited) { throw "Launcher exited before readiness (code $($first.ExitCode)); inspect instance service.log." }
        if (Test-Path -LiteralPath $stateFile) {
            try {
                $candidate = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json
                if ($candidate.status -eq 'ready') { $state = $candidate; break }
            } catch { }
        }
        Start-Sleep -Milliseconds 200
    }
    if (-not $state) { throw 'Launcher did not report readiness; inspect instance service.log.' }
    if ($state.url -eq 'http://127.0.0.1:18787') { throw 'Port collision did not select a free port' }
    $health = Invoke-RestMethod -Uri ($state.url + '/api/health') -TimeoutSec 8
    if ($health.service -ne 'quickextract' -or $health.status -ne 'ready' -or -not $health.worker_ready -or $health.version -ne '0.7.3') { throw 'Health did not confirm this ready service' }
    $second = [System.Diagnostics.Process]::Start($psi)
    if (-not $second.WaitForExit(8000)) { throw 'Second invocation did not reuse first tray instance' }
    $again = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json
    if ($again.api_pid -ne $state.api_pid -or $again.pid -ne $state.pid) { throw 'Second invocation spawned an extra API' }
    # Reusing an existing instance is an explicit request and must open even when auto-open is off.
    for ($i = 0; $i -lt 120 -and -not (Test-Path -LiteralPath $browserEvents); $i++) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path -LiteralPath $browserEvents)) { throw 'Manual reuse failed to attempt browser opening.' }
    $opens = @(Get-Content -LiteralPath $browserEvents)
    if ($opens.Count -ne 1 -or $opens[0] -ne $state.url) { throw "Auto suppression/manual opening mismatch: $($opens -join ', ')" }
    New-Item -ItemType File -Path $stopFile | Out-Null
    if (-not $first.WaitForExit(8000)) { throw 'Tray exit did not stop launcher' }
    Start-Sleep -Milliseconds 300
    if (Get-Process -Id $state.api_pid -ErrorAction SilentlyContinue) { throw 'Tray exit did not stop owned API' }
    if ($ownsPreferredPort -and $occupied.Server.IsBound -ne $true) { throw 'Tray exit affected the unrelated listener' }
    Write-Host 'PASS: fallback port, validated health, single instance, owned-child exit, unrelated listener preserved.'
} finally {
    $occupied.Stop()
    # Only our launcher may be cleaned up here; it owns its own API handle.
    if ($first -and -not $first.HasExited) {
        New-Item -ItemType File -Path $stopFile -Force | Out-Null
        if (-not $first.WaitForExit(5000)) { Write-Warning 'Launcher did not stop; do not kill it externally because it owns a child process.' }
    }
    Remove-Item Env:QUICKEXTRACT_TEST_STATE_FILE, Env:QUICKEXTRACT_TEST_STOP_FILE, Env:QUICKEXTRACT_TEST_BROWSER_EVENTS_FILE, Env:QUICKEXTRACT_NO_BROWSER -ErrorAction SilentlyContinue
}
