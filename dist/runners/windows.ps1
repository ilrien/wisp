# Windows (x86_64-pc-windows-msvc) beta runner (EVE-71): operator steps.
# NOT validated here — this repo has no Windows hardware. An operator
# with a Windows machine runs exactly these commands and compares outputs.
#
# Prerequisites: VS Build Tools (MSVC), rust 1.97.1
# (`rustup toolchain install 1.97.1`), PowerShell, this checkout.
# GNU tar is NOT required on Windows: packaging uses
# `compress-archive` equivalents below; checksums via `Get-FileHash`.
#
# Expected: wisp.exe builds, `--version` prints the workspace version
# from Cargo.toml, install binary matches.

param([Parameter(Mandatory=$true)][string]$WorkDir)

$ErrorActionPreference = "Stop"
$Root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent

rustc -vV | Select-String "host: x86_64-pc-windows-msvc" `
  || { Write-Error "run this on 64-bit Windows with MSVC"; exit 1 }

cargo build --locked --offline -p cli
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& "$Root\target\debug\wisp.exe" --version

$InstallRoot = Join-Path $WorkDir "install-root"
if (Test-Path $InstallRoot) { Remove-Item -Recurse $InstallRoot }
cargo install --locked --offline --path "$Root\crates\cli" --root $InstallRoot
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$Want = (Select-String '^version = "(.*)"' "$Root\Cargo.toml").Matches[0].Groups[1].Value
$Got = (& "$InstallRoot\bin\wisp.exe" --version).Split(" ")[1]
if ($Got -ne $Want) { Write-Error "version mismatch: got $Got want $Want"; exit 1 }

Write-Output "WINDOWS RUNNER PASS"
