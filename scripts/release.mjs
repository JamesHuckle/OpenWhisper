#!/usr/bin/env node
// Release steps for the GitHub Actions release workflow
// (.github/workflows/release.yml). Pushes test, dispatches release.
//
//   node scripts/release.mjs plan
//     Prints release=, version= and tag= lines for
//     $GITHUB_OUTPUT. A release is due when the commit comes after the last
//     release tag and app code changed since that tag. A commit that is
//     already in the last release (an old run re-run) is not released again,
//     and a commit whose history split from the last release fails. The
//     version is the last tag + 1, or the committed desktop version when
//     someone raised it by hand (for a minor or major release).
//
//   node scripts/release.mjs set-version <version>
//     Writes the version into tauri.conf.json, which the Windows, macOS and
//     Android builds all read. The build jobs run it on their own copy; their versions
//     are never committed.
//
//   node scripts/release.mjs publish --version <version> --assets <dir> --target <sha>
//     Copies the fixed-name installer, disk image and APK from the versioned
//     builds in <dir>, then uploads the signed Windows, macOS and Android files
//     and both update feeds to a draft release, checks the draft, then publishes it as latest and checks
//     the public feeds. The tag is created only when the draft is published.
//     Just before it creates the draft and again just before it publishes, it
//     fetches main and the tags and checks that the commit is on main, comes
//     after the newest published release and gets a higher version. When the
//     same tag was already published from the same commit (a re-run after a
//     partly finished run), it only checks that release's files and feeds and
//     never marks it latest again.

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";

export const repositoryRoot = resolve(fileURLToPath(new URL("..", import.meta.url)));
export const productName = "OpenWhisper";

// ── Versions ──────────────────────────────────────────────────────────────────

export function parseVersion(text) {
  const match = /^v?(\d+)\.(\d+)\.(\d+)$/.exec(String(text).trim());
  return match ? match.slice(1).map(Number) : null;
}

function compareVersions(a, b) {
  for (let index = 0; index < 3; index += 1) {
    if (a[index] !== b[index]) return a[index] - b[index];
  }
  return 0;
}

export function latestTag(tags) {
  let best = null;
  for (const tag of tags) {
    const version = parseVersion(tag);
    if (!version || !tag.startsWith("v")) continue;
    if (!best || compareVersions(version, best.version) > 0) best = { tag, version };
  }
  return best ? best.tag : null;
}

// The next release is the last tag + 1. A committed version above the last
// tag wins, so a minor or major release is one hand edit of tauri.conf.json.
export function nextVersion(lastTag, committedVersion) {
  const committed = parseVersion(committedVersion);
  if (!committed) throw new Error(`Unreadable committed version: ${committedVersion}`);
  const last = lastTag ? parseVersion(lastTag) : null;
  if (!last || compareVersions(committed, last) > 0) return committed.join(".");
  return [last[0], last[1], last[2] + 1].join(".");
}

// Android needs a whole number that grows with every release. 0.2.28 → 2028.
export function androidVersionCode(version) {
  const parts = parseVersion(version);
  if (!parts) throw new Error(`Unreadable version: ${version}`);
  const [major, minor, patch] = parts;
  if (minor > 999 || patch > 999 || major > 2000) {
    throw new Error(`Version ${version} does not fit the Android versionCode scheme.`);
  }
  return major * 1_000_000 + minor * 1_000 + patch;
}

// ── What needs a release ──────────────────────────────────────────────────────

// Paths that end up inside the Windows installer, the macOS app or the Android APK.
const desktopPaths = ["apps/desktop/", "scripts/build-windows-installer.ps1", "scripts/build-macos-release.sh"];
const androidPaths = ["apps/android/", "scripts/build-android-release.ps1", "scripts/build-android-proofreader.sh"];

// Files under those paths that never reach users.
const nonAppPatterns = [
  /\.md$/i,
  /\.test\.[cm]?[jt]s$/,
  /(^|\/)tests?\//,
  /^apps\/android\/app\/src\/(test|androidTest)\//,
  /^packages\/protocol\/audio-examples\//,
];

