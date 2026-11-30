# Runs the app in dev mode, with the company settings from scripts\company.env (needs `pnpm dev` running in app\ for the frontend).
#
#   .\scripts\dev.ps1
param([string]$EnvFile = "$PSScriptRoot\company.env")
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(.*?)\s*$') { Set-Item "env:$($Matches[1])" $Matches[2] }
}
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri dev"
