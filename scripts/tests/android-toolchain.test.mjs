// Runs the Gradle launcher (android.ps1) and the emulator status check
// (android-emulator.ps1 status) in a throwaway repository whose Gradle wrapper,
// adb and emulator are shell stand-ins that print the environment they were
// started with. Needs PowerShell on Linux or macOS (GitHub's Ubuntu runner has it).
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const noPowerShell = process.platform === "win32" || spawnSync("pwsh", ["-v"]).error
  ? "needs PowerShell on Linux or macOS"
  : false;

const printedVariables = ["JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "ANDROID_AVD_HOME", "ANDROID_USER_HOME", "Path"];

function runScript(t, script, scriptArguments, { withEmulator = true } = {}) {
  const root = mkdtempSync(join(tmpdir(), "android-toolchain-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const standIn = (relative) => {
    mkdirSync(dirname(join(root, relative)), { recursive: true });
    writeFileSync(join(root, relative), [
      "#!/bin/sh",
      'echo "arguments=$*"',
      ...printedVariables.map((name) => `echo "${name}=$${name}"`),
      "",
    ].join("\n"));
    chmodSync(join(root, relative), 0o755);
  };

  mkdirSync(join(root, "scripts"));
  for (const name of readdirSync(join(repositoryRoot, "scripts")).filter((name) => name.endsWith(".ps1"))) {
    cpSync(join(repositoryRoot, "scripts", name), join(root, "scripts", name));
  }
  standIn("apps/android/gradlew.bat");
  standIn(".tools/android-sdk/platform-tools/adb.exe");
  if (withEmulator) standIn(".tools/android-sdk/emulator/emulator.exe");

  const run = spawnSync("pwsh", ["-NoProfile", "-File", join(root, "scripts", script), ...scriptArguments], {
    encoding: "utf8",
    env: { ...process.env, NO_COLOR: "1", Path: "existing", ANDROID_AVD_HOME: "", ANDROID_USER_HOME: "" },
  });
  const printed = Object.fromEntries(
    run.stdout.split("\n").filter((line) => line.includes("=")).map((line) => line.split(/=(.*)/s).slice(0, 2)),
  );
  return { root, status: run.status, output: `${run.stdout}${run.stderr}`, printed };
}

// PowerShell wraps long error messages and starts each line with "     | ".
const unwrapped = (output) => output.replace(/\s*\n\s*\|?\s*/g, " ");

const toolchainEnvironment = (root) => ({
  JAVA_HOME: join(root, ".tools/jdk-17"),
  ANDROID_HOME: join(root, ".tools/android-sdk"),
  ANDROID_SDK_ROOT: join(root, ".tools/android-sdk"),
  Path: `${join(root, ".tools/jdk-17/bin")};${join(root, ".tools/android-sdk/platform-tools")};existing`,
});

describe("Android toolchain scripts", { skip: noPowerShell }, () => {
  it("starts the Gradle wrapper with the repository's JDK and Android SDK", (t) => {
    const gradle = runScript(t, "android.ps1", ["assembleDebug", "lintDebug"]);
    assert.equal(gradle.status, 0, gradle.output);
    assert.deepEqual(gradle.printed, {
      arguments: `-p ${join(gradle.root, "apps/android")} assembleDebug lintDebug`,
      ...toolchainEnvironment(gradle.root),
      ANDROID_AVD_HOME: "",
      ANDROID_USER_HOME: "",
    });
  });

  it("lists devices with the repository's toolchain and its own emulator folders", (t) => {
    const status = runScript(t, "android-emulator.ps1", ["status"]);
    assert.equal(status.status, 0, status.output);
    assert.deepEqual(status.printed, {
      arguments: "devices -l",
      ...toolchainEnvironment(status.root),
      ANDROID_AVD_HOME: join(status.root, ".tools/android-avd"),
      ANDROID_USER_HOME: join(status.root, ".tools/android-user"),
    });
  });

  it("asks for the emulator install when the emulator is missing", (t) => {
    const status = runScript(t, "android-emulator.ps1", ["status"], { withEmulator: false });
    assert.equal(status.status, 1, status.output);
    assert.match(unwrapped(status.output), /Android emulator is missing\. Run \.\\scripts\\bootstrap-android\.ps1 -WithEmulator\./);
  });
});
