# Builds the browser payloads first, then the setup wizard (its own
# crate under tools\setup, which embeds the payloads), and copies
# the result to dist\rustbravesetup.exe.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
cargo build --release --bin rustbrave --bin rustbrave-gui
if ($LASTEXITCODE -ne 0) { throw "payload build failed" }
cargo build --release --manifest-path tools\setup\Cargo.toml
if ($LASTEXITCODE -ne 0) { throw "setup build failed" }
New-Item -ItemType Directory -Force -Path dist | Out-Null
Copy-Item tools\setup\target\release\rustbrave-setup.exe dist\rustbravesetup.exe -Force
Get-Item dist\rustbravesetup.exe | ForEach-Object { "built: $($_.FullName) ($($_.Length) bytes)" }
