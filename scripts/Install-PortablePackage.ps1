# Run manually after extracting QuickExtract-0.6.1.zip; no elevation or security changes.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$PackageDirectory,
    [string]$InstallDirectory = 'E:\QuickExtract'
)
$ErrorActionPreference = 'Stop'
$version = '0.6.1'
function Read-Manifest([string]$directory) {
    $file = Join-Path $directory 'portable-manifest.json'
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing portable-manifest.json: $directory" }
    if ((Get-Item -LiteralPath $file -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked manifest: $file" }
    $manifest = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
    if ($manifest.product -cne 'QuickExtract' -or $manifest.version -notmatch '^0\.6\.[01]$') { throw "Unsupported QuickExtract manifest: $file" }
    $seen = @{}
    $items = @($manifest.files)
    if ($items.Count -lt 14) { throw "Incomplete manifest: $file" }
    foreach ($item in $items) {
        $p = [string]$item.path
        if ($p -cnotmatch '^(?:QuickExtract\.exe|quickextract-worker\.exe|LICENSE-NOTICE\.md|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|Web/(?:Start-Web\.exe|quickextract-api\.exe|quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css))))$' -or $p.Contains('..')) { throw "Unsafe manifest entry: $p" }
        if ($seen.ContainsKey($p.ToLowerInvariant())) { throw "Duplicate manifest entry: $p" }
        $seen[$p.ToLowerInvariant()] = $true
        if ([string]$item.sha256 -notmatch '^[a-fA-F0-9]{64}$') { throw "Invalid hash: $p" }
        $entryFile = Join-Path $directory ($p.Replace('/', '\'))
        $parent = Split-Path -Parent $entryFile
        while ($parent.Length -gt $directory.Length) {
            $folder = Get-Item -LiteralPath $parent -Force -ErrorAction Stop
            if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked package folder: $parent" }
            $parent = Split-Path -Parent $parent
        }
        if (-not (Test-Path -LiteralPath $entryFile -PathType Leaf)) { throw "Missing file: $entryFile" }
        if ((Get-Item -LiteralPath $entryFile -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing reparse point: $entryFile" }
        if ((Get-FileHash -LiteralPath $entryFile -Algorithm SHA256).Hash -cne ([string]$item.sha256).ToUpperInvariant()) { throw "Hash mismatch: $entryFile" }
    }
    foreach ($required in @('QuickExtract.exe','quickextract-worker.exe','LICENSE-NOTICE.md','7zip/7z.exe','7zip/7z.dll','7zip/License.txt','7zip/readme.txt','Web/Start-Web.exe','Web/quickextract-api.exe','Web/quickextract-worker.exe','Web/7zip/7z.exe','Web/7zip/7z.dll','Web/7zip/License.txt','Web/7zip/readme.txt','Web/web/index.html')) {
        if (-not $seen.ContainsKey($required.ToLowerInvariant())) { throw "Missing required entry: $required" }
    }
    return $manifest
}
$source = [IO.Path]::GetFullPath($PackageDirectory)
$target = [IO.Path]::GetFullPath($InstallDirectory)
if ($target.TrimEnd('\') -ieq ([IO.Path]::GetPathRoot($target)).TrimEnd('\')) { throw 'Choose a dedicated installation directory, not a drive root' }
if ($source.TrimEnd('\') -ieq $target.TrimEnd('\') -or $source.StartsWith($target.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase) -or $target.StartsWith($source.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Package and install directories must not overlap' }
if (-not (Test-Path -LiteralPath $source -PathType Container)) { throw "Package directory missing: $source" }
if ((Get-Item -LiteralPath $source -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked package directory: $source" }
$new = Read-Manifest $source
if ($new.version -cne $version) { throw "Expected package version $version" }
# A package may contain only its manifest and explicitly listed files; no runtime or user data.
$expected = @{'portable-manifest.json' = $true}
foreach ($item in @($new.files)) { $expected[([string]$item.path).ToLowerInvariant()] = $true }
$packageFiles = @(Get-ChildItem -LiteralPath $source -Recurse -File -Force)
foreach ($file in $packageFiles) {
    $relative = $file.FullName.Substring($source.TrimEnd('\').Length + 1).Replace('\','/').ToLowerInvariant()
    if (-not $expected.ContainsKey($relative)) { throw "Unexpected package file: $relative" }
}
foreach ($folder in @(Get-ChildItem -LiteralPath $source -Recurse -Directory -Force)) {
    if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked package folder: $($folder.FullName)" }
}
if ($packageFiles.Count -ne $expected.Count) { throw 'Package contains missing or duplicate files' }
$old = $null
if (Test-Path -LiteralPath $target) {
    if (-not (Test-Path -LiteralPath $target -PathType Container)) { throw "Not a directory: $target" }
    if ((Get-Item -LiteralPath $target -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked install directory: $target" }
    if (Test-Path -LiteralPath (Join-Path $target 'portable-manifest.json')) {
        $old = Read-Manifest $target
    }
    # An older untracked installation may contain a vault; preserve it. Any
    # colliding executable/assets without a managed manifest are rejected below.
}
$previous = @{}
if ((Test-Path -LiteralPath (Join-Path $target 'portable-manifest.json')) -and -not $old) { throw 'Existing manifest cannot be validated' }
if ($old) { foreach ($item in @($old.files)) { $previous[([string]$item.path).ToLowerInvariant()] = $true } }
foreach ($item in @($new.files)) {
    $p = [string]$item.path
    $existing = Join-Path $target ($p.Replace('/', '\'))
    if ((Test-Path -LiteralPath $existing) -and -not $previous.ContainsKey($p.ToLowerInvariant())) { throw "Existing user content would be overwritten: $existing" }
}
# Validate parent directories are ordinary directories, not links or user files.
foreach ($item in @($new.files)) {
    $parts = ([string]$item.path).Split('/')
    $cursor = $target
    for ($i = 0; $i -lt $parts.Length - 1; $i++) {
        $cursor = Join-Path $cursor $parts[$i]
        if (Test-Path -LiteralPath $cursor) {
            $node = Get-Item -LiteralPath $cursor -Force
            if (-not $node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unsafe install directory: $cursor" }
        }
    }
}
# Check locks before touching any managed file. Never close apps, kill processes or elevate.
$locks = @()
try {
    if ($old) {
        foreach ($item in @($old.files)) {
            $file = Join-Path $target (([string]$item.path).Replace('/', '\'))
            $locks += [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        }
        $locks += [IO.File]::Open((Join-Path $target 'portable-manifest.json'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
    }
} catch {
    throw "Application files are in use or inaccessible; close the application and retry. $($_.Exception.Message)"
} finally { foreach ($lock in $locks) { $lock.Dispose() } }
$parent = Split-Path -Parent $target
if (-not (Test-Path -LiteralPath $parent -PathType Container)) { throw "Install parent does not exist: $parent" }
$transaction = Join-Path $parent ('.qe-update-' + [guid]::NewGuid().ToString('N'))
$incoming = Join-Path $transaction 'incoming'
$backup = Join-Path $transaction 'backup'
$created = @()
$replaced = @()
try {
    New-Item -ItemType Directory -Path $incoming -Force | Out-Null
    New-Item -ItemType Directory -Path $backup -Force | Out-Null
    foreach ($item in @($new.files)) {
        $p = ([string]$item.path).Replace('/', '\')
        $file = Join-Path $incoming $p
        New-Item -ItemType Directory -Path (Split-Path -Parent $file) -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $source $p) -Destination $file -ErrorAction Stop
        if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -cne ([string]$item.sha256).ToUpperInvariant()) { throw "Staged file changed: $file" }
    }
    Copy-Item -LiteralPath (Join-Path $source 'portable-manifest.json') -Destination (Join-Path $incoming 'portable-manifest.json')
    if (-not (Test-Path -LiteralPath $target)) {
        New-Item -ItemType Directory -Path $target | Out-Null
    }
    foreach ($item in @($new.files)) {
        $p = ([string]$item.path).Replace('/', '\')
        $dest = Join-Path $target $p
        New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
        if (Test-Path -LiteralPath $dest) {
            $saved = Join-Path $backup $p
            New-Item -ItemType Directory -Path (Split-Path -Parent $saved) -Force | Out-Null
            Move-Item -LiteralPath $dest -Destination $saved -ErrorAction Stop
            $replaced += $p
        } else { $created += $p }
        Move-Item -LiteralPath (Join-Path $incoming $p) -Destination $dest -ErrorAction Stop
    }
    $oldManifest = Join-Path $target 'portable-manifest.json'
    if (Test-Path -LiteralPath $oldManifest) { Move-Item -LiteralPath $oldManifest -Destination (Join-Path $backup 'portable-manifest.json') -ErrorAction Stop; $replaced += 'portable-manifest.json' }
    else { $created += 'portable-manifest.json' }
    Move-Item -LiteralPath (Join-Path $incoming 'portable-manifest.json') -Destination $oldManifest -ErrorAction Stop
    Write-Host "Installed QuickExtract $version in $target; existing password vault and user content were untouched."
} catch {
    $failure = $_
    foreach ($p in @($created) + @($replaced)) {
        $dest = Join-Path $target $p
        if (Test-Path -LiteralPath $dest -PathType Leaf) { Remove-Item -LiteralPath $dest -Force -ErrorAction SilentlyContinue }
    }
    foreach ($p in $replaced) {
        $saved = Join-Path $backup $p
        if (Test-Path -LiteralPath $saved -PathType Leaf) {
            $dest = Join-Path $target $p
            Move-Item -LiteralPath $saved -Destination $dest -ErrorAction SilentlyContinue
        }
    }
    throw "Install failed and managed files were rolled back (inspect $transaction if recovery failed): $failure"
} finally {
    # Preserve any rollback files if restoring failed rather than deleting the only copy.
    if (Test-Path -LiteralPath $backup) {
        if (@(Get-ChildItem -LiteralPath $backup -File -Recurse -Force).Count -eq 0) {
            Remove-Item -LiteralPath $transaction -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
