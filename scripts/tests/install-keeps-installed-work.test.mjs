// Runs scripts/check-install-keeps-installed-work.sh in a throwaway repository
// against a fake installed app, the way install-mac.sh runs it before
// replacing /Applications/OpenWhisper.app.
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const checkScript = "scripts/check-install-keeps-installed-work.sh";

/** A repository with one commit on main and one on a side branch, and a fake app. */
function setUp(t) {
  const root = mkdtempSync(join(tmpdir(), "install-keeps-installed-work-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const repo = join(root, "repo");
  mkdirSync(join(repo, "scripts"), { recursive: true });
  mkdirSync(join(repo, "apps"), { recursive: true });
  cpSync(join(repositoryRoot, checkScript), join(repo, checkScript));
  const git = (...args) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
  git("init", "-q", "-b", "main");
  git("config", "user.email", "test@example.com");
  git("config", "user.name", "test");
  writeFileSync(join(repo, "apps", "app.txt"), "one\n");
  git("add", "-A");
  git("commit", "-q", "-m", "main");
  git("checkout", "-q", "-b", "feature");
  writeFileSync(join(repo, "apps", "feature.txt"), "feature\n");
  git("add", "-A");
  git("commit", "-q", "-m", "feature");
  const feature = git("rev-parse", "HEAD");
  git("checkout", "-q", "main");
  const app = join(root, "OpenWhisper.app");
  mkdirSync(join(app, "Contents", "Resources"), { recursive: true });
  const stamp = (commit) =>
    writeFileSync(
      join(app, "Contents", "Resources", "installed-from.txt"),
      `commit=${commit}\nbranch=feature\nworktree=/elsewhere\ninstalled_at=2026-12-10T15:29:00Z\n`,
    );
  // The app's log: the newest setState line says whether James is dictating.
  const log = join(root, "openwhisper.log");
  writeFileSync(log, "[frontend] setState transcribing -> idle\n");
  const dictating = () => writeFileSync(log, "[frontend] setState idle -> starting\n[frontend] setState starting -> recording\n", { flag: "a" });
  // A running sleep stands in for the app. Not this test's own node: its
  // process name can be "MainThread", which pgrep -x node does not find.
  const appStandIn = spawn("sleep", ["60"], { stdio: "ignore" });
  t.after(() => appStandIn.kill());
  const env = { ...process.env, OPENWHISPER_LOG: log, OPENWHISPER_PROCESS: "sleep", OPENWHISPER_IDLE_WAIT_SECONDS: "1" };
  const check = (...args) => spawnSync("bash", [join(repo, checkScript), app, ...args], { encoding: "utf8", env });
  const checkWithAppStopped = (...args) =>
    spawnSync("bash", [join(repo, checkScript), app, ...args], {
      encoding: "utf8",
      env: { ...env, OPENWHISPER_PROCESS: "no-such-openwhisper-process" },
    });
  return { root, repo, app, git, feature, stamp, check, checkWithAppStopped, dictating };
}

describe("check-install-keeps-installed-work.sh", () => {
  it("refuses to install main over a feature build it lacks, naming the build", (t) => {
    const { feature, stamp, check } = setUp(t);
    stamp(feature);
    const result = check();
    assert.equal(result.status, 2, result.stderr);
    assert.match(result.stderr, /has work this checkout lacks/);
    assert.match(result.stderr, new RegExp(`commit=${feature}`));
  });

  it("allows the install once the installed build is merged in", (t) => {
    const { git, feature, stamp, check } = setUp(t);
    stamp(feature);
    git("merge", "-q", "--no-edit", "feature");
    const result = check();
    assert.equal(result.status, 0, result.stderr);
  });

  it("refuses uncommitted changes, tracked or new app files", (t) => {
    const { repo, git, check } = setUp(t);
    writeFileSync(join(repo, "apps", "app.txt"), "changed\n");
    assert.equal(check().status, 2);
    git("checkout", "--", "apps/app.txt");
    writeFileSync(join(repo, "apps", "new.txt"), "new\n");
    const result = check();
    assert.equal(result.status, 2);
    assert.match(result.stderr, /commit your changes first/);
  });

  it("ignores npm's package-lock.json rewrite and untracked files outside the app", (t) => {
    const { repo, git, check } = setUp(t);
    writeFileSync(join(repo, "apps", "package-lock.json"), "{}\n");
    git("add", "-A");
    git("commit", "-q", "-m", "lock");
    writeFileSync(join(repo, "apps", "package-lock.json"), "{\"changed\":true}\n");
    mkdirSync(join(repo, "for-james"));
    writeFileSync(join(repo, "for-james", "notes.txt"), "notes\n");
    assert.equal(check().status, 0);
  });

  it("allows an app installed before stamps existed", (t) => {
    const { check } = setUp(t);
    const result = check();
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /no install stamp/);
  });

  it("refuses a stamp naming a commit this repository does not have", (t) => {
    const { stamp, check } = setUp(t);
    stamp("0123456789abcdef0123456789abcdef01234567");
    const result = check();
    assert.equal(result.status, 2);
    assert.match(result.stderr, /does not have/);
  });

  it("never replaces the app while James is dictating, and waits for him first", (t) => {
    const { check, dictating } = setUp(t);
    assert.equal(check("--before-replacing").status, 0, "idle: allowed");
    dictating();
    const result = check("--before-replacing");
    assert.equal(result.status, 75, "busy: install again later");
    assert.match(result.stderr, /James is dictating/);
  });

  it("only waits for dictation just before replacing, and not when the app is not running", (t) => {
    const { check, checkWithAppStopped, dictating } = setUp(t);
    dictating();
    assert.equal(check().status, 0, "the early check before building does not wait");
    assert.equal(checkWithAppStopped("--before-replacing").status, 0, "a stopped app is not dictating");
  });

  it("lets James's override through", (t) => {
    const { feature, stamp, check } = setUp(t);
    stamp(feature);
    const result = check("--abandon-installed-work");
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stderr, /may be dropped/);
  });

  it("refuses a mistyped argument instead of taking it for the installed app", (t) => {
    const { check } = setUp(t);
    for (const [argument, reason] of [
      ["abandon-installed-work", /unknown argument: abandon-installed-work/],
      ["--abandon", /unknown argument: --abandon/],
      ["--repo", /--repo needs a checkout/],
    ]) {
      const result = check(argument);
      assert.equal(result.status, 2, argument);
      assert.match(result.stderr, reason);
    }
  });

  it("checks the --repo checkout against an app path relative to the caller's folder", (t) => {
    const { root, repo, app, git, feature, stamp } = setUp(t);
    stamp(feature);
    const check = () =>
      spawnSync("bash", [join(repositoryRoot, checkScript), "--repo", "repo", relative(root, app)], { cwd: root, encoding: "utf8" });
    const refused = check();
    assert.equal(refused.status, 2, refused.stdout);
    assert.match(refused.stderr, /has work this checkout lacks/);
    git("merge", "-q", "--no-edit", "feature");
    assert.equal(check().status, 0);
  });
});