function affectsApp(path, paths) {
  return (path.startsWith("packages/protocol/") || paths.some((prefix) => path.startsWith(prefix))) &&
    !nonAppPatterns.some((pattern) => pattern.test(path));
}

export function isAppChange(path) {
  return affectsApp(path, desktopPaths) || affectsApp(path, androidPaths);
}

export function needsRelease(lastTag, changedPaths) {
  return !lastTag || changedPaths.some(isAppChange);
}

export function releaseTargets(lastTag, changedPaths) {
  const changed = (paths) => !lastTag || changedPaths.some((path) => affectsApp(path, paths));
  return { desktop: changed(desktopPaths), android: changed(androidPaths) };
}

// ── The app version ───────────────────────────────────────────────────────────

// The only place the app version is set. Gradle reads it from here too.
export const versionFile = "apps/desktop/src-tauri/tauri.conf.json";

export function committedVersion(root) {
  return JSON.parse(readFileSync(join(root, versionFile), "utf8")).version;
}

export function setVersion(root, version) {
  androidVersionCode(version); // Throws for a version Android cannot use.
  const path = join(root, versionFile);
  const updated = readFileSync(path, "utf8").replace(/(?<="version"\s*:\s*")[^"]+/, version);
  if (JSON.parse(updated).version !== version) throw new Error(`Unable to set the version in ${versionFile}.`);
  writeFileSync(path, updated);
}

// ── Release files and update feeds ────────────────────────────────────────────

export function releaseAssetNames(version, androidVersion = version) {
  return {
    windowsInstaller: `${productName}_${version}_x64-setup.exe`,
    windowsSignature: `${productName}_${version}_x64-setup.exe.sig`,
    windowsStableInstaller: `${productName}_x64-setup.exe`,
    macosDiskImage: `${productName}_${version}_aarch64.dmg`,
    macosStableDiskImage: `${productName}-macOS.dmg`,
    macosUpdateArchive: `${productName}_${version}_aarch64.app.tar.gz`,
    macosUpdateArchiveSignature: `${productName}_${version}_aarch64.app.tar.gz.sig`,
    desktopFeed: "latest.json",
    androidApk: `${productName}-Android-v${androidVersion}.apk`,
    androidStableApk: `${productName}-Android.apk`,
    androidChecksum: `${productName}-Android-v${androidVersion}.apk.sha256`,
    androidFeed: `${productName}-Android-update.json`,
  };
}

export function downloadUrl(repository, tag, name) {
  return `https://github.com/${repository}/releases/download/${tag}/${name}`;
}

// The feed the desktop updater reads (tauri.conf.json → plugins.updater):
// the Windows installer and the Apple silicon update archive, each with the
// updater signature its build made.
export function desktopFeed({ repository, version, windowsSignature, macosSignature, pubDate }) {
  const tag = `v${version}`;
  const names = releaseAssetNames(version);
  return {
    version,
    notes: `${productName} ${version} is ready. Your settings and API key will be preserved.`,
    pub_date: pubDate,
    platforms: {
      "windows-x86_64": {
        signature: windowsSignature.trim(),
        url: downloadUrl(repository, tag, names.windowsInstaller),
      },
      "darwin-aarch64": {
        signature: macosSignature.trim(),
        url: downloadUrl(repository, tag, names.macosUpdateArchive),
      },
    },
  };
}

// The feed the Android updater reads (AndroidUpdateClient).
export function androidFeed({ repository, version, sha256 }) {
  return {
    versionCode: androidVersionCode(version),
    versionName: version,
    apkUrl: downloadUrl(repository, `v${version}`, releaseAssetNames(version).androidStableApk),
    sha256,
    releaseNotes: "",
  };
}

