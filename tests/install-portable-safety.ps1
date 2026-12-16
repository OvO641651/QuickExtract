# Isolated manual regression: install 0.6.2, upgrade 0.6.3, preserve user data,
# reject an unsafe target. No changes to an actual deployed application.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Package,
    [Parameter(Mandatory = $true)][string]$PreviousPackage,
    [Parameter(Mandatory = $true)][string]$ScratchRoot
)
$ErrorActionPreference = 'Stop'
$workspace = Split-Path -Parent $PSScriptRoot
$installer = Join-Path $workspace 'scripts\Install-PortablePackage.ps1'
$root = [IO.Path]::GetFullPath($ScratchRoot)
foreach ($zip in @($Package, $PreviousPackage)) {
    if (-not (Test-Path -LiteralPath $zip -PathType Leaf)) { throw "Missing package: $zip" }
    if ((Get-Item -LiteralPath $zip -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked package: $zip" }
}
if (-not (Test-Path -LiteralPath $root -PathType Container)) { throw "ScratchRoot must already exist: $root" }
if ((Get-Item -LiteralPath $root -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked ScratchRoot: $root" }
$case = Join-Path $root ('portable install with spaces ' + [guid]::NewGuid().ToString('N'))
$prior = Join-Path $case 'old package'
$new = Join-Path $case 'new package'
$target = Join-Path $case 'normal install'
$unsafe = Join-Path $case 'unsafe target'
$clean = $false
try {
    New-Item -ItemType Directory -Path $prior, $new, $unsafe -Force | Out-Null
    Expand-Archive -LiteralPath $PreviousPackage -DestinationPath $prior -ErrorAction Stop
    Expand-Archive -LiteralPath $Package -DestinationPath $new -ErrorAction Stop
    $old = Get-Content -LiteralPath (Join-Path $prior 'portable-manifest.json') -Raw | ConvertFrom-Json
    $current = Get-Content -LiteralPath (Join-Path $new 'portable-manifest.json') -Raw | ConvertFrom-Json
    if ($old.version -cne '0.6.2' -or $current.version -cne '0.6.3') { throw 'Expected real 0.6.2 and 0.6.3 packages' }
    # Seed a legacy deployment only inside this uniquely owned test directory.
    New-Item -ItemType Directory -Path $target | Out-Null
    Copy-Item -Path (Join-Path $prior '*') -Destination $target -Recurse -Force
    $data = Join-Path $target 'data'
    New-Item -ItemType Directory -Path $data | Out-Null
    $sentinel = Join-Path $data 'do-not-touch.txt'
    'personal-data' | Set-Content -LiteralPath $sentinel -Encoding UTF8
    & $installer -PackageDirectory $new -InstallDirectory $target
    if ((Get-Content -LiteralPath $sentinel -Raw).Trim() -cne 'personal-data') { throw 'Installer changed user data' }
    if ((Get-Content -LiteralPath (Join-Path $target 'portable-manifest.json') -Raw | ConvertFrom-Json).version -cne '0.6.3') { throw 'Old-package upgrade did not commit' }
    # A file in the target path is never a valid installation directory.
    $blocked = Join-Path $unsafe 'occupied'
    New-Item -ItemType File -Path $blocked | Out-Null
    try { & $installer -PackageDirectory $new -InstallDirectory $blocked; throw 'Installer accepted an unsafe target' }
    catch { if ($_.Exception.Message -eq 'Installer accepted an unsafe target') { throw } }
    Write-Host 'PASS: isolated paths with spaces, real 0.6.2 upgrade, user data preserved, unsafe target rejected.'
    $clean = $true
} finally {
    if ($clean -and (Test-Path -LiteralPath $case)) { Remove-Item -LiteralPath $case -Recurse -Force -ErrorAction Stop }
    elseif (Test-Path -LiteralPath $case) { Write-Warning "Test files retained for diagnosis: $case" }
}
