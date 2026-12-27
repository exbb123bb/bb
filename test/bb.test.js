import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { availableParallelism, tmpdir } from "node:os";
import { cp, mkdir, mkdtemp, writeFile, rm, readFile, copyFile, realpath } from "node:fs/promises";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { GIT_ENV } from "./git-fixture.js";

const cli = fileURLToPath(new URL("../target/debug/bb", import.meta.url));
const run = promisify(execFile);

const keyOf = (data, reviewer) => data.findings.find((i) => i.reviewer === reviewer).key;

const FAKE_ACP_CJS = `const fs = require("fs");
let next = 0;
const warmup = (input) => input.startsWith("Build a concise factual map");
const role = (input) => (input.startsWith("two") ? "two" : "one");
const prevId = (input) => {
  const line = input.split("\\n").find((l) => l.startsWith("Previous findings: "));
  if (!line) return null;
  try { return JSON.parse(line.slice("Previous findings: ".length))[0]?.id ?? null; } catch { return null; }
};
const response = (input) =>
  warmup(input)
    ? { summary: "map" }
    : { comments: [{ id: prevId(input), title: process.env.TITLE || role(input), kind: "bug", severity: "major", file: "example.js", line: 1, sections: { cause: "a", effect: "b" }, suggestion: null }] };
const record = (entry) => fs.appendFileSync(process.env.RUN_LOG, JSON.stringify(entry) + "\\n");
const send = (message) => console.log(JSON.stringify({ jsonrpc: "2.0", ...message }));
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  let result = {};
  if (method === "initialize") result = { agentCapabilities: { sessionCapabilities: { fork: {} } } };
  if (method === "session/new" || method === "session/fork" || method === "session/resume") {
    const sessionId = method === "session/resume" ? params.sessionId : "agy-" + ++next;
    result = { sessionId };
    record({ method, sessionId, parent: params.sessionId });
  }
  if (method === "session/prompt") {
    const input = params.prompt[0].text;
    const patches = JSON.parse(input.split("\\n").find((l) => l.startsWith("comparison numbered patches")).split(": ")[1]);
    if (!fs.readFileSync(patches[0].file, "utf8").includes("+1 | const x=1")) process.exit(2);
    send({ method: "session/update", params: { sessionId: params.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: JSON.stringify(response(input)) } } } });
    result = { stopReason: "end_turn", usage: { inputTokens: 20, cachedReadTokens: 5, outputTokens: 4 } };
  }
  if (id !== undefined) send({ id, result });
});
`;

function fakeRunnerScript(runner) {
  return `#!/bin/bash
trap 'kill $sleep_pid 2>/dev/null; exit 143' TERM INT

json_escape() {
  esc_out="$1"
  esc_out="\${esc_out//\\\\/\\\\\\\\}"
  esc_out="\${esc_out//\\"/\\\\\\"}"
}

if [ -n "$ARGV_PATH" ]; then
  {
    printf '['
    sep=''
    for a in "$@"; do
      s="$a"
      s="\${s//\\\\/\\\\\\\\}"
      s="\${s//\\"/\\\\\\"}"
      s="\${s//$'\\n'/\\\\n}"
      s="\${s//$'\\r'/\\\\r}"
      s="\${s//$'\\t'/\\\\t}"
      printf '%s"%s"' "$sep" "$s"
      sep=','
    done
    printf ']'
  } > "$ARGV_PATH"
fi

last_arg=''
prev_arg=''
has_help=0
has_acp=0
has_fork=0
has_resume=0
has_fork_session=0
resume_flag_val=''
next_is_resume=0
for a in "$@"; do
  if [ "$next_is_resume" = 1 ]; then
    resume_flag_val="$a"
    next_is_resume=0
  fi
  case "$a" in
    --help) has_help=1 ;;
    acp) has_acp=1 ;;
    fork) has_fork=1 ;;
    resume) has_resume=1 ;;
    --fork-session) has_fork_session=1 ;;
    --resume) next_is_resume=1 ;;
  esac
  prev_arg="$last_arg"
  last_arg="$a"
done

case "$last_arg" in
  "Address the following"*)
    if [ -n "$INTERACTIVE_PID_PATH" ]; then
      printf '%s' "$$" > "$INTERACTIVE_PID_PATH"
      exec sleep 5
    fi
    if [ -n "$DECIDE_CLI" ] && [ -n "$DECIDE_KEY" ]; then
      "$DECIDE_CLI" findings update "$DECIDE_KEY" --mark fixed >/dev/null
    fi
    if [ -n "$FAIL" ]; then exit 1; fi
    exit 0
    ;;
esac

if [ "$has_help" = 1 ]; then
  if [ -n "$RUN_LOG" ]; then printf '%s\\n' '--output-schema --fork-session'; fi
  exit 0
fi

if [ "$has_acp" = 1 ]; then
  if [ "$FAIL" = "acp" ]; then exit 1; fi
  if [ -z "$RUN_LOG" ]; then exit 0; fi
  exec node "\${0%/*}/fake-acp.cjs" "$@"
fi

wait_ms() {
  ms="$1"
  if [ -n "$ms" ] && [ "$ms" != "0" ]; then
    secs=$((ms / 1000)).$(printf '%03d' $((ms % 1000)))
    sleep "$secs" </dev/null >/dev/null 2>&1 &
    sleep_pid=$!
    wait "$sleep_pid"
  fi
}

IFS= read -r -d '' input || true

case "$input" in
  *"Address the following"*)
    if [ "$FAIL" = "exit" ]; then
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      exit 1
    fi
    if [ -n "$RELEASE_PATH" ]; then
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      n=0
      while [ ! -e "$RELEASE_PATH" ]; do
        sleep 0.01 </dev/null >/dev/null 2>&1 &
        sleep_pid=$!
        wait "$sleep_pid"
        n=$((n + 1))
        if [ "$n" -ge 3000 ]; then exit 2; fi
      done
    elif [ -n "$WAIT" ] && [ "$WAIT" != "0" ]; then
      secs=$((WAIT / 1000)).$(printf '%03d' $((WAIT % 1000)))
      sleep "$secs" </dev/null >/dev/null 2>&1 &
      sleep_pid=$!
      if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi
      wait "$sleep_pid"
    elif [ -n "$PROMPT_PATH" ]; then
      printf '%s' "$input" > "$PROMPT_PATH"
    fi
    case "${runner}" in
      claude) printf '{"structured_output":%s}\\n' "$REPORT" ;;
      agy) printf '{"event":"result","result":{"status":"SUCCESS","structured_output":%s}}\\n' "$REPORT" ;;
      codex) printf '%s\\n' "$REPORT" ;;
    esac
    exit 0
    ;;
esac

is_warmup=0
case "$input" in
  "Build a concise factual map"*) is_warmup=1 ;;
esac

role="one"
case "$input" in
  two*) role="two" ;;
esac

prev_id="null"
case "$input" in
  *"Previous findings: "*)
    pf="\${input#*Previous findings: }"
    if [[ "$pf" =~ id\\\\?\\"?:\\\\?\\"([0-9a-f]{8}) ]]; then
      prev_id="\\"\${BASH_REMATCH[1]}\\""
    fi
    ;;
esac

make_response() {
  if [ "$is_warmup" = 1 ]; then
    resp_out='{"summary":"map"}'
  else
    json_escape "\${TITLE:-$1}"
    resp_out='{"comments":[{"id":'"$prev_id"',"title":"'"$esc_out"'","kind":"bug","severity":"major","file":"example.js","line":1,"sections":{"cause":"a","effect":"b"},"suggestion":null}]}'
  fi
}

if [ -n "$RUN_LOG" ]; then
  case "$input" in
    *"bb diff --base"*) ;;
    *) exit 2 ;;
  esac
  case "$input" in
    *"+1 | const x=1"*) exit 2 ;;
  esac
  if [ "$has_fork" = 1 ] || [ "$has_resume" = 1 ]; then
    parent="$prev_arg"
  else
    parent="$resume_flag_val"
  fi
  if [ "$is_warmup" = 1 ]; then
    sid="parent"
    method="warm"
  else
    sid="$role-$$"
    if [ "$has_fork" = 1 ] || [ "$has_fork_session" = 1 ]; then
      method="fork"
    elif [ "$has_resume" = 1 ]; then
      method="resume"
    else
      method="cold"
    fi
  fi
  if [ -n "$parent" ]; then
    json_escape "$parent"
    printf '{"method":"%s","sessionId":"%s","parent":"%s"}\\n' "$method" "$sid" "$esc_out" >> "$RUN_LOG"
  else
    printf '{"method":"%s","sessionId":"%s"}\\n' "$method" "$sid" >> "$RUN_LOG"
  fi
  if [ "$is_warmup" = 1 ] && [ "$FAIL" = "warm" ]; then exit 3; fi
  if [ "$has_fork" = 1 ] && [ "$role" = "two" ] && [ "$FAIL" = "fork" ]; then exit 3; fi
  make_response "$role"
  if [ "${runner}" = "claude" ]; then
    printf '{"session_id":"%s","structured_output":%s,"usage":{"input_tokens":15,"cache_read_input_tokens":5,"output_tokens":4}}\\n' "$sid" "$resp_out"
  else
    json_escape "$resp_out"
    printf '{"type":"thread.started","thread_id":"%s"}\\n{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\\n{"type":"turn.completed","usage":{"input_tokens":20,"cached_input_tokens":5,"output_tokens":4}}\\n' "$sid" "$esc_out"
  fi
  exit 0
fi

name="one"
case "$input" in
  *two*) name="two" ;;
esac
case "$input" in
  *example.js*) ;;
  *) exit 2 ;;
esac
case "$input" in
  *"+1 | const x=1"*) exit 2 ;;
esac
if [ "$FAIL" = "usage" ]; then printf '%s\\n' "$PROVIDER_ERROR" >&2; exit 1; fi
if [ "$FAIL" = "auth" ]; then printf '{"result":"Login expired"}\\n'; exit 1; fi
if [ "$FAIL" = "distinct" ]; then printf '%s failed\\n' "$name" >&2; exit 3; fi
if [ "$FAIL" = "signal" ]; then trap - TERM; kill -TERM "$$"; exit 143; fi
if [ "$FAIL" = "$name" ]; then exit 3; fi
if [ -n "$PROMPT_PATH" ]; then printf '%s' "$input" > "$PROMPT_PATH"; fi

make_response "$name"
if [ -n "$READY_PATH" ]; then
  printf '%s' "$$" > "$READY_PATH"
fi
if [ -n "$RELEASE_PATH" ]; then
  n=0
  while [ ! -e "$RELEASE_PATH" ]; do
    wait_ms 10
    n=$((n + 1))
    if [ "$n" -ge 3000 ]; then exit 2; fi
  done
else
  wait_ms "$WAIT"
fi
case "${runner}" in
  codex)
    json_escape "$resp_out"
    printf '{"type":"thread.started","thread_id":"cold-1"}\\n{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\\n{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":3}}\\n' "$esc_out"
    ;;
  claude)
    printf '{"structured_output":%s}\\n' "$resp_out"
    ;;
  agy)
    printf '{"event":"result","result":{"status":"SUCCESS","structured_output":%s}}\\n' "$resp_out"
    ;;
esac
`;
}