export function releaseNotes(repository, version) {
  const names = releaseAssetNames(version);
  const apkUrl = downloadUrl(repository, `v${version}`, names.androidStableApk);
  const diskImageUrl = downloadUrl(repository, `v${version}`, names.macosStableDiskImage);
  return `## macOS (Apple silicon)

Download **${names.macosStableDiskImage}**, open it and drag ${productName} to Applications. The app is signed but not notarised by Apple, so the first launch is blocked: open System Settings > Privacy & Security and click **Open Anyway** next to ${productName}. See the README for the Accessibility and microphone permissions.

**[Download the macOS disk image](${diskImageUrl})**

## Android beta

Download **${productName}-Android.apk** to install ${productName} on Android 9 or newer. The app works alongside the selected keyboard and requires microphone and user-enabled accessibility permissions. Live transcription uses a personal OpenAI API key saved in the app. On Samsung devices, Auto Blocker may need to be disabled temporarily for installation.

**[Download the Android APK](${apkUrl})**

SHA-256 checksums are included in the release assets. This APK is signed with the persistent ${productName} Android release key so future versions can update it in place.
`;
}

// A feed the updater can read has its publish date as stageRelease writes it,
// such as 2026-11-15T10:00:00Z, and the date must exist.
function isPublishDate(text) {
  return typeof text === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(text) &&
    !Number.isNaN(Date.parse(text)) && new Date(text).toISOString() === text.replace("Z", ".000Z");
}

// Returns a list of problems; an empty list means both feeds are exactly what
// stageRelease builds for these files, with no field or platform changed,
// missing or added. Only the publish date comes from the feed itself, so it
// is checked on its own.
export function checkFeeds({ repository, version, desktopVersion = version, androidVersion = version,
  windowsSignature, macosSignature, apkSha256, desktop, android }) {
  const problems = [];
  const names = releaseAssetNames(version);
  const pubDate = desktop?.pub_date;
  if (!isPublishDate(pubDate)) problems.push(`${names.desktopFeed} has the publish date ${JSON.stringify(pubDate)}.`);
  for (const [name, actual, expected] of [
    [names.desktopFeed, desktop, desktopFeed({ repository, version: desktopVersion, windowsSignature, macosSignature, pubDate })],
    [names.androidFeed, android, androidFeed({ repository, version: androidVersion, sha256: apkSha256 })],
  ]) {
    if (!isDeepStrictEqual(actual, expected)) {
      problems.push(`${name} is wrong.\n  expected ${JSON.stringify(expected)}\n  actual   ${JSON.stringify(actual)}`);
    }
  }
  return problems;
}

// ── Commands ──────────────────────────────────────────────────────────────────

export function gitIn(root) {
  return (...args) => execFileSync("git", ["-C", root, ...args], { encoding: "utf8" }).trim();
}

const repositoryGit = gitIn(repositoryRoot);

// The paginated release list passed Node's 1 MB default output limit on 24
// Nov 2026 (spawnSync gh ENOBUFS), which stopped every release after v0.2.75.
export const commandOutputLimitBytes = 512 * 1024 * 1024;

export function commandOutput(command, args) {
  return execFileSync(command, args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: commandOutputLimitBytes,
  }).trim();
}

const githubCli = (...args) => commandOutput("gh", args);

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

// ── Release order ─────────────────────────────────────────────────────────────

function isAncestor(run, ancestor, commit) {
  try {
    run("merge-base", "--is-ancestor", ancestor, commit);
    return true;
  } catch (error) {
    if (error.status === 1) return false;
    throw error;
  }
}

export function commitOf(run, ref) {
  return run("rev-parse", "--verify", `${ref}^{commit}`);
}

// Where a commit sits against a release's commit: the same commit, "after" it
// (the release is in the commit's history), "before" it (the commit is
// already in the release) or "split" (neither history contains the other).
export function commitOrder(run, releaseCommit, commit) {
  if (releaseCommit === commit) return "same";
  if (isAncestor(run, releaseCommit, commit)) return "after";
  if (isAncestor(run, commit, releaseCommit)) return "before";
  return "split";
}

