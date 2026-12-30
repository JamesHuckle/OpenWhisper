$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$envPath = Join-Path $repoRoot ".env"
$androidProject = Join-Path $repoRoot "apps\android"

. "$PSScriptRoot/load-env.ps1" -Path $envPath

$requiredVariables = @(
  "OPENWHISPER_ANDROID_KEYSTORE",
  "OPENWHISPER_ANDROID_KEY_ALIAS",
  "OPENWHISPER_ANDROID_STORE_PASSWORD",
  "OPENWHISPER_ANDROID_KEY_PASSWORD"
)
$missingVariables = $requiredVariables | Where-Object {
  -not [Environment]::GetEnvironmentVariable($_, "Process")
}
if ($missingVariables) {
  throw "Android signing is not configured. Run .\scripts\setup-android-signing.ps1 first. Missing: $($missingVariables -join ', ')"
}
if (-not (Test-Path -LiteralPath $env:OPENWHISPER_ANDROID_KEYSTORE)) {
  throw "Android release keystore not found: $env:OPENWHISPER_ANDROID_KEYSTORE"
}
# Gradle would resolve a relative path from apps\android\app, not from here.
$env:OPENWHISPER_ANDROID_KEYSTORE = (Resolve-Path -LiteralPath $env:OPENWHISPER_ANDROID_KEYSTORE).Path

$tauriConfig = Get-Content (Join-Path $repoRoot "apps/desktop/src-tauri/tauri.conf.json") -Raw | ConvertFrom-Json
$version = [string]$tauriConfig.version
# The number androidVersionCode in scripts/release.mjs puts in the update feed.
$major, $minor, $patch = [int[]]$version.Split(".")
$versionCode = $major * 1000000 + $minor * 1000 + $patch

Write-Host "==> Building and linting Android release"
& "$PSScriptRoot/android.ps1" --stop | Out-Null
$buildSucceeded = $false
for ($attempt = 1; $attempt -le 2; $attempt += 1) {
  # Gradle owns incremental invalidation. Avoid its clean task here because
  # OneDrive and antivirus scanners can transiently lock generated files.
  & "$PSScriptRoot/android.ps1" assembleRelease lintRelease
  if ($LASTEXITCODE -eq 0) {
    $buildSucceeded = $true
    break
  }
  if ($attempt -lt 2) {
    Write-Warning "Gradle build attempt $attempt failed; stopping the daemon and retrying once."
    & "$PSScriptRoot/android.ps1" --stop | Out-Null
    Start-Sleep -Seconds 1
  }
}
if (-not $buildSucceeded) {
  throw "Android release build failed after two attempts."
}

# Gradle aligns and signs the release APK with the keystore above
# (signingConfigs in apps/android/app/build.gradle.kts). Check it before
# anything is copied to the public folder.
$signedApk = Join-Path $androidProject "app\build\outputs\apk\release\app-release.apk"
if (-not (Test-Path -LiteralPath $signedApk)) {
  throw "Signed release APK not found: $signedApk"
}

# android.ps1 set JAVA_HOME and ANDROID_HOME to the repository toolchain.
$buildTools = Get-ChildItem -LiteralPath (Join-Path $env:ANDROID_HOME "build-tools") -Directory |
  Sort-Object { [version]$_.Name } -Descending |
  Select-Object -First 1

Write-Host "==> Verifying Android release signature"
$signatureReport = & (Join-Path $buildTools.FullName "apksigner.bat") verify --verbose --print-certs $signedApk 2>&1
if ($LASTEXITCODE -ne 0) {
  throw "APK signature verification failed:`n$($signatureReport -join "`n")"
}
$signatureText = $signatureReport -join "`n"
if (
  $signatureText -notmatch "Verified using v2 scheme \(APK Signature Scheme v2\): true" -and
  $signatureText -notmatch "Verified using v3 scheme \(APK Signature Scheme v3\): true"
) {
  throw "APK is missing a verified modern Android signature (v2 or v3)."
}

Write-Host "==> Verifying the APK is signed with the release key"
# The digest apksigner prints is the SHA-256 of the DER certificate.
$certificatePath = Join-Path ([IO.Path]::GetTempPath()) "openwhisper-release-certificate-$PID.der"
& (Join-Path $env:JAVA_HOME "bin\keytool.exe") -exportcert -keystore $env:OPENWHISPER_ANDROID_KEYSTORE `
  -alias $env:OPENWHISPER_ANDROID_KEY_ALIAS "-storepass:env" OPENWHISPER_ANDROID_STORE_PASSWORD `
  -file $certificatePath | Out-Null
if ($LASTEXITCODE -ne 0) {
  throw "Unable to read the release certificate from $env:OPENWHISPER_ANDROID_KEYSTORE"
}
try {
  $releaseCertificateDigest = (Get-FileHash -LiteralPath $certificatePath -Algorithm SHA256).Hash.ToLowerInvariant()
} finally {
  Remove-Item -LiteralPath $certificatePath -Force
}
$apkSignerDigests = [regex]::Matches($signatureText, "Signer #\d+ certificate SHA-256 digest: ([0-9a-fA-F]+)") |
  ForEach-Object { $_.Groups[1].Value }
if (-not $apkSignerDigests -or ($apkSignerDigests | Where-Object { $_ -ne $releaseCertificateDigest })) {
  throw "APK is not signed with the release key in $env:OPENWHISPER_ANDROID_KEYSTORE (alias $env:OPENWHISPER_ANDROID_KEY_ALIAS)."
}

Write-Host "==> Verifying release manifest"
$badging = & (Join-Path $buildTools.FullName "aapt.exe") dump badging $signedApk 2>&1
if ($LASTEXITCODE -ne 0) {
  throw "Unable to inspect APK manifest:`n$($badging -join "`n")"
}
$packageLine = $badging | Where-Object { $_ -like "package: name=*" } | Select-Object -First 1
if ($packageLine -notmatch "name='com\.openwhisper\.android'") {
  throw "Unexpected Android package identity: $packageLine"
}
if ($packageLine -notmatch " versionCode='$versionCode' versionName='$([regex]::Escape($version))'") {
  throw "Unexpected Android version: $packageLine"
}
# Without the proofreading engine for every processor the APK would not install
# on some phones, or its spelling checks would fail.
$nativeCode = ($badging | Where-Object { $_ -match "^(alt-)?native-code:" }) -join " "
foreach ($abi in "arm64-v8a", "armeabi-v7a", "x86_64", "x86") {
  if ($nativeCode -notmatch "'$abi'") {
    throw "The APK lacks the proofreading engine for $abi. Run scripts/build-android-proofreader.sh first. Found: $nativeCode"
  }
}
if ($badging -contains "application-debuggable") {
  throw "Public APK must not be debuggable."
}

$outputDirectory = Join-Path $androidProject "app\build\outputs\apk\public"
New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null

$versionedApk = Join-Path $outputDirectory "OpenWhisper-Android-v$version.apk"
$checksumPath = Join-Path $outputDirectory "OpenWhisper-Android-v$version.apk.sha256"

Copy-Item -LiteralPath $signedApk -Destination $versionedApk -Force
$sha256 = (Get-FileHash -LiteralPath $versionedApk -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText(
  $checksumPath,
  "$sha256  $(Split-Path -Leaf $versionedApk)`n",
  [Text.UTF8Encoding]::new($false)
)

Write-Host "Android release artifacts ready:"
Write-Host "    $versionedApk"
Write-Host "    $checksumPath"
