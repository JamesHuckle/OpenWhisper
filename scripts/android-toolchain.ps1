# The repository's own JDK and Android SDK, which bootstrap-android.ps1 installs.
# Dot-source this file for their paths, then call Use-AndroidToolchain to point
# Java, Gradle and the Android tools at them.

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$toolsRoot = Join-Path $repoRoot ".tools"
$jdkRoot = Join-Path $toolsRoot "jdk-17"
$androidRoot = Join-Path $toolsRoot "android-sdk"
$adb = Join-Path $androidRoot "platform-tools\adb.exe"

function Use-AndroidToolchain {
  $env:JAVA_HOME = $jdkRoot
  $env:ANDROID_HOME = $androidRoot
  $env:ANDROID_SDK_ROOT = $androidRoot
  $env:Path = "$(Join-Path $jdkRoot 'bin');$(Join-Path $androidRoot 'platform-tools');$env:Path"
}