// Decides whether the commit `head` is released and with which version.
// Re-running an old run must never give old code a higher version, so a
// commit that is not after the last release tag is never released.
export function planRelease({ run, committed, head = "HEAD", onMain = true }) {
  const commit = commitOf(run, head);
  const lastTag = latestTag(run("tag", "--list", "v*").split("\n").filter(Boolean));
  const version = nextVersion(lastTag, committed);
  if (!lastTag) return { release: true, ...releaseTargets(null, []), version, message: `No release tag yet: releasing v${version}.` };

  const order = commitOrder(run, commitOf(run, lastTag), commit);
  if (order === "same" || order === "before") {
    return {
      release: false,
      version,
      message: `Commit ${commit} is already in ${lastTag}, the newest release (an old run was re-run): no release.`,
    };
  }
  if (order === "split") {
    const message = `Commit ${commit} does not contain ${lastTag}, the newest release: its history split from the released code.`;
    // A manual run on another branch only tests, so a branch cut before the
    // last release is fine there; on main it means the history was rewritten.
    if (!onMain) return { release: false, version, message: `${message} No release outside main.` };
    throw new Error(`${message} Releasing it would replace newer code; merge ${lastTag} into main first.`);
  }

  // Include both sides of a move between apps.
  const changed = run("diff", "--no-renames", "--name-only", lastTag, commit).split("\n").filter(Boolean);
  // Both builders read a manually raised product version from tauri.conf.json.
  const raised = compareVersions(parseVersion(committed), parseVersion(lastTag)) > 0;
  const { desktop, android } = raised ? { desktop: true, android: true } : releaseTargets(lastTag, changed);
  const release = desktop || android;
  return {
    release,
    desktop, android, lastTag,
    version,
    message: release
      ? `App code changed since ${lastTag}: releasing v${version}.`
      : `No app code changed since ${lastTag}: no release.`,
  };
}

function plan() {
  const ref = process.env.GITHUB_REF;
  const { release, desktop, android, lastTag, version, message } = planRelease({
    run: repositoryGit,
    committed: committedVersion(repositoryRoot),
    onMain: !ref || ref === "refs/heads/main",
  });
  // Fails the plan, not the Android build, when the version does not fit a versionCode.
  androidVersionCode(version);
  const reuse = !release || (desktop && android) ? "none" : desktop ? "android" : "desktop";
  console.log([`release=${release}`, `version=${version}`, `tag=v${version}`,
    `reuse=${reuse}`, `previous=${lastTag ?? "none"}`].join("\n"));
  console.error(message);
}

// Checks, against freshly fetched main and tags, that publishing `version` from
// `target` moves users forward. `releases` is GitHub's list of releases.
// Returns { action: "publish" } for a new release, or { action: "finish",
// release, newest } when this tag was already published from this commit by a
// run that stopped part way; throws when publishing would ship older code.
export function checkPublish({ run, version, target, releases, main = "refs/remotes/origin/main" }) {
  const tag = `v${version}`;
  const commit = commitOf(run, target);
  if (!isAncestor(run, commit, commitOf(run, main))) {
    throw new Error(`Commit ${commit} is not on main; releases come only from main.`);
  }

  const published = releases.filter((release) => !release.draft && latestTag([release.tag_name]));
  const newestTag = latestTag(published.map((release) => release.tag_name));
  const same = published.find((release) => release.tag_name === tag);
  if (same) {
    const releasedCommit = commitOf(run, tag);
    if (releasedCommit !== commit) {
      throw new Error(`Release ${tag} is already published from commit ${releasedCommit}, not ${commit}.`);
    }
    return { action: "finish", release: same, newest: newestTag === tag };
  }
  // GitHub creates a release from an existing tag as it is; --target only
  // places a tag that does not exist yet.
  const publishNew = () => {
    if (run("tag", "--list", tag)) {
      const taggedCommit = commitOf(run, tag);
      if (taggedCommit !== commit) {
        throw new Error(`Tag ${tag} already points to commit ${taggedCommit}, not ${commit}.`);
      }
    }
    return { action: "publish" };
  };
  if (!newestTag) return publishNew();

  if (compareVersions(parseVersion(version), parseVersion(newestTag)) <= 0) {
    throw new Error(
      `${tag} is not newer than ${newestTag}, the newest published release. Run the workflow again so it plans a new version.`,
    );
  }
  const order = commitOrder(run, commitOf(run, newestTag), commit);
  if (order === "same" || order === "before") {
    throw new Error(`Commit ${commit} is already in ${newestTag}, the newest published release: not publishing it as ${tag}.`);
  }
  if (order === "split") {
    throw new Error(`Commit ${commit} does not contain ${newestTag}, the newest published release: not publishing it as ${tag}.`);
  }
  return publishNew();
}

