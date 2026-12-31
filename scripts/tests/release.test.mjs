import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { describe, it } from "node:test";

import {
  androidFeed,
  androidVersionCode,
  checkFeeds,
  checkPublish,
  checkReleaseAssets,
  commandOutput,
  committedVersion,
  desktopFeed,
  gitIn,
  isAppChange,
  latestTag,
  needsRelease,
  nextVersion,
  planRelease,
  publish,
  releaseAssetNames,
  releaseTargets,
  repositoryRoot,
  setVersion,
  stageRelease,
  versionFile,
} from "../release.mjs";

describe("release version", () => {
  it("takes the highest v-tag, not the newest by name", () => {
    assert.equal(latestTag(["v0.2.9", "v0.2.27", "v0.2.10", "nightly", "0.9.0"]), "v0.2.27");
    assert.equal(latestTag([]), null);
  });

  it("is the last tag + 1, unless the committed version was raised by hand", () => {
    assert.equal(nextVersion("v0.2.27", "0.2.27"), "0.2.28");
    assert.equal(nextVersion("v0.2.27", "0.2.20"), "0.2.28");
    assert.equal(nextVersion("v0.2.27", "0.3.0"), "0.3.0");
    assert.equal(nextVersion(null, "0.2.27"), "0.2.27");
  });

  it("gives Android a versionCode that grows with every release", () => {
    assert.equal(androidVersionCode("0.2.28"), 2028);
    // 0.2.27 shipped with versionCode 29; the next release must be higher.
    assert.ok(androidVersionCode("0.2.28") > 29);
    assert.ok(androidVersionCode("0.3.0") > androidVersionCode("0.2.999"));
    assert.ok(androidVersionCode("1.0.0") > androidVersionCode("0.999.999"));
    assert.throws(() => androidVersionCode("0.2.1000"));
  });
});

describe("release decision", () => {
  it("batches the full diff and only rebuilds apps affected by it", () => {
    const desktop = ["apps/desktop/src/main.ts", "apps/desktop/src-tauri/src/lib.rs", "packages/protocol/README.md"];
    const android = ["apps/android/app/build.gradle.kts", "scripts/build-android-release.ps1"];
    const targets = (paths) => releaseTargets("v0.2.27", paths);
    assert.deepEqual(targets(desktop), { desktop: true, android: false });
    assert.deepEqual(targets(android), { desktop: false, android: true });
    assert.deepEqual(targets([...desktop, ...android]), { desktop: true, android: true });
    assert.deepEqual(targets(["packages/protocol/models.json"]), { desktop: true, android: true });
    assert.deepEqual(targets(["apps/web/page.tsx", "apps/desktop/tests/foo.ts"]), { desktop: false, android: false });
  });

  it("releases for app code and not for the website, docs or tests", () => {
    for (const path of [
      "apps/android/app/src/main/java/com/openwhisper/android/MainActivity.kt",
      "apps/desktop/src/main.ts",
      "apps/desktop/src-tauri/src/lib.rs",
      "apps/desktop/src-tauri/core/src/transcriber.rs",
      "apps/desktop/src-tauri/core/src/lib.rs",
      "packages/protocol/audio-rules.json",
      "packages/protocol/models.json",
      "scripts/build-windows-installer.ps1",
      "scripts/build-macos-release.sh",
    ]) {
      assert.equal(isAppChange(path), true, path);
    }
    for (const path of [
      "apps/web/app/page.tsx",
      "README.md",
      "docs/android.md",
      "apps/desktop/src/ui-regressions.test.ts",
      "apps/android/app/src/test/java/com/openwhisper/android/AudioRulesTest.kt",
      "packages/protocol/README.md",
      "packages/protocol/audio-examples/cases.json",
      "packages/protocol/audio-examples/make_examples.py",
      "packages/protocol/audio-examples/tap.wav",
      ".github/workflows/release.yml",
      "scripts/android-toolchain.ps1",
    ]) {
      assert.equal(isAppChange(path), false, path);
    }
  });

  it("skips website-only and audio-example-only pushes and always releases when there is no tag yet", () => {
    assert.equal(needsRelease("v0.2.27", ["apps/web/app/page.tsx", "README.md"]), false);
    assert.equal(needsRelease("v0.2.27", ["apps/web/app/page.tsx", "apps/android/app/build.gradle.kts"]), true);
    assert.equal(needsRelease("v0.2.27", ["packages/protocol/audio-examples/cases.json"]), false);
    assert.equal(
      needsRelease("v0.2.27", ["packages/protocol/audio-examples/cases.json", "packages/protocol/audio-rules.json"]),
      true,
    );
    assert.equal(needsRelease(null, []), true);
  });
});

// A throwaway repository: v0.2.27 released at `released`, then main moves on
// to `next` (app code); `old` is a branch cut before the release.
function releaseHistory() {
  const root = mkdtempSync(join(tmpdir(), "openwhisper-history-"));
  const plain = gitIn(root);
  const run = (...args) => plain(
    "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
    "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "core.hooksPath=/dev/null",
    ...args,
  );
  const commit = (path, message) => {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), `${message}\n`);
    run("add", "-A");
    run("commit", "-q", "-m", message);
    return run("rev-parse", "HEAD");
  };
  run("init", "-q", "-b", "main");
  const base = commit("apps/desktop/src/main.ts", "base");
  const released = commit("apps/desktop/src/main.ts", "released");
  run("tag", "v0.2.27", released);
  const website = commit("apps/web/app/page.tsx", "website");
  const next = commit("apps/android/app/build.gradle.kts", "next");
  run("checkout", "-q", "-b", "old", base);
  const old = commit("apps/desktop/src/lib.ts", "old branch");
  run("checkout", "-q", "main");
  run("update-ref", "refs/remotes/origin/main", next);
  return { root, run, base, released, website, next, old, cleanup: () => rmSync(root, { recursive: true, force: true }) };
}

