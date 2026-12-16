$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/Enter-BuildEnvironment.ps1"
Push-Location $projectRoot
try {
    & 'node_modules/.bin/vite.cmd' build --config apps/web/vite.config.ts
    if ($LASTEXITCODE -ne 0) { throw "Web interface build failed ($LASTEXITCODE)" }
    cargo build -p quickextract-worker
    if ($LASTEXITCODE -ne 0) { throw "Worker build failed ($LASTEXITCODE)" }
    cargo build --manifest-path services/api/Cargo.toml
    if ($LASTEXITCODE -ne 0) { throw "Web service build failed ($LASTEXITCODE)" }
    $instance = Join-Path $projectRoot ('target\debug\.quickextract-runtime\' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $instance -Force | Out-Null
    $readyFile = Join-Path $instance 'ready.json'
    $env:QUICKEXTRACT_READY_FILE = $readyFile
    $env:QUICKEXTRACT_PORT = '18787'
    $env:QUICKEXTRACT_WEB_DIST = Join-Path $projectRoot 'apps\web\dist'
    $env:QUICKEXTRACT_WORKER = Join-Path $projectRoot 'target\debug\quickextract-worker.exe'
    $env:QUICKEXTRACT_SCRATCH = Join-Path $instance 'scratch'
    $env:QUICKEXTRACT_NO_BROWSER = '1'
    $env:QUICKEXTRACT_7ZIP = Join-Path $projectRoot 'third_party\7zip\7z.exe'
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = Join-Path $projectRoot 'target\debug\quickextract-api.exe'
    $info.WorkingDirectory = $projectRoot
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
        Write-Host "QuickExtract dev web: $url (close this window to stop)"
        Start-Process $url
        Wait-Process -Id $service.Id
    } finally {
        if (-not $service.HasExited) { $service.Kill(); $service.WaitForExit() }
        Remove-Item -LiteralPath $readyFile -Force -ErrorAction SilentlyContinue
    }
} finally {
    Pop-Location
}