// Returns the problems with a draft's or published release's files; empty means complete.
export function checkReleaseAssets(release, expected) {
  const problems = [];
  for (const [name, size] of Object.entries(expected)) {
    const asset = release.assets?.find((candidate) => candidate.name === name);
    if (!asset || asset.state !== "uploaded") problems.push(`${release.tag_name} is missing ${name}.`);
    else if (asset.size !== size) problems.push(`${release.tag_name} has a ${name} of ${asset.size} bytes, not ${size}.`);
  }
  return problems;
}

// A later release may already contain an older app. Read its actual version
// from the pinned feed, never from the enclosing release's tag.
export function reuseBuild({ gh, repository, assets, previous, reuse }) {
  if (!previous || previous.draft || !["desktop", "android"].includes(reuse)) {
    throw new Error("Missing previous release or invalid app to reuse.");
  }
  const download = (...files) => {
    gh("release", "download", previous.tag_name, "--repo", repository, "--dir", assets,
      ...files.flatMap((file) => ["--pattern", file]));
    for (const file of files) {
      const asset = previous.assets.find((entry) => entry.name === file);
      if (asset?.digest !== `sha256:${sha256(join(assets, file))}`) {
        throw new Error(`Previous release digest mismatch for ${file}.`);
      }
    }
  };
  const feedName = releaseAssetNames(previous.tag_name.slice(1))[`${reuse}Feed`];
  download(feedName);
  const feed = JSON.parse(readFileSync(join(assets, feedName), "utf8"));
  const version = reuse === "desktop" ? feed.version : feed.versionName;
  if (!parseVersion(version) || compareVersions(parseVersion(version), parseVersion(previous.tag_name)) > 0) {
    throw new Error(`Invalid previous version in ${feedName}.`);
  }
  const names = releaseAssetNames(version);
  if (reuse === "desktop") {
    download(names.windowsInstaller, names.windowsSignature, names.macosDiskImage,
      names.macosUpdateArchive, names.macosUpdateArchiveSignature);
    return { desktopVersion: version, pubDate: feed.pub_date };
  }
  download(names.androidApk, names.androidChecksum);
  return { androidVersion: version };
}

// The build jobs hand over only the versioned files: the Windows installer,
// the macOS disk image and update archive, their updater signatures, the APK
// and its checksum. This adds the fixed-name copies the latest-download links
// use and both update feeds, so `directory` holds every release file. Returns
// the signatures and APK digest the feeds carry and the names to upload.
export function stageRelease({ directory, repository, version, desktopVersion = version, androidVersion = version, pubDate }) {
  const names = releaseAssetNames(desktopVersion, androidVersion);
  const path = (name) => join(resolve(directory), name);
  for (const name of [
    names.windowsInstaller,
    names.windowsSignature,
    names.macosDiskImage,
    names.macosUpdateArchive,
    names.macosUpdateArchiveSignature,
    names.androidApk,
    names.androidChecksum,
  ]) {
    if (!existsSync(path(name))) throw new Error(`Missing release file: ${name}`);
  }
  const readSignature = (name, platform) => {
    const signature = readFileSync(path(name), "utf8").trim();
    if (!signature) throw new Error(`The ${platform} updater signature is empty.`);
    return signature;
  };
  const windowsSignature = readSignature(names.windowsSignature, "Windows");
  const macosSignature = readSignature(names.macosUpdateArchiveSignature, "macOS");
  const apkSha256 = sha256(path(names.androidApk));
  // The build wrote "<sha256>  <apk name>"; the feed may only carry the bytes it signed.
  const builtSha256 = readFileSync(path(names.androidChecksum), "utf8").trim().split(/\s+/)[0]?.toLowerCase();
  if (builtSha256 !== apkSha256) {
    throw new Error(`${names.androidApk} does not match ${names.androidChecksum} from the build.`);
  }

  copyFileSync(path(names.windowsInstaller), path(names.windowsStableInstaller));
  copyFileSync(path(names.macosDiskImage), path(names.macosStableDiskImage));
  copyFileSync(path(names.androidApk), path(names.androidStableApk));
  const stageFeed = (name, feed, reused) => {
    if (!reused) writeFileSync(path(name), JSON.stringify(feed));
    else if (!isDeepStrictEqual(JSON.parse(readFileSync(path(name), "utf8")), feed)) {
      throw new Error(`Previous ${name} does not match the signed files.`);
    }
  };
  stageFeed(names.desktopFeed, desktopFeed({ repository, version: desktopVersion, windowsSignature, macosSignature, pubDate }),
    desktopVersion !== version);
  stageFeed(names.androidFeed, androidFeed({ repository, version: androidVersion, sha256: apkSha256 }), androidVersion !== version);
  return { windowsSignature, macosSignature, apkSha256, uploads: Object.values(names) };
}

