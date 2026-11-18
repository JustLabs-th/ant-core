# Builds signed Personal and Enterprise installers and publishes one public release.
#
#   .\scripts\release.ps1 -Notes "What changed"
#   .\scripts\release.ps1 -NoPublish  # stage both installers/manifests without uploading
#
# Needs ~/.tauri/ant-code.key, scripts/enterprise.env and gh access to the releases repo.
# Bump the version first. Both manifests must be present on every latest release.
param(
    [string]$Notes = "",
    [switch]$NoPublish,
    [string]$Repo = "JustLabs-th/ant-code-releases",
    [string]$EnterpriseEnvFile = "$PSScriptRoot\enterprise.env"
)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$conf = Get-Content "$root\app\src-tauri\tauri.conf.json" -Raw | ConvertFrom-Json
$version = $conf.version
$key = "$env:USERPROFILE\.tauri\ant-code.key"
if (-not (Test-Path $key)) { throw "signing key not found at $key" }
if (-not (Test-Path $EnterpriseEnvFile)) { throw "Enterprise settings not found at $EnterpriseEnvFile" }

$bundle = "$root\target\release\bundle\nsis"
$out = "$bundle\release-$version"
New-Item -ItemType Directory -Force $out | Out-Null
$pubDate = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")

function Stage-Edition([string]$Product, [string]$Asset, [string]$Manifest) {
    $exe = "$bundle\${Product}_${version}_x64-setup.exe"
    if (-not (Test-Path $exe)) { throw "installer missing: $exe" }
    if (-not (Test-Path "$exe.sig")) { throw "signature missing: $exe.sig" }
    Copy-Item -LiteralPath $exe -Destination "$out\$Asset" -Force
    $latest = [ordered]@{
        version = $version
        notes = $Notes
        pub_date = $pubDate
        platforms = [ordered]@{
            "windows-x86_64" = [ordered]@{
                signature = (Get-Content -LiteralPath "$exe.sig" -Raw).Trim()
                url = "https://github.com/$Repo/releases/download/v$version/$Asset"
            }
        }
    }
    [IO.File]::WriteAllText("$out\$Manifest", ($latest | ConvertTo-Json -Depth 5))
}

# The same shell may have been used for Enterprise development. Do not bake those
# settings into the Personal installer, and restore the caller's environment afterward.
$companyNames = @("ANT_EDITION", "ANT_COMPANY_GATEWAY", "ANT_COMPANY_ISSUER", "ANT_COMPANY_CLIENT_ID", "ANT_COMPANY_MODEL", "ANT_COMPANY_CONTEXT")
$envNames = @($companyNames) + @("TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD")
# build-enterprise loads its env file; also restore any extra variables it sets.
foreach ($line in Get-Content -LiteralPath $EnterpriseEnvFile) {
    if ($line -match '^\s*([A-Z_][A-Z0-9_]*)\s*=') { $envNames += $Matches[1] }
}
$envNames = @($envNames | Select-Object -Unique)
$savedEnv = @{}
foreach ($name in $envNames) { $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, "Process") }
try {
    foreach ($name in $companyNames) { [Environment]::SetEnvironmentVariable($name, $null, "Process") }
    & "$PSScriptRoot\fetch-mingit.ps1"
    $env:TAURI_SIGNING_PRIVATE_KEY = Get-Content -LiteralPath $key -Raw
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
    $vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
    cmd /c "`"$vcvars`" >nul 2>nul && cd /d `"$root\app`" && pnpm tauri build"
    if ($LASTEXITCODE -ne 0) { throw "Personal build failed" }
    Stage-Edition "Ant Code" "Ant-Code_${version}_x64-setup.exe" "latest.json"

    & "$PSScriptRoot\build-enterprise.ps1" -EnvFile $EnterpriseEnvFile
    Stage-Edition "Ant Code Enterprise" "Ant-Code-Enterprise_${version}_x64-setup.exe" "latest-enterprise.json"
}
finally {
    foreach ($name in $envNames) { [Environment]::SetEnvironmentVariable($name, $savedEnv[$name], "Process") }
}
Write-Host "built $out"
if ($NoPublish) { return }
$title = "Ant Code $version"
$body = if ($Notes) { $Notes } else { $title }
# Publish only after both editions have built and staged successfully.
gh release create "v$version" "$out\Ant-Code_${version}_x64-setup.exe" "$out\latest.json" "$out\Ant-Code-Enterprise_${version}_x64-setup.exe" "$out\latest-enterprise.json" --repo $Repo --title $title --notes $body
if ($LASTEXITCODE -ne 0) { throw "publishing failed" }
Write-Host "published v$version to $Repo"
