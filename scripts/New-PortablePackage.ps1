# Build a portable 0.7.7 package from explicitly selected release files only.
[CmdletBinding()]
param([string]$OutputDirectory = (Join-Path (Split-Path -Parent $PSScriptRoot) 'release\packages'))
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = '0.7.7'
$desktop = Join-Path $root 'release\QuickExtract'
$web = Join-Path $root 'release\Web'
$allowed = [ordered]@{
    'QuickExtract.exe' = (Join-Path $desktop 'QuickExtract.exe')
    'QuickExtract-Web.exe' = (Join-Path $web 'Start-Web.exe')
    'runtime/desktop/quickextract-worker.exe' = (Join-Path $desktop 'quickextract-worker.exe')
    'runtime/desktop/7zip/7z.exe' = (Join-Path $desktop '7zip\7z.exe')
    'runtime/desktop/7zip/7z.dll' = (Join-Path $desktop '7zip\7z.dll')
    'runtime/desktop/7zip/License.txt' = (Join-Path $desktop '7zip\License.txt')
    'runtime/desktop/7zip/readme.txt' = (Join-Path $desktop '7zip\readme.txt')
    'runtime/web/quickextract-api.exe' = (Join-Path $web 'quickextract-api.exe')
    'runtime/web/quickextract-worker.exe' = (Join-Path $web 'quickextract-worker.exe')
    'runtime/web/7zip/7z.exe' = (Join-Path $web '7zip\7z.exe')
    'runtime/web/7zip/7z.dll' = (Join-Path $web '7zip\7z.dll')
    'runtime/web/7zip/License.txt' = (Join-Path $web '7zip\License.txt')
    'runtime/web/7zip/readme.txt' = (Join-Path $web '7zip\readme.txt')
    'runtime/web/web/index.html' = (Join-Path $web 'web\index.html')
    'LICENSE-NOTICE.md' = (Join-Path $root 'LICENSE-NOTICE.md')
}
# Include only the Vite assets actually referenced by index.html.
$index = Join-Path $web 'web\index.html'
if (-not (Test-Path -LiteralPath $index -PathType Leaf)) { throw "Missing release asset: $index" }
$markup = Get-Content -LiteralPath $index -Raw
$assetNames = @([regex]::Matches($markup, '(?:/|\./)assets/([a-zA-Z0-9_.-]+\.(?:js|css))') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
if ($assetNames.Count -eq 0) { throw 'No referenced assets in release index.html' }
foreach ($name in $assetNames) { $allowed["runtime/web/web/assets/$name"] = Join-Path $web "web\assets\$name" }
foreach ($source in $allowed.Values) {
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing release file: $source" }
    if ((Get-Item -LiteralPath $source -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point in package input: $source" }
}
# Release binaries may not carry Windows version resources; reject a mismatching version if present.
foreach ($binary in @($allowed['QuickExtract.exe'], $allowed['QuickExtract-Web.exe'], $allowed['runtime/web/quickextract-api.exe'])) {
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
    $readme = Join-Path $stage 'QuickExtract-Readme.txt'
    $readmeLines = @(
        "QuickExtract 0.7.7 便携版",
        "",
        "双击 QuickExtract.exe 启动桌面版；双击 QuickExtract-Web.exe 启动本地 Web 版。",
        "请保持两个启动程序、runtime 目录、许可证及此说明处于同一个目录。",
        "多层压缩的物理分卷（.001、.002…）与 .qesplit.json 清单可在授权输入范围内跨子目录匹配；缺卷或清单无效时拒绝重组。逐层密码须按外层到内层提供；RAR/ZIP 原生分卷和此清单格式不同。支持通过密码标准输入安全解压加密的原生 RAR .partN.rar 分卷；加密的原生 ZIP 分卷不支持安全解压。",
        "安装或更新：先解压到独立目录，在普通权限 PowerShell 中从项目仓库运行 scripts/Install-PortablePackage.ps1 -PackageDirectory '<解压目录>'；默认安装到当前用户 LocalAppData\QuickExtract\App，亦可显式指定独立的 -InstallDirectory；可选 -CreateShortcuts 创建用户开始菜单快捷方式。先退出程序并备份资料，不要搬移低完整性 EXE、改动系统权限或从异常低完整性进程安装。",
        "安装程序不会覆盖 workspace、data、packages 中的个人内容；同名快捷方式也不会覆盖。",
        "第三方组件许可证详见 LICENSE-NOTICE.md 和 runtime 下 7zip 目录内的许可证。"
    )
    $readmeContent = $readmeLines -join [Environment]::NewLine
    Set-Content -LiteralPath $readme -Value $readmeContent -Encoding UTF8
    $entries += [ordered]@{ path = 'QuickExtract-Readme.txt'; sha256 = (Get-FileHash -LiteralPath $readme -Algorithm SHA256).Hash.ToLowerInvariant() }
    $manifest = [ordered]@{ product = 'QuickExtract'; version = $version; files = $entries }
    $manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $stage 'portable-manifest.json') -Encoding UTF8
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $package -CompressionLevel Optimal -ErrorAction Stop
    Write-Host "Created $package"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
