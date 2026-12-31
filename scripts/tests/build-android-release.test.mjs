// Runs scripts/build-android-release.ps1 in a throwaway repository whose JDK,
// Gradle and Android SDK are shell stand-ins, so it needs PowerShell on Linux or
// macOS (GitHub's Ubuntu runner has it).
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { androidVersionCode, committedVersion, versionFile } from "../release.mjs";
import { noPowerShell, unwrapped } from "./powershell.mjs";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const sha256 = (text) => createHash("sha256").update(text).digest("hex");

const version = committedVersion(repositoryRoot);
const apkName = `OpenWhisper-Android-v${version}.apk`;

const certificate = "release certificate";
const v2 = "Verified using v2 scheme (APK Signature Scheme v2): true";
const v3 = "Verified using v3 scheme (APK Signature Scheme v3): true";
const signer = (number, digest) => `Signer #${number} certificate SHA-256 digest: ${digest}`;
const goodSignature = [v2, signer(1, sha256(certificate))];
const packageLine = (name, versionName, versionCode = androidVersionCode(version)) =>
  `package: name='${name}' versionCode='${versionCode}' versionName='${versionName}'`;
const nativeCode = "native-code: 'arm64-v8a' 'armeabi-v7a' 'x86' 'x86_64'";
const goodManifest = [packageLine("com.openwhisper.android", version), "sdkVersion:'26'", nativeCode];

