param(
  [Parameter(ValueFromRemainingArguments = $true)]
  [string[]]$GradleArguments = @("testDebugUnitTest")
)

$ErrorActionPreference = "Stop"

. "$PSScriptRoot/android-toolchain.ps1"
$androidProject = Join-Path $repoRoot "apps\android"
$gradleWrapper = Join-Path $androidProject "gradlew.bat"

if (-not (Test-Path $gradleWrapper)) {
  throw "Android toolchain is missing. Run .\scripts\bootstrap-android.ps1 first."
}

Use-AndroidToolchain

& $gradleWrapper -p $androidProject @GradleArguments
exit $LASTEXITCODE
