# Manually install an extracted QuickExtract-0.7.7.zip; no elevation, DACL changes or process termination.
# -ProjectRuntime explicitly upgrades an already managed project root and labels only verified release files.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$PackageDirectory,
    [string]$InstallDirectory,
    [switch]$CreateShortcuts,
    [switch]$ProjectRuntime
)
$ErrorActionPreference = 'Stop'
$version = '0.7.7'
# Without an explicit target, install separately under the current ordinary user's profile.
$perUserDefault = -not $PSBoundParameters.ContainsKey('InstallDirectory')
if ($perUserDefault) {
    $local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ([string]::IsNullOrWhiteSpace($local)) { throw 'LocalAppData is unavailable; pass -InstallDirectory explicitly.' }
    $InstallDirectory = Join-Path $local 'QuickExtract\App'
}
if ([string]::IsNullOrWhiteSpace($InstallDirectory)) { throw 'InstallDirectory cannot be empty.' }
if ($ProjectRuntime -and $perUserDefault) { throw '-ProjectRuntime requires an explicit -InstallDirectory.' }
# Get-Acl omits mandatory labels and WindowsIdentity.Groups omits integrity SIDs.
# Read the actual TokenIntegrityLevel and LABEL_SECURITY_INFORMATION, read-only.
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) { throw 'Portable installation requires Windows.' }
if (-not ('QuickExtractInstallIntegrity' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class QuickExtractInstallIntegrity {
    [DllImport("kernel32.dll")]
    public static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    public static extern IntPtr LocalFree(IntPtr handle);
    [DllImport("advapi32.dll", SetLastError = true)]
    public static extern bool OpenProcessToken(IntPtr process, UInt32 access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true)]
    public static extern bool GetTokenInformation(IntPtr token, Int32 kind, IntPtr buffer, Int32 length, out Int32 returned);
    [DllImport("advapi32.dll")]
    public static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")]
    public static extern IntPtr GetSidSubAuthority(IntPtr sid, UInt32 index);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern UInt32 GetNamedSecurityInfoW(string path, Int32 objectType, UInt32 securityInformation,
        IntPtr owner, IntPtr group, IntPtr dacl, out IntPtr sacl, out IntPtr securityDescriptor);
    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool GetSecurityDescriptorSacl(IntPtr securityDescriptor,
        [MarshalAs(UnmanagedType.Bool)] out bool present, out IntPtr sacl,
        [MarshalAs(UnmanagedType.Bool)] out bool defaulted);
    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool GetAce(IntPtr acl, Int32 index, out IntPtr ace);
    public static Int32 SidRid(IntPtr sid) {
        if (sid == IntPtr.Zero) throw new InvalidOperationException("Missing integrity SID");
        IntPtr count = GetSidSubAuthorityCount(sid);
        if (count == IntPtr.Zero) throw new InvalidOperationException("Invalid integrity SID");
        int n = Marshal.ReadByte(count);
        if (n < 1 || n > 15) throw new InvalidOperationException("Invalid integrity SID subauthorities");
        return Marshal.ReadInt32(GetSidSubAuthority(sid, (UInt32)(n - 1)));
    }
    public static Int32 ProcessRid() {
        IntPtr token = IntPtr.Zero;
        if (!OpenProcessToken(GetCurrentProcess(), 0x0008, out token))
            throw new InvalidOperationException("OpenProcessToken: " + Marshal.GetLastWin32Error());
        try {
            int length = 0;
            GetTokenInformation(token, 25, IntPtr.Zero, 0, out length);
            if (length < IntPtr.Size || length > 65536)
                throw new InvalidOperationException("TokenIntegrityLevel length invalid");
            IntPtr buffer = Marshal.AllocHGlobal(length);
            try {
                int returned;
                if (!GetTokenInformation(token, 25, buffer, length, out returned))
                    throw new InvalidOperationException("GetTokenInformation: " + Marshal.GetLastWin32Error());
                return SidRid(Marshal.ReadIntPtr(buffer));
            } finally { Marshal.FreeHGlobal(buffer); }
        } finally { CloseHandle(token); }
    }
    public static Int32 FileLabelRid(string path) {
        IntPtr descriptor = IntPtr.Zero, requestedSacl;
        // SE_FILE_OBJECT = 1; LABEL_SECURITY_INFORMATION = 0x10.
        UInt32 status = GetNamedSecurityInfoW(path, 1, 0x10, IntPtr.Zero, IntPtr.Zero,
            IntPtr.Zero, out requestedSacl, out descriptor);
        if (status != 0) throw new InvalidOperationException("GetNamedSecurityInfoW(label): " + status);
        if (descriptor == IntPtr.Zero) throw new InvalidOperationException("Missing security descriptor");
        try {
            bool present, defaulted;
            IntPtr sacl;
            if (!GetSecurityDescriptorSacl(descriptor, out present, out sacl, out defaulted))
                throw new InvalidOperationException("GetSecurityDescriptorSacl: " + Marshal.GetLastWin32Error());
            // Absent mandatory label means Windows' default medium integrity, not low.
            if (!present || sacl == IntPtr.Zero) return 8192;
            int count = (UInt16)Marshal.ReadInt16(sacl, 4);
            for (int i = 0; i < count; i++) {
                IntPtr ace;
                if (!GetAce(sacl, i, out ace))
                    throw new InvalidOperationException("GetAce: " + Marshal.GetLastWin32Error());
                if (Marshal.ReadByte(ace) == 0x11) {
                    // SYSTEM_MANDATORY_LABEL_ACE = header (4) + mask (4) + SID.
                    return SidRid(IntPtr.Add(ace, 8));
                }
            }
            return 8192;
        } finally { LocalFree(descriptor); }
    }
}
'@
}
function Set-ManagedIntegrity([string]$path, [string]$level = 'M') {
    # Only a manifest-validated regular file may be relabelled, never a directory or DACL.
    $node = Get-Item -LiteralPath $path -Force -ErrorAction Stop
    if ($node.PSIsContainer -or ($node.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unsafe managed file for integrity label: $path" }
    & icacls.exe $path /setintegritylevel $level | Out-Null
    $expectedRid = if ($level -ceq 'H') { 12288 } else { 8192 }
    if ($LASTEXITCODE -ne 0 -or [QuickExtractInstallIntegrity]::FileLabelRid($path) -ne $expectedRid) {
        throw "Could not verify $level integrity on managed file: $path"
    }
}
function Assert-WorkerProbe([string]$workerPath, [string]$output) {
    $probeLine = @{ op = 'probe_output'; id = 'install-probe'; output = $output } | ConvertTo-Json -Compress
    $probeResponse = @($probeLine | & $workerPath 2>$null)
    if ($LASTEXITCODE -ne 0 -or $probeResponse.Count -ne 1) { throw "Worker probe failed: $workerPath" }
    $probe = $probeResponse[0] | ConvertFrom-Json
    if ($probe.id -cne 'install-probe' -or $probe.ok -ne $true) { throw "Worker cannot write the output location: $workerPath ($($probe.error))" }
    $tokenStep = @($probe.steps | Where-Object { $_.name -ceq 'process_token' })
    if ($tokenStep.Count -ne 1 -or $tokenStep[0].ok -ne $true -or $tokenStep[0].detail -notmatch '完整性=(?:中完整性|高完整性|系统完整性或更高)') {
        throw "Cannot confirm an ordinary-integrity worker process: $workerPath"
    }
}
function Assert-NormalIntegrity([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return }
    $node = Get-Item -LiteralPath $path -Force
    if ($node.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked installation path: $path" }
    if ([QuickExtractInstallIntegrity]::FileLabelRid($path) -lt 8192) {
        throw "Low-integrity installation path: $path. Open a normal PowerShell session and choose an independent ordinary-user location such as LocalAppData\QuickExtract\App; do not change Windows permissions."
    }
}
if ([QuickExtractInstallIntegrity]::ProcessRid() -lt 8192) {
    throw 'This PowerShell process has low integrity. Start a normal PowerShell session outside the low-integrity installation; do not change Windows permissions.'
}
$oldPattern = '^(?:QuickExtract\.exe|quickextract-worker\.exe|LICENSE-NOTICE\.md|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|Web/(?:Start-Web\.exe|quickextract-api\.exe|quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css))))$'
$newPattern = '^(?:QuickExtract\.exe|QuickExtract-Web\.exe|LICENSE-NOTICE\.md|QuickExtract-Readme\.txt|使用说明\.txt|runtime/(?:desktop/(?:quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt))|web/(?:quickextract-api\.exe|quickextract-worker\.exe|7zip/(?:7z\.exe|7z\.dll|License\.txt|readme\.txt)|web/(?:index\.html|assets/[A-Za-z0-9_.-]+\.(?:js|css)))))$'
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
    $manifest = [IO.File]::ReadAllText($file, [Text.Encoding]::UTF8) | ConvertFrom-Json
    if ($manifest.product -cne 'QuickExtract' -or $manifest.version -cnotmatch '^(?:0\.6\.[123]|0\.7\.[01234567])$') { throw "Unsupported QuickExtract manifest: $file" }
    $pattern = if ($manifest.version -cne '0.6.1') { $newPattern } else { $oldPattern }
    $required = if ($manifest.version -cne '0.6.1') {
        @('QuickExtract.exe','QuickExtract-Web.exe','LICENSE-NOTICE.md','runtime/desktop/quickextract-worker.exe','runtime/desktop/7zip/7z.exe','runtime/desktop/7zip/7z.dll','runtime/desktop/7zip/License.txt','runtime/desktop/7zip/readme.txt','runtime/web/quickextract-api.exe','runtime/web/quickextract-worker.exe','runtime/web/7zip/7z.exe','runtime/web/7zip/7z.dll','runtime/web/7zip/License.txt','runtime/web/7zip/readme.txt','runtime/web/web/index.html')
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
    $readmeNames = @('QuickExtract-Readme.txt', '使用说明.txt')
    $presentReadmeNames = @($readmeNames | Where-Object { $seen.ContainsKey($_) })
    if ($presentReadmeNames.Count -ne 1) { throw 'Manifest must contain exactly one supported README entry.' }
    if ($manifest.version -ceq '0.7.7' -and $presentReadmeNames[0] -cne 'QuickExtract-Readme.txt') { throw 'QuickExtract 0.7.7 packages must use QuickExtract-Readme.txt.' }
    return $manifest
}
$source = [IO.Path]::GetFullPath($PackageDirectory).TrimEnd('\')
$target = [IO.Path]::GetFullPath($InstallDirectory).TrimEnd('\')
if ($target -ieq ([IO.Path]::GetPathRoot($target)).TrimEnd('\')) { throw 'Choose a dedicated installation directory, not a drive root' }
if ($source -ieq $target -or $target.StartsWith($source + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Package directory must be independent of the installation' }
# Existing ancestors normally must be ordinary, normal-integrity locations.
# Project mode is restricted below to an existing managed project root; its existing low labels stay intact.
$ancestor = $target
while ($ancestor) {
    if ($ProjectRuntime) {
        if (Test-Path -LiteralPath $ancestor) {
            $node = Get-Item -LiteralPath $ancestor -Force
            if ($node.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing linked installation path: $ancestor" }
        }
    } else { Assert-NormalIntegrity $ancestor }
    $nextAncestor = Split-Path -Parent $ancestor
    if (-not $nextAncestor -or $nextAncestor -ieq $ancestor) { break }
    $ancestor = $nextAncestor
}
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
# Launcher integrity must match the invocation context: a High Explorer cannot host WebView2 from an M-labelled launcher.
# A mandatory label is a ceiling, not an elevation request.
$launcherLevel = if ([QuickExtractInstallIntegrity]::ProcessRid() -ge 12288) { 'H' } else { 'M' }
function Get-ManagedLabel([string]$entry) {
    if ($ProjectRuntime -and $entry -in @('QuickExtract.exe', 'QuickExtract-Web.exe')) { return $launcherLevel }
    return 'M'
}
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
if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
    if (-not $perUserDefault) { throw "Install parent does not exist: $parent" }
    New-Item -ItemType Directory -Path $parent -Force -ErrorAction Stop | Out-Null
}
Assert-OrdinaryDirectory $parent
if (-not $ProjectRuntime) { Assert-NormalIntegrity $parent }
Assert-OrdinaryDirectory $target
Assert-OrdinaryDirectory $work
$old = $null
if (Test-Path -LiteralPath (Join-Path $target 'portable-manifest.json')) { $old = Read-Manifest $target }
if ($ProjectRuntime) {
    if (-not (Test-Path -LiteralPath $target -PathType Container) -or -not $old) { throw '-ProjectRuntime requires an existing, valid managed portable installation.' }
    $projectWorkspace = Join-Path $target 'workspace'
    Assert-OrdinaryDirectory $projectWorkspace
    if (-not (Test-Path -LiteralPath $projectWorkspace -PathType Container) -or
        -not (Test-Path -LiteralPath (Join-Path $projectWorkspace 'scripts\Build-Release.ps1') -PathType Leaf) -or
        -not (Test-Path -LiteralPath (Join-Path $projectWorkspace 'scripts\Install-PortablePackage.ps1') -PathType Leaf)) {
        throw '-ProjectRuntime requires an existing project workspace with build and installer scripts.'
    }
    foreach ($scriptName in @('Build-Release.ps1', 'Install-PortablePackage.ps1')) {
        $scriptFile = Get-Item -LiteralPath (Join-Path $projectWorkspace "scripts\$scriptName") -Force
        if ($scriptFile.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked workspace script: $($scriptFile.FullName)" }
    }
}
$previous = @{}
if ($old) { foreach ($item in @($old.files)) { $previous[[string]$item.path] = $item } }
$next = @{}
foreach ($item in @($new.files)) { $next[[string]$item.path] = $true }
foreach ($item in @($new.files)) {
    $p = [string]$item.path
    $existing = Join-Path $target ($p.Replace('/', '\'))
    if ((Test-Path -LiteralPath $existing) -and -not $previous.ContainsKey($p)) { throw "Existing user content would be overwritten: $existing" }
    if (-not $ProjectRuntime) { Assert-NormalIntegrity $existing }
}
# Low-integrity source files are copied, never moved, so staging inherits the target ACL.
if ($old -and -not $ProjectRuntime) {
    foreach ($p in $previous.Keys) { Assert-NormalIntegrity (Join-Path $target ($p.Replace('/', '\'))) }
}
# An ordinary-user install must not leave an existing low-integrity runtime behind.
foreach ($folder in @($work, (Join-Path $target 'runtime'), (Join-Path $target 'runtime\desktop'), (Join-Path $target 'runtime\web'))) {
    if (-not $ProjectRuntime) { Assert-NormalIntegrity $folder }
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
# Never execute a staged worker from the low-labelled project .work tree.
# An ordinary-user profile staging directory is independent of the project root.
$transactionParent = $work
if ($ProjectRuntime) {
    $localStage = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ([string]::IsNullOrWhiteSpace($localStage)) { throw 'LocalAppData unavailable for safe project staging.' }
    $transactionParent = Join-Path $localStage 'QuickExtract\InstallStaging'
    $stageAncestor = $transactionParent
    while ($stageAncestor) {
        Assert-NormalIntegrity $stageAncestor
        $stageNext = Split-Path -Parent $stageAncestor
        if (-not $stageNext -or $stageNext -ieq $stageAncestor) { break }
        $stageAncestor = $stageNext
    }
    New-Item -ItemType Directory -Path $transactionParent -Force | Out-Null
    Assert-NormalIntegrity $transactionParent
}
$transaction = Join-Path $transactionParent ('.qe-update-' + [guid]::NewGuid().ToString('N'))
$incoming = Join-Path $transaction 'incoming'
# Keep old-file backup on the target volume so moves preserve original security labels.
# Never execute anything from this backup or from project .work.
$backup = if ($ProjectRuntime) { Join-Path $work ('.qe-backup-' + [guid]::NewGuid().ToString('N')) } else { Join-Path $transaction 'backup' }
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
        if ($ProjectRuntime) { Set-ManagedIntegrity $file (Get-ManagedLabel ([string]$item.path)) }
    }
    Copy-Item -LiteralPath (Join-Path $source 'portable-manifest.json') -Destination (Join-Path $incoming 'portable-manifest.json') -ErrorAction Stop
    if ($ProjectRuntime) { Set-ManagedIntegrity (Join-Path $incoming 'portable-manifest.json') }
    foreach ($item in @(Get-ChildItem -LiteralPath $incoming -File -Recurse -Force)) { Assert-NormalIntegrity $item.FullName }
    # Re-read verified files after labelling, before executing any staged binary.
    $stagedManifest = Read-Manifest $incoming
    if ($stagedManifest.version -cne $version) { throw 'Staged manifest changed.' }
    foreach ($binary in @('QuickExtract.exe', 'QuickExtract-Web.exe', 'runtime\web\quickextract-api.exe', 'runtime\desktop\quickextract-worker.exe')) {
        $binaryPath = Join-Path $incoming $binary
        $binaryVersion = (Get-Item -LiteralPath $binaryPath).VersionInfo.ProductVersion
        if ($binaryVersion -and $binaryVersion -notlike "$version*") { throw "Staged program version mismatch: $binaryPath ($binaryVersion)" }
    }
    # Probe both distinct worker entry points before touching the installed files.
    foreach ($worker in @('runtime\desktop\quickextract-worker.exe', 'runtime\web\quickextract-worker.exe')) {
        Assert-WorkerProbe (Join-Path $incoming $worker) $incoming
    }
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
        if ($ProjectRuntime) { Set-ManagedIntegrity $dest (Get-ManagedLabel $p) }
        if ((Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash -ine ([string]$item.sha256)) { throw "Installed file changed: $dest" }
    }
    $manifestPath = Join-Path $target 'portable-manifest.json'
    if ($old) {
        $savedManifest = Join-Path $backup 'portable-manifest.json'
        Move-Item -LiteralPath $manifestPath -Destination $savedManifest -ErrorAction Stop
        $saved.Add('portable-manifest.json')
    } elseif (Test-Path -LiteralPath $manifestPath) { throw "Unregistered install conflict: $manifestPath" }
    Move-Item -LiteralPath (Join-Path $incoming 'portable-manifest.json') -Destination $manifestPath -ErrorAction Stop
    $created.Add('portable-manifest.json')
    if ($ProjectRuntime) { Set-ManagedIntegrity $manifestPath }
    # Re-read all installed hashes and labels after relocation; failure rolls back managed files.
    $installedManifest = Read-Manifest $target
    if ($installedManifest.version -cne $version) { throw 'Installed version changed.' }
    if ($ProjectRuntime) {
        foreach ($item in @($installedManifest.files)) {
            $installedPath = Join-Path $target (([string]$item.path).Replace('/', '\'))
            $expectedRid = if ((Get-ManagedLabel ([string]$item.path)) -ceq 'H') { 12288 } else { 8192 }
            if ([QuickExtractInstallIntegrity]::FileLabelRid($installedPath) -ne $expectedRid) { throw "Installed managed integrity changed: $installedPath" }
        }
        if ([QuickExtractInstallIntegrity]::FileLabelRid($manifestPath) -ne 8192) { throw "Installed manifest integrity changed: $manifestPath" }
    }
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
    if ($ProjectRuntime -and (Test-Path -LiteralPath $backup)) {
        $remaining = @(Get-ChildItem -LiteralPath $backup -Recurse -File -Force -ErrorAction SilentlyContinue)
        if ($committed) { Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction Stop }
        elseif ($remaining.Count -eq 0) { Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue }
    }
}
# Optional normal-user Start Menu entries; never overwrite an existing personal shortcut.
if ($CreateShortcuts) {
    try {
        $startMenu = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
        if ([string]::IsNullOrWhiteSpace($startMenu)) { throw 'User Start Menu is unavailable.' }
        $linkDir = Join-Path $startMenu 'QuickExtract'
        Assert-OrdinaryDirectory $startMenu
        Assert-OrdinaryDirectory $linkDir
        New-Item -ItemType Directory -Path $linkDir -Force | Out-Null
        $shell = New-Object -ComObject WScript.Shell
        foreach ($entry in @(@('QuickExtract.lnk', 'QuickExtract.exe'), @('QuickExtract Web.lnk', 'QuickExtract-Web.exe'))) {
            $link = Join-Path $linkDir $entry[0]
            if (Test-Path -LiteralPath $link) { Write-Warning "Preserved existing shortcut: $link"; continue }
            $shortcut = $shell.CreateShortcut($link)
            $shortcut.TargetPath = Join-Path $target $entry[1]
            $shortcut.WorkingDirectory = $target
            $shortcut.Save()
        }
    } catch { Write-Warning "Installed, but could not create optional Start Menu shortcuts: $($_.Exception.Message)" }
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
