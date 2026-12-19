# Build and publish the portable package into a local installation without touching user runtime data.
[CmdletBinding()]
param([string]$InstallDirectory, [switch]$ProjectRuntime)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
if (-not $PSBoundParameters.ContainsKey('InstallDirectory')) {
    if ((Split-Path -Leaf $projectRoot) -cne 'workspace') {
        throw 'Default installation requires a project directory named workspace; pass -InstallDirectory explicitly.'
    }
    $InstallDirectory = Split-Path -Parent $projectRoot
}
if ([string]::IsNullOrWhiteSpace($InstallDirectory)) { throw 'InstallDirectory cannot be empty.' }
if ($ProjectRuntime -and (Split-Path -Leaf $projectRoot) -cne 'workspace') { throw '-ProjectRuntime requires a project source directory named workspace.' }
$target = [IO.Path]::GetFullPath($InstallDirectory)
$source = [IO.Path]::GetFullPath($projectRoot)
if ($target.TrimEnd('\') -ieq ([IO.Path]::GetPathRoot($target)).TrimEnd('\')) {
    throw 'Choose a dedicated installation directory, not a drive root.'
}
if ($target.TrimEnd('\') -ieq $source.TrimEnd('\') -or $target.StartsWith($source.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'InstallDirectory cannot be the source project or inside it.'
}
if ($ProjectRuntime -and $target.TrimEnd('\') -ine (Split-Path -Parent $source).TrimEnd('\')) {
    throw '-ProjectRuntime only accepts this source workspace parent as the project installation root.'
}
if ($ProjectRuntime -and -not (Test-Path -LiteralPath (Join-Path $target 'portable-manifest.json') -PathType Leaf)) {
    throw '-ProjectRuntime requires an existing managed portable installation.'
}
if (Test-Path -LiteralPath $target) {
    $node = Get-Item -LiteralPath $target -Force
    if (-not $node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unsafe installation directory: $target"
    }
    if (-not $ProjectRuntime -and (Get-Acl -LiteralPath $target -ErrorAction Stop).Sddl -match '\(ML;[^)]*;;;LW\)') {
        throw "Low-integrity target: $target. Use an independent ordinary-user location such as LocalAppData\\QuickExtract\\App; do not change permissions."
    }
}
# The installer validates the package and rolls back managed files on a failed install.
& (Join-Path $PSScriptRoot 'Build-Release.ps1')
if (-not $?) { throw 'Build-Release.ps1 failed.' }
$workRoot = Join-Path $target '.work'
if (Test-Path -LiteralPath $workRoot) {
    $node = Get-Item -LiteralPath $workRoot -Force
    if (-not $node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unsafe work directory: $workRoot"
    }
}
New-Item -ItemType Directory -Path $workRoot -Force | Out-Null
$stage = Join-Path $workRoot ('publish-' + [guid]::NewGuid().ToString('N'))
$buildOutput = Join-Path $stage 'package'
$unpacked = Join-Path $stage 'unpacked'
$packageName = 'QuickExtract-0.7.5.zip'
$zip = Join-Path $buildOutput $packageName
$published = $false
try {
    New-Item -ItemType Directory -Path $buildOutput, $unpacked -Force | Out-Null
    & (Join-Path $PSScriptRoot 'New-PortablePackage.ps1') -OutputDirectory $buildOutput
    if (-not $?) { throw 'New-PortablePackage.ps1 failed.' }
    if (-not (Test-Path -LiteralPath $zip -PathType Leaf)) { throw "Expected package missing: $zip" }
    Expand-Archive -LiteralPath $zip -DestinationPath $unpacked -ErrorAction Stop
    $packages = Join-Path $target 'packages'
    if (Test-Path -LiteralPath $packages) {
        $node = Get-Item -LiteralPath $packages -Force
        if (-not $node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Unsafe packages directory: $packages"
        }
    }
    New-Item -ItemType Directory -Path $packages -Force | Out-Null
    # Make the ZIP available for publication before installing; no old ZIP is changed yet.
    $candidate = Join-Path $packages ('.qe-publish-' + [guid]::NewGuid().ToString('N') + '.zip')
    Copy-Item -LiteralPath $zip -Destination $candidate -ErrorAction Stop
    try {
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -cne (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash) {
            throw 'Copied package hash mismatch.'
        }
        $finalZip = Join-Path $packages $packageName
        $oldZip = Join-Path $stage 'previous-package.zip'
        $hadOldZip = Test-Path -LiteralPath $finalZip
        if ($hadOldZip) { Move-Item -LiteralPath $finalZip -Destination $oldZip -ErrorAction Stop }
        try {
            Move-Item -LiteralPath $candidate -Destination $finalZip -ErrorAction Stop
            # The installer validates inputs and rolls back managed files if installation fails.
            & (Join-Path $PSScriptRoot 'Install-PortablePackage.ps1') -PackageDirectory $unpacked -InstallDirectory $target -ProjectRuntime:$ProjectRuntime
            if (-not $?) { throw 'Install-PortablePackage.ps1 failed.' }
        } catch {
            if (Test-Path -LiteralPath $finalZip) { Remove-Item -LiteralPath $finalZip -Force -ErrorAction Stop }
            if ($hadOldZip -and (Test-Path -LiteralPath $oldZip)) {
                Move-Item -LiteralPath $oldZip -Destination $finalZip -ErrorAction Stop
            }
            throw
        }
        $published = $true
        # Preserve older ZIP files in packages: callers may need them for rollback.
        Write-Host "Published $finalZip and installed QuickExtract in $target"
    } finally {
        if (Test-Path -LiteralPath $candidate) { Remove-Item -LiteralPath $candidate -Force -ErrorAction SilentlyContinue }
    }
} finally {
    # Keep the staging area on failure for diagnosis; only a successful publish deletes this run's files.
    if ($published) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction Stop }
}
