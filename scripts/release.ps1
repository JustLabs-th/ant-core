# Builds a signed Ant Code installer and publishes it where the app looks for updates.
#
#   .\scripts\release.ps1 -Notes "What changed"          # build and publish
#   .\scripts\release.ps1 -NoPublish                     # build and write latest.json only
#
# Needs the signing key at ~/.tauri/ant-code.key (made with `pnpm tauri signer generate`)
# and `gh` signed in with access to the releases repo. Bump the version first.
param(
    [string]$Notes = "",
    [switch]$NoPublish,
    [string]$Repo = "JustLabs-th/ant-code-releases"
)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$conf = Get-Content "$root\app\src-tauri\tauri.conf.json" -Raw | ConvertFrom-Json
$version = $conf.version
$key = "$env:USERPROFILE\.tauri\ant-code.key"
if (-not (Test-Path $key)) { throw "signing key not found at $key" }

& "$PSScriptRoot\fetch-mingit.ps1"
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content $key -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri build"
if ($LASTEXITCODE -ne 0) { throw "build failed" }

$bundle = "$root\target\release\bundle\nsis"
$exe = "$bundle\Ant Code_${version}_x64-setup.exe"
if (-not (Test-Path "$exe.sig")) { throw "no signature next to $exe; is createUpdaterArtifacts on?" }
# GitHub turns spaces in asset names into dots, so publish under a plain name.
$asset = "Ant-Code_${version}_x64-setup.exe"
$out = "$bundle\release-$version"
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item $exe "$out\$asset" -Force
$latest = [ordered]@{
    version   = $version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
        "windows-x86_64" = [ordered]@{
            signature = (Get-Content "$exe.sig" -Raw).Trim()
            url       = "https://github.com/$Repo/releases/download/v$version/$asset"
        }
    }
}
[IO.File]::WriteAllText("$out\latest.json", ($latest | ConvertTo-Json -Depth 5))
Write-Host "built $out"

if ($NoPublish) { return }
$title = "Ant Code $version"
$body = if ($Notes) { $Notes } else { $title }
gh release create "v$version" "$out\$asset" "$out\latest.json" --repo $Repo --title $title --notes $body
if ($LASTEXITCODE -ne 0) { throw "publishing failed" }
Write-Host "published v$version to $Repo"
