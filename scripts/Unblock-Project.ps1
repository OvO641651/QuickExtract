$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$roots = @($root, (Join-Path $root 'release'))
foreach ($path in $roots) {
    if (-not (Test-Path -LiteralPath $path)) { continue }
    Get-ChildItem -LiteralPath $path -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\(\.build-tools|target|node_modules|\.dsh-meow)\\' } |
        Unblock-File -ErrorAction SilentlyContinue
}
Write-Host 'Done. Downloaded-file zone markers were cleared for project files and release artifacts.'