function runBuild(t, { gradleFailures = 0, signature = goodSignature, manifest = goodManifest, failing = [] } = {}) {
  const root = mkdtempSync(join(tmpdir(), "build-android-release-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const path = (relative) => {
    mkdirSync(dirname(join(root, relative)), { recursive: true });
    return join(root, relative);
  };
  const tool = (relative, lines) => {
    writeFileSync(path(relative), ["#!/bin/sh", ...lines, ""].join("\n"));
    chmodSync(join(root, relative), 0o755);
  };
  const print = (name, lines) => {
    writeFileSync(path(name), lines.join("\n"));
    return [`cat '${join(root, name)}'`, ...(failing.includes(name) ? ["exit 1"] : [])];
  };

  for (const script of readdirSync(join(repositoryRoot, "scripts")).filter((name) => name.endsWith(".ps1"))) {
    cpSync(join(repositoryRoot, "scripts", script), path(`scripts/${script}`));
  }
  cpSync(join(repositoryRoot, versionFile), path(versionFile));
  writeFileSync(path("release.jks"), "");
  writeFileSync(path("temp/.keep"), "");

  const apk = join(root, "apps/android/app/build/outputs/apk/release/app-release.apk");
  tool("apps/android/gradlew.bat", [
    "shift 2",
    `echo "$*" >> '${root}/gradle.log'`,
    '[ "$1" = --stop ] && exit 0',
    `[ "$(grep -c assembleRelease '${root}/gradle.log')" -le ${gradleFailures} ] && exit 1`,
    `mkdir -p '${dirname(apk)}' && printf 'signed apk' > '${apk}'`,
  ]);
  tool(".tools/jdk-17/bin/java.exe", []);
  tool(".tools/jdk-17/bin/keytool.exe", [
    ...(failing.includes("keytool") ? ["exit 1"] : []),
    `[ "$*" = "-exportcert -keystore ${root}/release.jks -alias release -storepass:env OPENWHISPER_ANDROID_STORE_PASSWORD -file $9" ] || exit 1`,
    `printf '${certificate}' > "$9"`,
  ]);
  // 9.0.0 sorts last as text but is the older version.
  tool(".tools/android-sdk/build-tools/9.0.0/apksigner.bat", ["exit 1"]);
  tool(".tools/android-sdk/build-tools/9.0.0/aapt.exe", ["exit 1"]);
  tool(".tools/android-sdk/build-tools/36.0.0/apksigner.bat", [
    `[ "$*" = "verify --verbose --print-certs ${apk}" ] || exit 1`,
    ...print("apksigner", signature),
  ]);
  tool(".tools/android-sdk/build-tools/36.0.0/aapt.exe", [
    `[ "$*" = "dump badging ${apk}" ] || exit 1`,
    ...print("aapt", manifest),
  ]);

  const run = spawnSync("pwsh", ["-NoProfile", "-File", join(root, "scripts/build-android-release.ps1")], {
    encoding: "utf8",
    env: {
      ...process.env,
      NO_COLOR: "1",
      TMPDIR: join(root, "temp"),
      OPENWHISPER_ANDROID_KEYSTORE: join(root, "release.jks"),
      OPENWHISPER_ANDROID_KEY_ALIAS: "release",
      OPENWHISPER_ANDROID_STORE_PASSWORD: "store",
      OPENWHISPER_ANDROID_KEY_PASSWORD: "key",
    },
  });
  const publicFolder = join(root, "apps/android/app/build/outputs/apk/public");
  assert.ok(!readdirSync(join(root, "temp")).some((name) => name.endsWith(".der")), "the exported certificate is removed");
  return {
    status: run.status,
    output: `${run.stdout}${run.stderr}`,
    gradle: readFileSync(join(root, "gradle.log"), "utf8").trim().split("\n"),
    files: existsSync(publicFolder) ? readdirSync(publicFolder).sort() : [],
    read: (name) => readFileSync(join(publicFolder, name), "utf8"),
  };
}

describe("build-android-release.ps1", { skip: noPowerShell }, () => {
  it("builds, checks and copies the versioned APK with its checksum", (t) => {
    const build = runBuild(t);
    assert.equal(build.status, 0, build.output);
    assert.deepEqual(build.gradle, ["--stop", "assembleRelease lintRelease"]);
    // publish makes the fixed-name OpenWhisper-Android.apk from the versioned one.
    assert.deepEqual(build.files, [apkName, `${apkName}.sha256`]);
    assert.equal(build.read(apkName), "signed apk");
    assert.equal(build.read(`${apkName}.sha256`), `${sha256("signed apk")}  ${apkName}\n`);
  });

  it("accepts an APK signed only with v3", (t) => {
    const build = runBuild(t, { signature: [v3, signer(1, sha256(certificate))] });
    assert.equal(build.status, 0, build.output);
  });

  it("retries a failed Gradle build once", (t) => {
    const retried = runBuild(t, { gradleFailures: 1 });
    assert.equal(retried.status, 0, retried.output);
    assert.deepEqual(retried.gradle, ["--stop", "assembleRelease lintRelease", "--stop", "assembleRelease lintRelease"]);
    const failed = runBuild(t, { gradleFailures: 2 });
    assert.equal(failed.status, 1);
    assert.match(unwrapped(failed.output), /Android release build failed after two attempts\./);
    assert.deepEqual(failed.files, []);
  });

  for (const [name, options, message] of [
    ["an unverified signature", { failing: ["apksigner"] }, /APK signature verification failed:/],
    ["an APK without a v2 or v3 signature", { signature: goodSignature.slice(1) }, /APK is missing a verified modern Android signature/],
    ["an APK signed with another key", { signature: [v2, signer(1, sha256("other"))] }, /APK is not signed with the release key in/],
    ["an APK with a second signer", { signature: [...goodSignature, signer(2, sha256("other"))] }, /APK is not signed with the release key in/],
    ["an APK that names no signer", { signature: [v2] }, /APK is not signed with the release key in/],
    ["a keystore it cannot read", { failing: ["keytool"] }, /Unable to read the release certificate from/],
    ["an unreadable manifest", { failing: ["aapt"] }, /Unable to inspect APK manifest:/],
    ["another package", { manifest: [packageLine("com.example", version)] }, /Unexpected Android package identity:/],
    ["another version", { manifest: [packageLine("com.openwhisper.android", "0.0.1")] }, /Unexpected Android version:/],
    ["another versionCode", { manifest: [packageLine("com.openwhisper.android", version, 1)] }, /Unexpected Android version:/],
    ["an APK without the proofreading engine", { manifest: goodManifest.slice(0, -1) }, /The APK lacks the proofreading engine for arm64-v8a\./],
    ["an APK whose engine misses one processor", { manifest: [...goodManifest.slice(0, -1), nativeCode.replace(" 'x86'", "")] }, /The APK lacks the proofreading engine for x86\./],
    ["a debuggable APK", { manifest: [...goodManifest, "application-debuggable"] }, /Public APK must not be debuggable\./],
  ]) {
    it(`refuses ${name} before copying anything`, (t) => {
      const build = runBuild(t, options);
      assert.equal(build.status, 1, build.output);
      assert.match(unwrapped(build.output), message);
      assert.deepEqual(build.files, []);
    });
  }
});
