# Runs the Enterprise edition in dev mode (needs `pnpm dev` running in app\ for the frontend).
#
#   .\scripts\dev-enterprise.ps1
param([string]$EnvFile = "$PSScriptRoot\enterprise.env")
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(.*?)\s*$') { Set-Item "env:$($Matches[1])" $Matches[2] }
}
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri dev --config src-tauri\tauri.enterprise.json"
