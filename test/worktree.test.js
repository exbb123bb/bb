import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { cp, mkdir, mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import { GIT_ENV } from "./git-fixture.js";

const BB = fileURLToPath(new URL("../target/debug/bb", import.meta.url));
const BB_DIR = path.dirname(BB);
const WORKTREE_GITCONFIG = fileURLToPath(new URL("gitconfig-worktree", import.meta.url));

function makeEnv(home) {
  const env = {
    ...process.env,
    ...GIT_ENV,
    GIT_CONFIG_GLOBAL: WORKTREE_GITCONFIG,
    GIT_CONFIG_NOSYSTEM: "1",
    HOME: home,
    PATH: `${BB_DIR}:${process.env.PATH}`,
    BB_DB: path.join(home, "should-not-be-created.sqlite"),
  };
  delete env.BB_RUNNER;
  delete env.BB_FIX_RUNNER;
  delete env.HC_TERMINAL_ID;
  delete env.REX_SESSION;
  delete env.REX_BLOCK;
  delete env.TMUX;
  delete env.KITTY_WINDOW_ID;
  delete env.TERM_PROGRAM;
  return env;
}

function run(cmd, args, { cwd, env }) {
  return new Promise((resolve) => {
    execFile(cmd, args, { cwd, env, encoding: "utf8", maxBuffer: 10 * 1024 * 1024 }, (err, stdout, stderr) => {
      resolve({
        status: err ? (typeof err.code === "number" ? err.code : 1) : 0,
        stdout: stdout ?? "",
        stderr: stderr ?? "",
      });
    });
  });
}

function bb(args, opts) {
  return run(BB, args, opts);
}

async function bbJson(args, opts) {
  const res = await bb([...args, "--json"], opts);
  let data = null;
  if (res.stdout.trim()) {
    data = JSON.parse(res.stdout);
  }
  return { ...res, data };
}

// Helper for bash scripts to serialize "$@" as a JSON array with zero forks.
const SH_JSON_ARGS = `json_args() {
  json_out='['
  sep=''
  for a in "$@"; do
    esc="\${a//\\\\/\\\\\\\\}"
    esc="\${esc//\\"/\\\\\\"}"
    json_out="\${json_out}\${sep}\\"\${esc}\\""
    sep=','
  done
  json_out="\${json_out}]"
}`;

let templateDir;

describe("bb worktree", { concurrency: os.availableParallelism() }, () => {
  before(async () => {
    templateDir = fs.realpathSync(await mkdtemp(path.join(os.tmpdir(), "bb-wt-tpl-")));
    const mainDir = path.join(templateDir, "repo");
    await mkdir(mainDir, { recursive: true });
    const env = makeEnv(templateDir);
    const r1 = await run("git", ["init", "-b", "main"], { cwd: mainDir, env });
    assert.equal(r1.status, 0, r1.stderr);
    fs.writeFileSync(path.join(mainDir, "README.md"), "# demo\n");
    const r2 = await run("git", ["add", "README.md"], { cwd: mainDir, env });
    assert.equal(r2.status, 0, r2.stderr);
    const r3 = await run("git", ["commit", "-m", "initial"], { cwd: mainDir, env });
    assert.equal(r3.status, 0, r3.stderr);
  });

  const tempDirs = [];

  after(async () => {
    await Promise.all([
      templateDir && rm(templateDir, { recursive: true, force: true }),
      ...tempDirs.map((dir) => rm(dir, { recursive: true, force: true })),
    ]);
  });

  async function initFixture(_t, name = "demo") {
    const root = fs.realpathSync(await mkdtemp(path.join(os.tmpdir(), "bb-wt-")));
    tempDirs.push(root);
    const home = path.join(root, "home");
    const mainDir = path.join(root, name);
    await mkdir(home, { recursive: true });
    await cp(path.join(templateDir, "repo"), mainDir, { recursive: true });
    const env = makeEnv(home);

    const git = async (args, cwd = mainDir) => {
      const r = await run("git", args, { cwd, env });
      assert.equal(r.status, 0, `git ${args.join(" ")} failed: ${r.stderr}`);
      return r.stdout.trim();
    };

    return { root, home, mainDir, env, git };
  }

  test("list and list --branches return worktrees, detached/locked/prunable flags, and deduplicated branches without creating a DB", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "app");

    const bare = path.join(root, "origin.git");
    fs.mkdirSync(bare);
    await git(["init", "--bare", "-b", "main"], bare);
    await git(["remote", "add", "origin", bare]);
    await git(["push", "-u", "origin", "main"]);
    await git(["branch", "local-only"]);
    await git(["checkout", "-b", "remote-only"]);
    await git(["push", "origin", "remote-only"]);
    await git(["checkout", "main"]);
    await git(["branch", "-D", "remote-only"]);

    const detachedWt = path.join(root, "wt-detached");
    await git(["worktree", "add", "--detach", detachedWt]);
    await git(["worktree", "lock", detachedWt]);

    const staleWt = path.join(root, "wt-stale");
    await git(["worktree", "add", "-b", "stale-b", staleWt]);
    fs.rmSync(staleWt, { recursive: true, force: true });

    // Run from a nested directory inside the detached worktree.
    const nested = path.join(detachedWt, "sub", "dir");
    fs.mkdirSync(nested, { recursive: true });

    // Plain `bb worktree list` (without `--branches`) omits the `branches` key.
    const plainList = await bbJson(["worktree", "list"], { cwd: nested, env });
    assert.equal(plainList.status, 0, plainList.stderr);
    assert.equal("branches" in plainList.data, false);
    assert.equal(plainList.data.worktrees.length, 3);

    const res = await bbJson(["worktree", "list", "--branches"], { cwd: nested, env });
    assert.equal(res.status, 0, res.stderr);
    assert.equal(res.data.repo, "app");
    assert.equal(res.data.main, mainDir);
    assert.equal(res.data.current, detachedWt);

    const byPath = new Map(res.data.worktrees.map((w) => [w.path, w]));
    assert.equal(byPath.get(mainDir).main, true);
    assert.equal(byPath.get(mainDir).branch, "main");
    assert.equal(byPath.get(detachedWt).current, true);
    assert.equal(byPath.get(detachedWt).branch, null);
    assert.equal(byPath.get(detachedWt).locked, true);
    assert.equal(byPath.get(staleWt).prunable, true);

    assert.deepEqual(
      res.data.branches.map((b) => [b.name, b.kind, b.ref ?? null]),
      [
        ["local-only", "local", null],
        ["remote-only", "remote", "origin/remote-only"],
      ],
    );

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("add creates new, local, and remote branches, is idempotent, supports --base, --path, --print-path, and detects collisions", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "dotfiles");

    // New branch from a linked worktree still defaults to main's HEAD.
    const first = await bbJson(["worktree", "add", "--no-open", "feat/auth"], { cwd: mainDir, env });
    assert.equal(first.status, 0, first.stderr);
    const expectedPath = path.join(home, ".worktrees", "dotfiles", "feat-auth");
    assert.equal(first.data.path, expectedPath);
    assert.equal(first.data.branch, "feat/auth");
    assert.equal(first.data.created, true);
    assert.equal(first.data.branch_created, true);

    // Make a commit on feat/auth; adding another branch from inside feat/auth should start from main's HEAD.
    const mainHead = await git(["rev-parse", "HEAD"], mainDir);
    fs.writeFileSync(path.join(expectedPath, "auth.txt"), "auth\n");
    await git(["add", "auth.txt"], expectedPath);
    await git(["commit", "-m", "auth commit"], expectedPath);

    const fromLinked = await bbJson(["worktree", "add", "--no-open", "feat/other"], { cwd: expectedPath, env });
    assert.equal(fromLinked.status, 0, fromLinked.stderr);
    assert.equal(await git(["rev-parse", "HEAD"], fromLinked.data.path), mainHead);

    // Idempotent: re-adding checked-out branch returns existing worktree.
    const again = await bbJson(["worktree", "add", "--no-open", "feat/auth"], { cwd: mainDir, env });
    assert.equal(again.status, 0, again.stderr);
    assert.equal(again.data.path, expectedPath);
    assert.equal(again.data.created, false);
    assert.equal(again.data.branch_created, false);

    // --print-path on a newly created worktree prints only the absolute path and suppresses auto-open.
    const fakeBin = path.join(root, "fake-bin");
    const openLog = path.join(root, "print-path-open.log");
    fs.mkdirSync(fakeBin);
    fs.writeFileSync(path.join(fakeBin, "herdr-app"), `#!/bin/sh\necho "$*" >> "${openLog}"\n`, { mode: 0o755 });
    const printPathEnv = { ...env, PATH: `${fakeBin}:${env.PATH}`, HC_TERMINAL_ID: "caller" };
    const printedPath = path.join(home, ".worktrees", "dotfiles", "feat-printed");
    const printed = await bb(["worktree", "add", "feat/printed", "--print-path"], { cwd: mainDir, env: printPathEnv });
    assert.equal(printed.status, 0, printed.stderr);
    assert.equal(printed.stdout, `${printedPath}\n`);
    assert.equal(fs.existsSync(openLog), false, "--print-path must suppress auto-open");

    // Destination collision: feat-auth collides with feat/auth's directory.
    const collide = await bbJson(["worktree", "add", "--no-open", "feat-auth"], { cwd: mainDir, env });
    assert.notEqual(collide.status, 0);
    assert.equal(collide.data.code, "destination_exists");

    // --base and --path.
    const authHead = await git(["rev-parse", "HEAD"], expectedPath);
    const customDir = path.join(root, "custom-wt");
    const based = await bbJson(
      ["worktree", "add", "--no-open", "feat/based", "--base", "feat/auth", "--path", customDir],
      {
        cwd: mainDir,
        env,
      },
    );
    assert.equal(based.status, 0, based.stderr);
    assert.equal(based.data.path, customDir);
    assert.equal(await git(["rev-parse", "HEAD"], customDir), authHead);

    // Invalid branch name.
    const invalid = await bbJson(["worktree", "add", "--no-open", "bad..name"], { cwd: mainDir, env });
    assert.notEqual(invalid.status, 0);
    assert.equal(invalid.data.code, "invalid_branch");
  });

  test("add resolves remote branches and reports ambiguous_remote when multiple remotes match", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "multi");

    for (const rname of ["origin", "upstream"]) {
      const bare = path.join(root, `${rname}.git`);
      fs.mkdirSync(bare);
      await git(["init", "--bare", "-b", "main"], bare);
      await git(["remote", "add", rname, bare]);
      await git(["push", rname, "main"]);
    }

    await git(["checkout", "-b", "shared"]);
    fs.writeFileSync(path.join(mainDir, "shared.txt"), "v1\n");
    await git(["add", "shared.txt"]);
    await git(["commit", "-m", "shared"]);
    await git(["push", "origin", "shared"]);
    await git(["push", "upstream", "shared"]);
    await git(["checkout", "main"]);
    await git(["branch", "-D", "shared"]);

    const ambig = await bbJson(["worktree", "add", "--no-open", "shared"], { cwd: mainDir, env });
    assert.notEqual(ambig.status, 0);
    assert.equal(ambig.data.code, "ambiguous_remote");

    const resolved = await bbJson(["worktree", "add", "--no-open", "shared", "--remote", "upstream"], {
      cwd: mainDir,
      env,
    });
    assert.equal(resolved.status, 0, resolved.stderr);
    assert.equal(resolved.data.created, true);
    assert.equal(await git(["rev-parse", "--abbrev-ref", "@{upstream}"], resolved.data.path), "upstream/shared");
  });

  test("remove handles dirty, locked, main, prunable, unmerged branch deletion, and prune cleans stale entries", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "rm-app");

    // Refuse main checkout.
    const rmMain = await bbJson(["worktree", "remove", mainDir], { cwd: mainDir, env });
    assert.notEqual(rmMain.status, 0);
    assert.equal(rmMain.data.code, "main_worktree");

    // Dirty worktree requires --force.
    const wt = (await bbJson(["worktree", "add", "--no-open", "feat/dirty"], { cwd: mainDir, env })).data.path;
    fs.writeFileSync(path.join(wt, "untracked.txt"), "dirty\n");

    const rmDirty = await bbJson(["worktree", "remove", "feat/dirty"], { cwd: mainDir, env });
    assert.notEqual(rmDirty.status, 0);
    assert.equal(rmDirty.data.code, "dirty_worktree");
    assert.equal(fs.existsSync(wt), true);

    const rmForced = await bbJson(["worktree", "remove", "feat/dirty", "--force", "--delete-branch"], {
      cwd: mainDir,
      env,
    });
    assert.equal(rmForced.status, 0, rmForced.stderr);
    assert.equal(rmForced.data.removed, true);
    assert.equal(rmForced.data.branch_deleted, true);
    assert.equal(fs.existsSync(wt), false);

    // Locked worktree is respected.
    const lockedWt = (await bbJson(["worktree", "add", "--no-open", "feat/locked"], { cwd: mainDir, env })).data.path;
    await git(["worktree", "lock", lockedWt]);
    const rmLocked = await bbJson(["worktree", "remove", lockedWt, "--force"], { cwd: mainDir, env });
    assert.notEqual(rmLocked.status, 0);
    assert.equal(rmLocked.data.code, "locked_worktree");
    await git(["worktree", "unlock", lockedWt]);
    assert.equal((await bbJson(["worktree", "remove", lockedWt], { cwd: mainDir, env })).status, 0);

    // Unmerged branch deletion reports partial success.
    const unmergedWt = (await bbJson(["worktree", "add", "--no-open", "feat/unmerged"], { cwd: mainDir, env })).data
      .path;
    fs.writeFileSync(path.join(unmergedWt, "new.txt"), "unmerged\n");
    await git(["add", "new.txt"], unmergedWt);
    await git(["commit", "-m", "unmerged"], unmergedWt);
    const rmPartial = await bbJson(["worktree", "remove", unmergedWt, "--delete-branch"], { cwd: mainDir, env });
    assert.notEqual(rmPartial.status, 0);
    assert.equal(rmPartial.data.removed, true);
    assert.equal(rmPartial.data.branch_deleted, false);
    assert.ok(rmPartial.data.branch_delete_error);
    assert.equal(fs.existsSync(unmergedWt), false);

    // Stale/prunable worktree requires explicit prune.
    const staleWt = path.join(root, "stale-wt");
    await git(["worktree", "add", "-b", "stale-only", staleWt]);
    fs.rmSync(staleWt, { recursive: true, force: true });

    const rmStale = await bbJson(["worktree", "remove", staleWt], { cwd: mainDir, env });
    assert.notEqual(rmStale.status, 0);
    assert.equal(rmStale.data.code, "prunable_worktree");

    const pruned = await bbJson(["worktree", "prune"], { cwd: mainDir, env });
    assert.equal(pruned.status, 0, pruned.stderr);
    assert.equal(pruned.data.pruned.length, 1);
    assert.equal(pruned.data.pruned[0].path, staleWt);
  });

  test("remove closes the matching checkout in the calling app after Git succeeds", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "close-app");
    const bin = path.join(root, "bin");
    const receipt = path.join(root, "close.jsonl");
    fs.mkdirSync(bin);
    env.PATH = `${bin}:${env.PATH}`;
    env.FAKE_RECEIPT = receipt;
    const fakeApp = `#!/bin/bash
${SH_JSON_ARGS}
tool="\${0##*/}"
# Strip leading --autostart=false and --timeout <n>
while [ $# -gt 0 ]; do
  case "$1" in
    --autostart=false) shift ;;
    --timeout) shift 2 ;;
    *) break ;;
  esac
done
if [ "$1" = "whoami" ]; then exit 1; fi
if [ "$tool" = "herdr-app" ] && [ "$1" = "ls" ]; then
  printf '{"spaces":[{"id":"local","machine":null,"folder":"%s"},{"id":"remote","machine":"remote-machine","folder":"%s"},{"id":"other","machine":null,"folder":"%s"}]}\\n' "$FAKE_TARGET" "$FAKE_TARGET" "$FAKE_OTHER"
  exit 0
fi
if [ "$1" = "session" ] && [ "$2" = "ls" ]; then
  printf '{"sessions":[{"session_id":"repo-session"}]}\\n'
  exit 0
fi
if [ "$1" = "window" ] && [ "$2" = "ls" ]; then
  printf '{"windows":[{"window_id":"matched","label":"⎇ close-app - rex-branch","layers":[{"blocks":[{"block_id":"matched","creator_name":"com.superlogical.terminal"}]}]},{"window_id":"unrelated","label":"⎇ close-app - rex-branch","layers":[{"blocks":[{"block_id":"unrelated","creator_name":"com.superlogical.terminal"}]}]}]}\\n'
  exit 0
fi
if [ "$1" = "block" ] && [ "$2" = "call" ]; then
  case " $* " in
    *" matched "*) cwd="$FAKE_TARGET" ;;
    *) cwd="$FAKE_OTHER" ;;
  esac
  printf '{"foreground":{"cwd":"%s"}}\\n' "$cwd"
  exit 0
fi
exists=false
[ -e "$FAKE_TARGET" ] && exists=true
json_args "$@"
printf '{"tool":"%s","args":%s,"checkoutExists":%s}\\n' "$tool" "$json_out" "$exists" >> "$FAKE_RECEIPT"
if [ -n "$FAKE_CLOSE_FAIL" ]; then
  echo "could not close" >&2
  exit 1
fi
`;
    for (const app of ["herdr-app", "rex"]) {
      fs.writeFileSync(path.join(bin, app), fakeApp, { mode: 0o755 });
    }
    const readCloses = () => fs.readFileSync(receipt, "utf8").trim().split("\n").map(JSON.parse);
    env.FAKE_OTHER = mainDir;

    const herdrTree = path.join(root, "herdr-checkout");
    await git(["worktree", "add", "-b", "herdr-branch", herdrTree]);
    const herdrEnv = { ...env, HC_TERMINAL_ID: "caller", REX_SESSION: "also-set", FAKE_TARGET: herdrTree };
    fs.writeFileSync(path.join(herdrTree, "dirty"), "keep this until confirmed");
    const refused = await bbJson(["worktree", "remove", herdrTree], { cwd: mainDir, env: herdrEnv });
    assert.equal(refused.data.code, "dirty_worktree");
    assert.equal(fs.existsSync(receipt), false);
    const removed = await bbJson(["worktree", "remove", herdrTree, "--force"], { cwd: mainDir, env: herdrEnv });
    assert.equal(removed.status, 0, removed.stderr);
    assert.deepEqual(readCloses(), [
      { tool: "herdr-app", args: ["do", "space.close", "--id", "local", "--confirmed", "true"], checkoutExists: false },
    ]);
    fs.unlinkSync(receipt);

    const rexTree = path.join(root, "rex-checkout");
    await git(["worktree", "add", "-b", "rex-branch", rexTree]);
    fs.writeFileSync(path.join(rexTree, "commit.txt"), "unmerged");
    await git(["add", "."], rexTree);
    await git(["commit", "-m", "unmerged"], rexTree);
    const rexEnv = { ...env, REX_SESSION: "caller-session", FAKE_TARGET: rexTree, FAKE_CLOSE_FAIL: "1" };
    const partial = await bbJson(["worktree", "remove", rexTree, "--delete-branch"], { cwd: mainDir, env: rexEnv });
    assert.equal(partial.status, 1);
    assert.equal(partial.data.removed, true);
    assert.ok(partial.data.branch_delete_error);
    assert.match(partial.data.tab_close_error, /could not close/);
    assert.deepEqual(readCloses(), [
      { tool: "rex", args: ["window", "close", "-s", "repo-session", "matched"], checkoutExists: false },
    ]);
  });

  test("include copies gitignored files, preserves symlinks/spaces, skips nested repos, guards symlink escapes, logs and retries", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "inc-app");

    fs.writeFileSync(path.join(mainDir, ".gitignore"), "*.local\n/.claude/\nspace dir/\n*.ignored\n");
    fs.writeFileSync(
      path.join(mainDir, ".worktreeinclude"),
      "*.local\n/.claude/\nspace dir/\ntracked.txt\n!keep-out.local\n",
    );
    fs.writeFileSync(path.join(mainDir, "tracked.txt"), "COMMITTED\n");
    await git(["add", ".gitignore", ".worktreeinclude", "tracked.txt"]);
    await git(["commit", "-m", "add includes"]);

    fs.writeFileSync(path.join(mainDir, "tracked.txt"), "DIRTY_MAIN\n");
    fs.writeFileSync(path.join(mainDir, ".env.local"), "ENV=1\n");
    fs.writeFileSync(path.join(mainDir, "keep-out.local"), "NEGATED\n");
    fs.writeFileSync(path.join(mainDir, "skip.ignored"), "NO\n");
    fs.mkdirSync(path.join(mainDir, ".claude", "agents"), { recursive: true });
    fs.writeFileSync(path.join(mainDir, ".claude", "agents", "a.md"), "AGENT\n");
    fs.symlinkSync("agents", path.join(mainDir, ".claude", "agent-link"));
    fs.symlinkSync("missing", path.join(mainDir, ".claude", "dangling"));
    fs.mkdirSync(path.join(mainDir, "space dir"), { recursive: true });
    fs.writeFileSync(path.join(mainDir, "space dir", "my file.local"), "SPACE\n");

    // Nested repo under .claude/nested should be skipped.
    const nestedRepo = path.join(mainDir, ".claude", "nested");
    await git(["-c", "core.hooksPath=/dev/null", "worktree", "add", nestedRepo, "-b", "nested-b"]);

    const wtDir = path.join(root, "wt-inc");
    await git(["-c", "core.hooksPath=/dev/null", "worktree", "add", wtDir, "-b", "feat/inc"]);

    // Pre-existing file must not be overwritten, and blocked parent dir causes partial failure.
    fs.writeFileSync(path.join(wtDir, ".env.local"), "EXISTING\n");
    fs.writeFileSync(path.join(wtDir, ".claude"), "blocker");

    // Symlink escape guard: destination directory pointing outside worktree.
    const outside = path.join(root, "outside");
    fs.mkdirSync(outside);
    fs.symlinkSync(outside, path.join(wtDir, "space dir"));

    const first = await bbJson(["worktree", "include", wtDir], { cwd: mainDir, env });
    assert.notEqual(first.status, 0);
    assert.equal(fs.readFileSync(path.join(wtDir, ".env.local"), "utf8"), "EXISTING\n");
    assert.equal(fs.existsSync(path.join(outside, "my file.local")), false, "must not copy outside worktree");
    assert.ok(first.data.errors.some((e) => e.includes("escapes worktree")));
    assert.ok(first.data.errors.some((e) => e.includes(".claude")));

    // Fix blockers and retry.
    fs.unlinkSync(path.join(wtDir, ".claude"));
    fs.unlinkSync(path.join(wtDir, "space dir"));
    const retry = await bbJson(["worktree", "include"], { cwd: wtDir, env });
    assert.equal(retry.status, 0, retry.stderr);
    assert.equal(fs.readFileSync(path.join(wtDir, ".claude", "agents", "a.md"), "utf8"), "AGENT\n");
    assert.equal(fs.readlinkSync(path.join(wtDir, ".claude", "agent-link")), "agents");
    assert.equal(fs.readlinkSync(path.join(wtDir, ".claude", "dangling")), "missing");
    assert.equal(fs.existsSync(path.join(wtDir, ".claude", "nested")), false);
    assert.equal(fs.readFileSync(path.join(wtDir, "space dir", "my file.local"), "utf8"), "SPACE\n");
    assert.equal(fs.existsSync(path.join(wtDir, "keep-out.local")), false);
    assert.equal(fs.readFileSync(path.join(wtDir, "tracked.txt"), "utf8"), "COMMITTED\n");

    // Status reflects copied files and matched count.
    const status = await bbJson(["worktree", "status"], { cwd: wtDir, env });
    assert.equal(status.status, 0, status.stderr);
    assert.equal(status.data.includes.exists, true);
    assert.ok(status.data.includes.copied.includes(".claude/agents/a.md"));
  });

  test("include enforces 2000-file confirmation threshold unless --allow-large is passed", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "bulk-app");
    fs.writeFileSync(path.join(mainDir, ".gitignore"), "bulk/\n");
    fs.writeFileSync(path.join(mainDir, ".worktreeinclude"), "bulk/*\n");
    await git(["add", ".gitignore", ".worktreeinclude"]);
    await git(["commit", "-m", "bulk"]);

    const bulkDir = path.join(mainDir, "bulk");
    fs.mkdirSync(bulkDir);
    for (let i = 0; i < 2001; i++) {
      fs.closeSync(fs.openSync(path.join(bulkDir, `f${i}`), "w"));
    }

    const wtDir = path.join(root, "wt-bulk");
    await git(["worktree", "add", wtDir, "-b", "feat/bulk"]);

    const dry = await bbJson(["worktree", "include", "--dry-run"], { cwd: wtDir, env });
    assert.equal(dry.status, 0, dry.stderr);
    assert.equal(dry.data.matched, 2001);
    assert.equal(dry.data.requires_confirmation, true);

    const guarded = await bbJson(["worktree", "include"], { cwd: wtDir, env });
    assert.equal(guarded.status, 0, guarded.stderr);
    assert.equal(guarded.data.requires_confirmation, true);
    assert.equal(guarded.data.copied.length, 0);
    assert.equal(fs.existsSync(path.join(wtDir, "bulk", "f0")), false);

    const allowed = await bbJson(["worktree", "include", "--allow-large"], { cwd: wtDir, env });
    assert.equal(allowed.status, 0, allowed.stderr);
    assert.equal(allowed.data.requires_confirmation, false);
    assert.equal(allowed.data.copied.length, 2001);
    assert.equal(fs.existsSync(path.join(wtDir, "bulk", "f0")), true);
  });

  test("hook install, upgrade from legacy v2, disable, enable, third-party hooks, core.hooksPath, and bb worktree add suppression", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "hook-app");
    fs.writeFileSync(path.join(mainDir, ".gitignore"), "*.local\n");
    fs.writeFileSync(path.join(mainDir, ".worktreeinclude"), "*.local\n");
    await git(["add", ".gitignore", ".worktreeinclude"]);
    await git(["commit", "-m", "init"]);
    fs.writeFileSync(path.join(mainDir, ".env.local"), "HOOK=1\n");

    const hookFile = path.join(mainDir, ".git", "hooks", "post-checkout");

    // Upgrade legacy herdr-worktreeinclude v2 hook.
    fs.mkdirSync(path.dirname(hookFile), { recursive: true });
    fs.writeFileSync(hookFile, "#!/bin/sh\n# herdr-worktreeinclude v2\nexit 0\n", { mode: 0o755 });
    const before = await bbJson(["worktree", "status"], { cwd: mainDir, env });
    assert.equal(before.data.hook.state, "on");
    assert.equal(before.data.hook.needs_update, true);

    const upgraded = await bbJson(["worktree", "hook", "install"], { cwd: mainDir, env });
    assert.equal(upgraded.status, 0, upgraded.stderr);
    assert.equal(upgraded.data.action, "updated");
    assert.equal(upgraded.data.state, "on");

    // Direct `git worktree add` triggers the managed hook and copies .env.local.
    const directWt = path.join(root, "wt-direct");
    await git(["worktree", "add", directWt, "-b", "feat/direct"]);
    assert.equal(fs.readFileSync(path.join(directWt, ".env.local"), "utf8"), "HOOK=1\n");

    // `bb worktree add --no-include` suppresses the managed hook so nothing is copied.
    const noInc = await bbJson(["worktree", "add", "--no-open", "feat/no-inc", "--no-include"], { cwd: mainDir, env });
    assert.equal(noInc.status, 0, noInc.stderr);
    assert.equal(fs.existsSync(path.join(noInc.data.path, ".env.local")), false);

    // Disable removes the managed hook and sets worktreeinclude.off=true.
    const disabled = await bbJson(["worktree", "hook", "disable"], { cwd: mainDir, env });
    assert.equal(disabled.status, 0, disabled.stderr);
    assert.equal(disabled.data.state, "off");
    assert.equal(fs.existsSync(hookFile), false);

    // Install respects worktreeinclude.off=true.
    const skipped = await bbJson(["worktree", "hook", "install"], { cwd: mainDir, env });
    assert.equal(skipped.data.action, "skipped");
    assert.equal(fs.existsSync(hookFile), false);

    // Enable unsets worktreeinclude.off and reinstalls.
    const enabled = await bbJson(["worktree", "hook", "enable"], { cwd: mainDir, env });
    assert.equal(enabled.data.action, "installed");
    assert.equal(enabled.data.state, "on");
    assert.equal(fs.existsSync(hookFile), true);

    // Third-party hook is never overwritten.
    fs.writeFileSync(hookFile, "#!/bin/sh\necho custom\n", { mode: 0o755 });
    const other = await bbJson(["worktree", "hook", "install"], { cwd: mainDir, env });
    assert.equal(other.data.state, "other");
    assert.equal(other.data.action, "skipped");
    assert.equal(fs.readFileSync(hookFile, "utf8"), "#!/bin/sh\necho custom\n");
    fs.unlinkSync(hookFile);

    // core.hooksPath is respected.
    const managedDir = path.join(root, "managed-hooks");
    fs.mkdirSync(managedDir);
    await git(["config", "core.hooksPath", managedDir]);
    const managed = await bbJson(["worktree", "hook", "install"], { cwd: mainDir, env });
    assert.equal(managed.data.state, "managed");
    assert.equal(managed.data.action, "skipped");
    assert.deepEqual(fs.readdirSync(managedDir), []);
  });

  test("open resolves target by branch, path, or cwd and supports --app rex|herdr and add auto-open", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "open-app");
    const wtDir = path.join(root, "wt-feat");
    await git(["worktree", "add", "-b", "feat/open-me", wtDir]);

    const binDir = path.join(root, "bin");
    fs.mkdirSync(binDir);
    const logFile = path.join(root, "invocations.jsonl");

    const writeFake = (name, script) => {
      const p = path.join(binDir, name);
      fs.writeFileSync(p, script, { mode: 0o755 });
      return p;
    };

    writeFake(
      "rex",
      `#!/bin/bash
${SH_JSON_ARGS}
if [ "$1" = "whoami" ]; then exit 1; fi
if [ "$1" = "do" ] && [ "$2" = "-e" ]; then
  case "$3" in
    *client.list*)
      printf '{"clients":[{"client_id":"cli-1","connection_state":"connected","info":{"kind":"cli"}},{"client_id":"app-1","connection_state":"connected","info":{"kind":"app"},"session_ids":["sess-1"]}]}\\n'
      exit 0
      ;;
  esac
  if [ "$FAKE_REX_NO_SESSION" = "1" ]; then
    printf '{"sessions":[]}\\n'
  else
    printf '{"sessions":[{"session_id":"sess-1","label":"open-app"}]}\\n'
  fi
  exit 0
fi
json_args "$@"
printf '{"tool":"rex","args":%s}\\n' "$json_out" >> "${logFile}"
case " $* " in
  *" session.select "*)
    if [ "$FAKE_REX_SELECT_FAIL" = "1" ]; then
      echo "remote control is disabled" >&2
      exit 1
    fi
    ;;
esac
printf '{"ok":true,"window_id":"win-42"}\\n'
`,
    );

    writeFake(
      "herdr-app",
      `#!/bin/bash
${SH_JSON_ARGS}
if [ "$1" = "ls" ]; then
  if [ -n "$FAKE_HERDR_EXISTING" ]; then
    printf '{"spaces":[{"id":"sp-9","machine":null,"folder":"%s"}]}\\n' "$FAKE_HERDR_EXISTING"
  else
    printf '{"spaces":[]}\\n'
  fi
  exit 0
fi
json_args "$@"
printf '{"tool":"herdr-app","args":%s}\\n' "$json_out" >> "${logFile}"
`,
    );

    const baseEnv = {
      ...env,
      PATH: `${binDir}:${env.PATH}`,
    };

    const readLog = () => {
      if (!fs.existsSync(logFile)) return [];
      return fs
        .readFileSync(logFile, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line));
    };

    // 1. Explicit --app rex by branch name opens worktree and selects its tab in the Rex app.
    const rexByBranch = await bbJson(["worktree", "open", "feat/open-me", "--app", "rex"], {
      cwd: mainDir,
      env: baseEnv,
    });
    assert.equal(rexByBranch.status, 0, rexByBranch.stderr);
    assert.equal(rexByBranch.data.app, "rex");
    assert.equal(rexByBranch.data.path, wtDir);
    assert.equal(rexByBranch.data.branch, "feat/open-me");
    assert.equal(rexByBranch.data.opened, true);
    assert.deepEqual(readLog().slice(-2), [
      {
        tool: "rex",
        args: ["do", "-s", "sess-1", "worktree_open", `path=${wtDir}`, "--json"],
      },
      {
        tool: "rex",
        args: ["-C", "app-1", "do", "session.select", "session_id=sess-1", "window_id=win-42"],
      },
    ]);

    const rexSelectionFailed = await bbJson(["worktree", "open", "feat/open-me", "--app", "rex"], {
      cwd: mainDir,
      env: { ...baseEnv, FAKE_REX_SELECT_FAIL: "1" },
    });
    assert.equal(rexSelectionFailed.status, 1);
    assert.match(JSON.stringify(rexSelectionFailed.data), /tab selection failed.*remote control is disabled/);

    // 2. Explicit --app herdr creates a new space, then selects existing space.
    const herdrNew = await bbJson(["worktree", "open", wtDir, "--app", "herdr"], {
      cwd: mainDir,
      env: baseEnv,
    });
    assert.equal(herdrNew.status, 0, herdrNew.stderr);
    assert.equal(herdrNew.data.app, "herdr");
    assert.deepEqual(readLog().at(-1), {
      tool: "herdr-app",
      args: ["do", "space.new", "--folder", wtDir, "--focus", "true"],
    });

    const herdrExisting = await bbJson(["worktree", "open", "--app", "herdr"], {
      cwd: wtDir,
      env: { ...baseEnv, FAKE_HERDR_EXISTING: wtDir },
    });
    assert.equal(herdrExisting.status, 0, herdrExisting.stderr);
    assert.equal(herdrExisting.data.path, wtDir);
    assert.deepEqual(readLog().at(-1), {
      tool: "herdr-app",
      args: ["do", "space.select", "--id", "sp-9"],
    });

    // 3. Auto-detect Herdr via HC_TERMINAL_ID and verify add auto-open / --no-open.
    const autoHerdr = await bbJson(["worktree", "open", "feat/open-me"], {
      cwd: mainDir,
      env: { ...baseEnv, HC_TERMINAL_ID: "term-1" },
    });
    assert.equal(autoHerdr.status, 0, autoHerdr.stderr);
    assert.equal(autoHerdr.data.app, "herdr");
    assert.deepEqual(readLog().at(-1), {
      tool: "herdr-app",
      args: ["do", "space.new", "--folder", wtDir, "--focus", "true"],
    });

    const added = await bbJson(["worktree", "add", "feat/auto-open"], {
      cwd: mainDir,
      env: { ...baseEnv, HC_TERMINAL_ID: "term-1" },
    });
    assert.equal(added.status, 0, added.stderr);
    assert.equal(added.data.open.app, "herdr");
    assert.deepEqual(readLog().at(-1), {
      tool: "herdr-app",
      args: ["do", "space.new", "--folder", added.data.path, "--focus", "true"],
    });

    const previousCalls = readLog().length;
    const skipped = await bbJson(["worktree", "add", "feat/skip-open", "--no-open"], {
      cwd: mainDir,
      env: { ...baseEnv, HC_TERMINAL_ID: "term-1" },
    });
    assert.equal(skipped.status, 0, skipped.stderr);
    assert.equal(skipped.data.created, true);
    assert.equal(readLog().length, previousCalls);

    // 4. Auto-detect Rex via REX_SESSION and open via `rex new` when no session matches.
    const autoRex = await bbJson(["worktree", "open", "feat/open-me"], {
      cwd: mainDir,
      env: { ...baseEnv, REX_SESSION: "sess-env" },
    });
    assert.equal(autoRex.status, 0, autoRex.stderr);
    assert.equal(autoRex.data.app, "rex");
    assert.deepEqual(readLog().slice(-2), [
      {
        tool: "rex",
        args: ["do", "-s", "sess-1", "worktree_open", `path=${wtDir}`, "--json"],
      },
      {
        tool: "rex",
        args: ["-C", "app-1", "do", "session.select", "session_id=sess-1", "window_id=win-42"],
      },
    ]);

    const rexNew = await bbJson(["worktree", "open", "feat/open-me", "--app", "rex"], {
      cwd: mainDir,
      env: { ...baseEnv, FAKE_REX_NO_SESSION: "1" },
    });
    assert.equal(rexNew.status, 0, rexNew.stderr);
    assert.equal(rexNew.data.app, "rex");
    assert.equal(readLog().at(-1).tool, "rex");
    assert.equal(readLog().at(-1).args[0], "new");

    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("open auto-detects tmux, wezterm, falls back to $SHELL, and rejects unknown or prunable targets", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "open-terms");
    const wtDir = path.join(root, "wt-feat");
    await git(["worktree", "add", "-b", "feat/open-me", wtDir]);

    const binDir = path.join(root, "bin");
    fs.mkdirSync(binDir);
    const logFile = path.join(root, "invocations.jsonl");

    const writeFake = (name, script) => {
      const p = path.join(binDir, name);
      fs.writeFileSync(p, script, { mode: 0o755 });
      return p;
    };

    writeFake(
      "tmux",
      `#!/bin/bash
${SH_JSON_ARGS}
json_args "$@"
printf '{"tool":"tmux","args":%s}\\n' "$json_out" >> "${logFile}"
`,
    );

    writeFake(
      "wezterm",
      `#!/bin/bash
${SH_JSON_ARGS}
json_args "$@"
printf '{"tool":"wezterm","args":%s}\\n' "$json_out" >> "${logFile}"
`,
    );

    const fakeShell = writeFake(
      "fake-shell",
      `#!/bin/sh
printf '{"tool":"shell","cwd":"%s"}\\n' "$(pwd -P)" >> "${logFile}"
`,
    );

    const baseEnv = {
      ...env,
      PATH: `${binDir}:${env.PATH}`,
      SHELL: fakeShell,
    };

    const readLog = () => {
      if (!fs.existsSync(logFile)) return [];
      return fs
        .readFileSync(logFile, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line));
    };

    // 5. Auto-detect tmux via TMUX.
    const autoTmux = await bbJson(["worktree", "open", "feat/open-me"], {
      cwd: mainDir,
      env: { ...baseEnv, TMUX: "/tmp/tmux-1000/default,1,0" },
    });
    assert.equal(autoTmux.status, 0, autoTmux.stderr);
    assert.equal(autoTmux.data.app, "tmux");
    assert.deepEqual(readLog().at(-1), {
      tool: "tmux",
      args: ["new-window", "-c", wtDir],
    });

    // 6. Auto-detect WezTerm via TERM_PROGRAM.
    const autoWez = await bbJson(["worktree", "open", "feat/open-me"], {
      cwd: mainDir,
      env: { ...baseEnv, TERM_PROGRAM: "WezTerm" },
    });
    assert.equal(autoWez.status, 0, autoWez.stderr);
    assert.equal(autoWez.data.app, "wezterm");
    assert.deepEqual(readLog().at(-1), {
      tool: "wezterm",
      args: ["cli", "spawn", "--cwd", wtDir],
    });

    // 7. Fall back to $SHELL when no terminal app matches.
    const autoShell = await bbJson(["worktree", "open", "feat/open-me"], {
      cwd: mainDir,
      env: baseEnv,
    });
    assert.equal(autoShell.status, 0, autoShell.stderr);
    assert.equal(autoShell.data.app, "shell");
    assert.deepEqual(readLog().at(-1), {
      tool: "shell",
      cwd: wtDir,
    });

    // 8. Error cases: unknown target and stale/prunable worktree.
    const missing = await bbJson(["worktree", "open", "no-such-branch"], {
      cwd: mainDir,
      env: baseEnv,
    });
    assert.notEqual(missing.status, 0);
    assert.equal(missing.data.code, "not_a_worktree");

    const staleWt = path.join(root, "wt-stale");
    await git(["worktree", "add", "-b", "stale-open", staleWt]);
    fs.rmSync(staleWt, { recursive: true, force: true });
    const prunable = await bbJson(["worktree", "open", "stale-open"], {
      cwd: mainDir,
      env: baseEnv,
    });
    assert.notEqual(prunable.status, 0);
    assert.equal(prunable.data.code, "prunable_worktree");

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("add checks out existing local branch, auto-tracks single remote, rejects missing remote branch, and reports open_error", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "add-extra");

    // Existing unchecked-out local branch -> created: true, branch_created: false.
    await git(["branch", "existing-local"]);
    const localRes = await bbJson(["worktree", "add", "--no-open", "existing-local"], { cwd: mainDir, env });
    assert.equal(localRes.status, 0, localRes.stderr);
    assert.equal(localRes.data.created, true);
    assert.equal(localRes.data.branch_created, false);

    // Single-remote auto-tracking without --remote.
    const bare = path.join(root, "origin.git");
    fs.mkdirSync(bare);
    await git(["init", "--bare", "-b", "main"], bare);
    await git(["remote", "add", "origin", bare]);
    await git(["push", "origin", "main"]);
    await git(["checkout", "-b", "remote-auto"]);
    fs.writeFileSync(path.join(mainDir, "r.txt"), "remote\n");
    await git(["add", "r.txt"]);
    await git(["commit", "-m", "remote commit"]);
    await git(["push", "origin", "remote-auto"]);
    await git(["checkout", "main"]);
    await git(["branch", "-D", "remote-auto"]);

    const tracked = await bbJson(["worktree", "add", "--no-open", "remote-auto"], { cwd: mainDir, env });
    assert.equal(tracked.status, 0, tracked.stderr);
    assert.equal(tracked.data.created, true);
    assert.equal(await git(["rev-parse", "--abbrev-ref", "@{upstream}"], tracked.data.path), "origin/remote-auto");

    // --remote with a non-existent branch -> remote_branch_not_found.
    const missingRemote = await bbJson(["worktree", "add", "--no-open", "no-such-remote", "--remote", "origin"], {
      cwd: mainDir,
      env,
    });
    assert.notEqual(missingRemote.status, 0);
    assert.equal(missingRemote.data.code, "remote_branch_not_found");

    // Auto-open failure after creating a worktree keeps worktree created, exits 1, and populates open_error.
    const failBin = path.join(root, "fail-bin");
    fs.mkdirSync(failBin);
    fs.writeFileSync(path.join(failBin, "herdr-app"), '#!/bin/sh\necho "herdr unavailable" >&2\nexit 1\n', {
      mode: 0o755,
    });
    const failEnv = { ...env, PATH: `${failBin}:${env.PATH}`, HC_TERMINAL_ID: "caller" };
    const openFailed = await bbJson(["worktree", "add", "feat/open-fail"], { cwd: mainDir, env: failEnv });
    assert.equal(openFailed.status, 1);
    assert.equal(openFailed.data.created, true);
    assert.equal(fs.existsSync(openFailed.data.path), true);
    assert.ok(openFailed.data.open_error);
  });

  test("remove exits 0 on tab_close_error alone, and rejects non-git directories and unknown targets", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "rm-extra");

    // Clean merged worktree with failing tab close still exits 0 with removed: true and tab_close_error.
    const bin = path.join(root, "bin");
    fs.mkdirSync(bin);
    fs.writeFileSync(
      path.join(bin, "herdr-app"),
      `#!/bin/sh
while [ "$1" = "--autostart=false" ]; do shift; done
if [ "$1" = "ls" ]; then
  printf '{"spaces":[{"id":"sp-1","machine":null,"folder":"%s"}]}\\n' "$FAKE_TARGET"
  exit 0
fi
echo "tab close boom" >&2
exit 1
`,
      { mode: 0o755 },
    );
    const wt = path.join(root, "wt-close-err");
    await git(["worktree", "add", "-b", "feat/close-err", wt]);
    const closeErr = await bbJson(["worktree", "remove", wt], {
      cwd: mainDir,
      env: { ...env, PATH: `${bin}:${env.PATH}`, HC_TERMINAL_ID: "caller", FAKE_TARGET: wt },
    });
    assert.equal(closeErr.status, 0, closeErr.stderr);
    assert.equal(closeErr.data.removed, true);
    assert.match(closeErr.data.tab_close_error, /tab close boom/);
    assert.equal(fs.existsSync(wt), false);

    // Unknown target -> not_a_worktree.
    const unknown = await bbJson(["worktree", "remove", "does-not-exist"], { cwd: mainDir, env });
    assert.notEqual(unknown.status, 0);
    assert.equal(unknown.data.code, "not_a_worktree");

    // Existing non-git directory -> not_git_repo.
    const nonGit = path.join(root, "not-a-repo");
    fs.mkdirSync(nonGit);
    const notGit = await bbJson(["worktree", "remove", "anything"], { cwd: nonGit, env });
    assert.notEqual(notGit.status, 0);
    assert.equal(notGit.data.code, "not_git_repo");
  });

  test("include ignores untracked non-gitignored files and is a no-op in the main checkout", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "inc-extra");
    fs.writeFileSync(path.join(mainDir, ".gitignore"), "*.ignored\n");
    fs.writeFileSync(path.join(mainDir, ".worktreeinclude"), "*.ignored\nuntracked.txt\n");
    await git(["add", ".gitignore", ".worktreeinclude"]);
    await git(["commit", "-m", "setup"]);

    fs.writeFileSync(path.join(mainDir, "keep.ignored"), "IGNORED\n");
    fs.writeFileSync(path.join(mainDir, "untracked.txt"), "UNTRACKED\n");

    // Main checkout is a clean no-op.
    const mainInc = await bbJson(["worktree", "include"], { cwd: mainDir, env });
    assert.equal(mainInc.status, 0, mainInc.stderr);
    assert.deepEqual(mainInc.data.copied, []);

    // Linked worktree copies gitignored file, not untracked non-gitignored file.
    const wt = path.join(root, "wt-inc-extra");
    await git(["-c", "core.hooksPath=/dev/null", "worktree", "add", wt, "-b", "feat/inc-extra"]);
    const wtInc = await bbJson(["worktree", "include"], { cwd: wt, env });
    assert.equal(wtInc.status, 0, wtInc.stderr);
    assert.equal(fs.readFileSync(path.join(wt, "keep.ignored"), "utf8"), "IGNORED\n");
    assert.equal(fs.existsSync(path.join(wt, "untracked.txt")), false);
  });

  test("hook disable preserves third-party hooks and managed hook ignores normal branch switches", async (t) => {
    const { mainDir, env, git } = await initFixture(t, "hook-extra");
    fs.writeFileSync(path.join(mainDir, ".gitignore"), "*.local\n");
    fs.writeFileSync(path.join(mainDir, ".worktreeinclude"), "*.local\n");
    await git(["add", ".gitignore", ".worktreeinclude"]);
    await git(["commit", "-m", "init"]);
    fs.writeFileSync(path.join(mainDir, ".env.local"), "HOOK=1\n");

    const hookFile = path.join(mainDir, ".git", "hooks", "post-checkout");

    // Managed hook does not copy on a normal branch switch.
    const installed = await bbJson(["worktree", "hook", "install"], { cwd: mainDir, env });
    assert.equal(installed.status, 0, installed.stderr);
    await git(["checkout", "-b", "normal-switch"]);
    assert.equal(fs.readFileSync(path.join(mainDir, ".env.local"), "utf8"), "HOOK=1\n");

    // Disable on third-party hook does not delete the hook file.
    fs.writeFileSync(hookFile, "#!/bin/sh\necho third-party\n", { mode: 0o755 });
    const disabled = await bbJson(["worktree", "hook", "disable"], { cwd: mainDir, env });
    assert.equal(disabled.status, 0, disabled.stderr);
    assert.equal(fs.readFileSync(hookFile, "utf8"), "#!/bin/sh\necho third-party\n");
  });

  test("open falls back to $SHELL when a detected terminal app fails", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t, "open-fallback");
    const wt = path.join(root, "wt-fb");
    await git(["worktree", "add", "-b", "feat/fb", wt]);

    const binDir = path.join(root, "bin");
    fs.mkdirSync(binDir);
    const logFile = path.join(root, "fallback.jsonl");
    fs.writeFileSync(path.join(binDir, "tmux"), '#!/bin/sh\necho "tmux server not running" >&2\nexit 1\n', {
      mode: 0o755,
    });
    const fakeShell = path.join(binDir, "fake-shell");
    fs.writeFileSync(fakeShell, `#!/bin/sh\nprintf '{"tool":"shell","cwd":"%s"}\\n' "$(pwd -P)" >> "${logFile}"\n`, {
      mode: 0o755,
    });

    const res = await bbJson(["worktree", "open", "feat/fb"], {
      cwd: mainDir,
      env: {
        ...env,
        PATH: `${binDir}:${env.PATH}`,
        SHELL: fakeShell,
        TMUX: "/tmp/tmux-1000/default,1,0",
      },
    });
    assert.equal(res.status, 0, res.stderr);
    assert.equal(res.data.app, "shell");
    assert.deepEqual(JSON.parse(fs.readFileSync(logFile, "utf8").trim()), { tool: "shell", cwd: wt });
  });

  test("merge checks GitHub, pins the PR head, and cleans up only after syncing main", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t);
    const wt = path.join(root, "wt");
    await git(["worktree", "add", "-b", "feat/pr", wt]);
    await git(["commit", "--allow-empty", "-m", "feature"], wt);
    const head = await git(["rev-parse", "feat/pr"]);
    const before = await git(["rev-parse", "main"]);
    const remote = path.join(root, "remote");
    await git(["clone", "--bare", mainDir, remote]);
    const merged = await git(["commit-tree", "HEAD^{tree}", "-p", before, "-p", head, "-m", "GitHub merge"]);
    await git(["push", remote, merged + ":refs/heads/main"]);
    await git(["remote", "add", "origin", "git@github.com:org/demo.git"]);
    const log = path.join(root, "calls");
    fs.writeFileSync(
      path.join(root, "gh"),
      `#!/bin/bash
echo "$*" >> "$LOG"
case "$*" in
  *" GET "*) echo "$PRS" ;;
  *" PUT "*)
    if [ "$SYNC" = yes ]; then git remote set-url origin "$REMOTE"; fi
    echo "$RESULT" ;;
  *) exit 1 ;;
esac
`,
      { mode: 0o755 },
    );
    const pr = {
      number: 42,
      head: { ref: "feat/pr", sha: head, repo: { full_name: "org/demo" } },
      base: { ref: "main" },
    };
    const merge = (prs, result = false, sync = false) =>
      bbJson(["wt", "merge", "feat/pr"], {
        cwd: mainDir,
        env: {
          ...env,
          PATH: root + ":" + env.PATH,
          LOG: log,
          REMOTE: remote,
          PRS: JSON.stringify(prs),
          RESULT: JSON.stringify({ merged: result, message: "blocked" }),
          SYNC: sync ? "yes" : "no",
        },
      });
    for (const prs of [
      null,
      [{ ...pr, head: { ...pr.head, sha: before } }],
      [{ ...pr, base: { ref: "release" } }],
      [pr, pr],
      [pr],
    ]) {
      const res = await merge(prs);
      assert.notEqual(res.status, 0);
      assert.equal(await git(["rev-parse", "main"]), before);
      assert.ok(fs.existsSync(wt));
    }
    const calls = fs.readFileSync(log, "utf8").trim().split("\n");
    assert.equal(calls.filter((line) => line.includes(" PUT ")).length, 1);
    assert.match(calls[0], /repos\/org\/demo\/pulls .*GET .*state=open .*head=org:feat\/pr/);
    assert.ok(calls.at(-1).includes("repos/org/demo/pulls/42/merge -X PUT -f sha=" + head));
    await git(["update-ref", "refs/heads/main", before], remote);
    const partial = await merge([pr], true, true);
    assert.notEqual(partial.status, 0);
    assert.match(partial.stdout + partial.stderr, /GitHub merged PR #42, but local sync failed/);
    assert.ok(fs.existsSync(wt));
    assert.equal(await git(["rev-parse", "main"]), before);
    await git(["remote", "set-url", "origin", "git@github.com:org/demo.git"]);
    await git(["update-ref", "refs/heads/main", merged], remote);
    const res = await merge([pr], true, true);
    assert.equal(res.status, 0, res.stdout + res.stderr);
    assert.equal(res.data.pr_number, 42);
    assert.equal(await git(["rev-parse", "main"]), merged);
    assert.equal(res.data.branch_deleted, true);
    assert.ok(!fs.existsSync(wt));
  });

  test("merge falls back locally when GitHub has no open PR", async (t) => {
    const { root, mainDir, env, git } = await initFixture(t);
    await git(["worktree", "add", "-b", "feature", path.join(root, "wt")]);
    await git(["remote", "add", "origin", "https://github.com/org/demo"]);
    fs.writeFileSync(path.join(root, "gh"), '#!/bin/sh\necho "[]" > "$HOME/lookup"\ncat "$HOME/lookup"\n', {
      mode: 0o755,
    });
    const res = await bbJson(["wt", "merge", "feature"], {
      cwd: mainDir,
      env: { ...env, PATH: root + ":" + env.PATH },
    });
    assert.equal(res.status, 0, res.stdout);
    assert.ok(fs.existsSync(path.join(env.HOME, "lookup")));
    assert.equal(res.data.pr_number, undefined);
    assert.equal(res.data.removed, true);
  });

  test("merge merges into main, removes worktree, deletes branch, closes calling app tab, and handles conflicts and safeguards", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "merge-app");

    const bin = path.join(root, "bin");
    const receipt = path.join(root, "merge-close.jsonl");
    fs.mkdirSync(bin);
    const fakeRex = `#!/bin/bash
${SH_JSON_ARGS}
while [ $# -gt 0 ]; do
  case "$1" in
    --autostart=false) shift ;;
    --timeout) shift 2 ;;
    *) break ;;
  esac
done
if [ "$1" = "whoami" ]; then exit 1; fi
if [ "$1" = "session" ] && [ "$2" = "ls" ]; then
  printf '{"sessions":[{"session_id":"repo-session"}]}\\n'
  exit 0
fi
if [ "$1" = "window" ] && [ "$2" = "ls" ]; then
  printf '{"windows":[{"window_id":"win-merge","label":"⎇ merge-app - %s","layers":[{"blocks":[{"block_id":"blk-merge","creator_name":"com.superlogical.terminal"}]}]}]}\\n' "$FAKE_BRANCH"
  exit 0
fi
if [ "$1" = "block" ] && [ "$2" = "call" ]; then
  printf '{"foreground":{"cwd":"%s"}}\\n' "$FAKE_TARGET"
  exit 0
fi
exists=false
[ -e "$FAKE_TARGET" ] && exists=true
json_args "$@"
printf '{"tool":"rex","args":%s,"checkoutExists":%s}\\n' "$json_out" "$exists" >> "${receipt}"
`;
    fs.writeFileSync(path.join(bin, "rex"), fakeRex, { mode: 0o755 });
    const readCloses = () =>
      fs.existsSync(receipt) ? fs.readFileSync(receipt, "utf8").trim().split("\n").filter(Boolean).map(JSON.parse) : [];

    // 1. Fast-forward merge by branch name deletes branch and closes Rex tab.
    const ffWt = (await bbJson(["worktree", "add", "--no-open", "feat/ff"], { cwd: mainDir, env })).data.path;
    fs.writeFileSync(path.join(ffWt, "ff.txt"), "hello ff\n");
    await git(["add", "ff.txt"], ffWt);
    await git(["commit", "-m", "add ff"], ffWt);

    const ffRes = await bbJson(["wt", "merge", "feat/ff"], {
      cwd: mainDir,
      env: {
        ...env,
        PATH: `${bin}:${env.PATH}`,
        REX_SESSION: "caller-session",
        FAKE_BRANCH: "feat/ff",
        FAKE_TARGET: ffWt,
      },
    });
    assert.equal(ffRes.status, 0, ffRes.stderr);
    assert.equal(ffRes.data.merged, true);
    assert.equal(ffRes.data.fast_forward, true);
    assert.equal(ffRes.data.already_up_to_date, false);
    assert.equal(ffRes.data.target_branch, "main");
    assert.equal(ffRes.data.removed, true);
    assert.equal(ffRes.data.branch_deleted, true);
    assert.equal(fs.existsSync(ffWt), false);
    assert.equal(fs.readFileSync(path.join(mainDir, "ff.txt"), "utf8"), "hello ff\n");
    assert.deepEqual(readCloses(), [
      { tool: "rex", args: ["window", "close", "-s", "repo-session", "win-merge"], checkoutExists: false },
    ]);
    fs.unlinkSync(receipt);

    // 2. Diverged branch merged from inside the linked worktree with --keep-branch.
    const divWt = (await bbJson(["worktree", "add", "--no-open", "feat/div"], { cwd: mainDir, env })).data.path;
    fs.writeFileSync(path.join(divWt, "div.txt"), "from div\n");
    await git(["add", "div.txt"], divWt);
    await git(["commit", "-m", "add div"], divWt);
    fs.writeFileSync(path.join(mainDir, "main-change.txt"), "from main\n");
    await git(["add", "main-change.txt"], mainDir);
    await git(["commit", "-m", "main change"], mainDir);

    const divRes = await bbJson(["worktree", "merge", "--keep-branch"], {
      cwd: divWt,
      env: {
        ...env,
        PATH: `${bin}:${env.PATH}`,
        REX_SESSION: "caller-session",
        FAKE_BRANCH: "feat/div",
        FAKE_TARGET: divWt,
      },
    });
    assert.equal(divRes.status, 0, divRes.stderr);
    assert.equal(divRes.data.merged, true);
    assert.equal(divRes.data.fast_forward, false);
    assert.equal(divRes.data.removed, true);
    assert.equal(divRes.data.branch_deleted, false);
    assert.equal(fs.existsSync(divWt), false);
    assert.equal(fs.readFileSync(path.join(mainDir, "div.txt"), "utf8"), "from div\n");
    assert.equal((await git(["rev-parse", "--verify", "--quiet", "refs/heads/feat/div"], mainDir)) !== "", true);
    assert.deepEqual(readCloses(), [
      { tool: "rex", args: ["window", "close", "-s", "repo-session", "win-merge"], checkoutExists: false },
    ]);
    fs.unlinkSync(receipt);

    // 3. Conflict aborts cleanly, keeps both worktrees intact, and does not close tab.
    const conflictWt = (await bbJson(["worktree", "add", "--no-open", "feat/conflict"], { cwd: mainDir, env })).data
      .path;
    fs.writeFileSync(path.join(conflictWt, "README.md"), "branch version\n");
    await git(["add", "README.md"], conflictWt);
    await git(["commit", "-m", "branch edit"], conflictWt);
    fs.writeFileSync(path.join(mainDir, "README.md"), "main version\n");
    await git(["add", "README.md"], mainDir);
    await git(["commit", "-m", "main edit"], mainDir);

    const conflictRes = await bbJson(["worktree", "merge", "feat/conflict"], {
      cwd: mainDir,
      env: {
        ...env,
        PATH: `${bin}:${env.PATH}`,
        REX_SESSION: "caller-session",
        FAKE_BRANCH: "feat/conflict",
        FAKE_TARGET: conflictWt,
      },
    });
    assert.notEqual(conflictRes.status, 0);
    assert.equal(conflictRes.data.code, "merge_conflict");
    assert.equal(fs.existsSync(conflictWt), true);
    assert.equal(fs.readFileSync(path.join(mainDir, "README.md"), "utf8"), "main version\n");
    assert.deepEqual(readCloses(), []);

    // 4. Safeguards: dirty worktree, dirty main checkout, main checkout itself, wrong branch on main.
    fs.writeFileSync(path.join(conflictWt, "untracked.txt"), "dirty\n");
    const dirtyRes = await bbJson(["worktree", "merge", "feat/conflict"], { cwd: mainDir, env });
    assert.notEqual(dirtyRes.status, 0);
    assert.equal(dirtyRes.data.code, "dirty_worktree");
    fs.unlinkSync(path.join(conflictWt, "untracked.txt"));

    const mainSelf = await bbJson(["worktree", "merge"], { cwd: mainDir, env });
    assert.notEqual(mainSelf.status, 0);
    assert.equal(mainSelf.data.code, "main_worktree");

    fs.writeFileSync(path.join(mainDir, "README.md"), "dirty main\n");
    const dirtyMain = await bbJson(["worktree", "merge", "feat/conflict"], { cwd: mainDir, env });
    assert.notEqual(dirtyMain.status, 0);
    assert.equal(dirtyMain.data.code, "dirty_main_worktree");
    await git(["checkout", "--", "README.md"], mainDir);

    await git(["checkout", "-b", "other"], mainDir);
    const wrongMain = await bbJson(["worktree", "merge", "feat/conflict"], { cwd: mainDir, env });
    assert.notEqual(wrongMain.status, 0);
    assert.equal(wrongMain.data.code, "main_not_checked_out");
    await git(["checkout", "main"], mainDir);

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("conflicts detects clean vs conflicting tracked snapshots, caches by snapshot and base, reports excluded untracked files, and preserves real indexes", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "conflicts-demo");

    fs.mkdirSync(path.join(mainDir, "src/api"), { recursive: true });
    fs.mkdirSync(path.join(mainDir, "src/types"), { recursive: true });
    fs.writeFileSync(
      path.join(mainDir, "src/api/client.ts"),
      "export const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const d = 4;\nexport const e = 5;\n",
    );
    fs.writeFileSync(
      path.join(mainDir, "src/types/user.ts"),
      "export type Id = string;\nexport type Name = string;\nexport type Role = string;\nexport type Active = boolean;\n",
    );
    await git(["add", "src"]);
    await git(["commit", "-m", "add api files"]);

    const wtAuth = (await bbJson(["wt", "add", "--no-open", "feat/auth"], { cwd: mainDir, env })).data.path;
    const wtApi = (await bbJson(["wt", "add", "--no-open", "refactor/api"], { cwd: mainDir, env })).data.path;

    // Stage one edit in wtAuth and leave another unstaged to verify real index bytes stay untouched.
    fs.writeFileSync(
      path.join(wtAuth, "src/types/user.ts"),
      "export type Id = number;\nexport type Name = string;\nexport type Role = string;\nexport type Active = boolean;\n",
    );
    await git(["add", "src/types/user.ts"], wtAuth);
    fs.writeFileSync(
      path.join(wtAuth, "src/api/client.ts"),
      "export const a = 10;\nexport const b = 2;\nexport const c = 3;\nexport const d = 4;\nexport const e = 5;\n",
    );

    // Edit different lines in wtApi -> clean merge on both shared files.
    fs.writeFileSync(
      path.join(wtApi, "src/types/user.ts"),
      "export type Id = string;\nexport type Name = string;\nexport type Role = string;\nexport type Active = number;\n",
    );
    fs.writeFileSync(
      path.join(wtApi, "src/api/client.ts"),
      "export const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const d = 4;\nexport const e = 50;\n",
    );

    // Add untracked files at the same path in both worktrees: must be excluded and reported.
    fs.writeFileSync(path.join(wtAuth, "scratch.txt"), "auth untracked\n");
    fs.writeFileSync(path.join(wtApi, "scratch.txt"), "api untracked\n");

    const idxAuthPath = await git(["rev-parse", "--path-format=absolute", "--git-path", "index"], wtAuth);
    const idxApiPath = await git(["rev-parse", "--path-format=absolute", "--git-path", "index"], wtApi);
    const idxAuthBefore = fs.readFileSync(idxAuthPath);
    const idxApiBefore = fs.readFileSync(idxApiPath);

    // Wrap git to count merge-tree invocations and prove cache hits skip re-simulation.
    const bin = path.join(root, "git-wrap-bin");
    fs.mkdirSync(bin);
    const realGit = (await run("which", ["git"], { cwd: root, env })).stdout.trim();
    const mergeLog = path.join(root, "merge-tree.log");
    fs.writeFileSync(
      path.join(bin, "git"),
      `#!/usr/bin/env bash
for arg in "$@"; do
  if [ "$arg" = "merge-tree" ]; then
    echo "merge-tree" >> "${mergeLog}"
    break
  fi
done
exec "${realGit}" "$@"
`,
      { mode: 0o755 },
    );
    const wrapEnv = { ...env, PATH: `${bin}:${env.PATH}` };
    const mergeTreeCount = () =>
      fs.existsSync(mergeLog) ? fs.readFileSync(mergeLog, "utf8").trim().split("\n").filter(Boolean).length : 0;

    // 1. Different lines -> clean merge, not conflict, fresh simulation.
    const clean1 = await bbJson(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(clean1.status, 0, clean1.stderr);
    assert.equal(clean1.data.selected, wtAuth);
    assert.equal(clean1.data.summary.conflict_pairs, 0);
    assert.equal(clean1.data.summary.clean_overlap_pairs, 1);
    assert.equal(clean1.data.summary.excluded_untracked, 2);
    assert.equal(clean1.data.pairs.length, 1);
    assert.equal(clean1.data.pairs[0].left.branch, "feat/auth");
    assert.equal(clean1.data.pairs[0].right.branch, "refactor/api");
    assert.equal(clean1.data.pairs[0].status, "clean");
    assert.equal(clean1.data.pairs[0].cached, false);
    assert.deepEqual(clean1.data.pairs[0].paths, [
      { path: "src/api/client.ts", status: "clean" },
      { path: "src/types/user.ts", status: "clean" },
    ]);
    assert.equal(mergeTreeCount(), 1);
    assert.deepEqual(fs.readFileSync(idxAuthPath), idxAuthBefore);
    assert.deepEqual(fs.readFileSync(idxApiPath), idxApiBefore);

    // 2. Repeat unchanged -> cache hit, merge-tree NOT called again.
    const clean2 = await bbJson(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(clean2.status, 0, clean2.stderr);
    assert.equal(clean2.data.pairs[0].status, "clean");
    assert.equal(clean2.data.pairs[0].cached, true);
    assert.equal(mergeTreeCount(), 1);

    // 3. Edit the same line differently in src/api/client.ts -> predicted conflict on client.ts, clean on user.ts.
    fs.writeFileSync(
      path.join(wtApi, "src/api/client.ts"),
      "export const a = 999;\nexport const b = 2;\nexport const c = 3;\nexport const d = 4;\nexport const e = 5;\n",
    );
    const conflict1 = await bbJson(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(conflict1.status, 0, conflict1.stderr);
    assert.equal(conflict1.data.summary.conflict_pairs, 1);
    assert.equal(conflict1.data.pairs.length, 1);
    assert.equal(conflict1.data.pairs[0].status, "conflict");
    assert.equal(conflict1.data.pairs[0].cached, false);
    assert.deepEqual(conflict1.data.pairs[0].paths, [
      { path: "src/api/client.ts", status: "conflict" },
      { path: "src/types/user.ts", status: "clean" },
    ]);
    assert.equal(mergeTreeCount(), 2);
    assert.deepEqual(fs.readFileSync(idxAuthPath), idxAuthBefore);
    assert.deepEqual(fs.readFileSync(idxApiPath), idxApiBefore);

    // Human-readable output matches proposal style and lists excluded untracked files.
    const textOut = await bb(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(textOut.status, 0, textOut.stderr);
    assert.match(textOut.stdout, /feat\/auth ↔ refactor\/api/);
    assert.match(textOut.stdout, /src\/api\/client\.ts\s+predicted conflict/);
    assert.match(textOut.stdout, /src\/types\/user\.ts\s+shared file, clean merge/);
    assert.match(textOut.stdout, /Excluded untracked files:/);
    assert.match(textOut.stdout, /scratch\.txt/);
    // Text run hit cache too.
    assert.equal(mergeTreeCount(), 2);

    // Repeat conflicting JSON run -> asserts cached=true and exact path equality.
    const conflict2 = await bbJson(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(conflict2.status, 0, conflict2.stderr);
    assert.equal(conflict2.data.pairs[0].cached, true);
    assert.deepEqual(conflict2.data.pairs[0].paths, conflict1.data.pairs[0].paths);
    assert.equal(mergeTreeCount(), 2);

    // 4. Staged additions at the same new path in both worktrees trigger an add/add conflict
    // without modifying either real index.
    fs.writeFileSync(path.join(wtAuth, "staged_new.txt"), "auth staged content\n");
    await git(["add", "staged_new.txt"], wtAuth);
    fs.writeFileSync(path.join(wtApi, "staged_new.txt"), "api staged content\n");
    await git(["add", "staged_new.txt"], wtApi);
    const idxAuthStaged = fs.readFileSync(idxAuthPath);
    const idxApiStaged = fs.readFileSync(idxApiPath);

    const stagedConflict = await bbJson(["wt", "conflicts"], { cwd: wtAuth, env: wrapEnv });
    assert.equal(stagedConflict.status, 0, stagedConflict.stderr);
    assert.equal(stagedConflict.data.pairs[0].status, "conflict");
    assert.deepEqual(stagedConflict.data.pairs[0].paths, [
      { path: "src/api/client.ts", status: "conflict" },
      { path: "staged_new.txt", status: "conflict" },
      { path: "src/types/user.ts", status: "clean" },
    ]);
    assert.deepEqual(fs.readFileSync(idxAuthPath), idxAuthStaged);
    assert.deepEqual(fs.readFileSync(idxApiPath), idxApiStaged);

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("conflicts invalidates cache on merge-base and merge-driver changes, honors GIT_INDEX_FILE, and keeps healthy pairs after a failed simulation", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "conflicts-cache-edge");

    fs.writeFileSync(path.join(mainDir, "shared.txt"), "base-v1\n");
    await git(["add", "shared.txt"]);
    await git(["commit", "-m", "base-v1"]);
    const base1 = await git(["rev-parse", "HEAD"]);

    const wtA = (await bbJson(["wt", "add", "--no-open", "feat/a"], { cwd: mainDir, env })).data.path;
    const wtB = (await bbJson(["wt", "add", "--no-open", "feat/b"], { cwd: mainDir, env })).data.path;

    fs.writeFileSync(path.join(wtA, "shared.txt"), "side-a\n");
    fs.writeFileSync(path.join(wtB, "shared.txt"), "side-b\n");

    const bin = path.join(root, "wrap-bin");
    fs.mkdirSync(bin);
    const realGit = (await run("which", ["git"], { cwd: root, env })).stdout.trim();
    const mergeLog = path.join(root, "merge.log");
    const failOnceFlag = path.join(root, "fail-first-merge");
    fs.writeFileSync(
      path.join(bin, "git"),
      `#!/usr/bin/env bash
for arg in "$@"; do
  if [ "$arg" = "merge-tree" ]; then
    echo "merge-tree" >> "${mergeLog}"
    if [ -f "${failOnceFlag}" ]; then
      rm -f "${failOnceFlag}"
      echo "fatal: simulated single-pair failure" >&2
      exit 128
    fi
    break
  fi
done
exec "${realGit}" "$@"
`,
      { mode: 0o755 },
    );
    const wrapEnv = { ...env, PATH: `${bin}:${env.PATH}` };
    const mergeTreeCount = () =>
      fs.existsSync(mergeLog) ? fs.readFileSync(mergeLog, "utf8").trim().split("\n").filter(Boolean).length : 0;

    // 1. Run under base1 -> caches (base1, treeA, treeB).
    const r1 = await bbJson(["wt", "conflicts"], { cwd: wtA, env: wrapEnv });
    assert.equal(r1.status, 0, r1.stderr);
    assert.equal(r1.data.pairs[0].merge_base, base1);
    assert.equal(r1.data.pairs[0].cached, false);
    assert.equal(mergeTreeCount(), 1);

    // 2. Rewrite base commit with a different commit message (new merge base OID) while keeping
    // the exact same snapshot trees on wtA and wtB -> must invalidate cache and re-run merge-tree.
    await git(["commit", "--amend", "-m", "base-v1-rewritten"], mainDir);
    const base2 = await git(["rev-parse", "HEAD"], mainDir);
    assert.notEqual(base2, base1);
    await git(["reset", "--soft", base2], wtA);
    await git(["reset", "--soft", base2], wtB);

    const r2 = await bbJson(["wt", "conflicts"], { cwd: wtA, env: wrapEnv });
    assert.equal(r2.status, 0, r2.stderr);
    assert.equal(r2.data.pairs[0].merge_base, base2);
    assert.equal(r2.data.pairs[0].cached, false);
    assert.equal(mergeTreeCount(), 2);

    // 3. Configure an external merge driver -> cache must be bypassed even with identical snapshots.
    const driverScript = path.join(root, "driver.sh");
    fs.writeFileSync(driverScript, "#!/usr/bin/env bash\nexit 0\n", { mode: 0o755 });
    fs.mkdirSync(path.join(mainDir, ".git/info"), { recursive: true });
    fs.writeFileSync(path.join(mainDir, ".git/info/attributes"), "shared.txt merge=custom\n");
    await git(["config", "merge.custom.driver", `${driverScript} %O %A %B`], mainDir);
    const drv1 = await bbJson(["wt", "conflicts"], { cwd: wtA, env: wrapEnv });
    assert.equal(drv1.status, 0, drv1.stderr);
    assert.equal(drv1.data.pairs[0].status, "clean");
    assert.equal(drv1.data.pairs[0].cached, false);
    // Flip driver to fail without touching any snapshot or Git config -> must immediately report conflict.
    fs.writeFileSync(driverScript, "#!/usr/bin/env bash\nexit 1\n", { mode: 0o755 });
    const drv2 = await bbJson(["wt", "conflicts"], { cwd: wtA, env: wrapEnv });
    assert.equal(drv2.status, 0, drv2.stderr);
    assert.equal(drv2.data.pairs[0].status, "conflict");
    assert.equal(drv2.data.pairs[0].cached, false);
    await git(["config", "--unset", "merge.custom.driver"], mainDir);
    fs.unlinkSync(path.join(mainDir, ".git/info/attributes"));

    // 4. Fail ONLY the first pair's merge-tree while a second overlapping pair succeeds in the same scan.
    const wtC = (await bbJson(["wt", "add", "--no-open", "feat/c"], { cwd: mainDir, env })).data.path;
    fs.writeFileSync(path.join(wtC, "shared.txt"), "side-c\n");
    fs.writeFileSync(failOnceFlag, "1");
    const partial = await bbJson(["wt", "conflicts"], { cwd: wtC, env: wrapEnv });
    assert.equal(partial.status, 0, partial.stderr);
    const unknownOne = partial.data.pairs.find((p) => p.status === "unknown");
    const healthyOne = partial.data.pairs.find((p) => p.status === "conflict");
    assert.ok(unknownOne, "expected failed pair to be unknown");
    assert.match(unknownOne.reason, /simulated single-pair failure/);
    assert.ok(healthyOne, "expected subsequent healthy pair to still be predicted");

    // 5. Selecting a prunable worktree explicitly returns prunable_worktree error code.
    const staleWt = (await bbJson(["wt", "add", "--no-open", "feat/stale"], { cwd: mainDir, env })).data.path;
    fs.rmSync(staleWt, { recursive: true, force: true });
    const staleRes = await bbJson(["wt", "conflicts", "feat/stale"], { cwd: mainDir, env });
    assert.notEqual(staleRes.status, 0);
    assert.equal(staleRes.data.code, "prunable_worktree");

    // 6. GIT_INDEX_FILE alternate index is respected when taking snapshots.
    const altRoot = path.join(root, "alt-idx-repo");
    fs.mkdirSync(altRoot);
    await git(["init", "-b", "main"], altRoot);
    fs.writeFileSync(path.join(altRoot, "base.txt"), "v0\n");
    await git(["add", "base.txt"], altRoot);
    await git(["commit", "-m", "init"], altRoot);
    const altWt = path.join(root, "alt-wt");
    await git(["worktree", "add", "-b", "alt-branch", altWt], altRoot);
    fs.writeFileSync(path.join(altWt, "alt_added.txt"), "from-wt\n");
    await git(["add", "alt_added.txt"], altWt);
    await git(["commit", "-m", "commit alt_added"], altWt);
    // Stage conflicting alt_added.txt ONLY into an alternate GIT_INDEX_FILE for altRoot.
    const altIndex = path.join(root, "custom.index");
    fs.copyFileSync(path.join(altRoot, ".git/index"), altIndex);
    fs.writeFileSync(path.join(altRoot, "alt_added.txt"), "from-main-alt-index\n");
    const addAlt = await run("git", ["add", "alt_added.txt"], {
      cwd: altRoot,
      env: { ...env, GIT_INDEX_FILE: altIndex },
    });
    assert.equal(addAlt.status, 0, addAlt.stderr);
    const altRes = await bbJson(["wt", "conflicts"], {
      cwd: altRoot,
      env: { ...env, GIT_INDEX_FILE: altIndex },
    });
    assert.equal(altRes.status, 0, altRes.stderr);
    assert.equal(altRes.data.pairs.length, 1);
    assert.equal(altRes.data.pairs[0].status, "conflict");
    assert.deepEqual(altRes.data.pairs[0].paths, [{ path: "alt_added.txt", status: "conflict" }]);

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });

  test("conflicts reports missing history, unmerged indexes, and unsupported merge-tree as unknown, and prioritizes selected worktree", async (t) => {
    const { root, home, mainDir, env, git } = await initFixture(t, "conflicts-edge");

    fs.writeFileSync(path.join(mainDir, "shared.txt"), "one\ntwo\nthree\n");
    await git(["add", "shared.txt"]);
    await git(["commit", "-m", "c1"]);

    // Prepare a remote with two diverging branches for a shallow-history test later.
    const wtA = (await bbJson(["wt", "add", "--no-open", "feat/a"], { cwd: mainDir, env })).data.path;
    const wtB = (await bbJson(["wt", "add", "--no-open", "feat/b"], { cwd: mainDir, env })).data.path;
    const wtOrphan = path.join(root, "wt-orphan");
    await git(["worktree", "add", "--orphan", "-b", "orphan/x", wtOrphan]);
    fs.writeFileSync(path.join(wtOrphan, "only.txt"), "orphan\n");
    await git(["add", "only.txt"], wtOrphan);
    await git(["commit", "-m", "orphan commit"], wtOrphan);

    fs.writeFileSync(path.join(wtA, "shared.txt"), "A\ntwo\nthree\n");
    fs.writeFileSync(path.join(wtB, "shared.txt"), "B\ntwo\nthree\n");

    // 1. Unsupported git merge-tree --write-tree -> reported as unknown and NOT cached.
    const bin = path.join(root, "old-git-bin");
    fs.mkdirSync(bin);
    const realGit = (await run("which", ["git"], { cwd: root, env })).stdout.trim();
    fs.writeFileSync(
      path.join(bin, "git"),
      `#!/usr/bin/env bash
for arg in "$@"; do
  if [ "$arg" = "merge-tree" ]; then
    echo "error: unknown option 'write-tree'" >&2
    exit 129
  fi
done
exec "${realGit}" "$@"
`,
      { mode: 0o755 },
    );

    const unsup = await bbJson(["wt", "conflicts", "feat/b"], {
      cwd: mainDir,
      env: { ...env, PATH: `${bin}:${env.PATH}` },
    });
    assert.equal(unsup.status, 0, unsup.stderr);
    // Selected target feat/b is ordered first.
    assert.equal(unsup.data.worktrees[0].branch, "feat/b");
    assert.equal(unsup.data.pairs[0].left.branch, "feat/b");
    const abUnsup = unsup.data.pairs.find((p) => p.left.branch === "feat/b" && p.right.branch === "feat/a");
    assert.equal(abUnsup.status, "unknown");
    assert.match(abUnsup.reason, /unsupported merge simulation/i);
    assert.deepEqual(abUnsup.paths, [{ path: "shared.txt", status: "unknown" }]);

    // Re-running with real git succeeds (unknown was not cached).
    const normal = await bbJson(["wt", "conflicts", "feat/b"], { cwd: mainDir, env });
    assert.equal(normal.status, 0, normal.stderr);
    const abNormal = normal.data.pairs.find((p) => p.left.branch === "feat/b" && p.right.branch === "feat/a");
    assert.equal(abNormal.status, "conflict");
    assert.equal(abNormal.cached, false);

    // Orphan pairs are unknown due to missing merge base.
    const orphanPair = normal.data.pairs.find((p) => p.left.branch === "feat/b" && p.right.branch === "orphan/x");
    assert.equal(orphanPair.status, "unknown");
    assert.match(orphanPair.reason, /missing merge base/);

    // 2. Unmerged index conflict in a worktree -> reported as unknown without failing the command.
    const wtConflictIdx = (await bbJson(["wt", "add", "--no-open", "feat/idx-conflict"], { cwd: mainDir, env })).data
      .path;
    fs.writeFileSync(path.join(wtConflictIdx, "shared.txt"), "branch-merge-1\ntwo\nthree\n");
    await git(["add", "shared.txt"], wtConflictIdx);
    await git(["commit", "-m", "branch edit"], wtConflictIdx);
    fs.writeFileSync(path.join(mainDir, "shared.txt"), "main-merge-1\ntwo\nthree\n");
    await git(["add", "shared.txt"], mainDir);
    await git(["commit", "-m", "main edit"], mainDir);
    const badMerge = await run("git", ["merge", "main"], { cwd: wtConflictIdx, env });
    assert.notEqual(badMerge.status, 0);

    const withUnmerged = await bbJson(["wt", "conflicts"], { cwd: wtConflictIdx, env });
    assert.equal(withUnmerged.status, 0, withUnmerged.stderr);
    assert.equal(withUnmerged.data.pairs[0].status, "unknown");
    assert.match(withUnmerged.data.pairs[0].reason, /unresolved index conflicts/);

    // 3. Shallow clone missing common ancestor -> unknown with shallow history reason.
    const origin = path.join(root, "shallow-origin");
    fs.mkdirSync(origin);
    await git(["init", "-b", "main"], origin);
    fs.writeFileSync(path.join(origin, "f.txt"), "v0\n");
    await git(["add", "f.txt"], origin);
    await git(["commit", "-m", "root"], origin);
    await git(["checkout", "-b", "side"], origin);
    fs.writeFileSync(path.join(origin, "f.txt"), "side-1\n");
    await git(["add", "f.txt"], origin);
    await git(["commit", "-m", "side-1"], origin);
    fs.writeFileSync(path.join(origin, "f.txt"), "side-2\n");
    await git(["add", "f.txt"], origin);
    await git(["commit", "-m", "side-2"], origin);
    await git(["checkout", "main"], origin);
    fs.writeFileSync(path.join(origin, "f.txt"), "main-1\n");
    await git(["add", "f.txt"], origin);
    await git(["commit", "-m", "main-1"], origin);
    fs.writeFileSync(path.join(origin, "f.txt"), "main-2\n");
    await git(["add", "f.txt"], origin);
    await git(["commit", "-m", "main-2"], origin);

    const shallowRepo = path.join(root, "shallow-clone");
    await git(["clone", "--depth=1", `file://${origin}`, shallowRepo], root);
    await git(["fetch", "--depth=1", "origin", "side:refs/heads/side"], shallowRepo);
    const shallowWt = path.join(root, "shallow-side");
    await git(["worktree", "add", shallowWt, "side"], shallowRepo);

    const shallowRes = await bbJson(["wt", "conflicts"], { cwd: shallowRepo, env });
    assert.equal(shallowRes.status, 0, shallowRes.stderr);
    assert.equal(shallowRes.data.pairs.length, 1);
    assert.equal(shallowRes.data.pairs[0].status, "unknown");
    assert.match(shallowRes.data.pairs[0].reason, /shallow history/);

    // Must not create the review SQLite database.
    assert.equal(fs.existsSync(path.join(home, "should-not-be-created.sqlite")), false);
  });
});