let suiteTmp;
let templateHome;
let templateBin;
let templateOneDb;
let templateOneData;
let templateAllDb;
let templateAllData;

describe("bb", { concurrency: availableParallelism() }, () => {
  before(async () => {
    suiteTmp = await realpath(await mkdtemp(join(tmpdir(), "bb-review-suite-")));
    templateHome = join(suiteTmp, "tpl-home");
    templateBin = join(suiteTmp, "tpl-bin");
    const cwd = join(templateHome, "repo");
    const dir = join(templateHome, ".codex/agents");
    await Promise.all([mkdir(dir, { recursive: true }), mkdir(cwd, { recursive: true }), mkdir(templateBin)]);
    const env = {
      ...process.env,
      ...GIT_ENV,
      HOME: templateHome,
      PATH: `${templateHome}:${templateBin}:${process.env.PATH}`,
      BB_RUNNER: "codex",
    };
    delete env.BB_FIX_RUNNER;
    delete env.HC_TERMINAL_ID;
    delete env.REX_SESSION;
    delete env.REX_BLOCK;
    delete env.CLAUDECODE;
    delete env.CODEX_HOME;
    const git = (...args) => run("git", args, { cwd, env });
    await git("init", "-b", "main");
    await Promise.all([
      git("commit", "--allow-empty", "-m", "base").then(async () => {
        await writeFile(join(cwd, "example.js"), "const x=1\n");
        await git("add", "example.js");
      }),
      ...["one", "two", "excluded"].map((name) =>
        writeFile(
          join(dir, name + ".md"),
          [
            "---",
            "name: " + name,
            "ai-review: reviewer",
            "finding-sections: Cause, Effect",
            name === "excluded" ? "ignore-paths: **/*.js" : "",
            "---",
            name,
          ].join("\n"),
        ),
      ),
      writeFile(join(templateBin, "fake-acp.cjs"), FAKE_ACP_CJS),
      ...["claude", "agy", "codex"].map((runner) =>
        writeFile(join(templateBin, runner), fakeRunnerScript(runner), { mode: 0o755 }),
      ),
    ]);
    // Pre-seed real SQLite snapshots via actual `bb review run` so tests focused on
    // findings/fix/UI don't repeat identical initial review setup 20+ times.
    const seed = async (name, args) => {
      const dbPath = join(suiteTmp, `seed-${name}.sqlite`);
      const out = (await run(cli, ["--json", ...args], { cwd, env: { ...env, BB_DB: dbPath } })).stdout;
      const db = new DatabaseSync(dbPath);
      db.exec("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE");
      db.close();
      return { dbPath, data: JSON.parse(out) };
    };
    const [oneSeed, allSeed] = await Promise.all([
      seed("one", ["review", "run", "one"]),
      seed("all", ["review", "run"]),
    ]);
    templateOneDb = oneSeed.dbPath;
    templateOneData = oneSeed.data;
    templateAllDb = allSeed.dbPath;
    templateAllData = allSeed.data;
  });

  after(async () => {
    if (suiteTmp) await rm(suiteTmp, { recursive: true, force: true });
  });

  async function seedReviewed(cwd, dbPath, reviewed) {
    const srcDb = reviewed === "one" ? templateOneDb : templateAllDb;
    await Promise.all([rm(dbPath + "-wal", { force: true }), rm(dbPath + "-shm", { force: true })]);
    await copyFile(srcDb, dbPath);
    const db = new DatabaseSync(dbPath);
    db.prepare("UPDATE comparisons SET repo=?").run(cwd);
    db.close();
    return structuredClone(reviewed === "one" ? templateOneData : templateAllData);
  }

  async function waitForReviewJobs(dbPath, expected) {
    const want = [...expected].sort().join(",");
    const db = new DatabaseSync(dbPath);
    try {
      for (let i = 0; i < 400; i++) {
        const rows = db
          .prepare(
            "SELECT target_key AS reviewer FROM background_jobs WHERE kind='review' AND owns_slot=1 ORDER BY target_key",
          )
          .all();
        if (rows.map((r) => r.reviewer).join(",") === want) return;
        await delay(5);
      }
      assert.fail(`expected active background_jobs [${want}]`);
    } finally {
      db.close();
    }
  }

  async function fixture(_t, { reviewed } = {}) {
    const parent = await mkdtemp(join(suiteTmp, "case-"));
    const home = join(parent, "h");
    await cp(templateHome, home, { recursive: true });
    const cwd = join(home, "repo");
    const dbPath = join(home, "reviews.sqlite");
    const seeded = reviewed ? await seedReviewed(cwd, dbPath, reviewed) : null;
    const env = {
      ...process.env,
      ...GIT_ENV,
      HOME: home,
      PATH: `${home}:${templateBin}:${process.env.PATH}`,
      BB_DB: dbPath,
      BB_RUNNER: "codex",
    };
    delete env.BB_FIX_RUNNER;
    delete env.HC_TERMINAL_ID;
    delete env.REX_SESSION;
    delete env.REX_BLOCK;
    delete env.CLAUDECODE;
    delete env.CODEX_HOME;
    const git = (...args) => run("git", args, { cwd, env });
    const bb = async (...args) => JSON.parse((await run(cli, ["--json", ...args], { env, cwd })).stdout);
    return { bb, git, cwd, home, env, reviewed: seeded };
  }

  // Schedule longest tests first (LPT) so the 1.5s PTY test and 1s timeout test overlap with all fast tests.
  const uiEntry = process.env.BB_UI_TEST_BINARY || cli;
  const uiScript = fileURLToPath(new URL("./ui.py", import.meta.url));
  test("ui: review_notes_fix_settings", async (t) => {
    const { env, cwd } = await fixture(t, { reviewed: "one" });
    await run("python3", [uiScript, uiEntry, "review_notes_fix_settings"], { env, cwd, timeout: 15000 });
  });

  test("a headless fix deadline cancels the runner and releases the feedback for retry", async (t) => {
    const { bb, home, env, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    const marker = join(home, "runner-pid");
    const release = join(home, "release");
    await writeFile(
      join(home, "codex"),
      `#!/bin/sh
printf '%s' "$$" > ${JSON.stringify(marker)}
exec sleep 5 </dev/null >/dev/null 2>&1
`,
      { mode: 0o755 },
    );
    const fallback = setTimeout(() => writeFile(release, "go"), 5000);
    t.after(() => clearTimeout(fallback));
    await assert.rejects(
      bb("fix", "run", "--all", "--headless", "--runner", "codex", "--timeout", "1"),
      /codex timed out/,
    );
    await assert.rejects(readFile(release), { code: "ENOENT" });
    const pid = Number(await readFile(marker, "utf8"));
    assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
    assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
    env.REPORT = report([oneKey]);
    await bb("fix", "run", "--queued", "--headless", "--runner", "agy");
    assert.equal((await bb("findings", "list")).findings[0].mark, "fixed");
  });

  for (const scenario of [
    "stale_draft_and_herdr_fix",
    "worktrees_tab",
    "worktrees_dashboard",
    "changes_commit_and_lines",
    "detached_review_and_delete",
    "tabs_and_files",
    "settings_usage",
    "review_coverage",
  ]) {
    test(`ui: ${scenario}`, async (t) => {
      const { env, cwd } = await fixture(t, { reviewed: "one" });
      await run("python3", [uiScript, uiEntry, scenario], { env, cwd, timeout: 15000 });
    });
  }

  test("ui: cli guards reject non-interactive stdin and extra arguments", async (t) => {
    const { env, cwd } = await fixture(t);
    await assert.rejects(run(uiEntry, ["ui"], { env, cwd }), /interactive input/);
    await assert.rejects(run(uiEntry, ["ui", "extra"], { env, cwd }), /unexpected argument/);
  });

  test("all adapters share one inbox, assign 8-char hex IDs, respect exclusions and keep notes on rerun", async (t) => {
    const { bb, cwd, git, home } = await fixture(t);
    const saved = await bb("review", "run");
    assert.deepEqual(saved.findings.map((i) => i.reviewer).sort(), ["one", "two"]);
    for (const f of saved.findings) {
      assert.match(f.id, /^[0-9a-f]{8}$/);
      assert.equal(f.key, `${f.reviewer}/${f.id}`);
      assert.match(f.revision, /^[0-9a-f]{12}$/);
    }
    const oneKey = keyOf(saved, "one");
    await bb("findings", "update", oneKey, "--mark", "dismissed", "--note", "intentional");
    for (const runner of ["agy", "claude"]) {
      const r = await bb("review", "run", "one", "--runner", runner);
      assert.equal(r.findings.find((i) => i.key === oneKey).note, "intentional");
      assert.equal((await bb("findings", "list", "--open")).findings.length, 1);
    }
    await writeFile(join(cwd, "example.js"), "changed");
    assert.ok((await bb("findings", "list")).findings.every((f) => f.stale));
    await git("switch", "-c", "feature");
    const branchList = await bb("findings", "list");
    assert.equal(branchList.mode, "branch");
    assert.deepEqual(branchList.findings, []);
    await assert.rejects(readFile(join(home, ".local/state/bb/reviews.sqlite")), { code: "ENOENT" });
  });

  test("Last commit shows committed lines from the root and subsequent commits", async (t) => {
    const { git, cwd, env } = await fixture(t);
    const diff = () => run(cli, ["diff", "--mode", "last-commit"], { cwd, env });
    await git("commit", "--amend", "--no-edit");
    await writeFile(join(cwd, "example.js"), "const x=2\n");
    await git("add", "example.js");
    await writeFile(join(cwd, "example.js"), "const x=3\n");
    const root = (await diff()).stdout;
    assert.match(root, /\+1 \| const x=1/);
    assert.doesNotMatch(root, /const x=[23]/);
    await git("commit", "-m", "second");
    const second = (await diff()).stdout;
    assert.match(second, /-1 \| const x=1/);
    assert.match(second, /\+1 \| const x=2/);
    assert.doesNotMatch(second, /const x=3/);
  });

  test("Last commit requires the first parent at a shallow boundary", async (t) => {
    const { git, cwd, env, home } = await fixture(t);
    await git("commit", "-m", "second");
    const shallow = join(home, "shallow");
    await git("clone", "--depth=1", "file://" + cwd, shallow);
    await assert.rejects(
      run(cli, ["diff", "--mode", "last-commit"], { cwd: shallow, env }),
      /Fetch the last commit’s first parent/,
    );
  });

  test("finding decisions and freshness are independent across review modes", async (t) => {
    const { bb, git, cwd } = await fixture(t);
    await git("switch", "-c", "feature");
    await git("commit", "-m", "first change");
    await writeFile(join(cwd, "example.js"), "const x=2\n");
    const modes = ["uncommitted", "last-commit", "branch"];
    await Promise.all(modes.map((mode) => bb("review", "run", "one", "--mode", mode)));
    const lastInitial = (await bb("findings", "list", "--mode", "last-commit")).findings[0];
    await bb(
      "findings",
      "update",
      lastInitial.key,
      "--mode",
      "last-commit",
      "--mark",
      "queued",
      "--note",
      "Review the commit",
    );
    await writeFile(join(cwd, "example.js"), "const x=3\n");
    const finding = async (mode) => (await bb("findings", "list", "--mode", mode)).findings[0];
    const last = await finding("last-commit");
    assert.equal(last.key, lastInitial.key);
    assert.equal(last.mark, "queued");
    assert.equal(last.note, "Review the commit");
    assert.equal(last.stale, false);
    const modeArgs = ["--mode", "last-commit"];
    const claim = await bb("fix", "claim", `${last.key}@${last.revision}`, ...modeArgs);
    assert.equal(typeof claim.id, "string");
    assert.match(claim.prompt, /Review the commit/);
    assert.deepEqual(Object.keys(claim).sort(), ["id", "items", "prompt"]);
    await bb("fix", "finish", claim.id, "--cancel", ...modeArgs);
    for (const mode of ["uncommitted", "branch"]) {
      const other = await finding(mode);
      assert.equal(other.reviewer, "one");
      assert.equal(other.mark, "clear");
      assert.equal(other.stale, true);
    }
    await git("add", "example.js");
    await git("commit", "-m", "second change");
    const afterCommit = await finding("last-commit");
    assert.equal(afterCommit.stale, true);
    assert.equal(afterCommit.note, "Review the commit");
  });

  test("status projects every comparison and retains individual comparison errors", async (t) => {
    const { bb, git, cwd, env } = await fixture(t);
    const [initial, compact, { efforts }, topLevel, uncommittedList, lastCommitList] = await Promise.all([
      bb("status", "--files"),
      bb("status"),
      bb("config", "get", "--options"),
      git("rev-parse", "--show-toplevel"),
      bb("findings", "list", "--mode", "uncommitted"),
      bb("findings", "list", "--mode", "last-commit"),
    ]);
    assert.equal(compact.comparisons.uncommitted.fileCount, initial.comparisons.uncommitted.files.length);
    assert.equal(compact.comparisons.uncommitted.files, undefined);
    assert.ok(efforts.codex.includes("ultra"));
    assert.ok(!efforts.claude.includes("ultra"));
    assert.equal(initial.repo, topLevel.stdout.trim());
    assert.equal(initial.branch, "main");
    assert.equal(initial.defaultMode, "uncommitted");
    assert.match(initial.comparisons.branch.error, /On main: branch review is unavailable/);
    assert.deepEqual(initial.comparisons.uncommitted, uncommittedList);
    assert.deepEqual(initial.comparisons["last-commit"], lastCommitList);

    await git("switch", "-c", "feature");
    await git("commit", "-m", "first change");
    await writeFile(join(cwd, "example.js"), "const x=2\n");
    const reviewed = await bb("review", "run", "one", "--mode", "last-commit");
    assert.deepEqual(
      reviewed.reviewers.find((r) => r.name === "one"),
      {
        name: "one",
        displayName: "One",
        description: "",
        running: false,
        ran: true,
        stale: false,
      },
    );
    const [finding] = reviewed.findings;
    assert.deepEqual(finding, {
      reviewer: "one",
      id: finding.id,
      key: `one/${finding.id}`,
      file: "example.js",
      line: 1,
      severity: "major",
      kind: "bug",
      title: "one",
      sections: { cause: "a", effect: "b" },
      suggestion: null,
      mark: "clear",
      note: "",
      revision: finding.revision,
      stale: false,
    });
    const [status, branchComp, lastComp, uncommComp, reviewersText, findingsText] = await Promise.all([
      bb("status", "--files"),
      bb("findings", "list", "--mode", "branch"),
      bb("findings", "list", "--mode", "last-commit"),
      bb("findings", "list", "--mode", "uncommitted"),
      run(cli, ["review", "reviewers", "--mode", "last-commit"], { cwd, env }),
      run(cli, ["findings", "list", "--mode", "last-commit"], { cwd, env }),
    ]);
    assert.equal(status.branch, "feature");
    assert.equal(status.defaultMode, "branch");
    assert.deepEqual(Object.keys(status.comparisons).sort(), ["branch", "last-commit", "uncommitted"]);
    const expectedByMode = { branch: branchComp, "last-commit": lastComp, uncommitted: uncommComp };
    for (const [mode, comparison] of Object.entries(status.comparisons)) {
      assert.equal(comparison.mode, mode);
      assert.deepEqual(comparison, expectedByMode[mode]);
    }
    assert.deepEqual(status.comparisons["last-commit"].findings, reviewed.findings);
    assert.deepEqual(status.comparisons["last-commit"].usage, reviewed.usage);
    assert.deepEqual(status.comparisons.uncommitted.findings, []);
    assert.match(reviewersText.stdout, /^one {2}current {2}/m);
    assert.match(findingsText.stdout, /^last-commit · 1 findings$/m);
    assert.ok(findingsText.stdout.includes(`${finding.key}  clear  major  example.js:1  one`));
  });

  test("fix claim rejects a finding updated by a re-review under the same key", async (t) => {
    const { bb, env, reviewed: initial } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(initial, "one");
    await bb("findings", "update", oneKey, "--mark", "queued");
    const displayed = (await bb("findings", "list")).findings[0];
    env.TITLE = "updated issue title";
    await bb("review", "run", "one", "--force");
    await assert.rejects(bb("fix", "claim", `${displayed.key}@${displayed.revision}`), /Feedback changed/);
    const refreshed = (await bb("findings", "list")).findings[0];
    assert.equal(refreshed.key, displayed.key);
    assert.equal(refreshed.title, "updated issue title");
    assert.notEqual(refreshed.revision, displayed.revision);
    const claim = await bb("fix", "claim", `${refreshed.key}@${refreshed.revision}`);
    assert.equal(claim.items[0].title, "updated issue title");
    await bb("fix", "finish", claim.id, "--cancel");
  });

  test("shared Claude failures show the login error once with reviewer labels", async (t) => {
    const { bb, env } = await fixture(t);
    env.FAIL = "auth";
    await assert.rejects(bb("review", "run", "--runner", "claude"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors, ["One, Two: claude exit 1: Login expired"]);
      return true;
    });
  });

  test("partial failure, cancellation and duplicate runs preserve successful results", async (t) => {
    const { bb, env } = await fixture(t);
    env.FAIL = "two";
    await assert.rejects(bb("review", "run"), (e) => {
      const { errors } = JSON.parse(e.stdout);
      assert.equal(errors.length, 1);
      assert.match(errors[0], /^Two:/);
      return true;
    });
    const preserved = (await bb("findings", "list")).findings;
    assert.equal(preserved.length, 1);
    assert.equal(preserved[0].reviewer, "one");
    env.WAIT = "3000";
    const pending = assert.rejects(bb("review", "run", "one", "--force"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors, ["One: Cancelled or timed out"]);
      return true;
    });
    await waitForReviewJobs(env.BB_DB, ["one"]);
    assert.ok(
      (await bb("review", "reviewers")).some((r) => r.running),
      "expected reviewer one to be running",
    );
    assert.equal((await bb("review", "run", "one")).reviewers.find((r) => r.name === "one").running, true);
    const cancelled = await bb("review", "cancel", "one");
    assert.deepEqual(cancelled, { cancelled: ["one"] });
    await pending;
    assert.equal((await bb("findings", "list")).findings.length, 1);
  });

  test("review cancel --all cancels all active reviewers", async (t) => {
    const { bb, env } = await fixture(t);
    await bb("config", "get");
    env.WAIT = "3000";
    const pending = assert.rejects(bb("review", "run"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors, ["One, Two: Cancelled or timed out"]);
      return true;
    });
    await waitForReviewJobs(env.BB_DB, ["one", "two"]);
    const cancelled = await bb("review", "cancel", "--all");
    assert.deepEqual(cancelled.cancelled.sort(), ["one", "two"]);
    await pending;
  });

  test("findings includes comparison metadata and fix claim/finish manages delivery state", async (t) => {
    const { bb, cwd, env } = await fixture(t);
    const initial = await bb("findings", "list");
    assert.equal(typeof initial.base, "string");
    assert.equal(initial.tree, null);
    assert.equal("comments" in initial, false);
    assert.equal("fixAgent" in initial, false);
    assert.deepEqual(
      initial.files.map((f) => [f.path, f.add]),
      [["example.js", 1]],
    );
    const reviewed = await seedReviewed(cwd, env.BB_DB, "one");
    const oneKey = keyOf(reviewed, "one");
    await bb("findings", "update", oneKey, "--mark", "queued");
    const claim = await bb("fix", "claim", "--queued", "--scope", initial.scope);
    assert.equal(typeof claim.id, "string");
    assert.equal(claim.items.length, 1);
    assert.equal(claim.items[0].key, oneKey);
    assert.equal((await bb("findings", "list")).findings[0].mark, "fixing");
    const finished = await bb("fix", "finish", claim.id, "--sent", "--scope", initial.scope);
    assert.deepEqual(finished, { id: claim.id, status: "sent" });
    const result = await bb("findings", "list");
    assert.equal(result.findings[0].mark, "fixing");
    await assert.rejects(bb("findings", "update", oneKey, "--mark", "clear", "--scope", "other"), /Branch changed/);
    assert.equal((await bb("findings", "list")).findings[0].mark, "fixing");
  });

  test("installed reviewers use role labels and keep their stable selection IDs", async (t) => {
    const { bb, home } = await fixture(t);
    const roles = {
      adr: "Decisions",
      bugs: "Bugs",
      ponytail: "Simplicity",
      product: "Product & Docs",
      security: "Security",
      tests: "Tests",
    };
    for (const [key, displayName] of Object.entries(roles)) {
      const name = "reviewer-" + key;
      await writeFile(
        join(home, ".codex/agents", name + ".md"),
        `---\nai-review: reviewer\nname: ${name}\ndisplay-name: ${displayName}\ndescription: Check ${key}\n---\nReview ${key}.\n`,
      );
    }
    const reviewers = await bb("review", "reviewers");
    assert.deepEqual(
      Object.fromEntries(
        reviewers.filter((r) => r.name.startsWith("reviewer-")).map((r) => [r.name.slice(9), r.displayName]),
      ),
      roles,
    );
  });

  test("findings update supports multiple IDs and --if-clear only updates undecided findings", async (t) => {
    const { bb, reviewed } = await fixture(t, { reviewed: "all" });
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");
    await bb("findings", "update", oneKey, "--note", "test");
    await bb("findings", "update", oneKey, "--mark", "queued", "--if-clear");
    const items = async () => Object.fromEntries((await bb("findings", "list")).findings.map((i) => [i.key, i]));
    const first = await items();
    assert.equal(first[oneKey].mark, "queued");
    assert.equal(first[oneKey].note, "test");
    assert.equal(first[twoKey].mark, "clear");
    await bb("findings", "update", oneKey, "--mark", "dismissed");
    const batch = await bb("findings", "update", oneKey, twoKey, "--mark", "queued", "--if-clear");
    assert.equal(Array.isArray(batch), true);
    const after = await items();
    assert.equal(after[oneKey].mark, "dismissed");
    assert.equal(after[twoKey].mark, "queued");
    await assert.rejects(bb("findings", "update", oneKey, "--note", "x", "--if-clear"), /--mark/);
  });

  test("a missing finding rolls back the entire bulk decision", async (t) => {
    const { bb, reviewed } = await fixture(t, { reviewed: "all" });
    const oneKey = keyOf(reviewed, "one");
    await assert.rejects(
      bb("findings", "update", oneKey, "missing/deadbeef", "--mark", "queued", "--note", "no commit"),
      /Unknown finding/,
    );
    assert.deepEqual((await bb("findings", "list")).findings, reviewed.findings);
  });

  test("findings delete removes findings atomically and rolls back on unknown keys", async (t) => {
    const { bb, cwd, env, reviewed } = await fixture(t, { reviewed: "all" });
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");

    await assert.rejects(bb("findings", "delete", oneKey, "missing/deadbeef"), /Unknown finding/);
    assert.deepEqual((await bb("findings", "list")).findings, reviewed.findings);

    const plain = (await run(cli, ["findings", "delete", oneKey], { cwd, env })).stdout;
    assert.match(plain, new RegExp(`Deleted ${oneKey}`));
    assert.deepEqual(
      (await bb("findings", "list")).findings.map((f) => f.key),
      [twoKey],
    );

    const jsonResult = await bb("findings", "delete", twoKey);
    assert.deepEqual(jsonResult, { deleted: [twoKey] });
    assert.deepEqual((await bb("findings", "list")).findings, []);
  });

  test("expired reviewer jobs do not block a replacement", async (t) => {
    const { bb, env } = await fixture(t);
    await bb("config", "get");
    env.WAIT = "3000";
    const pending = bb("review", "run", "one").then(
      (value) => ({ value }),
      (error) => ({ error }),
    );
    const db = new DatabaseSync(env.BB_DB);
    t.after(() => db.close());
    let job;
    for (let attempt = 0; attempt < 400; attempt++) {
      job = db.prepare("SELECT id FROM background_jobs WHERE kind='review' AND target_key='one' AND owns_slot=1").get();
      if (job) break;
      await delay(5);
    }
    assert.ok(job);
    assert.equal(db.prepare("UPDATE background_jobs SET lease_expires_at=0 WHERE id=?").run(job.id).changes, 1);
    assert.equal((await bb("review", "reviewers")).find((reviewer) => reviewer.name === "one").running, false);

    delete env.WAIT;
    env.TITLE = "Replacement review";
    const replaced = await bb("review", "run", "one");
    assert.equal(replaced.findings[0].title, "Replacement review");
    const expired = await pending;
    assert.ok(expired.error, "expected expired review run to reject");
    assert.match(expired.error.stdout, /Cancelled or timed out/);
    assert.equal((await bb("findings", "list")).findings[0].title, "Replacement review");
  });

  test("cancelling a review lets a replacement keep ownership and blocks late old-worker results", async (t) => {
    const { bb, env, home } = await fixture(t);
    await bb("config", "get");
    const readyPath = join(home, "review-ready");
    const releasePath = join(home, "review-release");
    env.READY_PATH = readyPath;
    env.RELEASE_PATH = releasePath;
    env.TITLE = "Stale cancelled result";
    const first = bb("review", "run", "one").then(
      (value) => ({ value }),
      (error) => ({ error }),
    );
    // Wait until the fake provider actually entered the review so the job is deterministically running.
    let started = false;
    for (let i = 0; i < 400; i++) {
      try {
        await readFile(readyPath);
        started = true;
        break;
      } catch {
        await delay(5);
      }
    }
    assert.ok(started, "expected first reviewer subprocess to start");

    const db = new DatabaseSync(env.BB_DB);
    t.after(() => db.close());
    const firstJob = db
      .prepare("SELECT id FROM background_jobs WHERE kind='review' AND target_key='one' AND owns_slot=1")
      .get();
    assert.ok(firstJob);

    // Cancel requests cancellation and releases ownership immediately.
    const cancelled = await bb("review", "cancel", "one");
    assert.deepEqual(cancelled, { cancelled: ["one"] });
    const afterRequest = db
      .prepare("SELECT owns_slot, cancel_requested_at FROM background_jobs WHERE id=?")
      .get(firstJob.id);
    assert.equal(afterRequest.owns_slot, 0);
    assert.ok(afterRequest.cancel_requested_at !== null);

    // Immediately start replacement before the first worker finishes.
    delete env.READY_PATH;
    delete env.RELEASE_PATH;
    env.TITLE = "Replacement result";
    const replacement = await bb("review", "run", "one");
    assert.equal(replacement.findings[0].title, "Replacement result");

    // Release the first worker if still waiting, then await its rejection and cancellation confirmation.
    await writeFile(releasePath, "go");
    const firstOutcome = await first;
    assert.ok(firstOutcome.error, "expected cancelled first review run to reject");
    assert.match(firstOutcome.error.stdout, /Cancelled or timed out/);

    // Replacement result must survive untouched; old job is confirmed cancelled.
    assert.equal((await bb("findings", "list")).findings[0].title, "Replacement result");
    const finalFirst = db
      .prepare(
        "SELECT state, owns_slot, cancel_requested_at, cancel_confirmed_at, finished_at FROM background_jobs WHERE id=?",
      )
      .get(firstJob.id);
    assert.equal(finalFirst.state, "cancelled");
    assert.equal(finalFirst.owns_slot, 0);
    assert.ok(finalFirst.cancel_requested_at <= finalFirst.cancel_confirmed_at);
    assert.equal(finalFirst.cancel_confirmed_at, finalFirst.finished_at);

    const jobs = db
      .prepare(
        "SELECT id, state, owns_slot FROM background_jobs WHERE kind='review' AND target_key='one' ORDER BY queued_at ASC, rowid ASC",
      )
      .all();
    assert.equal(jobs.length, 2);
    assert.equal(jobs[0].id, firstJob.id);
    assert.equal(jobs[0].state, "cancelled");
    assert.equal(jobs[1].state, "succeeded");
    assert.equal(jobs[1].owns_slot, 0);

    const firstEvents = db
      .prepare("SELECT kind FROM background_job_events WHERE job_id=? ORDER BY seq ASC")
      .all(firstJob.id)
      .map((r) => r.kind);
    assert.deepEqual(firstEvents, ["queued", "started", "cancel-requested", "cancel-confirmed"]);
    const secondEvents = db
      .prepare("SELECT kind FROM background_job_events WHERE job_id=? ORDER BY seq ASC")
      .all(jobs[1].id)
      .map((r) => r.kind);
    assert.deepEqual(secondEvents, ["queued", "started", "succeeded"]);
  });

  test("concurrent fix claims lease a finding once and preserve SQLite integrity", async (t) => {
    const { bb, env, reviewed } = await fixture(t, { reviewed: "one" });
    const key = keyOf(reviewed, "one");
    await bb("findings", "update", key, "--mark", "queued");
    const responses = await Promise.allSettled([bb("fix", "claim", key), bb("fix", "claim", key)]);
    const claims = responses.flatMap((response) =>
      response.status === "fulfilled" && response.value.id ? [response.value] : [],
    );
    const rejected = responses.filter((response) => response.status === "rejected");
    assert.equal(claims.length, 1);
    assert.equal(rejected.length, 1);
    assert.match(String(rejected[0].reason), /already/);
    assert.equal(claims[0].items[0].key, key);
    const db = new DatabaseSync(env.BB_DB);
    t.after(() => db.close());
    assert.equal(db.prepare("SELECT COUNT(*) AS count FROM fix_claims").get().count, 1);
    const finding = db.prepare("SELECT revision, content_version, decision_version FROM findings").get();
    assert.ok(Number.isSafeInteger(finding.revision) && finding.revision > 0);
    assert.ok(Number.isSafeInteger(finding.content_version));
    assert.ok(Number.isSafeInteger(finding.decision_version));
    await bb("fix", "finish", claims[0].id, "--cancel");
    assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);
    assert.equal(db.prepare("PRAGMA integrity_check").get().integrity_check, "ok");
  });

  test("different failures retain their reviewer labels and a crash retains its signal", async (t) => {
    const { bb, env } = await fixture(t);
    env.FAIL = "distinct";
    await assert.rejects(bb("review", "run"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors.sort(), [
        "One: codex exit 3: one failed",
        "Two: codex exit 3: two failed",
      ]);
      return true;
    });
    env.FAIL = "signal";
    await assert.rejects(bb("review", "run", "one"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors, ["One: codex SIGTERM"]);
      return true;
    });
  });

  test("review diff uses tracked changes and can read a pinned snapshot by path", async (t) => {
    const { bb, git, cwd, env } = await fixture(t);
    await writeFile(join(cwd, "untracked.js"), "excluded");
    const status = (await git("status", "--porcelain")).stdout;
    const first = await bb("review", "run");
    const { tree } = first;
    assert.equal((await git("status", "--porcelain")).stdout, status);
    assert.equal((await bb("review", "usage")).length, 2);
    assert.deepEqual((await bb("review", "run")).findings, first.findings);
    assert.equal((await bb("review", "usage")).length, 2);
    assert.deepEqual(
      (await bb("findings", "list")).files.map((f) => f.path),
      ["example.js"],
    );
    await writeFile(join(cwd, "example.js"), "changed");
    const diff = (await run(cli, ["diff", "--tree", tree, "--", "example.js"], { env, cwd })).stdout;
    assert.match(diff, /\+1 \| const x=1/);
    assert.doesNotMatch(diff, /untracked|changed/);
  });

  test("a numbered per-path diff preserves rename headers and excludes requested paths", async (t) => {
    const { git, cwd, env } = await fixture(t);
    await git("commit", "-m", "tracked file");
    await git("mv", "example.js", "renamed file.js");
    const diff = async (...args) => (await run(cli, ["diff", ...args], { env, cwd })).stdout;
    const rename = await diff("--", "renamed file.js");
    assert.match(rename, /rename from example.js/);
    assert.match(rename, /rename to renamed file.js/);
    assert.doesNotMatch(rename, /new file mode/);
    assert.equal(await diff("--exclude", "**/*.js", "--", "renamed file.js"), "");
  });

  test(
    "compatible reviewers fork from one warm-up per provider and record separate usage",
    { concurrency: true },
    async (t) => {
      await Promise.all(
        ["claude", "codex", "agy"].map((runner) =>
          t.test(runner, async (t) => {
            const { bb, env, home } = await fixture(t);
            env.RUN_LOG = join(home, "runs");
            const result = await bb("review", "run", "--runner", runner);
            assert.deepEqual(result.findings.map((item) => item.reviewer).sort(), ["one", "two"]);
            const calls = (await readFile(env.RUN_LOG, "utf8"))
              .trim()
              .split("\n")
              .map((line) => JSON.parse(line));
            assert.equal(calls.length, 3);
            assert.equal(calls[0].method, runner === "agy" ? "session/new" : "warm");
            const forks = calls.slice(1);
            assert.ok(
              forks.every(
                (call) =>
                  call.method === (runner === "agy" ? "session/fork" : "fork") && call.parent === calls[0].sessionId,
              ),
            );
            assert.equal(new Set(calls.map((call) => call.sessionId)).size, 3);
            const usage = await bb("review", "usage");
            assert.equal(new Set(usage.map((row) => row.batch)).size, 1);
            assert.deepEqual(usage.map((row) => row.name).sort(), ["one", "two", "warm-up"]);
            assert.ok(usage.every((row) => row.input === 20 && row.cached === 5 && row.uncached === 15));
          }),
        ),
      );
    },
  );

  test("Codex retries a failed fork independently and resumes a successful reviewer for a delta", async (t) => {
    const { bb, env, home, cwd } = await fixture(t);
    env.RUN_LOG = join(home, "runs");
    env.FAIL = "fork";
    await bb("review", "run");
    await writeFile(join(cwd, "example.js"), "const x=2\n");
    await bb("review", "run", "one");
    const calls = (await readFile(env.RUN_LOG, "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    assert.equal(calls.filter((call) => call.method === "warm").length, 1);
    assert.equal(calls.filter((call) => call.method === "fork").length, 2);
    assert.equal(calls.filter((call) => call.method === "cold").length, 1);
    assert.equal(calls.at(-1).method, "resume");
    assert.match(calls.at(-1).parent, /^one-/);

    const db = new DatabaseSync(env.BB_DB);
    t.after(() => db.close());
    const retried = db.prepare("SELECT id FROM background_jobs WHERE kind='review' AND target_key='two'").get();
    assert.ok(retried);
    const retryEvents = db
      .prepare("SELECT kind, message FROM background_job_events WHERE job_id=? ORDER BY seq ASC")
      .all(retried.id);
    const retryIdx = retryEvents.findIndex((e) => e.kind === "progress" && e.message === "Retrying fresh session");
    const succeededIdx = retryEvents.findIndex((e) => e.kind === "succeeded");
    assert.ok(retryIdx !== -1, "expected retry progress event");
    assert.ok(succeededIdx > retryIdx, "expected retry progress event before succeeded");
  });

  test("review effort uses provider flags and defaults to no override", async (t) => {
    const { bb, env, home } = await fixture(t);
    env.ARGV_PATH = join(home, "args");
    for (const runner of ["claude", "agy", "codex"]) {
      await bb("review", "run", "one", "--runner", runner, "--model", "example", "--effort", "high");
      const args = JSON.parse(await readFile(env.ARGV_PATH, "utf8"));
      const index = args.indexOf("--model");
      assert.deepEqual(args.slice(index, index + 4), [
        "--model",
        "example",
        ...(runner === "codex" ? ["-c", 'model_reasoning_effort="high"'] : ["--effort", "high"]),
      ]);
    }
    await bb("review", "run", "one");
    assert.ok(!JSON.parse(await readFile(env.ARGV_PATH, "utf8")).includes("-c"));
  });

  test("Codex usage limits show one actionable message without the diff or token counts", async (t) => {
    const { bb, env } = await fixture(t);
    env.FAIL = "usage";
    const line = "ERROR: You've hit your usage limit. Upgrade to Pro or try again at 1:31 PM.";
    env.PROVIDER_ERROR = ["+ private code", line, line, "tokens used", "24,231"].join("\n");
    await assert.rejects(bb("review", "run", "one"), (error) => {
      const { errors } = JSON.parse(error.stdout);
      assert.equal(errors.length, 1);
      assert.equal(errors[0].match(/Usage limit reached\. Try again at 1:31 PM\./g)?.length, 1);
      assert.doesNotMatch(errors[0], /private code|tokens used|24,231/);
      return true;
    });
  });

  test("stored decisions and cancel/finish actions don't require a review runner", async (t) => {
    const { bb, env, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    env.BB_RUNNER = "unknown";
    assert.equal((await bb("findings", "update", oneKey, "--note", "check")).note, "check");
    assert.equal((await bb("findings", "update", oneKey, "--mark", "queued", "--if-clear")).mark, "queued");
    assert.deepEqual(await bb("review", "cancel", "one"), { cancelled: [] });
    await assert.rejects(bb("unknown-command"), /unrecognized subcommand/);
  });

  test("config profiles work outside Git, skip writes on read, and resolve runner overrides", async (t) => {
    const { home, bb, env } = await fixture(t);
    const initial = JSON.parse((await run(cli, ["config", "get"], { env, cwd: home })).stdout);
    assert.deepEqual(initial, {
      review: { runner: "claude", model: "", effort: "" },
      fix: { runner: "claude", model: "", effort: "" },
    });
    const db = new DatabaseSync(env.BB_DB);
    assert.equal(db.prepare("SELECT role FROM profiles").get(), undefined);
    db.close();
    await bb("config", "set", "review", "--runner", "codex", "--model", "review-model", "--effort", "high");
    await bb("config", "set", "fix", "--runner", "agy", "--model", "fix-model", "--effort", "low");
    const saved = await bb("config", "get");
    assert.deepEqual(saved.review, { runner: "codex", model: "review-model", effort: "high" });
    assert.deepEqual(saved.fix, { runner: "agy", model: "fix-model", effort: "low" });
    delete env.BB_RUNNER;
    env.ARGV_PATH = join(home, "args");
    const args = async () => JSON.parse(await readFile(env.ARGV_PATH, "utf8"));
    await bb("review", "run", "one");
    assert.ok((await args()).includes("review-model"));
    assert.ok((await args()).includes('model_reasoning_effort="high"'));
    env.BB_RUNNER = "claude";
    await bb("review", "run", "one");
    assert.ok(!(await args()).includes("--model"));
    await bb("review", "run", "one", "--runner", "codex", "--model", "another");
    assert.ok(!(await args()).some((arg) => arg.startsWith("model_reasoning_effort=")));
    assert.deepEqual(await bb("config", "get", "fix", "--resolved"), saved.fix);
    env.BB_FIX_RUNNER = "claude";
    assert.deepEqual(await bb("config", "get", "fix", "--resolved"), { runner: "claude", model: "", effort: "" });
    assert.equal((await bb("config", "set", "fix", "--model", "new")).effort, "");
    assert.equal((await bb("config", "set", "fix", "--model", "default")).model, "");
    assert.deepEqual(await bb("config", "set", "review", "--runner", "agy"), { runner: "agy", model: "", effort: "" });
    await assert.rejects(bb("config", "set", "review", "--effort", "invalid"), /Invalid effort/);
    await assert.rejects(bb("config", "set", "review", "--runner", "claude", "--resolved"), /unexpected argument/);
    assert.equal((await bb("config", "get", "review")).effort, "");
    env.BB_DB = join(home, "other.sqlite");
    assert.equal((await bb("config", "get", "review")).runner, "claude");
  });

  test("legacy migration backs up old reviews, preserves profiles, and resets comparison state once", async (t) => {
    const { bb, cwd, env } = await fixture(t);
    const scope = JSON.stringify({ repo: cwd, branch: "main", mode: "uncommitted" });
    const preferences = {
      review: { runner: "codex", model: "review-example", effort: "high" },
      fix: { runner: "claude", model: "fix-example", effort: "low" },
    };
    const state = {
      results: { one: { hash: "legacy", items: [{ id: "abcdef12", title: "Old finding" }] } },
      jobs: { two: { id: "old-job" } },
      usage: [{ batch: "old-batch" }],
    };
    const legacy = new DatabaseSync(env.BB_DB);
    legacy.exec(
      "CREATE TABLE reviews(scope TEXT PRIMARY KEY,data TEXT NOT NULL); CREATE TABLE settings(id INTEGER PRIMARY KEY,data TEXT NOT NULL)",
    );
    legacy.prepare("INSERT INTO reviews VALUES(?,?)").run(scope, JSON.stringify(state));
    legacy.prepare("INSERT INTO settings VALUES(1,?)").run(JSON.stringify(preferences));
    legacy.close();

    assert.deepEqual(await bb("config", "get"), preferences);
    const backupPath = env.BB_DB + ".bak";
    const backup = new DatabaseSync(backupPath, { readOnly: true });
    assert.deepEqual(JSON.parse(backup.prepare("SELECT data FROM reviews WHERE scope=?").get(scope).data), state);
    assert.deepEqual(JSON.parse(backup.prepare("SELECT data FROM settings WHERE id=1").get().data), preferences);
    backup.close();
    const originalBackup = await readFile(backupPath);

    const migrated = await bb("findings", "list");
    assert.notEqual(migrated.scope, scope);
    assert.deepEqual(migrated.findings, []);
    assert.deepEqual(migrated.usage, []);
    assert.ok(migrated.reviewers.every((reviewer) => !reviewer.running && !reviewer.ran));
    const db = new DatabaseSync(env.BB_DB);
    assert.equal(db.prepare("PRAGMA user_version").get().user_version, 4);
    assert.deepEqual(db.prepare("SELECT name FROM sqlite_schema WHERE name = 'settings'").all(), []);
    assert.equal(db.prepare("SELECT runner FROM profiles WHERE role='review'").get().runner, preferences.review.runner);
    db.close();

    const reviewed = await bb("review", "run", "one");
    assert.equal(reviewed.findings.length, 1);
    assert.deepEqual((await bb("findings", "list")).findings, reviewed.findings);
    assert.deepEqual(await bb("config", "get"), preferences);
    assert.deepEqual(await readFile(backupPath), originalBackup);
  });

  function report(resolved, unresolved = []) {
    return JSON.stringify({
      tests: "npm test",
      outcomes: [...resolved, ...unresolved].map((id) => ({
        id,
        resolved: resolved.includes(id),
        explanation: "checked",
      })),
    });
  }

  test("fix requires an explicit selection and launches one interactive session with notes", async (t) => {
    const { home, cwd, bb, env } = await fixture(t);
    const interactive = (...args) => run(cli, ["fix", ...args], { env, cwd });
    await Promise.all(
      [
        [],
        ["run", "--all", "--queued"],
        ["run", "--queued", "one/a1b2c3d4"],
        ["run", "--headless"],
        ["claim"],
        ["finish", "id"],
        ["finish", "id", "--sent", "--cancel"],
      ].map((args) => assert.rejects(interactive(...args), /Usage: bb fix/)),
    );
    await assert.rejects(readFile(env.BB_DB), /ENOENT/);
    const reviewed = await seedReviewed(cwd, env.BB_DB, "all");
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");
    await bb("findings", "update", oneKey, "--mark", "queued", "--note", "preserve me");
    await bb("config", "set", "fix", "--runner", "agy", "--model", "example", "--effort", "low");
    env.ARGV_PATH = join(home, "args");
    env.FAIL = "exit";
    await assert.rejects(interactive("run", "--queued"), /exit 1/);
    assert.equal((await bb("findings", "list", "--reviewer", "one")).findings[0].mark, "queued");
    delete env.FAIL;
    await interactive("run", oneKey);
    const args = JSON.parse(await readFile(env.ARGV_PATH, "utf8"));
    assert.deepEqual(args.slice(0, -1), ["--model", "example", "--effort", "low", "-i"]);
    assert.match(args.at(-1), /preserve me/);
    assert.doesNotMatch(args.at(-1), new RegExp(twoKey));
    assert.equal((await bb("findings", "list", "--reviewer", "one")).findings[0].mark, "queued");
    const claim = await bb("fix", "claim", oneKey);
    assert.match(claim.prompt, /preserve me/);
    await bb("fix", "finish", claim.id, "--sent");
    assert.equal((await bb("findings", "list", "--reviewer", "one")).findings[0].mark, "fixing");
    await assert.rejects(interactive("run", oneKey), /unavailable/);
    assert.match((await interactive("run", "--queued")).stdout, /No matching/);
  });

  test("headless fixes mark verified findings fixed and retain unresolved feedback", async (t) => {
    const { bb, env, home } = await fixture(t);
    env.ARGV_PATH = join(home, "argv");
    const capturedArgs = async () => JSON.parse(await readFile(env.ARGV_PATH, "utf8"));
    const sandbox = async () => {
      const args = await capturedArgs();
      return args.slice(args.indexOf("--sandbox"), args.indexOf("--sandbox") + 2);
    };
    const reviewed = await bb("review", "run");
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");
    assert.deepEqual(await sandbox(), ["--sandbox", "read-only"]);
    await bb("findings", "update", oneKey, twoKey, "--mark", "queued", "--if-clear");
    env.PROMPT_PATH = join(home, "prompt");
    env.REPORT = report([oneKey], [twoKey]);
    await assert.rejects(
      bb("fix", "run", "--queued", "--headless", "--runner", "codex"),
      (e) => JSON.parse(e.stdout).outcomes.length === 2 && e.code === 1,
    );
    assert.deepEqual(await sandbox(), ["--sandbox", "workspace-write"]);
    const data = await bb("findings", "list");
    assert.equal(data.findings.find((i) => i.key === oneKey).mark, "fixed");
    assert.equal(data.findings.find((i) => i.key === twoKey).mark, "queued");
    env.REPORT = report([twoKey]);
    await bb("fix", "run", "--all", "--reviewer", "two", "--headless", "--runner", "claude");
    const claude = await capturedArgs();
    assert.equal(claude[claude.indexOf("--permission-mode") + 1], "acceptEdits");
    for (const flag of ["--safe-mode", "--tools", "--allowedTools"]) assert.ok(!claude.includes(flag), flag);
    assert.ok((await bb("findings", "list")).findings.every((i) => i.mark === "fixed"));
  });

  test("headless fixes reject incomplete reports without applying partial outcomes", async (t) => {
    const { bb, env, reviewed } = await fixture(t, { reviewed: "all" });
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");
    await bb("findings", "update", oneKey, twoKey, "--mark", "queued", "--if-clear");
    env.REPORT = report([oneKey]);

    await assert.rejects(bb("fix", "run", "--queued", "--headless"), /Missing fix outcomes/);
    const { findings } = await bb("findings", "list");
    assert.deepEqual(
      findings.map(({ key, mark }) => [key, mark]).sort(),
      [
        [oneKey, "queued"],
        [twoKey, "queued"],
      ].sort(),
    );
  });

  test("invalid results and provider failures requeue, concurrent decisions survive", async (t) => {
    const { bb, env, home, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    const fix = () => bb("fix", "run", "--all", "--headless");
    env.REPORT = report(["wrong"]);
    await assert.rejects(fix(), /Invalid fix outcome/);
    assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
    env.FAIL = "exit";
    await assert.rejects(fix(), /exit 1/);
    delete env.FAIL;
    env.REPORT = report([oneKey]);
    const release = join(home, "release");
    env.RELEASE_PATH = release;
    env.PROMPT_PATH = join(home, "started");
    const pending = fix();
    delete env.RELEASE_PATH;
    try {
      await waitForMarker(env.PROMPT_PATH);
      await assert.rejects(fix(), /already/);
      await bb("findings", "update", oneKey, "--mark", "dismissed");
    } finally {
      await writeFile(release, "go");
      await pending;
    }
    assert.equal((await bb("findings", "list")).findings[0].mark, "dismissed");
  });

  test("headless fixes apply verified outcomes after a concurrent note edit", async (t) => {
    const { bb, env, home, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    env.REPORT = report([oneKey]);
    env.RELEASE_PATH = join(home, "release");
    env.PROMPT_PATH = join(home, "started");
    const pending = bb("fix", "run", "--all", "--headless");
    try {
      await waitForMarker(env.PROMPT_PATH);
      await bb("findings", "update", oneKey, "--note", "edited during fix");
    } finally {
      await writeFile(env.RELEASE_PATH, "go");
      await pending;
    }
    const [item] = (await bb("findings", "list")).findings;
    assert.equal(item.mark, "fixed");
    assert.equal(item.note, "edited during fix");
  });

  test("clearing an initially undecided finding during a fix preserves that decision", async (t) => {
    const { bb, env, home, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    env.REPORT = report([oneKey]);
    env.RELEASE_PATH = join(home, "release");
    env.PROMPT_PATH = join(home, "started");
    const pending = bb("fix", "run", "--all", "--headless");
    try {
      await waitForMarker(env.PROMPT_PATH);
      assert.equal((await bb("findings", "list")).findings[0].mark, "fixing");
      await bb("findings", "update", oneKey, "--mark", "clear");
      assert.equal((await bb("findings", "list")).findings[0].mark, "clear");
    } finally {
      await writeFile(env.RELEASE_PATH, "go");
      await pending;
    }
    assert.equal((await bb("findings", "list")).findings[0].mark, "clear");
  });

  async function waitForMarker(path) {
    for (let i = 0; i < 400; i++) {
      const marker = await readFile(path, "utf8").catch(() => null);
      if (marker) return marker;
      await delay(5);
    }
    assert.fail("runner did not write " + path);
  }

  test("interrupting an interactive fix releases its feedback for retry", async (t) => {
    const { bb, env, home, cwd, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    await bb("findings", "update", oneKey, "--mark", "queued");
    env.INTERACTIVE_PID_PATH = join(home, "interactive-pid");
    const pending = run(cli, ["fix", "run", "--queued"], { env, cwd });
    const result = assert.rejects(
      pending,
      (err) => err.code !== 0 || err.signal !== null || /Fix cancelled/.test(String(err.stderr || err.message)),
    );
    const pid = Number(await waitForMarker(env.INTERACTIVE_PID_PATH));
    try {
      pending.child.kill("SIGINT");
      await result;
      assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
    } finally {
      try {
        process.kill(pid, "SIGKILL");
      } catch {}
    }
  });

  test("cancelled and abandoned fix claims leave feedback available", async (t) => {
    const { bb, cwd, home, env, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    await bb("findings", "update", oneKey, "--mark", "queued");
    const claim = await bb("fix", "claim", oneKey);
    assert.equal((await bb("findings", "list")).findings[0].mark, "fixing");
    const db = new DatabaseSync(env.BB_DB);
    assert.equal(db.prepare("UPDATE fix_claims SET expires_at=0 WHERE id=?").run(claim.id).changes, 1);
    db.close();
    assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
    env.PROMPT_PATH = join(home, "started");
    env.REPORT = report([oneKey]);
    env.WAIT = "15000";
    const pending = run(cli, ["fix", "run", "--queued", "--headless"], { env, cwd });
    await waitForMarker(env.PROMPT_PATH);
    pending.child.kill("SIGTERM");
    await assert.rejects(pending, /Fix cancelled/);
    assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
  });

  test("interactive exit keeps explicit fixes and returns unfinished feedback to the queue", async (t) => {
    const { bb, cwd, env, reviewed } = await fixture(t, { reviewed: "all" });
    const oneKey = keyOf(reviewed, "one");
    const twoKey = keyOf(reviewed, "two");
    env.DECIDE_CLI = cli;
    env.DECIDE_KEY = twoKey;
    await run(cli, ["fix", "run", "--all"], { env, cwd });
    const data = await bb("findings", "list");
    assert.equal(data.findings.find((i) => i.key === twoKey).mark, "fixed");
    assert.equal(data.findings.find((i) => i.key === oneKey).mark, "queued");
  });

  test("a cancelled fix claim leaves findings available for retry and empty claim returns null id", async (t) => {
    const { bb, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    assert.deepEqual(await bb("fix", "claim", "--queued"), { id: null, items: [] });
    await bb("findings", "update", oneKey, "--mark", "queued");
    const first = await bb("fix", "claim", oneKey);
    await bb("fix", "finish", first.id, "--cancel");
    assert.equal((await bb("findings", "list")).findings[0].mark, "queued");
    const second = await bb("fix", "claim", oneKey);
    await bb("fix", "finish", second.id, "--sent");
    assert.equal((await bb("findings", "list")).findings[0].mark, "fixing");
  });

  test("a conflicting legacy backup leaves the original database intact", async (t) => {
    const { bb, env } = await fixture(t);
    const old = new DatabaseSync(env.BB_DB);
    old.exec(
      "CREATE TABLE reviews(scope TEXT PRIMARY KEY,data TEXT NOT NULL); CREATE TABLE settings(id INTEGER PRIMARY KEY,data TEXT NOT NULL); INSERT INTO reviews VALUES('original','{}')",
    );
    old.close();
    await writeFile(env.BB_DB + ".bak", "previous backup");
    await assert.rejects(bb("config", "get"), /Cannot save backup/);
    assert.equal(await readFile(env.BB_DB + ".bak", "utf8"), "previous backup");
    const check = new DatabaseSync(env.BB_DB, { readOnly: true });
    assert.equal(check.prepare("PRAGMA user_version").get().user_version, 0);
    assert.equal(check.prepare("SELECT scope FROM reviews").get().scope, "original");
    check.close();
  });

  test("opening a v1 store preserves results and job failures are replaced only by a new run", async (t) => {
    const { bb, env, reviewed: saved } = await fixture(t, { reviewed: "one" });
    const db = new DatabaseSync(env.BB_DB);
    t.after(() => db.close());
    db.exec("DROP TABLE ui_launches; DROP TABLE review_failures; PRAGMA user_version=1");
    assert.deepEqual((await bb("findings", "list")).findings, saved.findings);
    env.FAIL = "distinct";
    await assert.rejects(bb("review", "run", "one", "--force"), (e) => {
      assert.deepEqual(JSON.parse(e.stdout).errors, ["One: codex exit 3: one failed"]);
      return true;
    });
    assert.equal(db.prepare("SELECT reviewer FROM review_failures").get().reviewer, "one");
    assert.deepEqual((await bb("findings", "list")).findings, saved.findings);
    delete env.FAIL;
    await bb("review", "run", "one", "--force");
    assert.equal(db.prepare("SELECT * FROM review_failures").get(), undefined);
  });

  test("dispatch guards reject invalid flag combinations, unknown reviewers, and missing reviewers", async (t) => {
    const { bb, cwd, env, home } = await fixture(t);
    await Promise.all([
      assert.rejects(bb("fix", "run", "--all"), /--json requires --headless/),
      assert.rejects(run(cli, ["ui", "--json"], { env, cwd }), /bb ui takes no options/),
      assert.rejects(run(cli, ["ui", "--mode", "uncommitted"], { env, cwd }), /bb ui takes no options/),
      assert.rejects(bb("review", "run", "nonexistent"), /Unknown reviewer/),
    ]);

    await rm(join(home, ".codex/agents"), { recursive: true, force: true });
    await mkdir(join(home, ".codex/agents"), { recursive: true });
    await assert.rejects(bb("review", "run"), /No reviewers installed/);
  });

  test("diff --base succeeds in detached HEAD when default comparison differs", async (t) => {
    const { git, cwd, env } = await fixture(t);
    const base = (await git("rev-parse", "HEAD")).stdout.trim();
    await git("commit", "-m", "add example");
    await git("checkout", "--detach", "HEAD");
    const diff = (await run(cli, ["diff", "--base", base, "--", "example.js"], { env, cwd })).stdout;
    assert.match(diff, /\+1 \| const x=1/);
  });

  test("untracked findings are marked unavailable and excluded from fix claim and fix run", async (t) => {
    const { bb, git, cwd, env, reviewed } = await fixture(t, { reviewed: "one" });
    const oneKey = keyOf(reviewed, "one");
    await bb("findings", "update", oneKey, "--mark", "queued");
    await git("rm", "--cached", "example.js");

    const listed = await bb("findings", "list");
    assert.equal(listed.findings.length, 1);
    assert.equal(listed.findings[0].unavailable, true);

    assert.deepEqual(await bb("fix", "claim", "--queued"), { id: null, items: [] });
    await assert.rejects(bb("fix", "claim", oneKey), /unavailable/);
    await assert.rejects(run(cli, ["fix", "run", oneKey], { env, cwd }), /unavailable/);
  });

  test("reviewer with invalid finding-sections fails cleanly while sibling reviewers succeed", async (t) => {
    const { bb, home } = await fixture(t);
    await writeFile(
      join(home, ".codex/agents/bad.md"),
      ["---", "name: bad", "ai-review: reviewer", "finding-sections: Cause, cause", "---", "bad"].join("\n"),
    );
    await assert.rejects(bb("review", "run"), (e) => {
      const { errors } = JSON.parse(e.stdout);
      assert.equal(errors.length, 1);
      assert.match(errors[0], /^Bad:/);
      return true;
    });
    const findings = (await bb("findings", "list")).findings;
    assert.deepEqual(findings.map((f) => f.reviewer).sort(), ["one", "two"]);
  });

  test("warm-up failure runs compatible reviewers independently as cold and succeeds", async (t) => {
    const { bb, env, home } = await fixture(t);
    env.RUN_LOG = join(home, "runs");
    env.FAIL = "warm";
    const result = await bb("review", "run");
    assert.deepEqual(result.findings.map((item) => item.reviewer).sort(), ["one", "two"]);
    const calls = (await readFile(env.RUN_LOG, "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    assert.equal(calls.filter((call) => call.method === "warm").length, 1);
    assert.equal(calls.filter((call) => call.method === "fork").length, 0);
    assert.equal(calls.filter((call) => call.method === "cold").length, 2);
  });

  test("AGY ACP failure falls back to AGY CLI and succeeds", async (t) => {
    const { bb, env } = await fixture(t);
    env.FAIL = "acp";
    const result = await bb("review", "run", "one", "--runner", "agy");
    assert.deepEqual(
      result.findings.map((f) => f.reviewer),
      ["one"],
    );
  });

  test("review coverage warns on untracked source files, ignores gitignored secrets, distinguishes reviewer globs, keeps last-commit scoped, and clears on stage", async (t) => {
    const { bb, git, cwd, home, env } = await fixture(t);
    // Commit .gitignore and base files so we can test both uncommitted and last-commit cleanly.
    await writeFile(join(cwd, ".gitignore"), ".env\n");
    await git("add", ".gitignore");
    await git("commit", "-m", "initial commit with example and gitignore");
    await git("switch", "-c", "feature");

    // Configure reviewers cleanly: remove the fixture's extra `excluded` reviewer so only `one`
    // and `two` are installed, and have both ignore *.md (so README.md is excluded by all globs).
    await rm(join(home, ".codex/agents/excluded.md"), { force: true });
    await writeFile(
      join(home, ".codex/agents/one.md"),
      "---\nname: one\nai-review: reviewer\nignore-paths: '*.md', docs/**\nfinding-sections: Cause, Effect\n---\none\n",
    );
    await writeFile(
      join(home, ".codex/agents/two.md"),
      "---\nname: two\nai-review: reviewer\nignore-paths: '*.md'\nfinding-sections: Cause, Effect\n---\ntwo\n",
    );

    // Acceptance scenario: 1 tracked edit, 1 untracked source file, 1 ignored secret,
    // plus tracked files matching reviewer ignore-paths globs.
    await writeFile(join(cwd, "example.js"), "const x=2\n");
    await writeFile(join(cwd, "README.md"), "# docs\n");
    await git("add", "README.md");
    await writeFile(join(cwd, "new_module.js"), "export const UNTRACKED_SENTINEL = 42;\n");
    await writeFile(join(cwd, ".env"), "SECRET_TOKEN=top-secret\n");

    // Compact status exposes counts and fingerprint only (no path arrays); reviewedCount is 0 before any run.
    const compact = await bb("status");
    const uncommCov = compact.comparisons.uncommitted.coverage;
    assert.equal(uncommCov.trackedCount, 2);
    assert.equal(uncommCov.reviewedCount, 0);
    assert.equal(uncommCov.untrackedCount, 1);
    assert.equal(uncommCov.excludedCount, 1);
    assert.match(uncommCov.fingerprint, /^[0-9a-f]{16}$/);
    assert.deepEqual(uncommCov.reviewerExclusions, [
      { reviewer: "one", count: 1 },
      { reviewer: "two", count: 1 },
    ]);
    assert.equal(uncommCov.untrackedFiles, undefined);
    assert.equal(uncommCov.excludedFiles, undefined);
    assert.equal(compact.comparisons.branch.coverage.untrackedCount, 1);
    // Historical commit review stays scoped to the commit (0 untracked).
    assert.equal(compact.comparisons["last-commit"].coverage.untrackedCount, 0);

    // Detailed status with --files exposes exact paths and never includes ignored .env.
    const detailed = await bb("status", "--files");
    assert.deepEqual(detailed.comparisons.uncommitted.coverage.untrackedFiles, ["new_module.js"]);
    assert.deepEqual(detailed.comparisons.uncommitted.coverage.excludedFiles, ["README.md"]);
    assert.deepEqual(detailed.comparisons["last-commit"].coverage.untrackedFiles, []);

    // findings list --mode uncommitted exposes coverage in both JSON and text output.
    const findingsJson = await bb("findings", "list", "--mode", "uncommitted");
    assert.deepEqual(findingsJson.coverage.untrackedFiles, ["new_module.js"]);
    assert.deepEqual(findingsJson.coverage.excludedFiles, ["README.md"]);
    const findingsText = (await run(cli, ["findings", "list", "--mode", "uncommitted"], { cwd, env })).stdout;
    assert.match(findingsText, /Warning: 1 untracked file outside this review .*git add.*\n {2}new_module\.js/);
    assert.match(
      findingsText,
      /Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths.*\n {2}README\.md/,
    );

    // Human-readable output distinguishes untracked vs glob exclusions and explains how to include.
    const statusText = (await run(cli, ["status"], { cwd, env })).stdout;
    assert.match(statusText, /Warning: 1 untracked file outside this review .*bb status --files.*git add/);
    assert.match(statusText, /Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths/);
    const statusFilesText = (await run(cli, ["status", "--files"], { cwd, env })).stdout;
    assert.match(statusFilesText, /Warning: 1 untracked file outside this review .*git add.*\n {4}new_module\.js/);
    assert.match(
      statusFilesText,
      /Excluded: 1 tracked file excluded by all reviewer globs .*ignore-paths.*\n {4}README\.md/,
    );
    assert.ok(!statusFilesText.includes(".env"));

    // Running a review never stages untracked files or sends their contents to providers,
    // and its JSON response reports current reviewedCount alongside coverage paths.
    const statusBefore = (await git("status", "--porcelain")).stdout;
    env.PROMPT_PATH = join(home, "prompt.txt");
    const reviewRes = await bb("review", "run", "one", "--mode", "uncommitted");
    assert.equal(reviewRes.coverage.trackedCount, 2);
    assert.equal(reviewRes.coverage.reviewedCount, 1);
    assert.equal(reviewRes.coverage.untrackedCount, 1);
    assert.deepEqual(reviewRes.coverage.untrackedFiles, ["new_module.js"]);
    assert.deepEqual(reviewRes.coverage.excludedFiles, ["README.md"]);
    assert.equal((await git("status", "--porcelain")).stdout, statusBefore);
    const prompt = await readFile(env.PROMPT_PATH, "utf8");
    assert.ok(prompt.includes("example.js"));
    assert.ok(!prompt.includes("new_module.js"));
    assert.ok(!prompt.includes("UNTRACKED_SENTINEL"));
    assert.ok(!prompt.includes(".env"));
    assert.ok(!prompt.includes("SECRET_TOKEN"));

    // Stage the untracked source file and refresh -> warning clears completely and stale review drops reviewedCount to 0.
    await git("add", "new_module.js");
    const afterStage = await bb("status", "--files");
    assert.equal(afterStage.comparisons.uncommitted.coverage.untrackedCount, 0);
    assert.deepEqual(afterStage.comparisons.uncommitted.coverage.untrackedFiles, []);
    assert.equal(afterStage.comparisons.uncommitted.coverage.trackedCount, 3);
    assert.equal(afterStage.comparisons.uncommitted.coverage.reviewedCount, 0);
  });

  test("failed untracked enumeration fails working-tree requests while last-commit-only requests succeed", async (t) => {
    const { cwd, home, env } = await fixture(t);
    const realGit = (await run("which", ["git"])).stdout.trim();
    const failBin = join(home, "fail-git-bin");
    await mkdir(failBin);
    await writeFile(
      join(failBin, "git"),
      `#!/bin/sh
case " $* " in
  *" ls-files -z --others --exclude-standard "*)
    echo "simulated ls-files failure" >&2
    exit 128
    ;;
esac
exec ${JSON.stringify(realGit)} "$@"
`,
      { mode: 0o755 },
    );
    const failEnv = { ...env, PATH: `${failBin}:${env.PATH}` };

    await assert.rejects(run(cli, ["--json", "status"], { cwd, env: failEnv }), /simulated ls-files failure/);
    await assert.rejects(
      run(cli, ["--json", "findings", "list", "--mode", "uncommitted"], { cwd, env: failEnv }),
      /simulated ls-files failure/,
    );

    const lastStatus = JSON.parse(
      (await run(cli, ["--json", "status", "--mode", "last-commit"], { cwd, env: failEnv })).stdout,
    );
    assert.equal(lastStatus.comparisons["last-commit"].coverage.untrackedCount, 0);
    const lastFindings = JSON.parse(
      (await run(cli, ["--json", "findings", "list", "--mode", "last-commit"], { cwd, env: failEnv })).stdout,
    );
    assert.equal(lastFindings.coverage.untrackedCount, 0);
  });
});
