# Manually install an extracted QuickExtract-0.6.2.zip; no elevation or process termination.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$PackageDirectory,
    [string]$InstallDirectory = 'E:\QuickExtract'
)
$ErrorActionPreference = 'Stop'
$version = '0.6.2'
$oldPattern = '^(?:QuickExtract\.exe|quickextract-worker\.exe|LICENSE-NOTICE\.md|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|Web/(?:Start-Web\.exe|quickextract-api\.exe|quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css))))$'
$newPattern = '^(?:QuickExtract\.exe|QuickExtract-Web\.exe|LICENSE-NOTICE\.md|使用说明\.txt|runtime/(?:desktop/(?:quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt))|web/(?:quickextract-api\.exe|quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css)))))$'
function Assert-OrdinaryDirectory([string]$path) {
    if (Test-Path -LiteralPath $path) {
        $node = Get-Item -LiteralPath $path -Force
        if (-not $node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unsafe directory or linked path: $path" }
    }
}
function Read-Manifest([string]$directory) {
    $file = Join-Path $directory 'portable-manifest.json'
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing portable-manifest.json: $directory" }
    if ((Get-Item -LiteralPath $file -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked manifest: $file" }
    $manifest = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
    if ($manifest.product -cne 'QuickExtract' -or $manifest.version -cnotmatch '^0\.6\.[12]$') { throw "Unsupported QuickExtract manifest: $file" }
    $pattern = if ($manifest.version -ceq '0.6.2') { $newPattern } else { $oldPattern }
    $required = if ($manifest.version -ceq '0.6.2') {
        @('QuickExtract.exe','QuickExtract-Web.exe','LICENSE-NOTICE.md','使用说明.txt','runtime/desktop/quickextract-worker.exe','runtime/desktop/7zip/7z.exe','runtime/desktop/7zip/7z.dll','runtime/desktop/7zip/License.txt','runtime/desktop/7zip/readme.txt','runtime/web/quickextract-api.exe','runtime/web/quickextract-worker.exe','runtime/web/7zip/7z.exe','runtime/web/7zip/7z.dll','runtime/web/7zip/License.txt','runtime/web/7zip/readme.txt','runtime/web/web/index.html')
    } else {
        @('QuickExtract.exe','quickextract-worker.exe','LICENSE-NOTICE.md','7zip/7z.exe','7zip/7z.dll','7zip/License.txt','7zip/readme.txt','Web/Start-Web.exe','Web/quickextract-api.exe','Web/quickextract-worker.exe','Web/7zip/7z.exe','Web/7zip/7z.dll','Web/7zip/License.txt','Web/7zip/readme.txt','Web/web/index.html')
    }
    $seen = @{}
    foreach ($item in @($manifest.files)) {
        $p = [string]$item.path
        if ($p -cnotmatch $pattern -or $p.Contains('..')) { throw "Unsafe manifest entry: $p" }
        if ($seen.ContainsKey($p)) { throw "Duplicate manifest entry: $p" }
        $seen[$p] = $true
        if ([string]$item.sha256 -cnotmatch '^[a-fA-F0-9]{64}$') { throw "Invalid hash: $p" }
        $entryFile = Join-Path $directory ($p.Replace('/', '\'))
        $parts = $p.Split('/')
        $folder = $directory
        for ($i = 0; $i -lt $parts.Length - 1; $i++) {
            $folder = Join-Path $folder $parts[$i]
            Assert-OrdinaryDirectory $folder
        }
        if (-not (Test-Path -LiteralPath $entryFile -PathType Leaf)) { throw "Missing file: $entryFile" }
        if ((Get-Item -LiteralPath $entryFile -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked file: $entryFile" }
        if ((Get-FileHash -LiteralPath $entryFile -Algorithm SHA256).Hash -ine ([string]$item.sha256)) { throw "Hash mismatch: $entryFile" }
    }
    foreach ($p in $required) { if (-not $seen.ContainsKey($p)) { throw "Missing required entry: $p" } }
    return $manifest
}
$source = [IO.Path]::GetFullPath($PackageDirectory).TrimEnd('\')
$target = [IO.Path]::GetFullPath($InstallDirectory).TrimEnd('\')
if ($target -ieq ([IO.Path]::GetPathRoot($target)).TrimEnd('\')) { throw 'Choose a dedicated installation directory, not a drive root' }
if ($source -ieq $target -or $target.StartsWith($source + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Package directory must be independent of the installation' }
$work = Join-Path $target '.work'
# Accept an isolated extraction under .work or the publisher's exact .work/publish-<guid>/unpacked layout.
$sourceParent = Split-Path -Parent $source
$sourceInWork = ($source.StartsWith($work + '\', [StringComparison]::OrdinalIgnoreCase) -and $sourceParent -ieq $work)
$publisher = Split-Path -Leaf $sourceParent
$sourceInPublish = ((Split-Path -Leaf $source) -ceq 'unpacked' -and
    (Split-Path -Parent $sourceParent) -ieq $work -and $publisher -cmatch '^publish-[a-fA-F0-9]{32}$')
if ($source.StartsWith($target + '\', [StringComparison]::OrdinalIgnoreCase) -and -not ($sourceInWork -or $sourceInPublish)) { throw 'Package inside installation must be a direct child of .work or publish-<guid>/unpacked' }
if (-not (Test-Path -LiteralPath $source -PathType Container)) { throw "Package directory missing: $source" }
Assert-OrdinaryDirectory $source
if ($sourceInWork -or $sourceInPublish) { Assert-OrdinaryDirectory $work }
if ($sourceInPublish) { Assert-OrdinaryDirectory $sourceParent }
$new = Read-Manifest $source
if ($new.version -cne $version) { throw "Expected package version $version" }
$expected = @{'portable-manifest.json' = $true}
foreach ($item in @($new.files)) { $expected[[string]$item.path] = $true }
$packageFiles = @(Get-ChildItem -LiteralPath $source -Recurse -File -Force)
foreach ($file in $packageFiles) {
    $relative = $file.FullName.Substring($source.Length + 1).Replace('\','/')
    if (-not $expected.ContainsKey($relative) -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unexpected or linked package file: $relative" }
}
foreach ($folder in @(Get-ChildItem -LiteralPath $source -Recurse -Directory -Force)) {
    if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked package folder: $($folder.FullName)" }
}
if ($packageFiles.Count -ne $expected.Count) { throw 'Package contains missing or duplicate files' }
$parent = Split-Path -Parent $target
if (-not (Test-Path -LiteralPath $parent -PathType Container)) { throw "Install parent does not exist: $parent" }
Assert-OrdinaryDirectory $parent
Assert-OrdinaryDirectory $target
Assert-OrdinaryDirectory $work
$old = $null
if (Test-Path -LiteralPath (Join-Path $target 'portable-manifest.json')) { $old = Read-Manifest $target }
$previous = @{}
if ($old) { foreach ($item in @($old.files)) { $previous[[string]$item.path] = $item } }
$next = @{}
foreach ($item in @($new.files)) { $next[[string]$item.path] = $true }
foreach ($item in @($new.files)) {
    $p = [string]$item.path
    $existing = Join-Path $target ($p.Replace('/', '\'))
    if ((Test-Path -LiteralPath $existing) -and -not $previous.ContainsKey($p)) { throw "Existing user content would be overwritten: $existing" }
}
# Validate existing ancestors for every installed path and refuse junctions and user files.
foreach ($p in @($next.Keys) + @($previous.Keys)) {
    $parts = $p.Split('/')
    $cursor = $target
    for ($i = 0; $i -lt $parts.Length - 1; $i++) {
        $cursor = Join-Path $cursor $parts[$i]
        Assert-OrdinaryDirectory $cursor
    }
}
# Open all old managed files exclusively, then release them before changing anything.
$locks = @()
try {
    if ($old) {
        foreach ($p in $previous.Keys) { $locks += [IO.File]::Open((Join-Path $target ($p.Replace('/', '\'))), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None) }
        $locks += [IO.File]::Open((Join-Path $target 'portable-manifest.json'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
    }
} catch {
    throw "Application files are in use or inaccessible; close the application and retry. $($_.Exception.Message)"
} finally { foreach ($lock in $locks) { $lock.Dispose() } }
$transaction = Join-Path $work ('.qe-update-' + [guid]::NewGuid().ToString('N'))
$incoming = Join-Path $transaction 'incoming'
$backup = Join-Path $transaction 'backup'
$created = [System.Collections.Generic.List[string]]::new()
$saved = [System.Collections.Generic.List[string]]::new()
$committed = $false
try {
    New-Item -ItemType Directory -Path $work -Force | Out-Null
    New-Item -ItemType Directory -Path $incoming -Force | Out-Null
    New-Item -ItemType Directory -Path $backup -Force | Out-Null
    foreach ($item in @($new.files)) {
        $p = ([string]$item.path).Replace('/', '\')
        $file = Join-Path $incoming $p
        New-Item -ItemType Directory -Path (Split-Path -Parent $file) -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $source $p) -Destination $file -ErrorAction Stop
        if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ine ([string]$item.sha256)) { throw "Staged file changed: $file" }
    }
    Copy-Item -LiteralPath (Join-Path $source 'portable-manifest.json') -Destination (Join-Path $incoming 'portable-manifest.json') -ErrorAction Stop
    if (-not (Test-Path -LiteralPath $target)) { New-Item -ItemType Directory -Path $target | Out-Null }
    # Move old managed files, including obsolete paths, into the transaction before new files.
    foreach ($p in $previous.Keys) {
        $dest = Join-Path $target ($p.Replace('/', '\'))
        if ((Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash -ine ([string]$previous[$p].sha256)) { throw "Managed file changed during install: $dest" }
        $savedFile = Join-Path $backup ($p.Replace('/', '\'))
        New-Item -ItemType Directory -Path (Split-Path -Parent $savedFile) -Force | Out-Null
        Move-Item -LiteralPath $dest -Destination $savedFile -ErrorAction Stop
        $saved.Add($p)
    }
    foreach ($item in @($new.files)) {
        $p = [string]$item.path
        $dest = Join-Path $target ($p.Replace('/', '\'))
        New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
        if (Test-Path -LiteralPath $dest) { throw "Unregistered install conflict: $dest" }
        Move-Item -LiteralPath (Join-Path $incoming ($p.Replace('/', '\'))) -Destination $dest -ErrorAction Stop
        $created.Add($p)
    }
    $manifestPath = Join-Path $target 'portable-manifest.json'
    if ($old) {
        $savedManifest = Join-Path $backup 'portable-manifest.json'
        Move-Item -LiteralPath $manifestPath -Destination $savedManifest -ErrorAction Stop
        $saved.Add('portable-manifest.json')
    } elseif (Test-Path -LiteralPath $manifestPath) { throw "Unregistered install conflict: $manifestPath" }
    Move-Item -LiteralPath (Join-Path $incoming 'portable-manifest.json') -Destination $manifestPath -ErrorAction Stop
    $created.Add('portable-manifest.json')
    $committed = $true
    Write-Host "Installed QuickExtract $version in $target; workspace, data and packages were untouched."
} catch {
    $failure = $_
    $recovery = @()
    # Never remove an unexpected replacement: retain the original in backup if restoration cannot proceed.
    foreach ($p in $created) {
        $dest = Join-Path $target ($p.Replace('/', '\'))
        if (Test-Path -LiteralPath $dest -PathType Leaf) {
            $known = if ($p -eq 'portable-manifest.json') { Join-Path $incoming 'portable-manifest.json' } else { Join-Path $incoming ($p.Replace('/', '\')) }
            try { Move-Item -LiteralPath $dest -Destination $known -ErrorAction Stop }
            catch { $recovery += "Could not remove new file $dest : $_" }
        }
    }
    foreach ($p in $saved) {
        $savedFile = Join-Path $backup ($p.Replace('/', '\'))
        $dest = Join-Path $target ($p.Replace('/', '\'))
        if (Test-Path -LiteralPath $savedFile -PathType Leaf) {
            try {
                if (Test-Path -LiteralPath $dest) { throw "Destination occupied: $dest" }
                Move-Item -LiteralPath $savedFile -Destination $dest -ErrorAction Stop
            } catch { $recovery += "Could not restore $dest : $_" }
        }
    }
    $suffix = if ($recovery.Count) { " Recovery incomplete: $($recovery -join '; '); backups preserved at $backup" } else { ' Managed files were rolled back.' }
    throw "Install failed: $failure.$suffix"
} finally {
    # A failed restore must never destroy the only surviving backup.
    if (Test-Path -LiteralPath $transaction) {
        $remaining = @(Get-ChildItem -LiteralPath $backup -Recurse -File -Force -ErrorAction SilentlyContinue)
        if ($committed) { Remove-Item -LiteralPath $transaction -Recurse -Force -ErrorAction Stop }
        elseif ($remaining.Count -eq 0) { Remove-Item -LiteralPath $transaction -Recurse -Force -ErrorAction SilentlyContinue }
    }
}
# Remove only directories of obsolete managed paths after the transaction commits and only if empty.
if ($old) {
    $folders = @($previous.Keys | Where-Object { -not $next.ContainsKey($_) } | ForEach-Object {
        $p = $_
        while ($p.Contains('/')) { $p = $p.Substring(0, $p.LastIndexOf('/')); $p }
    } | Sort-Object -Unique | Sort-Object { $_.Length } -Descending)
    foreach ($folder in $folders) {
        $path = Join-Path $target ($folder.Replace('/', '\'))
        if ((Test-Path -LiteralPath $path -PathType Container) -and @(Get-ChildItem -LiteralPath $path -Force).Count -eq 0) {
            Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
        }
    }
}