async function fetchWithRetry(url, attempts = 10) {
  for (let attempt = 1; ; attempt += 1) {
    try {
      const response = await fetch(url, { headers: { "Cache-Control": "no-cache" } });
      if (!response.ok) throw new Error(`${url} answered ${response.status}`);
      return Buffer.from(await response.arrayBuffer());
    } catch (error) {
      if (attempt >= attempts) throw error;
      await new Promise((done) => setTimeout(done, 3000));
    }
  }
}

function parseOptions(args) {
  const options = {};
  for (let index = 0; index < args.length; index += 2) {
    if (!args[index].startsWith("--")) throw new Error(`Unexpected argument ${args[index]}`);
    options[args[index].slice(2)] = args[index + 1];
  }
  return options;
}

// The release workflow's publish step. Tests pass their own `git` (to skip
// the fetch), `gh` (to record GitHub commands) and `download` (for the public files).
export async function publish(options, { git = repositoryGit, gh = githubCli, download = fetchWithRetry } = {}) {
  const { version, assets, target } = options;
  const repository = options.repository ?? process.env.GITHUB_REPOSITORY;
  if (!parseVersion(version) || !assets || !target || !repository) {
    throw new Error("publish needs --version, --assets, --target and GITHUB_REPOSITORY.");
  }
  const tag = `v${version}`;
  const path = (name) => join(resolve(assets), name);
  const releaseList = () =>
    JSON.parse(gh("api", `repos/${repository}/releases`, "--paginate", "--slurp")).flat();
  const confirmOrder = () => {
    console.log("==> Fetching main and the release tags");
    git("fetch", "--force", "--tags", "origin", "+refs/heads/main:refs/remotes/origin/main");
    const releases = releaseList();
    return { releases, ...checkPublish({ run: git, version, target, releases }) };
  };

  const first = confirmOrder();
  const previous = first.releases.find((release) => !release.draft && release.tag_name === options.previous);
  const reused = options.reuse && options.reuse !== "none"
    ? reuseBuild({ gh, repository, assets, previous, reuse: options.reuse }) : {};
  const names = releaseAssetNames(reused.desktopVersion ?? version, reused.androidVersion ?? version);
  const { windowsSignature, macosSignature, apkSha256, uploads } = stageRelease({
    directory: assets, repository, version,
    pubDate: new Date().toISOString().replace(/\.\d+Z$/, "Z"),
    ...reused,
  });
  const expectedSizes = () => Object.fromEntries(uploads.map((name) => [name, statSync(path(name)).size]));
  if (first.action === "finish") {
    // An earlier run published this tag from this commit and then stopped.
    console.log(`==> ${tag} is already published from ${target}; checking its files`);
    const problems = checkReleaseAssets(first.release, expectedSizes());
    if (problems.length) throw new Error(`The published release is incomplete:\n${problems.join("\n")}`);
    if (!first.newest) {
      console.log(`${productName} ${tag} is complete; a newer release has replaced it as latest.`);
      return;
    }
  } else {
    // A failed earlier run can leave a draft behind; published ones were checked above.
    for (const release of first.releases.filter((candidate) => candidate.tag_name === tag)) {
      console.log(`==> Removing the unfinished draft ${tag} (${release.id})`);
      gh("api", "-X", "DELETE", `repos/${repository}/releases/${release.id}`);
    }

    const notesDirectory = mkdtempSync(join(tmpdir(), "openwhisper-release-"));
    try {
      const notesPath = join(notesDirectory, "notes.md");
      const summary = `Desktop v${reused.desktopVersion ?? version} · Android v${reused.androidVersion ?? version}`;
      writeFileSync(notesPath, `${summary}\n\n${releaseNotes(repository, version)}`);
      console.log(`==> Creating draft release ${tag} for ${target}`);
      gh("release", "create", tag, "--repo", repository, "--draft", "--target", target,
        "--title", `${productName} ${tag}`, "--generate-notes", "--notes-file", notesPath);
      console.log("==> Uploading release files to the draft");
      gh("release", "upload", tag, "--repo", repository, "--clobber", ...uploads.map(path));

      console.log("==> Checking the draft");
      const draft = JSON.parse(gh("release", "view", tag, "--repo", repository, "--json", "isDraft,assets"));
      if (!draft.isDraft) throw new Error(`Release ${tag} is no longer a draft.`);
      const assetProblems = checkReleaseAssets({ tag_name: tag, assets: draft.assets }, expectedSizes());
      if (assetProblems.length) throw new Error(`The draft is incomplete:\n${assetProblems.join("\n")}`);
      const downloads = join(notesDirectory, "draft");
      gh("release", "download", tag, "--repo", repository, "--dir", downloads,
        "--pattern", names.desktopFeed, "--pattern", names.androidFeed);
      const draftProblems = checkFeeds({
        ...reused,
        repository,
        version,
        windowsSignature,
        macosSignature,
        apkSha256,
        desktop: JSON.parse(readFileSync(join(downloads, names.desktopFeed), "utf8")),
        android: JSON.parse(readFileSync(join(downloads, names.androidFeed), "utf8")),
      });
      if (draftProblems.length) throw new Error(`The draft's update feeds are wrong:\n${draftProblems.join("\n")}`);

      // Main or the releases may have moved while the draft was built.
      if (confirmOrder().action !== "publish") throw new Error(`Release ${tag} was published by another run.`);
      console.log(`==> Publishing ${tag} as the latest release`);
      gh("release", "edit", tag, "--repo", repository, "--draft=false", "--latest");
    } finally {
      rmSync(notesDirectory, { recursive: true, force: true });
    }
  }

  console.log("==> Checking the public update feeds, disk image and APK");
  const latest = (name) => `https://github.com/${repository}/releases/latest/download/${name}`;
  const publicProblems = checkFeeds({
    ...reused,
    repository,
    version,
    windowsSignature,
    macosSignature,
    apkSha256,
    desktop: JSON.parse(await download(latest(names.desktopFeed))),
    android: JSON.parse(await download(latest(names.androidFeed))),
  });
  for (const [built, published, label] of [
    [names.androidApk, names.androidStableApk, "APK"],
    [names.macosDiskImage, names.macosStableDiskImage, "macOS disk image"],
  ]) {
    const publicBytes = await download(downloadUrl(repository, tag, published));
    if (createHash("sha256").update(publicBytes).digest("hex") !== sha256(path(built))) {
      publicProblems.push(`The public ${label} does not match the built ${label}.`);
    }
  }
  if (publicProblems.length) throw new Error(`The public release is wrong:\n${publicProblems.join("\n")}`);
  console.log(`${productName} ${tag} is live. Desktop v${reused.desktopVersion ?? version}, Android v${reused.androidVersion ?? version}.`);
}

async function main([command, ...args]) {
  if (command === "plan") return plan();
  if (command === "set-version" && args.length === 1) {
    setVersion(repositoryRoot, args[0]);
    console.log(`Version set to ${args[0]} (Android versionCode ${androidVersionCode(args[0])}).`);
    return;
  }
  if (command === "publish") return publish(parseOptions(args));
  throw new Error("Usage: node scripts/release.mjs plan | set-version <version> | publish --version <v> --assets <dir> --target <sha>");
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
