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
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    $env:QUICKEXTRACT_PORT = "$port"
    $env:QUICKEXTRACT_WEB_DIST = Join-Path $projectRoot 'apps\web\dist'
    $env:QUICKEXTRACT_WORKER = Join-Path $projectRoot 'target\debug\quickextract-worker.exe'
    $env:QUICKEXTRACT_SCRATCH = Join-Path $projectRoot 'target\debug\scratch'
    $env:QUICKEXTRACT_NO_BROWSER = '1'
    $env:QUICKEXTRACT_7ZIP = Join-Path $projectRoot 'third_party\7zip\7z.exe'
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = Join-Path $projectRoot 'target\debug\quickextract-api.exe'
    $info.WorkingDirectory = $projectRoot
    $info.UseShellExecute = $false
    $service = [System.Diagnostics.Process]::Start($info)
    $url = "http://127.0.0.1:$port/"
    $ready = $false
    for ($i = 0; $i -lt 50; $i++) {
        try {
            Invoke-WebRequest -UseBasicParsing $url -TimeoutSec 1 | Out-Null
            $ready = $true
            break
        } catch {
            Start-Sleep -Milliseconds 200
        }
    }
    Write-Host "QuickExtract dev web: $url (close this window to stop)"
    if (-not $ready) { Write-Warning 'The web service did not respond in time; check the console output above.' }
    Start-Process $url
    Wait-Process -Id $service.Id
}
finally {
    Pop-Location
}
