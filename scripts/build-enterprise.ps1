# Builds the Enterprise installer: company SSO sign-in, the company gateway only, no provider setup and
# updates from the Enterprise manifest in the public releases repo. Company settings come from scripts\enterprise.env (or -EnvFile).
#
#   .\scripts\build-enterprise.ps1
param([string]$EnvFile = "$PSScriptRoot\enterprise.env")
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(.*?)\s*$') { Set-Item "env:$($Matches[1])" $Matches[2] }
}
if ($env:ANT_EDITION -ne "enterprise") { throw "$EnvFile must set ANT_EDITION=enterprise" }

& "$PSScriptRoot\fetch-mingit.ps1"
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri build --config src-tauri\tauri.enterprise.json"
if ($LASTEXITCODE -ne 0) { throw "build failed" }
$version = (Get-Content "$root\app\src-tauri\tauri.conf.json" -Raw | ConvertFrom-Json).version
Write-Host "built $root\target\release\bundle\nsis\Ant Code Enterprise_${version}_x64-setup.exe"
