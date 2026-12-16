$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'quickextract-api.exe')) {
    $webDir = $PSScriptRoot
} else {
    $root = Split-Path -Parent $PSScriptRoot
    $webDir = Join-Path $root 'release\Web'
}
$api = Join-Path $webDir 'quickextract-api.exe'
if (-not (Test-Path -LiteralPath $api)) {
    throw 'Release files not found. Run scripts\Build-Release.ps1 first.'
}
$instance = Join-Path $webDir ('.quickextract-runtime\' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $instance -Force | Out-Null
$readyFile = Join-Path $instance 'ready.json'
$env:QUICKEXTRACT_READY_FILE = $readyFile
$env:QUICKEXTRACT_PORT = '18787'
$env:QUICKEXTRACT_WEB_DIST = Join-Path $webDir 'web'
$env:QUICKEXTRACT_WORKER = Join-Path $webDir 'quickextract-worker.exe'
$env:QUICKEXTRACT_SCRATCH = Join-Path $instance 'scratch'
$env:QUICKEXTRACT_NO_BROWSER = '1'
$zipEngine = Join-Path $webDir '7zip\7z.exe'
if (Test-Path -LiteralPath $zipEngine) { $env:QUICKEXTRACT_7ZIP = $zipEngine }
$info = New-Object System.Diagnostics.ProcessStartInfo
$info.FileName = $api
$info.WorkingDirectory = $webDir
$info.UseShellExecute = $false
$service = [System.Diagnostics.Process]::Start($info)
try {
    $url = $null
    for ($i = 0; $i -lt 60; $i++) {
        if ($service.HasExited) { throw "Web service exited before readiness ($($service.ExitCode))" }
        if (Test-Path -LiteralPath $readyFile) {
            try {
                $signal = Get-Content -LiteralPath $readyFile -Raw | ConvertFrom-Json
                if ($signal.pid -eq $service.Id -and $signal.url -match '^http://127\.0\.0\.1:\d+$') {
                    $health = Invoke-RestMethod -Uri ($signal.url + '/api/health') -TimeoutSec 8
                    if ($health.service -eq 'quickextract' -and $health.status -eq 'ready' -and $health.worker_ready -eq $true -and $health.version -eq $signal.version) {
                        $url = $signal.url
                        break
                    }
                }
            } catch { }
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not $url) { throw 'Web service was not ready before timeout; browser was not opened.' }
    Write-Host "QuickExtract web: $url (close this window to stop)"
    Start-Process $url
    Wait-Process -Id $service.Id
} finally {
    if (-not $service.HasExited) { $service.Kill(); $service.WaitForExit() }
    Remove-Item -LiteralPath $readyFile -Force -ErrorAction SilentlyContinue
}
