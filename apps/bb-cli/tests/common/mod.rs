use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

pub const BB: &str = env!("CARGO_BIN_EXE_bb");
pub const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

pub struct Repo {
    root: PathBuf,
    pub home: PathBuf,
    pub path: PathBuf,
    pub db: PathBuf,
    bin: PathBuf,
    _temp: TempDir,
}

impl Repo {
    pub fn new(name: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join(name);
        let home = root.join("home");
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir(&path).unwrap();
        let db = home.join("reviews.sqlite");
        let repo = Self {
            root,
            home,
            path,
            db,
            bin,
            _temp: temp,
        };
        repo.git(["init", "-b", "main"]);
        repo
    }

    pub fn dir(&self) -> &Path {
        &self.root
    }

    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        let bin = Path::new(BB).parent().unwrap();
        let path = std::env::join_paths(
            [self.home.as_path(), &self.bin, bin]
                .into_iter()
                .map(Path::to_path_buf)
                .chain(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default(),
                )),
        )
        .unwrap();
        cmd.current_dir(&self.path)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", path)
            .env("BB_DB", &self.db)
            .env("LC_ALL", "C")
            .env(
                "GIT_CONFIG_GLOBAL",
                Path::new(ROOT).join("test/gitconfig-worktree"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
        cmd
    }

    pub fn git(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> String {
        stdout(self.command("git").args(args))
    }

    pub fn bb(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Value {
        parse(&stdout(self.command(BB).arg("--json").args(args)))
    }

    pub fn fail(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> (i32, Value) {
        let out = output(self.command(BB).arg("--json").args(args));
        assert!(!out.status.success(), "{out:?}");
        (
            out.status.code().unwrap(),
            parse(&String::from_utf8(out.stdout).unwrap()),
        )
    }

    pub fn write(&self, path: &str, body: &str) {
        write(self.path.join(path), body);
    }

    pub fn executable(&self, name: &str, body: &str) {
        let path = self.bin.join(name);
        write(&path, body);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

pub fn write(path: impl AsRef<Path>, body: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

pub fn output(cmd: &mut Command) -> Output {
    cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"))
}

pub fn stdout(cmd: &mut Command) -> String {
    let out = output(cmd);
    assert!(
        out.status.success(),
        "{cmd:?}: {}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

pub fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

pub fn review_fixture() -> Repo {
    let repo = Repo::new("repo");
    repo.git(["commit", "--allow-empty", "-m", "base"]);
    repo.write("example.js", "const x=1\n");
    repo.git(["add", "example.js"]);

    for name in ["one", "two", "excluded"] {
        let ignore = if name == "excluded" {
            "ignore-paths: **/*.js\n"
        } else {
            ""
        };
        write(
            repo.home.join(format!(".codex/agents/{name}.md")),
            &format!(
                "---\nname: {name}\nai-review: reviewer\nfinding-sections: Cause, Effect\n{ignore}---\n{name}\n"
            ),
        );
    }
    for runner in ["claude", "codex", "agy"] {
        repo.executable(runner, include_str!("../fixtures/provider.sh"));
    }
    write(
        repo.bin.join("fake-acp.py"),
        include_str!("../fixtures/fake-acp.py"),
    );
    repo
}
