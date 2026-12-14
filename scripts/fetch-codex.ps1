$ErrorActionPreference = "Stop"
$version = "0.175.0"
$archiveName = "codex-package-x86_64-pc-windows-msvc.tar.gz"
$sha256 = "d573b2f9ccf380d05a1628b2e17c991230e7efa7064c6899c98653c019a51886"
$tag = "rust-v$version"
$root = Split-Path $PSScriptRoot -Parent
$resources = [IO.Path]::GetFullPath((Join-Path $root "app/src-tauri"))
$destination = Join-Path $resources "codex"
$required = @(
    "bin/codex.exe",
    "bin/codex-code-mode-host.exe",
    "bin/codex-exec-server.exe",
    "codex-resources/codex-command-runner.exe",
    "codex-resources/codex-windows-sandbox-setup.exe",
    "codex-path/rg.exe",
    "LICENSE",
    "NOTICE"
)

function Test-CodexPackage([string]$Directory) {
    $manifest = Join-Path $Directory "codex-package.json"
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { return $false }
    $package = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
    if ($package.version -ne $version -or $package.target -ne "x86_64-pc-windows-msvc") { return $false }
    foreach ($file in $required) {
        if (-not (Test-Path -LiteralPath (Join-Path $Directory $file) -PathType Leaf)) { return $false }
    }
    return $true
}

function Stage-ModelCatalog([string]$Directory) {
    $catalog = Join-Path $Directory "models.json"
    if (Test-Path -LiteralPath $catalog -PathType Leaf) { return }
    $temporary = "$catalog.download"
    try {
        curl.exe --fail --location --silent --show-error --output $temporary "https://raw.githubusercontent.com/openai/codex/$tag/codex-rs/models-manager/models.json"
        if ($LASTEXITCODE -ne 0) { throw "Could not download the Codex model catalog." }
        $models = (Get-Content -LiteralPath $temporary -Raw | ConvertFrom-Json).models
        # The company's models are built from an entry with native patches and plain tool calls (codex_models.rs).
        if (-not ($models | Where-Object { $_.apply_patch_tool_type -eq "freeform" -and $null -eq $_.tool_mode -and -not $_.use_responses_lite } | Select-Object -First 1)) {
            throw "Codex model catalog has no entry with native patches and plain tool calls."
        }
        Move-Item -LiteralPath $temporary -Destination $catalog
    } finally {
        if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary -Force }
    }
}

if (Test-CodexPackage $destination) {
    Stage-ModelCatalog $destination
    Write-Host "Codex $version is already staged."
    return
}
if (Test-Path -LiteralPath $destination) {
    throw "Remove the stale Codex staging directory before building: $destination"
}

$stagingName = "codex-stage-" + [guid]::NewGuid().ToString("N")
$staging = [IO.Path]::GetFullPath((Join-Path $resources $stagingName))
if ((Split-Path -Parent $staging) -ne $resources -or (Split-Path -Leaf $staging) -ne $stagingName) {
    throw "Unexpected Codex staging path: $staging"
}
New-Item -ItemType Directory -Path $staging | Out-Null
try {
    $archive = Join-Path $staging $archiveName
    $package = New-Item -ItemType Directory -Path (Join-Path $staging "package")
    curl.exe --fail --location --silent --show-error --output $archive "https://github.com/openai/codex/releases/download/$tag/$archiveName"
    if ($LASTEXITCODE -ne 0) { throw "Could not download Codex $version." }
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $sha256) {
        throw "Codex package checksum mismatch."
    }
    tar.exe -xzf $archive -C $package.FullName
    if ($LASTEXITCODE -ne 0) { throw "Could not extract the Codex package." }
    foreach ($file in @("LICENSE", "NOTICE")) {
        curl.exe --fail --location --silent --show-error --output (Join-Path $package.FullName $file) "https://raw.githubusercontent.com/openai/codex/$tag/$file"
        if ($LASTEXITCODE -ne 0) { throw "Could not download Codex $file." }
    }
    Stage-ModelCatalog $package.FullName
    if (-not (Test-CodexPackage $package.FullName)) { throw "Codex package is incomplete." }
    Move-Item -LiteralPath $package.FullName -Destination $destination
    Write-Host "Codex $version staged in $destination."
}
finally {
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
}
