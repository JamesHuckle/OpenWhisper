// Runs scripts/build-windows-installer.ps1 in a throwaway repository whose npm
// and cargo are shell stand-ins, so it needs PowerShell on Linux or macOS
// (GitHub's Ubuntu runner has it).
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { noPowerShell, unwrapped } from "./powershell.mjs";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

function runBuild(t, { tools = ["cargo"], tauriFails = false } = {}) {
  const root = mkdtempSync(join(tmpdir(), "build-windows-installer-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const folder of ["scripts", "bin", "apps/desktop/src-tauri"]) mkdirSync(join(root, folder), { recursive: true });
  const tool = (name, lines) => {
    writeFileSync(join(root, "bin", name), ["#!/bin/sh", ...lines, ""].join("\n"));
    chmodSync(join(root, "bin", name), 0o755);
  };

  for (const script of ["build-windows-installer.ps1", "load-env.ps1"]) {
    cpSync(join(repositoryRoot, "scripts", script), join(root, "scripts", script));
  }
  writeFileSync(join(root, "apps/desktop/package-lock.json"), "{}");
  writeFileSync(join(root, "apps/desktop/src-tauri/tauri.conf.json"), '{"productName":"OpenWhisper","version":"1.2.3"}');
  for (const name of tools) tool(name, []);
  tool("npm", [
    '[ "$*" = "run tauri:build:signed" ] || exit 0',
    ...(tauriFails ? ["exit 1"] : []),
    'bundle="$CARGO_TARGET_DIR/release/bundle/nsis"',
    '/bin/mkdir -p "$bundle"',
    'echo installer > "$bundle/OpenWhisper_1.2.3_x64-setup.exe"',
    'echo signature > "$bundle/OpenWhisper_1.2.3_x64-setup.exe.sig"',
  ]);

  const pwsh = spawnSync("pwsh", ["-NoProfile", "-Command", "(Get-Process -Id $PID).Path"], { encoding: "utf8" }).stdout.trim();
  const run = spawnSync(pwsh, ["-NoProfile", "-File", join(root, "scripts/build-windows-installer.ps1")], {
    encoding: "utf8",
    // Only the stand-ins are on PATH, so a missing tool is really missing.
    env: { HOME: root, USERPROFILE: root, "ProgramFiles(x86)": root, NO_COLOR: "1", PATH: join(root, "bin") },
  });
  const artifacts = join(root, "artifacts/windows-installer");
  return {
    status: run.status,
    output: unwrapped(`${run.stdout}${run.stderr}`),
    files: existsSync(artifacts) ? readdirSync(artifacts).sort() : [],
  };
}

describe("build-windows-installer.ps1", { skip: noPowerShell }, () => {
  // Rust finds the MSVC linker itself. A link.exe on PATH can be Git's, so the
  // script must not ask for one.
  it("builds without link.exe on PATH and copies the versioned, signed and fixed-name installers", (t) => {
    const build = runBuild(t);
    assert.equal(build.status, 0, build.output);
    assert.deepEqual(build.files, [
      "OpenWhisper_1.2.3_x64-setup.exe",
      "OpenWhisper_1.2.3_x64-setup.exe.sig",
      "OpenWhisper_x64-setup.exe",
    ]);
  });

  it("says how to install Rust when Cargo is missing", (t) => {
    const build = runBuild(t, { tools: [] });
    assert.equal(build.status, 1, build.output);
    assert.match(build.output, /Rust\/Cargo was not found in PATH\..*winget install -e --id Rustlang\.Rustup/);
  });

  it("says how to install the MSVC linker when the Tauri build fails", (t) => {
    const build = runBuild(t, { tauriFails: true });
    assert.equal(build.status, 1, build.output);
    assert.match(build.output, /Tauri Windows build failed\..*link\.exe.*winget install -e --id Microsoft\.VisualStudio\.2022\.BuildTools/);
    assert.deepEqual(build.files, []);
  });
});
