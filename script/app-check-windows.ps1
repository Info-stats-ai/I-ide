# Opens the installed I on a Windows machine and uses it the way a person
# would: the first screen before sign-in, then a project, a typed line, a save
# and a command in the terminal. Leaves pictures of the screen and the app's
# logs in the output folder, and one line per check in result.md there.
#
# Used by the "I app check" workflow. Runs in Windows PowerShell 5.1.
param(
  [string]$App = "$env:LOCALAPPDATA\Programs\I\I.exe",
  [string]$Out = "$PWD\app-check",
  # The setup file I was installed from: with it, the check also sees I update itself.
  [string]$Package = ""
)
$ErrorActionPreference = "Continue"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class AppCheckWindow {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int how);
}
"@

New-Item -ItemType Directory -Force $Out | Out-Null
$result = Join-Path $Out "result.md"
Set-Content -Path $result -Value "" -NoNewline
$temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { $env:TEMP }
$work = Join-Path $temp ("i-app-check-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force $work | Out-Null
$script:failed = $false
function Say($text) { Write-Host $text; Add-Content -Path $result -Value $text }
function Pass($text) { Say "- ok: $text" }
function Fail($text) { Say "- FAILED: $text"; $script:failed = $true }

Say "### I on Windows ($((Get-CimInstance Win32_OperatingSystem).Caption))"

# The machine has no graphics card, so I draws with the software one. On a
# person's computer it asks first; here nobody can answer.
$env:ZED_ALLOW_EMULATED_GPU = "1"
# Nothing in this check may reach the real server or be counted as use.
$env:BLUEPRINT_HTTP_URL = "http://127.0.0.1:9"
$env:BLUEPRINT_SERVER_URL = "ws://127.0.0.1:9/ws"
$env:I_IDE_API_URL = "http://127.0.0.1:9/api"

$script:process = $null
$script:window = [IntPtr]::Zero

# The app's window, wherever its process ended up.
function Find-Window {
  foreach ($candidate in @(Get-Process -Name "I" -ErrorAction SilentlyContinue)) {
    if ($candidate.MainWindowHandle -ne [IntPtr]::Zero) { return $candidate }
  }
  return $null
}
# Start-I <name> <arguments>: I with a data folder of its own, until its window is up.
function Start-I($name, $arguments) {
  $all = @("--user-data-dir", "$work\$name-data") + $arguments
  Start-Process -FilePath $App -ArgumentList $all -RedirectStandardOutput "$Out\$name-output.log" -RedirectStandardError "$Out\$name-errors.log" | Out-Null
  for ($second = 0; $second -lt 90; $second++) {
    Start-Sleep 1
    $found = Find-Window
    if ($found) { $script:process = $found; $script:window = $found.MainWindowHandle; return $true }
  }
  return $false
}
function Stop-I {
  Get-Process -Name "I" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep 2
  $script:process = $null
  $script:window = [IntPtr]::Zero
}
function Running { return [bool](Get-Process -Name "I" -ErrorAction SilentlyContinue) }
# A picture of the whole screen, and how many colours the app's window shows:
# a window that drew nothing is one flat colour, text and icons make hundreds.
function Picture($name) {
  $screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $bitmap = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
  $graphics.CopyFromScreen($screen.Left, $screen.Top, 0, 0, $bitmap.Size)
  $bitmap.Save("$Out\$name.png", [System.Drawing.Imaging.ImageFormat]::Png)
  $colours = New-Object 'System.Collections.Generic.HashSet[int]'
  $rect = New-Object AppCheckWindow+RECT
  if ($script:window -ne [IntPtr]::Zero -and [AppCheckWindow]::GetWindowRect($script:window, [ref]$rect)) {
    $left = [Math]::Max($rect.Left - $screen.Left, 0); $top = [Math]::Max($rect.Top - $screen.Top, 0)
    $right = [Math]::Min($rect.Right - $screen.Left, $bitmap.Width); $bottom = [Math]::Min($rect.Bottom - $screen.Top, $bitmap.Height)
    for ($y = $top; $y -lt $bottom; $y += 6) {
      for ($x = $left; $x -lt $right; $x += 6) { [void]$colours.Add($bitmap.GetPixel($x, $y).ToArgb()) }
    }
  }
  $graphics.Dispose(); $bitmap.Dispose()
  return $colours.Count
}
function Press($keys) {
  [AppCheckWindow]::ShowWindow($script:window, 9) | Out-Null
  [AppCheckWindow]::SetForegroundWindow($script:window) | Out-Null
  Start-Sleep -Milliseconds 400
  [System.Windows.Forms.SendKeys]::SendWait($keys)
  Start-Sleep -Milliseconds 400
}

# 1. Before sign-in.
if (Start-I "signed-out" @()) {
  Pass "I starts and opens its window"
  Start-Sleep 10
  $colours = Picture "1-before-sign-in"
  if ($colours -gt 100) { Pass "the first screen is drawn ($colours colours)" } else { Fail "the first screen is blank ($colours colours)" }
  if (Running) { Pass "I is still running after 10 seconds" } else { Fail "I closed by itself" }
} else {
  Picture "1-before-sign-in" | Out-Null
  Fail "I didn't open a window within 90 seconds"
}
Stop-I

# 2. A project, as a signed-in person working alone.
$project = "$work\shop"
New-Item -ItemType Directory -Force $project, "$work\project-data\config" | Out-Null
[System.IO.File]::WriteAllText("$project\cart.py", "def total(prices):`n    return sum(prices)`n")
[System.IO.File]::WriteAllText("$project\notes.md", "# Notes`n`n")
Push-Location $project
git init -q 2>$null; git add -A 2>$null; git -c user.name=check -c user.email=check@example.test commit -qm Start 2>$null | Out-Null
Pop-Location
[System.IO.File]::WriteAllText("$work\project-data\config\settings.json", '{ "collab_mode": "single", "session": { "trust_all_worktrees": true } }')
$env:BLUEPRINT_DEV_TOKEN = "app-check"; $env:BLUEPRINT_DEV_USER_ID = "app-check"; $env:ZED_STATELESS = "1"
$line = "typed by the app check on Windows"
function Typed { return (Get-Content "$project\notes.md" -Raw) -like "*$line*" }
if (Start-I "project" @($project, "$project\notes.md")) {
  Pass "a project opens"
  Start-Sleep 12
  $colours = Picture "2-project"
  if ($colours -gt 100) { Pass "the project window is drawn ($colours colours)" } else { Fail "the project window is blank ($colours colours)" }
  Press "^{END}"; Press $line; Press "^s"
  Start-Sleep 3
  if (-not (Typed)) {
    # The keys went somewhere else: click into the editor and type once more.
    $rect = New-Object AppCheckWindow+RECT
    [AppCheckWindow]::GetWindowRect($script:window, [ref]$rect) | Out-Null
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point ([int]($rect.Left + ($rect.Right - $rect.Left) * 0.45)), ([int]($rect.Top + ($rect.Bottom - $rect.Top) * 0.4))
    Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);' -Name Mouse -Namespace AppCheck
    [AppCheck.Mouse]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [AppCheck.Mouse]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Press "^{END}"; Press $line; Press "^s"
    Start-Sleep 3
  }
  Picture "3-typed-and-saved" | Out-Null
  if (Typed) { Pass "a typed line is saved to the file" } else { Fail "the typed line didn't reach the file" }

  Press '^`'
  Start-Sleep 6
  Press "echo ok > from-terminal.txt{ENTER}"
  Start-Sleep 5
  Picture "4-terminal" | Out-Null
  if (Test-Path "$project\from-terminal.txt") { Pass "the terminal runs a command in the project" } else { Fail "the terminal didn't run the command" }
  if (Running) { Pass "I is still running at the end" } else { Fail "I closed by itself while it was used" }
} else {
  Picture "2-project" | Out-Null
  Fail "the project didn't open within 90 seconds"
}
Stop-I

