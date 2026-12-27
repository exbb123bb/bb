import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { chmod, cp, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import { GIT_ENV } from "./git-fixture.js";

const BB = fileURLToPath(new URL("../target/debug/bb", import.meta.url));
const BB_DIR = path.dirname(BB);
const WORKTREE_GITCONFIG = fileURLToPath(new URL("gitconfig-worktree", import.meta.url));

function makeEnv(home, extra = {}) {
  const env = {
    ...process.env,
    ...GIT_ENV,
    GIT_CONFIG_GLOBAL: WORKTREE_GITCONFIG,
    GIT_CONFIG_NOSYSTEM: "1",
    HOME: home,
    PATH: `${BB_DIR}:${process.env.PATH}`,
    BB_DB: path.join(home, "should-not-be-created.sqlite"),
    ...extra,
  };
  delete env.BB_ADR_DIR;
  delete env.BB_RUNNER;
  delete env.BB_FIX_RUNNER;
  Object.assign(env, extra);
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

async function bbJson(args, opts) {
  const res = await run(BB, [...args, "--json"], opts);
  const data = res.stdout.trim() ? JSON.parse(res.stdout) : null;
  return { ...res, data };
}

let templateDir;
const tempDirs = [];

describe("bb adr", { concurrency: os.availableParallelism() }, () => {
  before(async () => {
    templateDir = fs.realpathSync(await mkdtemp(path.join(os.tmpdir(), "bb-adr-tpl-")));
    const mainDir = path.join(templateDir, "repo");
    await mkdir(mainDir, { recursive: true });
    const env = makeEnv(templateDir);
    assert.equal((await run("git", ["init", "-b", "main"], { cwd: mainDir, env })).status, 0);
    await writeFile(path.join(mainDir, "README.md"), "# demo\n");
    assert.equal((await run("git", ["add", "README.md"], { cwd: mainDir, env })).status, 0);
    assert.equal((await run("git", ["commit", "-m", "initial"], { cwd: mainDir, env })).status, 0);
  });

  after(async () => {
    await Promise.all([
      templateDir && rm(templateDir, { recursive: true, force: true }),
      ...tempDirs.map((dir) => rm(dir, { recursive: true, force: true })),
    ]);
  });

  async function initRepo() {
    const dir = fs.realpathSync(await mkdtemp(path.join(os.tmpdir(), "bb-adr-")));
    tempDirs.push(dir);
    const repo = path.join(dir, "repo");
    await cp(path.join(templateDir, "repo"), repo, { recursive: true });
    return { home: dir, repo, env: makeEnv(dir) };
  }

  test("lifecycle: init, new, list, show, status cascade, and no SQLite side effects", async () => {
    const { repo, env } = await initRepo();

    const init1 = await bbJson(["adr", "init"], { cwd: repo, env });
    assert.equal(init1.status, 0, init1.stderr);
    assert.equal(init1.data.dir, "docs/adr");
    assert.equal(init1.data.created, true);
    assert.match(init1.data.agentsSnippet, /bb adr match/);

    const init2 = await bbJson(["adr", "init"], { cwd: repo, env });
    assert.equal(init2.status, 0);
    assert.equal(init2.data.created, false);

    const first = await bbJson(
      [
        "adr",
        "new",
        "Use SQLite for Local Cache",
        "--date",
        "2026-01-10",
        "--scope",
        "src/cache/**",
        "--tag",
        "storage",
        "--author",
        "agent:claude-code",
      ],
      { cwd: repo, env },
    );
    assert.equal(first.status, 0, first.stderr);
    assert.equal(first.data.id, "20260110-use-sqlite-for-local-cache");
    assert.equal(first.data.status, "proposed");
    assert.equal(first.data.path, "docs/adr/20260110-use-sqlite-for-local-cache.md");

    // Duplicate ID on same date & title is rejected with adr_exists
    const dup = await bbJson(["adr", "new", "Use SQLite for Local Cache", "--date", "2026-01-10"], { cwd: repo, env });
    assert.notEqual(dup.status, 0);
    assert.equal(dup.data.code, "adr_exists");

    // Default list only returns accepted ADRs
    const listDefault = await bbJson(["adr", "list"], { cwd: repo, env });
    assert.equal(listDefault.status, 0);
    assert.equal(listDefault.data.adrs.length, 0);

    const listAll = await bbJson(["adr", "list", "--all", "--tag", "storage"], { cwd: repo, env });
    assert.equal(listAll.data.adrs.length, 1);

    // Accept the first ADR
    const acc1 = await bbJson(["adr", "status", "use-sqlite", "accepted"], { cwd: repo, env });
    assert.equal(acc1.status, 0, acc1.stderr);
    assert.equal(acc1.data.status, "accepted");

    // Create a superseding ADR and accept it -> automatically marks first as superseded
    const second = await bbJson(
      [
        "adr",
        "new",
        "Switch Cache to Redis",
        "--date",
        "2026-02-15",
        "--scope",
        "src/cache/**",
        "--supersedes",
        "20260110",
      ],
      { cwd: repo, env },
    );
    assert.equal(second.status, 0, second.stderr);
    assert.deepEqual(second.data.supersedes, ["20260110-use-sqlite-for-local-cache"]);

    const acc2 = await bbJson(["adr", "status", second.data.id, "accepted"], { cwd: repo, env });
    assert.equal(acc2.status, 0, acc2.stderr);
    assert.deepEqual(acc2.data.superseded, ["20260110-use-sqlite-for-local-cache"]);

    // Show resolves unique substring and computes supersededBy dynamically
    const showOld = await bbJson(["adr", "show", "sqlite"], { cwd: repo, env });
    assert.equal(showOld.status, 0);
    assert.equal(showOld.data.status, "superseded");
    assert.deepEqual(showOld.data.supersededBy, ["20260215-switch-cache-to-redis"]);

    // Ambiguous ID returns ambiguous_adr_id
    const ambig = await bbJson(["adr", "show", "cache"], { cwd: repo, env });
    assert.notEqual(ambig.status, 0);
    assert.equal(ambig.data.code, "ambiguous_adr_id");

    // bb adr never creates or opens BB_DB
    assert.equal(fs.existsSync(env.BB_DB), false);
  });

  test("match filters accepted ADRs by scope globs, repo-wide defaults, and --diff", async () => {
    const { repo, env } = await initRepo();
    await mkdir(path.join(repo, "docs/adr"), { recursive: true });
    await mkdir(path.join(repo, "src/api"), { recursive: true });
    await mkdir(path.join(repo, "src/ui"), { recursive: true });

    await writeFile(
      path.join(repo, "docs/adr/20260101-global.md"),
      "---\nstatus: accepted\ndate: 2026-01-01\n---\n\n# Global Rule\n\n## Context\nCtx\n\n## Decision\nAlways log structured JSON.\n\n## Rejected Alternatives\nPlain text logs.\n",
    );
    await writeFile(
      path.join(repo, "docs/adr/20260102-api-only.md"),
      "---\nstatus: accepted\ndate: 2026-01-02\nscope: [src/api/**]\n---\n\n# API Rule\n\n## Context\nCtx\n\n## Decision\nValidate all payloads with Zod.\n\n## Rejected Alternatives\nManual checks.\n",
    );
    await writeFile(
      path.join(repo, "docs/adr/20260103-draft.md"),
      "---\nstatus: proposed\ndate: 2026-01-03\nscope: [src/api/**]\n---\n\n# Draft Rule\n\n## Context\nCtx\n\n## Decision\nDraft only.\n\n## Rejected Alternatives\nNone.\n",
    );

    const uiMatch = await bbJson(["adr", "match", "src/ui/app.tsx"], { cwd: repo, env });
    assert.equal(uiMatch.status, 0, uiMatch.stderr);
    assert.deepEqual(
      uiMatch.data.adrs.map((a) => a.id),
      ["20260101-global"],
    );

    const apiMatch = await bbJson(["adr", "match", "src/api/users.ts", "--full"], {
      cwd: repo,
      env,
    });
    assert.equal(apiMatch.status, 0);
    assert.deepEqual(
      apiMatch.data.adrs.map((a) => a.id),
      ["20260101-global", "20260102-api-only"],
    );
    assert.match(apiMatch.data.adrs[1].body, /Validate all payloads with Zod/);

    // Track a change in src/api/users.ts and query with --diff --mode uncommitted
    await writeFile(path.join(repo, "src/api/users.ts"), "export const a = 1;\n");
    assert.equal((await run("git", ["add", "src/api/users.ts"], { cwd: repo, env })).status, 0);
    assert.equal((await run("git", ["commit", "-m", "add api"], { cwd: repo, env })).status, 0);
    await writeFile(path.join(repo, "src/api/users.ts"), "export const a = 2;\n");

    const diffMatch = await bbJson(["adr", "match", "--diff", "--mode", "uncommitted"], {
      cwd: repo,
      env,
    });
    assert.equal(diffMatch.status, 0, diffMatch.stderr);
    assert.deepEqual(diffMatch.data.paths, ["src/api/users.ts"]);
    assert.deepEqual(
      diffMatch.data.adrs.map((a) => a.id),
      ["20260101-global", "20260102-api-only"],
    );
  });

  test("check enforces schema integrity and executable rules (forbid, require, forbid-path)", async () => {
    const { repo, env } = await initRepo();
    await mkdir(path.join(repo, "docs/adr"), { recursive: true });
    await mkdir(path.join(repo, "src/api"), { recursive: true });
    await mkdir(path.join(repo, "src/repositories"), { recursive: true });
    await mkdir(path.join(repo, "src/legacy"), { recursive: true });

    await writeFile(
      path.join(repo, "docs/adr/20260301-db-access.md"),
      `---
status: accepted
date: 2026-03-01
scope:
  - src/**
rules:
  - forbid: "from ['\\"]@prisma/client['\\"]"
    paths: [src/api/**]
    exclude: [src/repositories/**]
    message: "Import DB helpers from src/repositories/"
  - require: "^// @validated$"
    paths: [src/api/**]
    message: "API files must declare // @validated"
  - forbid-path: "src/legacy/**"
    message: "Do not add files under src/legacy/"
---

# Repository Pattern

## Context
Keep ORM imports out of route handlers.

## Decision
Use repositories under src/repositories/.

## Rejected Alternatives
- Direct Prisma imports in handlers.
`,
    );

    await writeFile(path.join(repo, "src/api/users.ts"), "import { PrismaClient } from '@prisma/client';\n");
    await writeFile(path.join(repo, "src/repositories/users.ts"), "import { PrismaClient } from '@prisma/client';\n");
    await writeFile(path.join(repo, "src/legacy/old.ts"), "export const x = 1;\n");

    const schemaOnly = await bbJson(["adr", "check", "--schema-only"], { cwd: repo, env });
    assert.equal(schemaOnly.status, 0, schemaOnly.stderr);
    assert.equal(schemaOnly.data.ok, true);
    assert.equal(schemaOnly.data.checkedFiles, 0);

    const full = await bbJson(["adr", "check"], { cwd: repo, env });
    assert.equal(full.status, 1);
    assert.equal(full.data.ok, false);
    assert.equal(full.data.schemaErrors.length, 0);
    assert.equal(full.data.ruleViolations.length, 3);
    assert.ok(
      full.data.ruleViolations.some((v) => v.file === "src/api/users.ts" && v.kind === "forbid" && v.line === 1),
    );
    assert.ok(full.data.ruleViolations.some((v) => v.file === "src/api/users.ts" && v.kind === "require"));
    assert.ok(full.data.ruleViolations.some((v) => v.file === "src/legacy/old.ts" && v.kind === "forbid-path"));

    // Fix violations -> check passes
    await writeFile(
      path.join(repo, "src/api/users.ts"),
      "// @validated\nimport { usersRepo } from '../repositories/users';\n",
    );
    await rm(path.join(repo, "src/legacy/old.ts"));

    const clean = await bbJson(["adr", "check"], { cwd: repo, env });
    assert.equal(clean.status, 0, clean.stderr);
    assert.equal(clean.data.ok, true);
  });

  test("BB_ADR_DIR, --dir precedence, and symlink rejection", async () => {
    const { repo, env } = await initRepo();
    const customEnv = { ...env, BB_ADR_DIR: "custom/decisions" };

    const initEnv = await bbJson(["adr", "init"], { cwd: repo, env: customEnv });
    assert.equal(initEnv.status, 0, initEnv.stderr);
    assert.equal(initEnv.data.dir, "custom/decisions");

    // --dir overrides BB_ADR_DIR
    const initFlag = await bbJson(["adr", "--dir", "override/adrs", "init"], {
      cwd: repo,
      env: customEnv,
    });
    assert.equal(initFlag.status, 0, initFlag.stderr);
    assert.equal(initFlag.data.dir, "override/adrs");

    // Refuses symlinked ADR directory
    await symlink(path.join(repo, "override/adrs"), path.join(repo, "linked-adrs"));
    const sym = await bbJson(["adr", "--dir", "linked-adrs", "list"], { cwd: repo, env });
    assert.notEqual(sym.status, 0);
    assert.equal(sym.data.code, "symlink_adr_dir");
  });

  test("bb review skips reviewer-adr without ADR dir and injects ADR context + violations when present", async () => {
    const { home, repo } = await initRepo();
    const binDir = path.join(home, "fake-bin");
    await mkdir(binDir, { recursive: true });
    const promptLog = path.join(home, "prompts.log");

    // Fake claude runner that records every prompt from stdin and returns empty findings
    const fakeClaude = path.join(binDir, "claude");
    await writeFile(
      fakeClaude,
      `#!/bin/bash
if [ "$1" = "--help" ]; then echo "usage"; exit 0; fi
cat >> "${promptLog}"
printf '\\n---PROMPT-END---\\n' >> "${promptLog}"
printf '{"type":"result","subtype":"success","session_id":"s1","structured_output":{"comments":[]},"usage":{"input_tokens":10,"output_tokens":2}}\\n'
`,
    );
    await chmod(fakeClaude, 0o755);

    // Install two repo-local reviewers: reviewer-adr and reviewer-demo
    const agentsDir = path.join(repo, ".claude/agents");
    await mkdir(agentsDir, { recursive: true });
    await writeFile(
      path.join(agentsDir, "reviewer-adr.md"),
      "---\nname: reviewer-adr\nai-review: reviewer\nfinding-sections: Decision, Conflict\n---\nCheck ADRs.\n",
    );
    await writeFile(
      path.join(agentsDir, "reviewer-demo.md"),
      "---\nname: reviewer-demo\nai-review: reviewer\nfinding-sections: Problem\n---\nDemo reviewer.\n",
    );

    await mkdir(path.join(repo, "src"), { recursive: true });
    await writeFile(path.join(repo, "src/app.ts"), "export const v = 1;\n");
    const env = makeEnv(home, {
      PATH: `${binDir}:${BB_DIR}:${process.env.PATH}`,
      BB_DB: path.join(home, "reviews.sqlite"),
      BB_RUNNER: "claude",
    });
    assert.equal((await run("git", ["add", "src/app.ts"], { cwd: repo, env })).status, 0);
    assert.equal((await run("git", ["commit", "-m", "add app"], { cwd: repo, env })).status, 0);
    await writeFile(path.join(repo, "src/app.ts"), "export const v = eval('2');\n");

    // 1. Without docs/adr/, running reviewer-adr alone skips spawning the provider completely
    const skipRes = await bbJson(["review", "run", "reviewer-adr", "--mode", "uncommitted"], {
      cwd: repo,
      env,
    });
    assert.equal(skipRes.status, 0, skipRes.stderr);
    assert.equal(fs.existsSync(promptLog), false);

    // 2. Add an accepted ADR with a forbid rule -> review injects ADR summary + violation and runs reviewer-adr
    await mkdir(path.join(repo, "docs/adr"), { recursive: true });
    await writeFile(
      path.join(repo, "docs/adr/20260401-no-eval.md"),
      `---
status: accepted
date: 2026-04-01
scope: [src/**]
rules:
  - forbid: "eval\\\\("
    message: "Never use eval()"
---

# Forbid eval

## Context
Security risk.

## Decision
Never call eval() in src/.

## Rejected Alternatives
- Allowing eval with sanitization.
`,
    );

    const runRes = await bbJson(
      ["review", "run", "reviewer-adr", "reviewer-demo", "--mode", "uncommitted", "--force"],
      { cwd: repo, env },
    );
    assert.equal(runRes.status, 0, runRes.stderr);

    const prompts = await readFile(promptLog, "utf8");
    assert.match(prompts, /Applicable accepted ADRs/);
    assert.match(prompts, /20260401-no-eval/);
    assert.match(prompts, /Never call eval\(\) in src\//);
    assert.match(prompts, /Deterministic ADR rule violations on changed files/);
    assert.match(prompts, /src\/app\.ts:1: Never use eval\(\)/);
  });
});
