# Builds the installer: company SSO sign-in and the company gateway (ant-queen) only. Company settings
# come from scripts\company.env (or -EnvFile).
#
#   .\scripts\build.ps1
param([string]$EnvFile = "$PSScriptRoot\company.env")
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(.*?)\s*$') { Set-Item "env:$($Matches[1])" $Matches[2] }
}
if (-not $env:ANT_COMPANY_GATEWAY) { throw "$EnvFile must set ANT_COMPANY_GATEWAY" }

& "$PSScriptRoot\fetch-mingit.ps1"
& "$PSScriptRoot\fetch-codex.ps1"
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri build --config src-tauri/tauri.codex.conf.json"
if ($LASTEXITCODE -ne 0) { throw "build failed" }
$version = (Get-Content "$root\app\src-tauri\tauri.conf.json" -Raw | ConvertFrom-Json).version
Write-Host "built $root\target\release\bundle\nsis\Ant Code Enterprise_${version}_x64-setup.exe"
