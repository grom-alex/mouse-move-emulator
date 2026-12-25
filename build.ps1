[CmdletBinding()]
param(
    [switch]$SkipTests,
    [string]$DistRoot = (Join-Path $PSScriptRoot 'dist')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot

# Use the portable toolchain prepared in .tools when present (the workspace is self-contained);
# otherwise use cargo from PATH. The local GNU toolchain needs its self-contained binutils on PATH.
$localCargo = Join-Path $PSScriptRoot '.tools\cargo\bin\cargo.exe'
if (Test-Path -LiteralPath $localCargo) {
    $env:CARGO_HOME = Join-Path $PSScriptRoot '.tools\cargo'
    $env:RUSTUP_HOME = Join-Path $PSScriptRoot '.tools\rustup'
    $env:PATH = (Split-Path -Parent $localCargo) + ';' + $env:PATH
    $selfContained = Join-Path $PSScriptRoot '.tools\rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained'
    if (Test-Path -LiteralPath $selfContained) {
        $env:PATH = $selfContained + ';' + $env:PATH
    }
    $localTemp = Join-Path $PSScriptRoot '.tools\tmp'
    New-Item -ItemType Directory -Force -Path $localTemp | Out-Null
    $env:TMP = $localTemp
    $env:TEMP = $localTemp
    $cargo = $localCargo
} elseif (Get-Command cargo -ErrorAction SilentlyContinue) {
    $cargo = (Get-Command cargo).Source
} else {
    throw 'cargo не найден. Установите Rust (https://rustup.rs) или положите портативный тулчейн в .tools.'
}

Write-Host '== cargo test'
if (-not $SkipTests) {
    & $cargo test
    if ($LASTEXITCODE -ne 0) { throw "cargo test завершился с кодом $LASTEXITCODE" }
}
Write-Host '== cargo build --release'
& $cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build завершился с кодом $LASTEXITCODE" }

$version = $null
foreach ($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml')) {
    if ($line -match '^\s*version\s*=\s*"([^"]+)"') { $version = $Matches[1]; break }
}
if (-not $version) { throw 'Не удалось определить версию из Cargo.toml' }

$releaseDir = Join-Path $PSScriptRoot 'target\release'
$required = @('tme.exe', 'tme-cli.exe')
foreach ($name in $required) {
    if (-not (Test-Path -LiteralPath (Join-Path $releaseDir $name))) { throw "Не найден release-файл $name" }
}

$packageName = "tme-$version-win-x64"
$packageDir = Join-Path $DistRoot $packageName
if (Test-Path -LiteralPath $packageDir) { Remove-Item -LiteralPath $packageDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $packageDir | Out-Null

$filesToCopy = @(
    @{ From = (Join-Path $releaseDir 'tme.exe'); Name = 'tme.exe' },
    @{ From = (Join-Path $releaseDir 'tme-cli.exe'); Name = 'tme-cli.exe' },
    @{ From = (Join-Path $PSScriptRoot 'config.json'); Name = 'config.json' },
    @{ From = (Join-Path $PSScriptRoot 'README.md'); Name = 'README.md' },
    @{ From = (Join-Path $PSScriptRoot 'CHANGELOG.md'); Name = 'CHANGELOG.md' },
    @{ From = (Join-Path $PSScriptRoot 'RELEASING.md'); Name = 'RELEASING.md' }
)
foreach ($item in $filesToCopy) { Copy-Item -LiteralPath $item.From -Destination (Join-Path $packageDir $item.Name) -Force }

$hashLines = foreach ($item in $filesToCopy) {
    $file = Join-Path $packageDir $item.Name
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $($item.Name)"
}
Set-Content -LiteralPath (Join-Path $packageDir 'SHA256SUMS.txt') -Value $hashLines -Encoding ascii

$zipPath = Join-Path $DistRoot ($packageName + '.zip')
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
Compress-Archive -Path $packageDir -DestinationPath $zipPath -CompressionLevel Optimal

Write-Host ''
Write-Host "Готово: $packageDir"
Write-Host "Архив:  $zipPath"
Get-ChildItem -LiteralPath $packageDir | Select-Object Name, Length | Format-Table -AutoSize
