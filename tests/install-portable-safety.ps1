# Isolated manual regression: install 0.7.5, upgrade 0.7.6, preserve user data,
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
    if ($old.version -cne '0.7.5' -or $current.version -cne '0.7.6') { throw 'Expected real 0.7.5 and 0.7.6 packages' }
    # Seed a legacy deployment only inside this uniquely owned test directory.
    New-Item -ItemType Directory -Path $target | Out-Null
    Copy-Item -Path (Join-Path $prior '*') -Destination $target -Recurse -Force
    $data = Join-Path $target 'data'
    New-Item -ItemType Directory -Path $data | Out-Null
    $sentinel = Join-Path $data 'do-not-touch.txt'
    'personal-data' | Set-Content -LiteralPath $sentinel -Encoding UTF8
    & $installer -PackageDirectory $new -InstallDirectory $target
    if ((Get-Content -LiteralPath $sentinel -Raw).Trim() -cne 'personal-data') { throw 'Installer changed user data' }
    if ((Get-Content -LiteralPath (Join-Path $target 'portable-manifest.json') -Raw | ConvertFrom-Json).version -cne '0.7.6') { throw 'Old-package upgrade did not commit' }
    # Project mode is opt-in and must reject a normal installation without a project workspace.
    try { & $installer -PackageDirectory $new -InstallDirectory $target -ProjectRuntime; throw 'Project mode accepted a non-project install' }
    catch { if ($_.Exception.Message -eq 'Project mode accepted a non-project install') { throw } }
    # Exercise project mode only inside an isolated copy; never change the real project root.
    $projectTarget = Join-Path $case 'project install'
    New-Item -ItemType Directory -Path $projectTarget | Out-Null
    Copy-Item -Path (Join-Path $prior '*') -Destination $projectTarget -Recurse -Force
    $projectScripts = Join-Path $projectTarget 'workspace\scripts'
    New-Item -ItemType Directory -Path $projectScripts -Force | Out-Null
    'test workspace' | Set-Content -LiteralPath (Join-Path $projectScripts 'Build-Release.ps1')
    'test workspace' | Set-Content -LiteralPath (Join-Path $projectScripts 'Install-PortablePackage.ps1')
    $projectData = Join-Path $projectTarget 'data'
    New-Item -ItemType Directory -Path $projectData | Out-Null
    'do-not-touch' | Set-Content -LiteralPath (Join-Path $projectData 'sentinel.txt')
    & $installer -PackageDirectory $new -InstallDirectory $projectTarget -ProjectRuntime
    if ((Get-Content -LiteralPath (Join-Path $projectTarget 'data\sentinel.txt') -Raw).Trim() -cne 'do-not-touch' -or
        (Get-Content -LiteralPath (Join-Path $projectScripts 'Build-Release.ps1') -Raw).Trim() -cne 'test workspace') {
        throw 'Project runtime upgrade changed data or workspace'
    }
    if ((Get-Content -LiteralPath (Join-Path $projectTarget 'portable-manifest.json') -Raw | ConvertFrom-Json).version -cne '0.7.6') { throw 'Project runtime upgrade did not commit' }
    # A file in the target path is never a valid installation directory.
    $blocked = Join-Path $unsafe 'occupied'
    New-Item -ItemType File -Path $blocked | Out-Null
    try { & $installer -PackageDirectory $new -InstallDirectory $blocked; throw 'Installer accepted an unsafe target' }
    catch { if ($_.Exception.Message -eq 'Installer accepted an unsafe target') { throw } }
    Write-Host 'PASS: isolated paths with spaces, real 0.7.5 → 0.7.6 upgrade, project opt-in, user data preserved, unsafe target rejected.'
    $clean = $true
} finally {
    if ($clean -and (Test-Path -LiteralPath $case)) { Remove-Item -LiteralPath $case -Recurse -Force -ErrorAction Stop }
    elseif (Test-Path -LiteralPath $case) { Write-Warning "Test files retained for diagnosis: $case" }
}
