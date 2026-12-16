# Builds a 0.6.1 distribution from an explicit allowlist; never copies release runtime or user files.
[CmdletBinding()]
param([string]$OutputDirectory = (Join-Path (Split-Path -Parent $PSScriptRoot) 'release\packages'))
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = '0.6.1'
$desktop = Join-Path $root 'release\QuickExtract'
$web = Join-Path $root 'release\Web'
$allowed = [ordered]@{
    'QuickExtract.exe' = (Join-Path $desktop 'QuickExtract.exe')
    'quickextract-worker.exe' = (Join-Path $desktop 'quickextract-worker.exe')
    '7zip/7z.exe' = (Join-Path $desktop '7zip\7z.exe')
    '7zip/7z.dll' = (Join-Path $desktop '7zip\7z.dll')
    '7zip/License.txt' = (Join-Path $desktop '7zip\License.txt')
    '7zip/readme.txt' = (Join-Path $desktop '7zip\readme.txt')
    'Web/Start-Web.exe' = (Join-Path $web 'Start-Web.exe')
    'Web/quickextract-api.exe' = (Join-Path $web 'quickextract-api.exe')
    'Web/quickextract-worker.exe' = (Join-Path $web 'quickextract-worker.exe')
    'Web/7zip/7z.exe' = (Join-Path $web '7zip\7z.exe')
    'Web/7zip/7z.dll' = (Join-Path $web '7zip\7z.dll')
    'Web/7zip/License.txt' = (Join-Path $web '7zip\License.txt')
    'Web/7zip/readme.txt' = (Join-Path $web '7zip\readme.txt')
    'Web/web/index.html' = (Join-Path $web 'web\index.html')
    'LICENSE-NOTICE.md' = (Join-Path $root 'LICENSE-NOTICE.md')
}
# Only the exact Vite asset names referenced by index.html may enter the distribution.
$index = Join-Path $web 'web\index.html'
if (-not (Test-Path -LiteralPath $index -PathType Leaf)) { throw "Missing release asset: $index" }
$markup = Get-Content -LiteralPath $index -Raw
$assetNames = @([regex]::Matches($markup, '(?:/|\./)assets/([a-zA-Z0-9_.-]+\.(?:js|css))') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
if ($assetNames.Count -eq 0) { throw 'No referenced assets in release index.html' }
foreach ($name in $assetNames) { $allowed["Web/web/assets/$name"] = Join-Path $web "web\assets\$name" }
foreach ($source in $allowed.Values) {
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing release file: $source" }
    if ((Get-Item -LiteralPath $source -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point in package input: $source" }
}
# Refuse a stale 0.6.0 build even if release files happen to exist.
foreach ($binary in @($allowed['QuickExtract.exe'], $allowed['Web/Start-Web.exe'], $allowed['Web/quickextract-api.exe'])) {
    $fileVersion = (Get-Item -LiteralPath $binary).VersionInfo.ProductVersion
    if ($fileVersion -and $fileVersion -notlike "$version*") { throw "Unexpected binary version $fileVersion : $binary" }
}
$package = Join-Path $OutputDirectory "QuickExtract-$version.zip"
if (Test-Path -LiteralPath $package) { throw "Refusing to overwrite existing package: $package" }
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$stage = Join-Path $OutputDirectory ('.qe-package-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    $entries = @()
    foreach ($entry in $allowed.GetEnumerator()) {
        $relative = $entry.Key
        $target = Join-Path $stage ($relative.Replace('/', '\'))
        New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
        Copy-Item -LiteralPath $entry.Value -Destination $target -ErrorAction Stop
        $entries += [ordered]@{ path = $relative; sha256 = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() }
    }
    $manifest = [ordered]@{ product = 'QuickExtract'; version = $version; files = $entries }
    $manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $stage 'portable-manifest.json') -Encoding UTF8
    # The zip root holds the exact deployable files, not a copy of the release directory.
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $package -CompressionLevel Optimal -ErrorAction Stop
    Write-Host "Created $package"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