describe("release order", () => {
  const published = (tag, extra = {}) => ({ tag_name: tag, draft: false, assets: [], ...extra });

  it("releases a commit that comes after the last release with new app code", () => {
    const history = releaseHistory();
    try {
      const plan = planRelease({ run: history.run, committed: "0.2.27", head: history.next });
      assert.equal(plan.release, true);
      assert.equal(plan.version, "0.2.28");
      assert.equal(plan.desktop, false);
      assert.equal(plan.android, true);
      const raised = planRelease({ run: history.run, committed: "0.3.0", head: history.next });
      assert.equal(raised.version, "0.3.0");
      assert.ok(raised.desktop && raised.android);
      const website = planRelease({ run: history.run, committed: "0.2.27", head: history.website });
      assert.equal(website.release, false);
      assert.match(website.message, /No app code changed/);
      assert.deepEqual(
        checkPublish({ run: history.run, version: "0.2.28", target: history.next, releases: [published("v0.2.27")] }),
        { action: "publish" },
      );
    } finally {
      history.cleanup();
    }
  });

  it("never releases an old run re-run after a newer release", () => {
    const history = releaseHistory();
    try {
      history.run("tag", "v0.2.28", history.next);
      for (const head of [history.released, history.website, history.next]) {
        const plan = planRelease({ run: history.run, committed: "0.2.27", head });
        assert.equal(plan.release, false, head);
        assert.match(plan.message, /already in v0\.2\.28/);
      }
      // Even if a stale plan reaches publish, it refuses to mark older code latest.
      const releases = [published("v0.2.27"), published("v0.2.28")];
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.29", target: history.website, releases }),
        /already in v0\.2\.28/,
      );
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.28", target: history.website, releases: [published("v0.2.27"), published("v0.2.29")] }),
        /not newer than v0\.2\.29/,
      );
    } finally {
      history.cleanup();
    }
  });

  it("fails on main, and only tests on other branches, when history split from the last release", () => {
    const history = releaseHistory();
    try {
      assert.throws(
        () => planRelease({ run: history.run, committed: "0.2.27", head: history.old }),
        /does not contain v0\.2\.27/,
      );
      assert.equal(planRelease({ run: history.run, committed: "0.2.27", head: history.old, onMain: false }).release, false);
      // A commit that never reached main is never published.
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.28", target: history.old, releases: [published("v0.2.27")] }),
        /not on main/,
      );
      history.run("update-ref", "refs/remotes/origin/main", history.old);
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.28", target: history.old, releases: [published("v0.2.27")] }),
        /does not contain v0\.2\.27/,
      );
    } finally {
      history.cleanup();
    }
  });

  it("finishes a re-run after publishing without marking the release latest again", () => {
    const history = releaseHistory();
    try {
      history.run("tag", "v0.2.28", history.next);
      const release = published("v0.2.28", {
        assets: [
          { name: "a.exe", state: "uploaded", size: 10 },
          { name: "b.apk", state: "uploaded", size: 20 },
        ],
      });
      const result = checkPublish({
        run: history.run, version: "0.2.28", target: history.next, releases: [published("v0.2.27"), release],
      });
      assert.equal(result.action, "finish");
      assert.equal(result.newest, true);
      assert.deepEqual(checkReleaseAssets(result.release, { "a.exe": 10, "b.apk": 20 }), []);
      assert.deepEqual(checkReleaseAssets(result.release, { "a.exe": 10, "b.apk": 21, "c.json": 5 }), [
        "v0.2.28 has a b.apk of 20 bytes, not 21.",
        "v0.2.28 is missing c.json.",
      ]);
      // A file GitHub has not finished receiving counts as missing.
      assert.deepEqual(
        checkReleaseAssets({ tag_name: "v0.2.28", assets: [{ name: "a.exe", state: "starter", size: 10 }] }, { "a.exe": 10 }),
        ["v0.2.28 is missing a.exe."],
      );
      assert.equal(
        checkPublish({
          run: history.run, version: "0.2.28", target: history.next, releases: [release, published("v0.2.29")],
        }).newest,
        false,
      );
      // The same tag from another commit is never touched.
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.28", target: history.website, releases: [release] }),
        /already published from commit/,
      );
      // An unpublished tag on another commit is never released from this one.
      history.run("tag", "v0.2.30", history.website);
      assert.throws(
        () => checkPublish({ run: history.run, version: "0.2.30", target: history.next, releases: [published("v0.2.27")] }),
        /Tag v0\.2\.30 already points to commit/,
      );
      // A leftover draft does not count as published.
      assert.deepEqual(
        checkPublish({
          run: history.run, version: "0.2.28", target: history.next,
          releases: [published("v0.2.27"), { tag_name: "v0.2.28", draft: true }],
        }),
        { action: "publish" },
      );
    } finally {
      history.cleanup();
    }
  });
});

describe("set-version", () => {
  const original = readFileSync(join(repositoryRoot, versionFile), "utf8");

  // Sets the version in a throwaway copy of the config and returns the new text.
  function setIn(t, config, version) {
    const root = mkdtempSync(join(tmpdir(), "openwhisper-version-"));
    t.after(() => rmSync(root, { recursive: true, force: true }));
    mkdirSync(dirname(join(root, versionFile)), { recursive: true });
    writeFileSync(join(root, versionFile), config);
    setVersion(root, version);
    assert.equal(committedVersion(root), version);
    return readFileSync(join(root, versionFile), "utf8");
  }

  it("changes only the version line of tauri.conf.json", (t) => {
    const updated = setIn(t, original, "7.8.9").split("\n");
    const lines = original.split("\n");
    assert.equal(updated.length, lines.length);
    assert.deepEqual(updated.filter((line, index) => line !== lines[index]), ['  "version": "7.8.9",']);
  });

  it("fails rather than building with a version it could not write", (t) => {
    assert.throws(() => setIn(t, '{ "productName": "OpenWhisper" }', "1.0.1"), /Unable to set the version/);
    assert.throws(() => setIn(t, '{ "plugins": { "version": "1" }, "version": "1.0.0" }', "1.0.1"), /Unable to set the version/);
    assert.throws(() => setIn(t, original, "1.0"), /Unreadable version/);
    assert.throws(() => setIn(t, original, "0.2.1000"), /does not fit the Android versionCode scheme/);
  });
});

