# Puts MinGit (Git for Windows' minimal build) in app/src-tauri/git, where the installer picks it up.
# The folder is not committed; run this once per checkout (release.ps1 runs it when the folder is missing).
#
#   .\scripts\fetch-mingit.ps1
#
# To move to a newer MinGit, change the version and the SHA-256 from the release page
# (https://github.com/git-for-windows/git/releases).
param([switch]$Force)
$ErrorActionPreference = "Stop"
$version = "2.56.1"
$tag = "v2.56.1.windows.1"
$sha256 = "4a92850b6e917da4fd010669b614b55dccf5b0ec333a534cc4be4700dfefdafd"

$root = Split-Path $PSScriptRoot -Parent
$dest = "$root\app\src-tauri\git"
if ((Test-Path "$dest\cmd\git.exe") -and -not $Force) {
    Write-Host "MinGit already in $dest"
    return
}
$zip = Join-Path ([IO.Path]::GetTempPath()) "MinGit-$version-64-bit.zip"
$url = "https://github.com/git-for-windows/git/releases/download/$tag/MinGit-$version-64-bit.zip"
Write-Host "downloading $url"
Invoke-WebRequest $url -OutFile $zip -UseBasicParsing
$actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $sha256) {
    Remove-Item $zip -Force
    throw "MinGit checksum mismatch: expected $sha256, got $actual"
}
if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
Expand-Archive $zip -DestinationPath $dest
Remove-Item $zip -Force
& "$dest\cmd\git.exe" --version
Write-Host "MinGit $version is in $dest"
