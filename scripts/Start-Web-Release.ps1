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
$listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
$listener.Stop()
$env:QUICKEXTRACT_PORT = "$port"
$env:QUICKEXTRACT_WEB_DIST = Join-Path $webDir 'web'
$env:QUICKEXTRACT_WORKER = Join-Path $webDir 'quickextract-worker.exe'
$env:QUICKEXTRACT_SCRATCH = Join-Path $webDir 'scratch'
$env:QUICKEXTRACT_NO_BROWSER = '1'
$zipEngine = Join-Path $webDir '7zip\7z.exe'
if (Test-Path -LiteralPath $zipEngine) { $env:QUICKEXTRACT_7ZIP = $zipEngine }
$info = New-Object System.Diagnostics.ProcessStartInfo
$info.FileName = $api
$info.WorkingDirectory = $webDir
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
Write-Host "QuickExtract web: $url (close this window to stop)"
if (-not $ready) { Write-Warning 'The web service did not respond in time; check the console output above.' }
Start-Process $url
Wait-Process -Id $service.Id