describe("update feeds", () => {
  const repository = "owner/OpenWhisper";
  const version = "0.2.28";
  const windowsSignature = "c2lnbmF0dXJl\n";
  const macosSignature = "bWFjIHNpZ25hdHVyZQ==\n";
  const signatures = { windowsSignature, macosSignature };
  const apkSha256 = "ab".repeat(32);

  it("points both feeds at this release's files", () => {
    const desktop = desktopFeed({ repository, version, ...signatures, pubDate: "2026-11-15T10:00:00Z" });
    const android = androidFeed({ repository, version, sha256: apkSha256 });
    assert.deepEqual(desktop.platforms, {
      "windows-x86_64": {
        signature: "c2lnbmF0dXJl",
        url: "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper_0.2.28_x64-setup.exe",
      },
      // Tauri's updater on an Apple silicon Mac reads this key and installs the archive.
      "darwin-aarch64": {
        signature: "bWFjIHNpZ25hdHVyZQ==",
        url: "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper_0.2.28_aarch64.app.tar.gz",
      },
    });
    assert.equal(android.apkUrl, "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper-Android.apk");
    assert.equal(android.versionCode, 2028);
    assert.deepEqual(checkFeeds({ repository, version, ...signatures, apkSha256, desktop, android }), []);
  });

  it("publishes twelve files under fixed public names", () => {
    // The website's latest-download links use the three names without a version.
    assert.deepEqual(Object.values(releaseAssetNames(version)).sort(), [
      "OpenWhisper-Android-update.json",
      "OpenWhisper-Android-v0.2.28.apk",
      "OpenWhisper-Android-v0.2.28.apk.sha256",
      "OpenWhisper-Android.apk",
      "OpenWhisper-macOS.dmg",
      "OpenWhisper_0.2.28_aarch64.app.tar.gz",
      "OpenWhisper_0.2.28_aarch64.app.tar.gz.sig",
      "OpenWhisper_0.2.28_aarch64.dmg",
      "OpenWhisper_0.2.28_x64-setup.exe",
      "OpenWhisper_0.2.28_x64-setup.exe.sig",
      "OpenWhisper_x64-setup.exe",
      "latest.json",
    ]);
    const website = readRepo("apps/web/lib/config.ts");
    assert.ok(website.includes("releases/latest/download/OpenWhisper_x64-setup.exe"));
    assert.ok(website.includes("releases/latest/download/OpenWhisper-Android.apk"));
  });

  // The versioned files the three build jobs hand to publish.
  const writeBuilds = (directory, names) => {
    writeFileSync(join(directory, names.windowsInstaller), "installer bytes");
    writeFileSync(join(directory, names.windowsSignature), windowsSignature);
    writeFileSync(join(directory, names.macosDiskImage), "disk image bytes");
    writeFileSync(join(directory, names.macosUpdateArchive), "update archive bytes");
    writeFileSync(join(directory, names.macosUpdateArchiveSignature), macosSignature);
    writeFileSync(join(directory, names.androidApk), "apk bytes");
  };

  it("stages all twelve files from the seven versioned builds", () => {
    const directory = mkdtempSync(join(tmpdir(), "openwhisper-stage-"));
    try {
      const names = releaseAssetNames(version);
      writeBuilds(directory, names);
      const builtApkSha256 = createHash("sha256").update("apk bytes").digest("hex");
      writeFileSync(join(directory, names.androidChecksum), `${builtApkSha256}  ${names.androidApk}\n`);
      const staged = stageRelease({ directory, repository, version, pubDate: "2026-11-15T10:00:00Z" });

      assert.deepEqual(readdirSync(directory).sort(), Object.values(names).sort());
      assert.deepEqual(staged.uploads.sort(), Object.values(names).sort());
      const read = (name) => readFileSync(join(directory, name), "utf8");
      assert.equal(read(names.windowsStableInstaller), "installer bytes");
      assert.equal(read(names.macosStableDiskImage), "disk image bytes");
      assert.equal(read(names.androidStableApk), "apk bytes");
      assert.equal(staged.windowsSignature, "c2lnbmF0dXJl");
      assert.equal(staged.macosSignature, "bWFjIHNpZ25hdHVyZQ==");
      assert.equal(staged.apkSha256, createHash("sha256").update("apk bytes").digest("hex"));

      const desktop = JSON.parse(read(names.desktopFeed));
      const android = JSON.parse(read(names.androidFeed));
      assert.equal(
        desktop.platforms["windows-x86_64"].url,
        "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper_0.2.28_x64-setup.exe",
      );
      assert.equal(
        desktop.platforms["darwin-aarch64"].url,
        "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper_0.2.28_aarch64.app.tar.gz",
      );
      assert.equal(desktop.platforms["darwin-aarch64"].signature, "bWFjIHNpZ25hdHVyZQ==");
      assert.equal(android.apkUrl, "https://github.com/owner/OpenWhisper/releases/download/v0.2.28/OpenWhisper-Android.apk");
      assert.deepEqual(
        checkFeeds({ repository, version, ...signatures, apkSha256: staged.apkSha256, desktop, android }),
        [],
      );
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("refuses to stage without a versioned build, with an empty signature or an APK unlike its checksum", () => {
    const directory = mkdtempSync(join(tmpdir(), "openwhisper-stage-"));
    try {
      const names = releaseAssetNames(version);
      const stage = () => stageRelease({ directory, repository, version, pubDate: "2026-11-15T10:00:00Z" });
      writeBuilds(directory, names);
      writeFileSync(join(directory, names.windowsSignature), " \n");
      assert.throws(stage, /Missing release file: OpenWhisper-Android-v0\.2\.28\.apk\.sha256/);
      writeFileSync(join(directory, names.androidChecksum), "checksum line\n");
      assert.throws(stage, /The Windows updater signature is empty/);
      writeFileSync(join(directory, names.windowsSignature), windowsSignature);
      writeFileSync(join(directory, names.macosUpdateArchiveSignature), "\n");
      assert.throws(stage, /The macOS updater signature is empty/);
      writeFileSync(join(directory, names.macosUpdateArchiveSignature), macosSignature);
      // A Mac build that did not hand over its disk image.
      rmSync(join(directory, names.macosDiskImage));
      assert.throws(stage, /Missing release file: OpenWhisper_0\.2\.28_aarch64\.dmg/);
      writeFileSync(join(directory, names.macosDiskImage), "disk image bytes");
      // An APK that changed after the build wrote its checksum.
      const builtSha256 = createHash("sha256").update("signed apk bytes").digest("hex");
      writeFileSync(join(directory, names.androidChecksum), `${builtSha256}  ${names.androidApk}\n`);
      assert.throws(stage, /does not match OpenWhisper-Android-v0\.2\.28\.apk\.sha256/);
      assert.equal(existsSync(join(directory, names.androidFeed)), false);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("refuses feeds from another version or with the wrong checksum", () => {
    const desktop = desktopFeed({ repository, version: "0.2.27", ...signatures, pubDate: "2026-11-15T10:00:00Z" });
    const android = { ...androidFeed({ repository, version, sha256: apkSha256 }), sha256: "00".repeat(32) };
    const problems = checkFeeds({ repository, version, ...signatures, apkSha256, desktop, android });
    assert.equal(problems.length, 2);
    assert.match(problems[0], /^latest\.json is wrong\.[\s\S]*actual {3}\{"version":"0\.2\.27"/);
    assert.match(problems[1], /^OpenWhisper-Android-update\.json is wrong\.[\s\S]*actual .*"sha256":"(00){32}"/);
  });

  // Each change must be reported as its own feed being wrong, with both versions of that feed.
  const feedNames = { desktop: "latest.json", android: "OpenWhisper-Android-update.json" };
  const wrongFeed = (which, expected, actual) =>
    `${feedNames[which]} is wrong.\n  expected ${JSON.stringify(expected)}\n  actual   ${JSON.stringify(actual)}`;
  const checkEachChange = (feeds, changes) => {
    const check = (feed) => checkFeeds({ repository, version, ...signatures, apkSha256, ...feed });
    assert.deepEqual(check(feeds()), []);
    for (const [which, change] of changes) {
      const feed = feeds();
      change(feed);
      assert.deepEqual(check(feed), [wrongFeed(which, feeds()[which], feed[which])], change.toString());
    }
  };

  it("refuses a feed with any of its version, link, signature or checksum changed", () => {
    const pubDate = "2026-11-15T10:00:00Z";
    const feeds = () => ({
      desktop: desktopFeed({ repository, version, ...signatures, pubDate }),
      android: androidFeed({ repository, version, sha256: apkSha256 }),
    });
    checkEachChange(feeds, [
      ["desktop", (feed) => { feed.desktop.version = "0.2.27"; }],
      ["desktop", (feed) => { feed.desktop.platforms["windows-x86_64"].url += "?old"; }],
      ["desktop", (feed) => { feed.desktop.platforms["windows-x86_64"].signature = "b3RoZXI="; }],
      ["desktop", (feed) => { feed.desktop.platforms["darwin-aarch64"].url += "?old"; }],
      ["desktop", (feed) => { feed.desktop.platforms["darwin-aarch64"].signature = "b3RoZXI="; }],
      // Swapped signatures would make each platform reject its own update.
      ["desktop", (feed) => {
        const { platforms } = feed.desktop;
        [platforms["windows-x86_64"].signature, platforms["darwin-aarch64"].signature] =
          [platforms["darwin-aarch64"].signature, platforms["windows-x86_64"].signature];
      }],
      ["android", (feed) => { feed.android.versionName = "0.2.27"; }],
      ["android", (feed) => { feed.android.versionCode = 2027; }],
      ["android", (feed) => { feed.android.apkUrl += "?old"; }],
      ["android", (feed) => { feed.android.sha256 = "00".repeat(32); }],
    ]);
  });

  it("refuses changed release notes, added fields or platforms and a bad publish date", () => {
    const feeds = (pubDate = "2026-11-15T10:00:00Z") => ({
      desktop: desktopFeed({ repository, version, ...signatures, pubDate }),
      android: androidFeed({ repository, version, sha256: apkSha256 }),
    });
    const check = (feed) => checkFeeds({ repository, version, ...signatures, apkSha256, ...feed });
    assert.deepEqual(check(feeds("2027-01-31T23:59:59Z")), []);
    checkEachChange(feeds, [
      ["desktop", (feed) => { feed.desktop.notes = "Other notes"; }],
      ["desktop", (feed) => { feed.desktop.platforms["darwin-x86_64"] = feed.desktop.platforms["darwin-aarch64"]; }],
      ["desktop", (feed) => { delete feed.desktop.platforms["darwin-aarch64"]; }],
      ["android", (feed) => { feed.android.releaseNotes = "Other notes"; }],
      ["android", (feed) => { feed.android.minSdk = 28; }],
    ]);
    const undated = feeds();
    delete undated.desktop.pub_date;
    assert.deepEqual(check(undated), [
      "latest.json has the publish date undefined.",
      wrongFeed("desktop", desktopFeed({ repository, version, ...signatures, pubDate: undefined }), undated.desktop),
    ]);
    for (const pubDate of ["not-a-date", "2026-02-30T10:00:00Z", "2026-11-15", "2026-11-15T10:00:00.123Z", 20261115]) {
      assert.deepEqual(check(feeds(pubDate)), [`latest.json has the publish date ${JSON.stringify(pubDate)}.`], String(pubDate));
    }
  });
});

// publish() as the release workflow runs it, on a throwaway history (see
// releaseHistory) with GitHub faked in memory. Every gh command and git fetch
// is recorded; `changeDraft` can spoil the draft's files after the upload.
async function runPublish(t, { history, releases, changeDraft = () => {}, reuse, corrupt }) {
  t.mock.method(console, "log", () => {});
  const repository = "owner/OpenWhisper";
  const version = "0.2.28";
  const names = releaseAssetNames(version);
  const assets = mkdtempSync(join(tmpdir(), "openwhisper-publish-"));
  t.after(() => rmSync(assets, { recursive: true, force: true }));
  writeFileSync(join(assets, names.windowsInstaller), "installer bytes");
  writeFileSync(join(assets, names.windowsSignature), "c2lnbmF0dXJl\n");
  writeFileSync(join(assets, names.macosDiskImage), "disk image bytes");
  writeFileSync(join(assets, names.macosUpdateArchive), "update archive bytes");
  writeFileSync(join(assets, names.macosUpdateArchiveSignature), "bWFjIHNpZ25hdHVyZQ==\n");
  writeFileSync(join(assets, names.androidApk), "apk bytes");
  const apkSha256 = createHash("sha256").update("apk bytes").digest("hex");
  writeFileSync(join(assets, names.androidChecksum), `${apkSha256}  ${names.androidApk}\n`);

  const commands = [];
  const list = typeof releases === "function" ? releases(assets) : releases;
  // The previous tag (0.2.27) already carried this app from 0.2.26.
  const priorFiles = new Map();
  if (reuse) {
    const old = "0.2.26";
    const prior = releaseAssetNames(old);
    const keys = reuse === "android" ? ["androidApk", "androidChecksum"] :
      ["windowsInstaller", "windowsSignature", "macosDiskImage", "macosUpdateArchive", "macosUpdateArchiveSignature"];
    for (const key of keys) {
      const file = join(assets, names[key]);
      priorFiles.set(prior[key], readFileSync(file, "utf8").replace(names.androidApk, prior.androidApk));
      rmSync(file);
    }
    const feed = reuse === "android" ? androidFeed({ repository, version: old, sha256: apkSha256 }) :
      desktopFeed({ repository, version: old, pubDate: "2026-11-01T00:00:00Z",
        windowsSignature: priorFiles.get(prior.windowsSignature), macosSignature: priorFiles.get(prior.macosUpdateArchiveSignature) });
    priorFiles.set(prior[`${reuse}Feed`], JSON.stringify(feed));
    list[0].assets = [...priorFiles].map(([name, data]) => ({
      name, digest: "sha256:" + createHash("sha256").update(data).digest("hex"),
    }));
    if (corrupt) priorFiles.set(prior.androidApk, "damaged");
  }
  const draftFiles = new Map();
  const gh = (...args) => {
    commands.push(args);
    const [group, action] = args;
    if (group === "api" && args.includes("--slurp")) return JSON.stringify([list]);
    if (action === "create") list.push({ tag_name: args[2], draft: true, id: 1, assets: [] });
    if (action === "upload") {
      for (const file of args.slice(args.indexOf("--clobber") + 1)) draftFiles.set(basename(file), readFileSync(file));
      changeDraft(draftFiles, names);
    }
    if (action === "view") {
      const files = [...draftFiles].map(([name, bytes]) => ({ name, state: "uploaded", size: bytes.length }));
      return JSON.stringify({ isDraft: true, assets: files });
    }
    if (action === "download") {
      const directory = args[args.indexOf("--dir") + 1];
      mkdirSync(directory, { recursive: true });
      for (const [index, arg] of args.entries()) {
        const files = args[2] === "v0.2.27" ? priorFiles : draftFiles;
        if (arg === "--pattern") writeFileSync(join(directory, args[index + 1]), files.get(args[index + 1]));
      }
    }
    return "";
  };
  const git = (...args) => {
    if (args[0] !== "fetch") return history.run(...args);
    commands.push(["git", ...args]);
    return "";
  };
  // The public links serve the files publish staged.
  const download = async (url) => readFileSync(join(assets, basename(url)));
  const run = publish({ version, assets, target: history.next, repository, reuse, previous: "v0.2.27" }, { git, gh, download });
  return { run, commands, names, draftFiles, priorFiles, kinds: () => commands.map((command) => command.slice(0, 2).join(" ")) };
}

describe("release publish", () => {
  it("reads command output far larger than Node's 1 MB default", () => {
    // From 24 Nov 2026 the paginated release list overflowed that default
    // (spawnSync gh ENOBUFS) and every publish failed before its draft.
    const bytes = 8 * 1024 * 1024;
    const output = commandOutput(process.execPath, ["-e", `process.stdout.write("r".repeat(${bytes}))`]);
    assert.equal(output.length, bytes);
  });

  const published = (tag, extra = {}) => ({ tag_name: tag, draft: false, assets: [], ...extra });
  const newRelease = ["git fetch", "api repos/owner/OpenWhisper/releases", "release create", "release upload", "release view"];

  for (const reuse of ["android", "desktop"]) {
    it(`keeps the ${reuse} version and signed downloads intact across consecutive releases`, async (t) => {
      const history = releaseHistory();
      t.after(history.cleanup);
      const { run, priorFiles, draftFiles, names } = await runPublish(t, { history, releases: [published("v0.2.27")], reuse });
      await run;
      for (const [name, data] of priorFiles) assert.equal(draftFiles.get(name).toString(), data);
      assert.equal(draftFiles.size, 12);
      assert.equal(JSON.parse(draftFiles.get(names.desktopFeed)).version, reuse === "desktop" ? "0.2.26" : "0.2.28");
      assert.equal(JSON.parse(draftFiles.get(names.androidFeed)).versionCode, reuse === "android" ? 2026 : 2028);
    });
  }

  it("stops before creating a draft when a carried download fails its digest", async (t) => {
    const history = releaseHistory();
    t.after(history.cleanup);
    const { run, kinds } = await runPublish(t, { history, releases: [published("v0.2.27")], reuse: "android", corrupt: true });
    await assert.rejects(run, /digest mismatch/);
    assert.ok(!kinds().includes("release create"));
  });

  it("publishes a complete, correct draft as latest", async (t) => {
    const history = releaseHistory();
    t.after(history.cleanup);
    const { run, commands, kinds } = await runPublish(t, { history, releases: [published("v0.2.27")] });
    await run;
    assert.deepEqual(kinds(), [...newRelease, "release download", "git fetch", "api repos/owner/OpenWhisper/releases", "release edit"]);
    assert.deepEqual(commands.at(-1), ["release", "edit", "v0.2.28", "--repo", "owner/OpenWhisper", "--draft=false", "--latest"]);
    const create = commands.find((command) => command[1] === "create");
    assert.equal(create[create.indexOf("--target") + 1], history.next);
  });

  it("never publishes a draft that is missing a file", async (t) => {
    const history = releaseHistory();
    t.after(history.cleanup);
    const { run, kinds } = await runPublish(t, {
      history,
      releases: [published("v0.2.27")],
      changeDraft: (files, names) => files.delete(names.windowsStableInstaller),
    });
    await assert.rejects(run, /^Error: The draft is incomplete:\nv0\.2\.28 is missing OpenWhisper_x64-setup\.exe\.$/);
    assert.deepEqual(kinds(), newRelease);
  });

  it("never publishes a draft whose downloaded update feed is wrong", async (t) => {
    const history = releaseHistory();
    t.after(history.cleanup);
    const { run, kinds } = await runPublish(t, {
      history,
      releases: [published("v0.2.27")],
      // Same size, so only the feed check can catch it.
      changeDraft: (files, names) => {
        const feed = JSON.parse(files.get(names.androidFeed));
        feed.sha256 = "00".repeat(32);
        files.set(names.androidFeed, Buffer.from(JSON.stringify(feed)));
      },
    });
    await assert.rejects(
      run,
      /^Error: The draft's update feeds are wrong:\nOpenWhisper-Android-update\.json is wrong\.\n.*\n {2}actual .*"sha256":"(00){32}"/,
    );
    assert.deepEqual(kinds(), [...newRelease, "release download"]);
  });

  it("only checks a release a stopped run already published from the same commit", async (t) => {
    const history = releaseHistory();
    t.after(history.cleanup);
    history.run("tag", "v0.2.28", history.next);
    // GitHub already holds every file publish stages, at the staged sizes.
    const releases = (missing) => (assets) => {
      stageRelease({ directory: assets, repository: "owner/OpenWhisper", version: "0.2.28", pubDate: "2026-11-15T10:00:00Z" });
      const files = readdirSync(assets).filter((name) => name !== missing)
        .map((name) => ({ name, state: "uploaded", size: readFileSync(join(assets, name)).length }));
      return [published("v0.2.27"), published("v0.2.28", { assets: files })];
    };
    const complete = await runPublish(t, { history, releases: releases() });
    await complete.run;
    assert.deepEqual(complete.kinds(), ["git fetch", "api repos/owner/OpenWhisper/releases"]);
    // A published release that lost a file fails without touching GitHub.
    const incomplete = await runPublish(t, { history, releases: releases("latest.json") });
    await assert.rejects(incomplete.run, /^Error: The published release is incomplete:\nv0\.2\.28 is missing latest\.json\.$/);
    assert.deepEqual(incomplete.kinds(), ["git fetch", "api repos/owner/OpenWhisper/releases"]);
  });
});

// The workflow and the PowerShell build scripts have nothing to call, so
// these tests read their text.
const workflow = readFileSync(join(repositoryRoot, ".github/workflows/release.yml"), "utf8");
const job = (name) => {
  const match = workflow.match(new RegExp(`\\n  ${name}:\\n([\\s\\S]*?)(?=\\n  [a-z-]+:\\n|$)`));
  assert.ok(match, `job ${name}`);
  return match[1];
};
const readRepo = (path) => readFileSync(join(repositoryRoot, path), "utf8");

describe("release workflow", () => {
  it("tests pushes but builds and publishes only on dispatch after the required checks", () => {
    assert.match(workflow, /on:\n  push:\n    branches: \[main\]/);
    assert.match(workflow, /group: release-.*github.event_name/);
    for (const name of ["test-android", "test-desktop", "test-web"]) assert.match(job(name), /github.event_name == 'push'/);
    const dispatch = "github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'";
    for (const name of ["build-windows", "build-macos", "build-android"]) {
      for (const line of [
        // The Android build waits for the tests through its proofreading engine, checked below.
        name === "build-android" ? "needs: [plan, build-android-proofreader]" : "needs: [plan, test-web, test-desktop, test-android]",
        dispatch,
        "needs.plan.outputs.release == 'true'",
        `needs.plan.outputs.reuse != '${name === "build-android" ? "android" : "desktop"}'`,
        "node scripts/release.mjs set-version",
      ]) {
        assert.ok(job(name).includes(line), `${name}: ${line}`);
      }
    }
    for (const line of ["needs: [plan, test-web, test-desktop, test-android]", dispatch, "needs.plan.outputs.reuse != 'android'"]) {
      assert.ok(job("build-android-proofreader").includes(line), `build-android-proofreader: ${line}`);
    }
    assert.ok(job("publish").includes(dispatch));
    assert.match(job("publish"), /!cancelled\(\)[\s\S]*needs.build-windows.result == 'success' && needs.build-macos.result == 'success'/);
    assert.match(job("publish"), /needs.plan.outputs.reuse == 'android' \|\| needs.build-android.result == 'success'/);
    assert.match(job("publish"), /needs: \[plan, build-windows, build-macos, build-android\][\s\S]*node scripts\/release\.mjs publish/);
    // publish() runs gh itself; the draft is checked before it is made latest.
    const steps = readRepo("scripts/release.mjs");
    const draft = steps.indexOf('"--draft", "--target"');
    const assetCheck = steps.indexOf("checkReleaseAssets({ tag_name: tag, assets: draft.assets }", draft);
    const check = steps.indexOf("checkFeeds({", draft);
    assert.ok(draft > -1 && assetCheck > draft && check > assetCheck && steps.indexOf('"--draft=false", "--latest"') > check);
  });

  it("hands only the versioned builds from the build jobs to publish", () => {
    // publish makes the fixed-name installer and APK, so the build jobs do not upload them.
    for (const [name, files] of [
      ["build-windows", ["_x64-setup.exe", "_x64-setup.exe.sig"]],
      ["build-macos", ["_aarch64.dmg", "_aarch64.app.tar.gz", "_aarch64.app.tar.gz.sig"]],
      ["build-android", [".apk", ".apk.sha256"]],
    ]) {
      const uploaded = job(name).match(/upload-artifact@v\d[\s\S]*?path: \|\n((?: {12}\S.*\n?)+)/);
      assert.ok(uploaded, name);
      const paths = uploaded[1].trim().split(/\n\s*/);
      assert.equal(paths.length, files.length, name);
      for (const [index, ending] of files.entries()) {
        assert.ok(paths[index].includes("${{ needs.plan.outputs.version }}") && paths[index].endsWith(ending), paths[index]);
      }
    }
  });

  it("runs the tests of every desktop Rust file that has them", () => {
    // The core crate holds the Rust files without Tauri, for the app and its
    // tests; a file its lib.rs leaves out has tests that never run. Files the
    // app keeps call Win32 through the windows crate, so their tests run there;
    // native_microphone.rs's one test needs a Mac's microphones, so it is run by hand.
    const rustFiles = (folder) => readdirSync(join(repositoryRoot, "apps/desktop/src-tauri", folder))
      .filter((name) => name.endsWith(".rs") && name !== "lib.rs")
      .map((name) => [name, readRepo(`apps/desktop/src-tauri/${folder}/${name}`)]);
    const core = readRepo("apps/desktop/src-tauri/core/src/lib.rs");
    const coreFiles = rustFiles("core/src").map(([name]) => name);
    assert.ok(coreFiles.includes("transcription_sessions.rs"));
    for (const name of coreFiles) assert.match(core, new RegExp(`^pub mod ${name.replace(/\.rs$/, "")};$`, "m"), name);
    for (const [name, source] of rustFiles("src")) {
      assert.ok(!source.includes("#[cfg(test)]") || /^use windows::/m.test(source) || name === "native_microphone.rs", name);
    }
    assert.match(job("test-desktop"), /working-directory: apps\/desktop\/src-tauri\s+run: cargo test --locked -p openwhisper_core\n/);
  });

  it("tests the core crate with the versions the app ships", () => {
    // The app and the core crate are one Cargo workspace with one Cargo.lock;
    // a second lock beside core let its tests drift to other reqwest and
    // rustls versions than the installer builds.
    assert.match(readRepo("apps/desktop/src-tauri/Cargo.toml"), /^\[workspace\]\nmembers = \["core"\]$/m);
    assert.ok(!existsSync(join(repositoryRoot, "apps/desktop/src-tauri/core/Cargo.lock")));
  });
});

describe("build scripts", () => {
  it("signs Windows builds without waiting for a key prompt", () => {
    // Fixed in 8ed08aa: an interactive password prompt hung unattended builds.
    const desktop = JSON.parse(readRepo("apps/desktop/package.json"));
    assert.match(desktop.scripts["tauri:build:signed"], /--ci\b/);
    assert.match(readRepo("scripts/build-windows-installer.ps1"), /npm run tauri:build:signed/);
  });

  it("refreshes the stable local installer after every Windows build", () => {
    // Fixed in 54acd04: only the release scripts refreshed it, so local builds left an old one.
    const build = readRepo("scripts/build-windows-installer.ps1");
    assert.ok(build.includes("Copy-Item -LiteralPath $VersionedInstaller -Destination $StableInstaller -Force"));
    assert.ok(build.includes('$OutDir = Join-Path $OriginalRepoRoot "artifacts/windows-installer"'));
  });

  it("installs the locked desktop dependencies before every Windows build", () => {
    const build = readRepo("scripts/build-windows-installer.ps1");
    assert.doesNotMatch(build, /SkipNpmInstall/);
    assert.match(
      build,
      /\nif \(Test-Path "package-lock\.json"\) \{\s+npm ci\s+\} else \{\s+npm install\s+\}\s+if \(\$LASTEXITCODE -ne 0\) \{ throw "Desktop dependency installation failed\./,
    );
  });

  it("never stops processes the Windows build did not start", () => {
    // Fixed in da44f50: the build stopped Node processes it had not started.
    assert.ok(!readRepo("scripts/build-windows-installer.ps1").includes("Stop-Process"));
  });

  it("keeps local Rust builds out of the folder Tauri watches", () => {
    // A target folder inside src-tauri restarts tauri dev on every build.
    assert.match(readRepo(".gitignore"), /^target\*\/\s*$/m);
    assert.ok(readRepo("scripts/run-local.ps1").includes('"target\\desktop-dev"'));
  });

  it("never seeds the repo-root .env with the placeholder signing key", () => {
    // The Windows installer loads that .env, so a copied placeholder replaced
    // a valid TAURI_SIGNING_PRIVATE_KEY already set in the environment.
    for (const launcher of ["scripts/run-local.ps1", "scripts/run-local.sh"]) {
      assert.ok(!readRepo(launcher).includes(".env.example"), launcher);
    }
    assert.ok(!readRepo("README.md").includes("cp .env.example .env"));
    assert.match(readRepo("scripts/load-env.ps1"), /\[Parameter\(Mandatory = \$true\)\]\s+\[string\]\$Path\s*\)/);
  });

  it("has no script that makes a new updater signing key", () => {
    // Installed Windows apps trust only the public key in tauri.conf.json, so
    // they reject an update signed with any other key.
    const scripts = readdirSync(join(repositoryRoot, "scripts"), { withFileTypes: true }).filter((entry) => entry.isFile());
    for (const { name } of scripts) {
      assert.doesNotMatch(readRepo(`scripts/${name}`), /signer\s+generate/, name);
    }
  });
});

describe("macOS release build", () => {
  const build = () => readRepo("scripts/build-macos-release.sh");

  it("builds on Apple silicon and signs with the release certificate during the Tauri build", () => {
    const macos = job("build-macos");
    assert.match(macos, /runs-on: macos-latest/);
    for (const secret of ["MACOS_RELEASE_SIGNING_P12_BASE64", "MACOS_RELEASE_SIGNING_P12_PASSWORD", "TAURI_SIGNING_PRIVATE_KEY"]) {
      assert.ok(macos.includes(`${secret}: \${{ secrets.${secret} }}`), secret);
    }
    // Tauri 2.0.0's APPLE_CERTIFICATE import cannot find a self-signed
    // identity, so the script gives Tauri only the identity to sign with.
    assert.match(build(), /export APPLE_SIGNING_IDENTITY="\$release_signing_sha1"/);
    assert.match(build(), /unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD/);
    assert.match(build(), /release_signing_sha1="99595AB5DF299FA74709D4581BA960B6578EC456"/);
    assert.match(build(), /npm run tauri:build:signed -- --bundles app,dmg/);
    // The rust-cache folder is the one the build uses.
    assert.match(macos, /workspaces: apps\/desktop\/src-tauri -> target[\s\S]*build-macos-release\.sh "\$GITHUB_WORKSPACE\/apps\/desktop\/src-tauri\/target"/);
  });

  it("puts the keychain search list back on every exit", () => {
    // Tauri's own import left its keychain in the user's search list.
    assert.match(build(), /trap restore_keychains EXIT INT TERM/);
    assert.ok(build().indexOf("trap restore_keychains") < build().indexOf("security list-keychains -d user -s \"${original_keychains[@]}\" \"$signing_keychain\""));
  });

  it("ships without the hardened runtime, which would block the microphone", () => {
    // Without notarisation the hardened runtime buys nothing, and it needs an
    // audio-input entitlement the app does not carry.
    const config = JSON.parse(readRepo("apps/desktop/src-tauri/tauri.conf.json"));
    assert.equal(config.bundle.macOS.hardenedRuntime, false);
    assert.match(build(), /flags=\.\*runtime/);
  });
});

describe("build caches", () => {

  it("builds the Windows installer in the Rust folder the cache keeps", () => {
    const windows = job("build-windows");
    const cached = windows.match(/Swatinem\/rust-cache@v2\s+with:\s+workspaces: (\S+) -> (\S+)/);
    assert.ok(cached, "build-windows caches its Rust build");
    const built = windows.match(/build-windows-installer\.ps1 -CargoTargetDir \(Join-Path \$env:GITHUB_WORKSPACE "([^"]+)"\)/);
    assert.ok(built, "build-windows passes its Rust folder to the build script");
    assert.equal(built[1], `${cached[1]}/${cached[2]}`);
    assert.ok(windows.indexOf("rust-cache") < windows.indexOf("build-windows-installer.ps1"));
  });

  it("downloads the Android toolchain again only when its scripts change", () => {
    const android = job("build-android");
    assert.match(android, /actions\/cache@v\d[\s\S]*?\.tools[\s\S]*?hashFiles\('scripts\/bootstrap-android\.ps1', 'scripts\/android-toolchain\.ps1'\)/);
    assert.ok(android.indexOf("actions/cache") < android.indexOf("./scripts/bootstrap-android.ps1"));
    assert.match(android, /gradle\/actions\/setup-gradle@/);
    assert.match(job("test-android"), /gradle\/actions\/setup-gradle@/);
  });

  it("downloads Gradle once, through the checked-in wrapper and its one version pin", () => {
    const bootstrap = readRepo("scripts/bootstrap-android.ps1");
    assert.doesNotMatch(bootstrap, /gradle/i, "bootstrap-android.ps1 leaves Gradle to the wrapper");
    assert.match(readRepo("scripts/android.ps1"), /gradlew\.bat/);
    assert.match(readRepo("apps/android/gradle/wrapper/gradle-wrapper.properties"), /distributionUrl=.*gradle-[\d.]+-bin\.zip/);
  });

  it("caches npm downloads in every job that installs them", () => {
    for (const name of ["test-web", "test-desktop", "build-windows"]) {
      assert.match(job(name), /cache: npm\s+cache-dependency-path: apps\/(web|desktop)\/package-lock\.json/, name);
    }
    // The desktop calls OpenAI itself; no Python is set up or bundled.
    assert.doesNotMatch(workflow, /setup-uv|apps\/worker/);
  });

  it("gives plan and publish the full history and tags to check the release order", () => {
    for (const name of ["plan", "publish"]) {
      assert.match(job(name), /actions\/checkout@v4\s+with:\s+fetch-depth: 0\s+fetch-tags: true/, name);
    }
  });
});
