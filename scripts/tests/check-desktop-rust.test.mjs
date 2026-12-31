// Runs scripts/check-desktop-rust.sh in a throwaway copy of the repository with
// a fake cargo and rustc on PATH, and checks what it would build, and how.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const checkScript = "scripts/check-desktop-rust.sh";

/**
 * A repository copy, a sysroot with the Windows and macOS libraries, a stand-in Apple SDK folder, and a
 * cargo, rustc and rustup that log their calls: on PATH, or (rustInstalled: false) left for a fake
 * rustup installer from curl to put in $CARGO_HOME/bin.
 */
function setUp(t, { failWhen = "no such argument", targets = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin"], appleSdk = true, rustInstalled = true } = {}) {
  const root = mkdtempSync(join(tmpdir(), "check-desktop-rust-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const repo = join(root, "repo");
  mkdirSync(join(repo, "apps", "desktop", "src-tauri"), { recursive: true });
  cpSync(join(repositoryRoot, checkScript), join(repo, checkScript));
  const sysroot = join(root, "sysroot");
  for (const target of targets) mkdirSync(join(sysroot, "lib", "rustlib", target), { recursive: true });
  const bin = join(root, "bin");
  mkdirSync(bin);
  const call = join(root, "cargo-call");
  const log = join(root, "rust-log");
  const tools = {
    rustc: `echo "${sysroot}"`,
    cargo: `[ "$1" = --version ] && exit 0\nenv > "${call}.env"\npwd > "${call}.pwd"\necho "$@" >> "${call}.args"\ncase "$*" in *"${failWhen}"*) exit 101 ;; esac`,
    rustup: `echo "rustup $*" >> "${log}"\n[ "$1 $2" = "target add" ] && mkdir -p "${sysroot}/lib/rustlib/$3"`,
    curl: `echo 'echo "install $*" >> "${log}"; mkdir -p "$CARGO_HOME/bin"; cp "${bin}/rust-tools"/* "$CARGO_HOME/bin"'`,
  };
  mkdirSync(join(bin, "rust-tools"));
  for (const [tool, body] of Object.entries(tools)) {
    const file = join(tool === "curl" || rustInstalled ? bin : join(bin, "rust-tools"), tool);
    writeFileSync(file, `#!/bin/sh\n${body}\n`);
    chmodSync(file, 0o755);
  }
  // With Rust "installed", the real PATH follows; without, only the system's own tools, so no real cargo.
  const env = { ...process.env, PATH: `${bin}:${rustInstalled ? process.env.PATH : "/usr/bin:/bin"}`, HOME: root, COREAUDIO_SDK_PATH: appleSdk ? root : "" };
  for (const name of ["CARGO_TARGET_DIR", "CARGO_BUILD_JOBS", "CARGO_HOME", "RUSTUP_HOME", "OPENWHISPER_RUST_CACHE"]) delete env[name];
  const check = (...args) => spawnSync("bash", [join(repo, checkScript), ...args], { encoding: "utf8", env });
  const checkFrom = ({ cwd, ...extraEnv }, ...args) => spawnSync("bash", [join(repo, checkScript), ...args], { cwd, encoding: "utf8", env: { ...env, ...extraEnv } });
  const cargoCall = () => ({
    args: readFileSync(`${call}.args`, "utf8").trim(),
    directory: readFileSync(`${call}.pwd`, "utf8").trim(),
    env: Object.fromEntries(readFileSync(`${call}.env`, "utf8").trim().split("\n").map((line) => line.split(/=(.*)/s).slice(0, 2))),
  });
  const rustLog = () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : []);
  return { root, repo, check, checkFrom, cargoCall, rustLog, called: () => existsSync(`${call}.args`) };
}

describe("check-desktop-rust.sh", () => {
  const expectedArgs = {
    core: "test --locked -p openwhisper_core",
    linux: "check --locked -p openwhisper_desktop --tests",
    windows: "check --locked --target x86_64-pc-windows-msvc -p openwhisper_desktop --tests",
    macos: "check --locked --target aarch64-apple-darwin -p openwhisper_desktop --tests",
  };
  for (const [platform, args] of Object.entries(expectedArgs)) {
    it(`${platform}: runs cargo ${args.split(" ")[0]} in src-tauri, building in this checkout`, (t) => {
      const { repo, check, cargoCall } = setUp(t);
      const result = check(platform);
      assert.equal(result.status, 0, result.stderr);
      assert.match(result.stdout, new RegExp(`${platform} passed in \\d+ s`));
      const call = cargoCall();
      assert.equal(call.args, args);
      assert.equal(call.directory, join(repo, "apps", "desktop", "src-tauri"));
      assert.equal(call.env.CARGO_TARGET_DIR, join(repo, "target", "desktop-check"));
      assert.equal(call.env.CARGO_BUILD_JOBS, "4");
    });
  }

  it("gives the build scripts stand-ins that write the files they ask for", (t) => {
    const { root, check, cargoCall } = setUp(t);
    assert.equal(check("windows").status, 0);
    const { env } = cargoCall();
    const run = (command, ...args) => execFileSync(command, args, { cwd: root, encoding: "utf8", env });
    assert.equal(run(env.PKG_CONFIG, "--modversion", "webkit2gtk-4.1").trim(), "99.0");
    run(env.AR_x86_64_pc_windows_msvc, "-out:windows.lib", "a.obj");
    run(env.AR_aarch64_apple_darwin, "cq", "libmac.a", "a.o");
    run(env.CC_aarch64_apple_darwin, "-c", "a.c", "-o", "a.o");
    run(env.CXX_aarch64_apple_darwin, "-c", "b.cpp", "-Fob.o");
    run("llvm-rc", "/fo", "resource.lib", "app.rc");
    for (const file of ["windows.lib", "libmac.a", "a.o", "b.o", "resource.lib"]) assert.ok(existsSync(join(root, file)), file);
    const config = JSON.parse(env.TAURI_CONFIG);
    assert.ok(existsSync(config.build.frontendDist));
    assert.deepEqual(config.bundle, { externalBin: [], resources: [] });
  });

  it("makes a relative CARGO_TARGET_DIR absolute, so its stand-ins still run from src-tauri", (t) => {
    const { root, repo, checkFrom, cargoCall } = setUp(t);
    assert.equal(checkFrom({ cwd: repo, CARGO_TARGET_DIR: "target/relative-check" }, "linux").status, 0);
    const { env, directory } = cargoCall();
    assert.equal(env.CARGO_TARGET_DIR, join(repo, "target", "relative-check"));
    assert.equal(execFileSync(env.PKG_CONFIG, ["--modversion", "gtk+-3.0"], { cwd: directory, encoding: "utf8" }).trim(), "99.0");
    assert.ok(existsSync(JSON.parse(env.TAURI_CONFIG).build.frontendDist));
    assert.ok(!existsSync(join(root, "target")));
  });

  it("core: leaves the real C compiler and archiver, since its tests link", (t) => {
    const { check, cargoCall } = setUp(t);
    assert.equal(check("core").status, 0);
    const { env } = cargoCall();
    for (const name of ["AR_x86_64_pc_windows_msvc", "AR_aarch64_apple_darwin", "CC_aarch64_apple_darwin", "CXX_aarch64_apple_darwin"]) {
      assert.equal(env[name], process.env[name], name);
    }
  });

  it("adds a missing target with rustup, then checks", (t) => {
    const { check, cargoCall, rustLog } = setUp(t, { targets: [] });
    assert.equal(check("windows").status, 0);
    assert.deepEqual(rustLog(), ["rustup target add x86_64-pc-windows-msvc"]);
    assert.equal(cargoCall().args, expectedArgs.windows);
  });

  it("all, with no cargo on PATH: installs Rust once into the shared cache, then runs the four checks in turn", { skip: process.platform !== "linux" }, (t) => {
    const { root, check, cargoCall, rustLog } = setUp(t, { targets: [], rustInstalled: false });
    const first = check("all");
    assert.equal(first.status, 0, first.stdout);
    assert.match(first.stdout, /core passed in \d+ s\n.*linux passed in \d+ s\n.*windows passed in \d+ s\n.*macos passed in \d+ s\n$/);
    assert.deepEqual(rustLog(), [
      "install -y --profile minimal --no-modify-path",
      "rustup target add x86_64-pc-windows-msvc",
      "rustup target add aarch64-apple-darwin",
    ]);
    assert.equal(check("all").status, 0);
    assert.equal(rustLog().length, 3);
    const { args, env } = cargoCall();
    assert.equal(args, Array(2).fill(Object.values(expectedArgs).join("\n")).join("\n"));
    assert.equal(env.CARGO_HOME, join(root, ".cache", "openwhisper-rust", "cargo"));
    assert.equal(env.RUSTUP_HOME, join(root, ".cache", "openwhisper-rust", "rustup"));
  });

  it("all: runs every check, shows a failing one's log and fails", (t) => {
    const { check, cargoCall } = setUp(t, { failWhen: "x86_64-pc-windows-msvc" });
    const result = check("all");
    assert.equal(result.status, 1);
    assert.match(result.stdout, /linux passed in \d+ s\nBuilding in .*\n.*windows failed in \d+ s\n.*macos passed in \d+ s\n$/);
    assert.equal(cargoCall().args.split("\n").length, 4);
  });

  it("checks macOS without its native microphone when Apple's SDK is missing", { skip: process.platform === "darwin" }, (t) => {
    const { check, cargoCall } = setUp(t, { appleSdk: false });
    const result = check("macos");
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /skipping the macOS microphone/);
    assert.equal(cargoCall().args, `${expectedArgs.macos} --no-default-features`);
  });

  it("all: says that the macOS microphone was not checked", { skip: process.platform === "darwin" }, (t) => {
    const { check } = setUp(t, { appleSdk: false });
    assert.match(check("all").stdout, /skipping the macOS microphone.*\n.*macos passed/);
  });

  it("fails with cargo's status and says so", (t) => {
    const { check } = setUp(t, { failWhen: "--tests" });
    const result = check("linux");
    assert.equal(result.status, 101);
    assert.match(result.stdout, /linux failed in \d+ s/);
  });
});
