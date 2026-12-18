// Runs scripts/test-android-linux.sh in a throwaway copy of the repository with
// a fake JDK 21, curl, unzip, sdkmanager and gradlew, and checks what it
// downloads, what it asks Gradle for and what it leaves behind.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const viewsTest = "app/src/androidTest/java/com/openwhisper/android/MainActivityViewsTest.kt";

function setUp(t, { curlStatus = 0 } = {}) {
  const root = mkdtempSync(join(tmpdir(), "test-android-linux-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const repo = join(root, "repo");
  const android = join(repo, "apps", "android");
  for (const file of ["scripts/test-android-linux.sh", "scripts/android-robolectric.init.gradle", "apps/android/app/build.gradle.kts"]) {
    cpSync(join(repositoryRoot, file), join(repo, file));
  }
  mkdirSync(dirname(join(android, viewsTest)), { recursive: true });
  writeFileSync(join(android, viewsTest), "class MainActivityViewsTest\n");
  const log = join(root, "log");
  // Gradle records its call and whether the Robolectric copy is there, then builds.
  writeFileSync(join(android, "gradlew"), `echo "$@" > "${log}.gradle"; env > "${log}.env"
ls "$OPENWHISPER_ROBOLECTRIC_TESTS" > "${log}.robolectric" 2>/dev/null
mkdir -p app/build build/robolectric .gradle .kotlin\n`);
  const bin = join(root, "bin");
  mkdirSync(bin);
  const tools = {
    curl: `echo "$@" >> "${log}.curl"\nwhile [ "$1" != -o ]; do shift; done; : > "$2"\nexit ${curlStatus}`,
    sdkmanager: `echo "$@" >> "${log}.sdkmanager"\nroot="\${1#--sdk_root=}"\nmkdir -p "$root/platforms/android-36" "$root/platform-tools"`,
    unzip: `mkdir -p "$4/cmdline-tools/bin"\ncp "${bin}/sdkmanager" "$4/cmdline-tools/bin/"`,
  };
  for (const [tool, body] of Object.entries(tools)) {
    writeFileSync(join(bin, tool), `#!/bin/sh\n${body}\n`);
    chmodSync(join(bin, tool), 0o755);
  }
  const jdk = join(root, "jdk");
  mkdirSync(jdk);
  writeFileSync(join(jdk, "release"), 'JAVA_VERSION="21.0.9"\n');
  const cache = join(root, "cache");
  const env = { ...process.env, PATH: `${bin}:${process.env.PATH}`, JAVA_HOME: jdk, OPENWHISPER_ANDROID_CACHE: cache };
  const run = (...args) => spawnSync("bash", [join(repo, "scripts/test-android-linux.sh"), ...args], { encoding: "utf8", env });
  const read = (name) => (existsSync(`${log}.${name}`) ? readFileSync(`${log}.${name}`, "utf8").trim() : "");
  const gradleEnv = () => Object.fromEntries(read("env").split("\n").map((line) => line.split(/=(.*)/s).slice(0, 2)));
  const leftovers = () => ["app/build", "build", ".gradle", ".kotlin"].filter((folder) => existsSync(join(android, folder)));
  return { cache, jdk, repo, run, read, gradleEnv, leftovers };
}

describe("test-android-linux.sh", () => {
  it("downloads the SDK once, reuses JDK 21, passes the filters to a capped Gradle and removes the build", (t) => {
    const { cache, jdk, run, read, gradleEnv, leftovers } = setUp(t);
    for (let attempt = 0; attempt < 2; attempt++) {
      const result = run("com.openwhisper.android.NamedExecutorTest", "*Retry*");
      assert.equal(result.status, 0, result.stderr);
      assert.match(read("curl"), /^-fsSL --retry 3 -o \S+ https:\/\/dl\.google\.com\/android\/repository\/commandlinetools-linux-\d+_latest\.zip$/);
      assert.equal(read("sdkmanager").split("\n").length, 2);
      assert.deepEqual(leftovers(), []);
    }
    assert.equal(
      read("gradle"),
      "--no-daemon --max-workers=2 -Dorg.gradle.jvmargs=-Xmx1536m -Dfile.encoding=UTF-8 -Pkotlin.compiler.execution.strategy=in-process " +
        "testDebugUnitTest --tests com.openwhisper.android.NamedExecutorTest --tests *Retry*",
    );
    const env = gradleEnv();
    assert.equal(env.JAVA_HOME, jdk);
    assert.equal(env.ANDROID_HOME, join(cache, "android-sdk"));
    assert.equal(env.GRADLE_USER_HOME, join(cache, "gradle"));
  });

  it("--robolectric adds the init script and a copy of MainActivityViewsTest; --clean deletes the cache", (t) => {
    const { cache, repo, run, read, leftovers } = setUp(t);
    const result = run("--robolectric", "--clean", "*Retry*");
    assert.equal(result.status, 0, result.stderr);
    assert.match(read("gradle"), new RegExp(`--max-workers=2 -I ${join(repo, "scripts", "android-robolectric.init.gradle")} .* --tests \\*Retry\\*$`));
    assert.equal(read("robolectric"), "MainActivityViewsTest.kt");
    assert.deepEqual(leftovers(), []);
    assert.equal(existsSync(cache), false);
  });

  it("names a download that failed, without running Gradle", (t) => {
    const { cache, run, read } = setUp(t, { curlStatus: 22 });
    const result = run();
    assert.equal(result.status, 1);
    assert.match(result.stderr, /Could not download the Android command-line tools from https:/);
    assert.equal(read("gradle"), "");
    assert.equal(existsSync(join(cache, "android-sdk")), false);
  });
});
