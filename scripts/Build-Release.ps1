$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/Enter-BuildEnvironment.ps1"
Push-Location $projectRoot
try {
    function Assert-Success($operation) {
        if ($LASTEXITCODE -ne 0) { throw "$operation failed with exit code $LASTEXITCODE" }
    }
    function Copy-Executable($source, $destination) {
        try {
            Copy-Item -LiteralPath $source -Destination $destination -Force -ErrorAction Stop
        }
        catch {
            Write-Warning "Could not update $destination because it is in use. Close the running app and rebuild to refresh that file."
        }
    }
    if (-not (Test-Path -LiteralPath 'node_modules/.bin/vite.cmd')) {
        corepack.cmd pnpm install --frozen-lockfile --store-dir (Join-Path $projectTools 'pnpm-store')
        Assert-Success 'Install frontend dependencies'
    }
    & 'node_modules/.bin/tsc.cmd' --noEmit
    Assert-Success 'Type-check interfaces'
    & 'node_modules/.bin/vite.cmd' build --config apps/web/vite.config.ts
    Assert-Success 'Build web interface'
    & 'node_modules/.bin/vite.cmd' build --config apps/desktop/vite.config.ts
    Assert-Success 'Build desktop interface'
    cargo build --release --locked -p quickextract-worker
    Assert-Success 'Build extraction worker'
    cargo build --release --locked --manifest-path apps/desktop/src-tauri/Cargo.toml
    Assert-Success 'Build Windows application'
    cargo build --release --locked --manifest-path services/api/Cargo.toml
    Assert-Success 'Build local web service'
    cargo build --release --locked -p quickextract-launcher
    Assert-Success 'Build web launcher'
    Copy-Executable 'target/release/quickextract-desktop.exe' 'Start-Desktop.exe'
    Copy-Executable 'target/release/quickextract-launcher.exe' 'Start-Web.exe'

    $releaseRoot = Join-Path $projectRoot 'release'
    $desktopDirectory = Join-Path $releaseRoot 'QuickExtract'
    $webDirectory = Join-Path $releaseRoot 'Web'
    $webAssets = Join-Path $webDirectory 'web'
    New-Item -ItemType Directory -Path $desktopDirectory -Force | Out-Null
    $runtimeProfile = Join-Path $desktopDirectory 'runtime'
    if (Test-Path -LiteralPath $runtimeProfile) {
        try { Remove-Item -LiteralPath $runtimeProfile -Recurse -Force -ErrorAction Stop }
        catch { Write-Warning 'Desktop app is running; runtime profile was left in place.' }
    }
    if (Test-Path -LiteralPath $webAssets) { Remove-Item -LiteralPath $webAssets -Recurse -Force }
    New-Item -ItemType Directory -Path $webAssets -Force | Out-Null
    Copy-Executable 'target/release/quickextract-desktop.exe' (Join-Path $desktopDirectory 'QuickExtract.exe')
    Copy-Executable 'target/release/quickextract-worker.exe' (Join-Path $desktopDirectory 'quickextract-worker.exe')
    Copy-Executable 'target/release/quickextract-worker.exe' (Join-Path $webDirectory 'quickextract-worker.exe')
    Copy-Executable 'target/release/quickextract-api.exe' (Join-Path $webDirectory 'quickextract-api.exe')
    Copy-Executable 'target/release/quickextract-launcher.exe' (Join-Path $webDirectory 'Start-Web.exe')
    Copy-Item -Path 'apps/web/dist/*' -Destination (Join-Path $webDirectory 'web') -Recurse -Force
    Copy-Item -LiteralPath 'scripts/Start-Web-Release.ps1' -Destination $webDirectory -Force
    Copy-Item -LiteralPath 'scripts/Start-Web-Release.bat' -Destination $webDirectory -Force
    foreach ($directory in @($desktopDirectory, $webDirectory)) {
        $zipDirectory = Join-Path $directory '7zip'
        if (Test-Path -LiteralPath $zipDirectory) { Remove-Item -LiteralPath $zipDirectory -Recurse -Force }
        New-Item -ItemType Directory -Path $zipDirectory -Force | Out-Null
        Copy-Item -Path 'third_party/7zip/*' -Destination $zipDirectory -Recurse -Force
    }
    Get-FileHash -Algorithm SHA256 (Join-Path $desktopDirectory '*.exe'), (Join-Path $webDirectory '*.exe') | Format-Table -AutoSize
}
finally { Pop-Location }
