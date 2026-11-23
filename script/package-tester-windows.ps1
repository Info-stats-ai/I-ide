# Packages an already-built I for Windows testers (run after
# `cargo build --release -p i-ide`): an installer (Inno Setup) and a portable
# .zip, both in target\tester.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$version = (Select-String -Path "crates\zed\Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$release = if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR "release" } else { "target\release" }
$exe = Join-Path $release "i-ide.exe"
if (-not (Test-Path $exe)) { throw "No build at ${exe}: run cargo build --release -p i-ide first" }

$out = "target\tester"
$name = "I-$version-windows-x64"
$stage = Join-Path $out $name
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item $exe (Join-Path $stage "I.exe")
# The build fetches Windows' newer terminal host; I falls back to the system's without it.
foreach ($extra in @("conpty.dll", "OpenConsole.exe")) {
    $path = Join-Path $release $extra
    if (Test-Path $path) { Copy-Item $path $stage }
}
Copy-Item "crates\zed\resources\windows\app-icon.ico" $stage
@"
I $version for Windows

Install: run I-$version-windows-x64-setup.exe (no admin rights needed).
Or unzip this folder anywhere and run I.exe.

On first launch, paste your Claude key in Settings -> AI.
"@ | Set-Content (Join-Path $stage "README.txt")

$zip = Join-Path $out "$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
Write-Host "Portable zip: $zip"

$iscc = @(
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 isn't installed (choco install innosetup)" }
& $iscc "/DAppVersion=$version" "/DSourceDir=$((Resolve-Path $stage).Path)" "script\i-tester.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }
Write-Host "Installer: $out\$name-setup.exe"
