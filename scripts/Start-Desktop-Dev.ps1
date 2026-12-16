$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/Enter-BuildEnvironment.ps1"
Push-Location $projectRoot
try {
    & 'node_modules/.bin/vite.cmd' build --config apps/desktop/vite.config.ts
    if ($LASTEXITCODE -ne 0) { throw "Desktop interface build failed ($LASTEXITCODE)" }
    cargo build -p quickextract-worker
    if ($LASTEXITCODE -ne 0) { throw "Worker build failed ($LASTEXITCODE)" }
    cargo build --manifest-path apps/desktop/src-tauri/Cargo.toml
    if ($LASTEXITCODE -ne 0) { throw "Desktop build failed ($LASTEXITCODE)" }
    $env:QUICKEXTRACT_7ZIP = Join-Path $projectRoot 'third_party\7zip\7z.exe'
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = Join-Path $projectRoot 'target\debug\quickextract-desktop.exe'
    $info.WorkingDirectory = $projectRoot
    $info.UseShellExecute = $false
    [System.Diagnostics.Process]::Start($info) | Out-Null
}
finally {
    Pop-Location
}
