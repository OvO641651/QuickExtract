$projectRoot = Split-Path -Parent $PSScriptRoot
$projectTools = Join-Path $projectRoot '.build-tools'
$env:CARGO_HOME = Join-Path $projectTools 'cargo'
$env:RUSTUP_HOME = Join-Path $projectTools 'rustup'
$env:TEMP = Join-Path $projectTools 'temp'
$env:TMP = $env:TEMP
$env:npm_config_cache = Join-Path $projectTools 'npm-cache'
$env:COREPACK_HOME = Join-Path $projectTools 'corepack'
$env:CARGO_TARGET_DIR = Join-Path $projectRoot 'target'
New-Item -ItemType Directory -Path $env:TEMP -Force | Out-Null
$env:Path = "$(Join-Path $env:CARGO_HOME 'bin');$env:Path"

if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $visualStudio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($visualStudio) {
            $vcvars = Join-Path $visualStudio 'VC\Auxiliary\Build\vcvars64.bat'
            $environment = & cmd.exe /d /c "`"$vcvars`" >nul && set"
            if ($LASTEXITCODE -ne 0) { throw 'Unable to initialize the Windows native compiler environment.' }
            foreach ($entry in $environment) {
                if ($entry -match '^([^=]+)=(.*)$') {
                    Set-Item -LiteralPath "Env:$($Matches[1])" -Value $Matches[2]
                }
            }
        }
    }
}
