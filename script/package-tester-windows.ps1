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
# Windows' newer terminal host goes next to I.exe; without it I falls back to
# the system's older one. The build fetches it, but its unpacking step has
# come up empty on the build machines without saying so, so fetch it here
# when it is missing, and say so plainly if it still isn't there.
$terminalHost = @("conpty.dll", "OpenConsole.exe")
if ($terminalHost | Where-Object { -not (Test-Path (Join-Path $release $_)) }) {
    try {
        $url = "https://github.com/microsoft/terminal/releases/download/v1.25.1912.0/Microsoft.Windows.Console.ConPTY.1.25.260710002-preview.nupkg"
        # Outside the package folder, so nothing of it is ever uploaded.
        $scratch = Join-Path ([System.IO.Path]::GetTempPath()) "i-terminal-host"
        if (Test-Path $scratch) { Remove-Item $scratch -Recurse -Force }
        New-Item -ItemType Directory -Path $scratch -Force | Out-Null
        $package = Join-Path $scratch "conpty.zip"
        $unpacked = Join-Path $scratch "conpty"
        $ProgressPreference = "SilentlyContinue"
        Invoke-WebRequest -Uri $url -OutFile $package
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::ExtractToDirectory($package, $unpacked)
        Copy-Item (Join-Path $unpacked "runtimes\win-x64\native\conpty.dll") $release -Force
        Copy-Item (Join-Path $unpacked "build\native\runtimes\x64\OpenConsole.exe") $release -Force
        Remove-Item $scratch -Recurse -Force
    } catch {
        Write-Host "::warning::Couldn't fetch Windows' terminal host: $($_.Exception.Message)"
    }
}
foreach ($extra in $terminalHost) {
    $path = Join-Path $release $extra
    if (Test-Path $path) {
        Copy-Item $path $stage
    } else {
        Write-Host "::warning::$extra is not in this package: the terminal will use the system's older host"
    }
}
Copy-Item "crates\zed\resources\windows\app-icon.ico" $stage
# The GPL asks for a copy of the license with every copy of the app.
Copy-Item "LICENSE-GPL" (Join-Path $stage "LICENSE-GPL.txt")
Copy-Item "LICENSE-APACHE" (Join-Path $stage "LICENSE-APACHE.txt")
@"
I $version for Windows

Install: run I-$version-windows-x64-setup.exe (no admin rights needed).
Or unzip this folder anywhere and run I.exe.

On first launch, paste your Claude key in Settings -> AI.

I is free software under the GNU GPL 3.0 (see LICENSE-GPL.txt), and a modified
version of Zed. Source code: https://github.com/Info-stats-ai/I-ide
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
