// Runs scripts/check-install-keeps-installed-work.sh in a throwaway repository
// against a fake installed app, the way install-mac.sh runs it before
// replacing /Applications/OpenWhisper.app.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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
  const check = (...args) => spawnSync("bash", [join(repo, checkScript), app, ...args], { encoding: "utf8" });
  return { repo, git, feature, stamp, check };
}

describe("check-install-keeps-installed-work.sh", () => {
  it("refuses to install main over a feature build it lacks, naming the build", (t) => {
    const { feature, stamp, check } = setUp(t);
    stamp(feature);
    const result = check();
    assert.equal(result.status, 1, result.stderr);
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
    assert.equal(check().status, 1);
    git("checkout", "--", "apps/app.txt");
    writeFileSync(join(repo, "apps", "new.txt"), "new\n");
    const result = check();
    assert.equal(result.status, 1);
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
    assert.equal(result.status, 1);
    assert.match(result.stderr, /does not have/);
  });

  it("lets James's override through", (t) => {
    const { feature, stamp, check } = setUp(t);
    stamp(feature);
    const result = check("--abandon-installed-work");
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stderr, /may be dropped/);
  });
});
