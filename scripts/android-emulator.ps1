param(
  [ValidateSet("start", "stop", "status")]
  [string]$Action = "start",
  [switch]$Reset,
  [switch]$Visible
)

$ErrorActionPreference = "Stop"

. "$PSScriptRoot/android-toolchain.ps1"
$avdHome = Join-Path $toolsRoot "android-avd"
$androidUserHome = Join-Path $toolsRoot "android-user"
$emulator = Join-Path $androidRoot "emulator\emulator.exe"
$avdManager = Join-Path $androidRoot "cmdline-tools\latest\bin\avdmanager.bat"
$avdName = "openwhisper_api36"

if (-not (Test-Path $emulator)) {
  throw "Android emulator is missing. Run .\scripts\bootstrap-android.ps1 -WithEmulator."
}

Use-AndroidToolchain
$env:ANDROID_AVD_HOME = $avdHome
$env:ANDROID_USER_HOME = $androidUserHome

if ($Action -eq "status") {
  & $adb devices -l
  exit $LASTEXITCODE
}

if ($Action -eq "stop") {
  $serials = & $adb devices | Select-String '^emulator-\d+\s+device$' | ForEach-Object {
    ($_ -split '\s+')[0]
  }
  foreach ($serial in $serials) {
    & $adb -s $serial emu kill | Out-Null
  }
  exit 0
}

New-Item -ItemType Directory -Force -Path $avdHome, $androidUserHome | Out-Null
$configPath = Join-Path $avdHome "$avdName.avd\config.ini"
if (-not (Test-Path $configPath)) {
  "no" | & $avdManager create avd --force --name $avdName `
    --package "system-images;android-36;google_apis;x86_64" --device "pixel_9_pro_xl"
}

$existing = & $adb devices | Select-String '^emulator-\d+\s+device$'
if (-not $existing) {
  $arguments = @(
    "-avd", $avdName,
    "-no-audio",
    "-no-boot-anim",
    "-no-snapshot",
    "-gpu", "swiftshader_indirect"
  )
  if (-not $Visible) { $arguments += "-no-window" }
  if ($Reset) { $arguments += "-wipe-data" }
  $startOptions = @{
    FilePath = $emulator
    ArgumentList = $arguments
    PassThru = $true
  }
  if (-not $Visible) { $startOptions.WindowStyle = "Hidden" }
  Start-Process @startOptions | Out-Null
}

& $adb wait-for-device
$deadline = (Get-Date).AddMinutes(4)
do {
  Start-Sleep -Seconds 2
  $booted = (& $adb shell getprop sys.boot_completed 2>$null).Trim()
  if ((Get-Date) -gt $deadline) { throw "Android emulator did not boot within four minutes." }
} until ($booted -eq "1")

& $adb shell settings put secure show_ime_with_hard_keyboard 1 | Out-Null
& $adb shell input keyevent 82 | Out-Null
Write-Host "Android emulator is ready."