# 3. It updates itself. A stand-in for i-ide.dev says a newer I exists and
# hands out this same setup: I must ask, fetch it, run it over itself while it
# is running, keep running, and start again afterwards from the new program.
if ($Package -and (Test-Path $Package)) {
  $port = 47911
  $folder = Split-Path $App
  $stub = Start-Process python -ArgumentList "`"$PSScriptRoot\update-stub.py`"", "`"$Package`"", "$port" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Out\update-stub.log" -RedirectStandardError "$Out\update-stub-errors.log"
  Start-Sleep 2
  New-Item -ItemType Directory -Force "$work\update-data\config" | Out-Null
  Set-Content -Path "$work\update-data\config\settings.json" -Value '{ "collab_mode": "single", "session": { "trust_all_worktrees": true } }'
  $before = (Get-Item $App).LastWriteTimeUtc
  $env:I_IDE_API_URL = "http://127.0.0.1:$port/api"
  if (Start-I "update" @($project)) {
    $log = "$work\update-data\logs\i-ide.log"
    for ($wait = 0; $wait -lt 150; $wait++) {
      if ((Test-Path $log) -and (Select-String -Path $log -Pattern "Auto Update: installed by" -Quiet)) { break }
      Start-Sleep 2
    }
    $asked = Get-Content "$Out\update-stub.log" -ErrorAction SilentlyContinue
    if ($asked -match "/api/releases/stable/latest/asset") { Pass "I asks whether a newer version exists" } else { Fail "I never asked for a newer version" }
    if ($asked -match "^/package") { Pass "I fetches the newer version by itself" } else { Fail "I didn't fetch the newer version" }
    if ((Test-Path $log) -and (Select-String -Path $log -Pattern "Auto Update: installed by" -Quiet)) {
      Pass "the update is installed while I runs"
    } else {
      $said = if (Test-Path $log) { (Select-String -Path $log -Pattern "auto.update" | Select-Object -Last 2 | ForEach-Object { $_.Line }) -join " " } else { "no log" }
      Fail "the update wasn't installed: $($said.Substring(0, [Math]::Min(220, $said.Length)))"
    }
    $aside = @(Get-ChildItem $folder -Filter "*.old" -ErrorAction SilentlyContinue)
    if ($aside.Count -gt 0 -and (Test-Path $App)) { Pass "the running program stepped aside and the new one is in its place" } else { Fail "the program wasn't replaced (stepped aside: $($aside.Count))" }
    if (Running) { Pass "I keeps running through its own update" } else { Fail "I closed while it updated" }
    Stop-I
    $env:I_IDE_API_URL = "http://127.0.0.1:9/api"
    if (Start-I "updated" @($project)) {
      Pass "I starts again after the update"
      Start-Sleep 8
      $left = @(Get-ChildItem $folder -Filter "*.old" -ErrorAction SilentlyContinue)
      if ($left.Count -eq 0) { Pass "what the old program left behind is cleared away" } else { Say "- note: $($left.Count) old file(s) are still beside the program" }
    } else {
      Fail "I didn't start after the update"
    }
  } else {
    Fail "I didn't open for the update check"
  }
  Stop-I
  $env:I_IDE_API_URL = "http://127.0.0.1:9/api"
  Stop-Process -Id $stub.Id -Force -ErrorAction SilentlyContinue
} else {
  Say "- note: no setup file was given, so updating itself wasn't checked"
}

# 4. What the app wrote down.
Get-ChildItem $work -Directory -Filter "*-data" | ForEach-Object {
  if (Test-Path "$($_.FullName)\logs") { Copy-Item "$($_.FullName)\logs" "$Out\$($_.Name)-logs" -Recurse -Force }
}
$logs = @(Get-ChildItem $Out -Recurse -Filter "*.log" | Where-Object { $_.Length -gt 0 })
$version = $logs | Select-String -Pattern "starting zed version ([^=]*)" | Select-Object -First 1
if ($version) { Pass "the log names the version: $($version.Matches[0].Groups[1].Value.Trim())" } else { Fail "the log has no version line" }
$crash = $logs | Select-String -Pattern "panicked at" | Select-Object -First 1
if ($crash) { Fail "the app crashed inside: $($crash.Line.Substring(0, [Math]::Min(160, $crash.Line.Length)))" } else { Pass "no crash in the logs" }

if ($env:GITHUB_STEP_SUMMARY) { Get-Content $result | Add-Content $env:GITHUB_STEP_SUMMARY }
if ($script:failed) { exit 1 } else { exit 0 }
