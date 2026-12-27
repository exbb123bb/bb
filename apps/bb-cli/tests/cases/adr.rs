use crate::common::{BB, Repo, parse, stdout, write};

use serde_json::json;
use std::{fs, os::unix::fs::symlink};

fn fixture() -> Repo {
    let repo = Repo::new("repo");
    repo.write("README.md", "# demo\n");
    repo.git(["add", "README.md"]);
    repo.git(["commit", "-m", "initial"]);
    repo
}

#[test]
fn lifecycle_and_status_cascade_leave_review_state_untouched() {
    let repo = fixture();
    let init = repo.bb(["adr", "init"]);
    assert_eq!(init["dir"], "docs/adr");
    assert_eq!(init["created"], true);
    assert!(
        init["agentsSnippet"]
            .as_str()
            .unwrap()
            .contains("bb adr match")
    );
    assert_eq!(repo.bb(["adr", "init"])["created"], false);

    let first = repo.bb([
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
    ]);
    let id = "20260110-use-sqlite-for-local-cache";
    let next = "20260215-switch-cache-to-redis";
    assert_eq!(first["id"], id);
    assert_eq!(first["status"], "proposed");
    assert_eq!(first["path"], format!("docs/adr/{id}.md"));
    assert_eq!(
        repo.fail([
            "adr",
            "new",
            "Use SQLite for Local Cache",
            "--date",
            "2026-01-10"
        ])
        .1["code"],
        "adr_exists"
    );
    assert_eq!(repo.bb(["adr", "list"])["adrs"], json!([]));
    assert_eq!(
        repo.bb(["adr", "list", "--all", "--tag", "storage"])["adrs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        repo.bb(["adr", "status", "use-sqlite", "accepted"])["status"],
        "accepted"
    );

    let second = repo.bb([
        "adr",
        "new",
        "Switch Cache to Redis",
        "--date",
        "2026-02-15",
        "--scope",
        "src/cache/**",
        "--supersedes",
        "20260110",
    ]);
    assert_eq!(second["id"], next);
    assert_eq!(second["supersedes"], json!([id]));
    assert_eq!(
        repo.bb(["adr", "status", next, "accepted"])["superseded"],
        json!([id])
    );
    let old = repo.bb(["adr", "show", "sqlite"]);
    assert_eq!(old["status"], "superseded");
    assert_eq!(old["supersededBy"], json!([next]));
    assert_eq!(
        repo.fail(["adr", "show", "cache"]).1["code"],
        "ambiguous_adr_id"
    );
    assert!(!repo.settings.exists());
}

#[test]
fn match_filters_accepted_adrs_by_scope_and_diff() {
    let repo = fixture();
    for (file, date, status, scope, decision) in [
        (
            "20260101-global",
            "2026-01-01",
            "accepted",
            "",
            "Always log structured JSON.",
        ),
        (
            "20260102-api-only",
            "2026-01-02",
            "accepted",
            "scope: [src/api/**]\n",
            "Validate all payloads with Zod.",
        ),
        (
            "20260103-draft",
            "2026-01-03",
            "proposed",
            "scope: [src/api/**]\n",
            "Draft only.",
        ),
    ] {
        repo.write(&format!("docs/adr/{file}.md"), &format!(
            "---\nstatus: {status}\ndate: {date}\n{scope}---\n\n# Rule\n\n## Context\nCtx\n\n## Decision\n{decision}\n\n## Rejected Alternatives\nManual checks.\n",
        ));
    }
    let ids = |data: serde_json::Value| -> Vec<serde_json::Value> {
        data["adrs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|adr| adr["id"].clone())
            .collect()
    };
    assert_eq!(
        ids(repo.bb(["adr", "match", "src/ui/app.tsx"])),
        ["20260101-global"]
    );
    let api = repo.bb(["adr", "match", "src/api/users.ts", "--full"]);
    assert!(
        api["adrs"][1]["body"]
            .as_str()
            .unwrap()
            .contains("Validate all payloads with Zod")
    );
    assert_eq!(ids(api), ["20260101-global", "20260102-api-only"]);
    repo.write("src/api/users.ts", "export const a = 1;\n");
    repo.git(["add", "src/api/users.ts"]);
    repo.git(["commit", "-m", "add api"]);
    repo.write("src/api/users.ts", "export const a = 2;\n");
    let matched = repo.bb(["adr", "match", "--diff", "--mode", "uncommitted"]);
    assert_eq!(matched["paths"], json!(["src/api/users.ts"]));
    assert_eq!(ids(matched), ["20260101-global", "20260102-api-only"]);
}

#[test]
fn check_enforces_forbid_require_and_forbid_path() {
    let repo = fixture();
    repo.write(
        "docs/adr/20260301-db-access.md",
        r#"---
status: accepted
date: 2026-03-01
scope:
  - src/**
rules:
  - forbid: "from ['\"]@prisma/client['\"]"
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
"#,
    );
    let prisma = "import { PrismaClient } from '@prisma/client';\n";
    repo.write("src/api/users.ts", prisma);
    repo.write("src/repositories/users.ts", prisma);
    repo.write("src/legacy/old.ts", "export const x = 1;\n");
    let schema = repo.bb(["adr", "check", "--schema-only"]);
    assert_eq!(schema["ok"], true);
    assert_eq!(schema["checkedFiles"], 0);
    let (status, full) = repo.fail(["adr", "check"]);
    assert_eq!(status, 1);
    assert_eq!(full["ok"], false);
    assert_eq!(full["schemaErrors"], json!([]));
    let violations = full["ruleViolations"].as_array().unwrap();
    assert_eq!(violations.len(), 3);
    assert!(
        violations
            .iter()
            .any(|v| v["file"] == "src/api/users.ts" && v["kind"] == "forbid" && v["line"] == 1)
    );
    assert!(
        violations
            .iter()
            .any(|v| v["file"] == "src/api/users.ts" && v["kind"] == "require")
    );
    assert!(
        violations
            .iter()
            .any(|v| v["file"] == "src/legacy/old.ts" && v["kind"] == "forbid-path")
    );
    repo.write(
        "src/api/users.ts",
        "// @validated\nimport { usersRepo } from '../repositories/users';\n",
    );
    fs::remove_file(repo.path.join("src/legacy/old.ts")).unwrap();
    assert_eq!(repo.bb(["adr", "check"])["ok"], true);
}

#[test]
fn explicit_adr_dir_overrides_environment_and_rejects_symlinks() {
    let repo = fixture();
    let init = |args: &[&str]| {
        parse(&stdout(
            repo.command(BB)
                .env("BB_ADR_DIR", "custom/decisions")
                .arg("--json")
                .args(args),
        ))
    };
    assert_eq!(init(&["adr", "init"])["dir"], "custom/decisions");
    assert_eq!(
        init(&["adr", "--dir", "override/adrs", "init"])["dir"],
        "override/adrs"
    );
    symlink(
        repo.path.join("override/adrs"),
        repo.path.join("linked-adrs"),
    )
    .unwrap();
    assert_eq!(
        repo.fail(["adr", "--dir", "linked-adrs", "list"]).1["code"],
        "symlink_adr_dir"
    );
}

#[test]
fn review_skips_adr_reviewer_until_decisions_exist_and_injects_violations() {
    let repo = fixture();
    let prompts = repo.home.join("prompts.log");
    repo.executable("claude", r#"#!/bin/bash
if [ "$1" = "--help" ]; then echo "usage"; exit 0; fi
cat >> "$PROMPT_LOG"
printf '\n---PROMPT-END---\n' >> "$PROMPT_LOG"
printf '{"type":"result","subtype":"success","session_id":"s1","structured_output":{"comments":[]},"usage":{"input_tokens":10,"output_tokens":2}}\n'
"#);
    write(
        repo.path.join(".claude/agents/reviewer-adr.md"),
        "---\nname: reviewer-adr\nai-review: reviewer\nfinding-sections: Decision, Conflict\n---\nCheck ADRs.\n",
    );
    write(
        repo.path.join(".claude/agents/reviewer-demo.md"),
        "---\nname: reviewer-demo\nai-review: reviewer\nfinding-sections: Problem\n---\nDemo reviewer.\n",
    );
    repo.write("src/app.ts", "export const v = 1;\n");
    repo.git(["add", "src/app.ts"]);
    repo.git(["commit", "-m", "add app"]);
    repo.write("src/app.ts", "export const v = eval('2');\n");
    let review = |args: &[&str]| {
        stdout(
            repo.command(BB)
                .env("BB_RUNNER", "claude")
                .env("PROMPT_LOG", &prompts)
                .args(["--json", "review", "run", "--mode", "uncommitted"])
                .args(args),
        )
    };
    review(&["reviewer-adr"]);
    assert!(!prompts.exists());
    repo.write(
        "docs/adr/20260401-no-eval.md",
        r#"---
status: accepted
date: 2026-04-01
scope: [src/**]
rules:
  - forbid: "eval\\("
    message: "Never use eval()"
---

# Forbid eval

## Context
Security risk.

## Decision
Never call eval() in src/.

## Rejected Alternatives
- Allowing eval with sanitization.
"#,
    );
    review(&["reviewer-adr", "reviewer-demo", "--force"]);
    let log = fs::read_to_string(prompts).unwrap();
    for expected in [
        "Applicable accepted ADRs",
        "20260401-no-eval",
        "Never call eval() in src/",
        "Deterministic ADR rule violations on changed files",
        "src/app.ts:1: Never use eval()",
    ] {
        assert!(log.contains(expected), "missing {expected:?} in {log}");
    }
}
