# A release build to hand out: the folders of this machine (your user folder, where the source is) are replaced
# in the paths Rust keeps inside the exe, and no debug-symbol path is left in it. The exe goes to dist\xprof.exe.
$ErrorActionPreference = "Stop"
$here = $PSScriptRoot
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE ".rustup" }
$env:RUSTFLAGS = "--remap-path-prefix=$cargo=cargo --remap-path-prefix=$rustup=rustup --remap-path-prefix=$here=xprof --remap-path-prefix=$env:USERPROFILE=user -C debuginfo=0 -C strip=symbols -C link-arg=/PDBALTPATH:xprof.pdb"
cargo build --release --target-dir (Join-Path $here "target\dist")
New-Item -ItemType Directory -Force (Join-Path $here "dist") | Out-Null
Copy-Item -Force (Join-Path $here "target\dist\release\xprof.exe") (Join-Path $here "dist\xprof.exe")
# What is left of this machine in it (should print nothing):
$bytes = [System.IO.File]::ReadAllBytes((Join-Path $here "dist\xprof.exe"))
$text = [System.Text.Encoding]::ASCII.GetString($bytes)
foreach ($s in @($env:USERNAME, $here)) {
    if ($s -and $text.Contains($s)) { Write-Warning "the exe still holds: $s" }
}
Write-Host "dist\xprof.exe"
