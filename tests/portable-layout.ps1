# Verify a 0.7.7 portable ZIP without deploying it or touching user data.
# The ZIP is read-only; the only files this script creates live in its unique workspace temp directory.
[CmdletBinding()]
param([string]$Package)
$ErrorActionPreference = 'Stop'
$workspace = Split-Path -Parent $PSScriptRoot
$parent = Split-Path -Parent $workspace
# The deployed workspace is <install>/workspace; this older checkout is a sibling of <install>.
if (-not $Package) {
    $install = if ((Split-Path -Leaf $workspace) -ieq 'workspace') { $parent } else { Join-Path $parent 'QuickExtract' }
    $Package = Join-Path $install 'packages\QuickExtract-0.7.7.zip'
}
$tempRoot = Join-Path $workspace '.build-tools\temp'
$packagePath = [IO.Path]::GetFullPath($Package)
if (-not (Test-Path -LiteralPath $packagePath -PathType Leaf)) { throw "Portable ZIP not found: $packagePath" }
if ((Get-Item -LiteralPath $packagePath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked ZIP: $packagePath" }
# Never extract into the package's location, or reuse another test's directory.
if (-not (Test-Path -LiteralPath $tempRoot -PathType Container)) { New-Item -ItemType Directory -Path $tempRoot -Force | Out-Null }
if ((Get-Item -LiteralPath $tempRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked temp root: $tempRoot" }
$isolated = Join-Path $tempRoot ('portable layout ' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $isolated -ErrorAction Stop | Out-Null
$launcher = $null
$occupied = $null
$ownsPreferredPort = $false
$stopFile = Join-Path $isolated 'stop'
$stateFile = Join-Path $isolated 'state.json'
$priorState = [Environment]::GetEnvironmentVariable('QUICKEXTRACT_TEST_STATE_FILE', 'Process')
$priorStop = [Environment]::GetEnvironmentVariable('QUICKEXTRACT_TEST_STOP_FILE', 'Process')
$priorBrowser = [Environment]::GetEnvironmentVariable('QUICKEXTRACT_NO_BROWSER', 'Process')
$clean = $true
try {
    Expand-Archive -LiteralPath $packagePath -DestinationPath $isolated -ErrorAction Stop
    $manifestPath = Join-Path $isolated 'portable-manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) { throw 'Portable ZIP has no root portable-manifest.json' }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.product -cne 'QuickExtract' -or $manifest.version -cne '0.7.7') { throw 'Expected QuickExtract 0.7.7 manifest' }
    $required = @(
        'QuickExtract.exe', 'QuickExtract-Web.exe', 'LICENSE-NOTICE.md', 'QuickExtract-Readme.txt',
        'runtime/desktop/quickextract-worker.exe',
        'runtime/desktop/7zip/7z.exe', 'runtime/desktop/7zip/7z.dll',
        'runtime/desktop/7zip/License.txt', 'runtime/desktop/7zip/readme.txt',
        'runtime/web/quickextract-api.exe', 'runtime/web/quickextract-worker.exe',
        'runtime/web/7zip/7z.exe', 'runtime/web/7zip/7z.dll',
        'runtime/web/7zip/License.txt', 'runtime/web/7zip/readme.txt',
        'runtime/web/web/index.html'
    )
    $seen = @{}
    foreach ($entry in @($manifest.files)) {
        $relative = [string]$entry.path
        if ($relative -cnotmatch '^(?:QuickExtract(?:-Web)?\.exe|LICENSE-NOTICE\.md|QuickExtract-Readme\.txt|runtime/(?:desktop/(?:quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt))|web/(?:quickextract-(?:api|worker)\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css)))))$') { throw "Unsafe or unexpected package entry: $relative" }
        $key = $relative.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { throw "Duplicate manifest entry: $relative" }
        $seen[$key] = $true
        if ([string]$entry.sha256 -cnotmatch '^[a-fA-F0-9]{64}$') { throw "Invalid SHA-256: $relative" }
        $file = Join-Path $isolated ($relative.Replace('/', '\'))
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing package file: $relative" }
        if ((Get-Item -LiteralPath $file -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked package file: $relative" }
        if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -cne ([string]$entry.sha256).ToUpperInvariant()) { throw "SHA-256 mismatch: $relative" }
    }
    foreach ($relative in $required) {
        if (-not $seen.ContainsKey($relative.ToLowerInvariant())) { throw "Missing required manifest entry: $relative" }
    }
    $indexMarkup = Get-Content -LiteralPath (Join-Path $isolated 'runtime\web\web\index.html') -Raw
    $assets = @([regex]::Matches($indexMarkup, '(?:/|\./)assets/([A-Za-z0-9_.-]+\.(?:js|css))') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    if ($assets.Count -eq 0) { throw 'Web index.html does not reference any JS/CSS assets' }
    foreach ($asset in $assets) {
        $relative = 'runtime/web/web/assets/' + $asset
        if (-not $seen.ContainsKey($relative.ToLowerInvariant())) { throw "Index references unlisted asset: $relative" }
    }
    foreach ($forbidden in @('data', '.work', '.qe', '.quickextract-data', 'workspace', 'packages')) {
        if (Test-Path -LiteralPath (Join-Path $isolated $forbidden)) { throw "Runtime or workspace data entered portable ZIP: $forbidden" }
    }
    foreach ($dir in @(Get-ChildItem -LiteralPath $isolated -Directory -Recurse -Force)) {
        if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked package directory: $($dir.FullName)" }
    }
    $packageFiles = @(Get-ChildItem -LiteralPath $isolated -File -Recurse -Force)
    foreach ($file in $packageFiles) {
        $relative = $file.FullName.Substring($isolated.Length + 1).Replace('\', '/')
        if ($relative -cne 'portable-manifest.json' -and -not $seen.ContainsKey($relative.ToLowerInvariant())) { throw "Unlisted package file: $relative" }
    }
    if ($packageFiles.Count -ne ($seen.Count + 1)) { throw 'Manifest file count does not match ZIP content' }
    $rootExe = Join-Path $isolated 'QuickExtract.exe'
    $webExe = Join-Path $isolated 'QuickExtract-Web.exe'
    foreach ($path in @($rootExe, $webExe, (Join-Path $isolated 'runtime\web\web\index.html'))) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing runtime entry: $path" }
    }
    $env:QUICKEXTRACT_TEST_STATE_FILE = $stateFile
    $env:QUICKEXTRACT_TEST_STOP_FILE = $stopFile
    $env:QUICKEXTRACT_NO_BROWSER = '1'
    # Verify fallback without stopping or modifying any existing listener on the preferred port.
    $occupied = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 18787)
    try { $occupied.Start(); $ownsPreferredPort = $true }
    catch [System.Net.Sockets.SocketException] { Write-Host 'Preferred port is already occupied by another listener; checking fallback without touching it.' }
    $psi = [System.Diagnostics.ProcessStartInfo]::new($webExe)
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $isolated
    $launcher = [System.Diagnostics.Process]::Start($psi)
    if (-not $launcher) { throw 'Web launcher could not be started' }
    $state = $null
    for ($i = 0; $i -lt 150; $i++) {
        if ($launcher.HasExited) { throw "Web launcher exited before readiness (code $($launcher.ExitCode))" }
        if (Test-Path -LiteralPath $stateFile -PathType Leaf) {
            try {
                $candidate = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json
                if ($candidate.status -eq 'ready') { $state = $candidate; break }
            } catch { }
        }
        Start-Sleep -Milliseconds 200
    }
    if (-not $state) { throw 'Web launcher did not report readiness in isolated runtime' }
    if ([int]$state.pid -ne $launcher.Id -or [int]$state.api_pid -le 0 -or $state.url -notmatch '^http://127\.0\.0\.1:\d+$') { throw 'State file did not identify this launcher and loopback API' }
    if ($state.url -ceq 'http://127.0.0.1:18787') { throw 'Preferred-port collision failed to select a free port' }
    $health = Invoke-RestMethod -Uri ($state.url + '/api/health') -TimeoutSec 8
    if ($health.service -cne 'quickextract' -or $health.status -cne 'ready' -or $health.worker_ready -ne $true -or $health.version -cne '0.7.7') { throw 'Isolated API did not report healthy QuickExtract 0.7.7' }
    New-Item -ItemType File -Path $stopFile -ErrorAction Stop | Out-Null
    if (-not $launcher.WaitForExit(10000)) { throw 'Owned Web launcher failed to exit via test stop file' }
    Start-Sleep -Milliseconds 300
    if (Get-Process -Id ([int]$state.api_pid) -ErrorAction SilentlyContinue) { $clean = $false; throw "Owned API survived launcher exit; preserving isolated files: $isolated" }
    if ($ownsPreferredPort -and -not $occupied.Server.IsBound) { throw 'Owned launcher exit affected the unrelated test listener' }
    Write-Host "PASS: verified manifest SHA-256, root entry points, isolated Web health 0.7.7 and owned API exit: $packagePath"
} finally {
    [Environment]::SetEnvironmentVariable('QUICKEXTRACT_TEST_STATE_FILE', $priorState, 'Process')
    [Environment]::SetEnvironmentVariable('QUICKEXTRACT_TEST_STOP_FILE', $priorStop, 'Process')
    [Environment]::SetEnvironmentVariable('QUICKEXTRACT_NO_BROWSER', $priorBrowser, 'Process')
    if ($launcher -and -not $launcher.HasExited) {
        if (-not (Test-Path -LiteralPath $stopFile)) { New-Item -ItemType File -Path $stopFile -ErrorAction SilentlyContinue | Out-Null }
        if (-not $launcher.WaitForExit(10000)) {
            $clean = $false
            Write-Warning "Owned launcher did not stop; preserved its isolated files for inspection: $isolated"
        }
    }
    if ($occupied) { $occupied.Stop() }
    if ($launcher) { $launcher.Dispose() }
    if ($clean) { Remove-Item -LiteralPath $isolated -Recurse -Force -ErrorAction SilentlyContinue }
}
