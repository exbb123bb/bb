mod agent;
mod workspace;

use agent::Agents;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{Manager, State};

type Reply<T> = Result<T, String>;
struct Desktop {
    dir: PathBuf,
    repos: Mutex<Vec<String>>,
    allowed: Mutex<HashSet<String>>,
    agents: Agents,
}
type App = Arc<Desktop>;

fn name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}
impl Desktop {
    fn check(&self, path: &str) -> Reply<()> {
        if self.allowed.lock().unwrap().contains(path)
            && Path::new(path)
                .canonicalize()
                .is_ok_and(|p| p == Path::new(path))
        {
            Ok(())
        } else {
            Err("Worktree unavailable. Refresh the workspace.".into())
        }
    }
    fn save(&self, repo: String, add: bool) -> Reply<()> {
        let mut repos = self.repos.lock().unwrap();
        let mut next = repos.clone();
        if add {
            if !next.contains(&repo) {
                next.push(repo)
            }
        } else {
            next.retain(|p| p != &repo)
        }
        let tmp = self.dir.join("repos.tmp");
        fs::write(&tmp, json!(next).to_string())
            .and_then(|_| fs::rename(tmp, self.dir.join("repos.json")))
            .map_err(|e| e.to_string())?;
        *repos = next;
        Ok(())
    }
    fn list(&self) -> Value {
        let repos = self.repos.lock().unwrap().clone();
        let mut allowed = HashSet::new();
        let mut groups = vec![];
        for repo in repos {
            let mut group = json!({"name":name(&repo),"repo":repo,"trees":[]});
            match workspace::trees(&repo) {
                Ok(mut trees) => {
                    trees.retain_mut(|tree| {
                        let Some(p) = tree["path"]
                            .as_str()
                            .and_then(|s| fs::canonicalize(s).ok())
                            .and_then(|p| p.into_os_string().into_string().ok())
                        else {
                            return false;
                        };
                        allowed.insert(p.clone());
                        tree["path"] = json!(p);
                        true
                    });
                    group["trees"] = json!(trees)
                }
                Err(e) => group["error"] = json!(e),
            }
            groups.push(group)
        }
        *self.allowed.lock().unwrap() = allowed;
        json!(groups)
    }
}
async fn background<T: Send + 'static>(f: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn register(state: State<'_, App>) -> Reply<()> {
    let Some(folder) = rfd::AsyncFileDialog::new()
        .set_title("Choose a trusted Git repository")
        .pick_folder()
        .await
    else {
        return Ok(());
    };
    let app = state.inner().clone();
    let repo = folder
        .path()
        .to_str()
        .ok_or("Unsupported folder name")?
        .to_owned();
    background(move || {
        let trees = workspace::trees(&repo)?;
        let main = trees
            .iter()
            .find(|t| t["main"] == true)
            .and_then(|t| t["path"].as_str())
            .ok_or("Main checkout unavailable")?;
        app.save(main.to_string(), true)
    })
    .await
}
#[tauri::command]
async fn catalog(state: State<'_, App>) -> Reply<Value> {
    let app = state.inner().clone();
    background(move || Ok(app.list())).await
}
#[tauri::command]
fn forget(state: State<App>, repo: String) -> Reply<()> {
    if state.agents.running() {
        return Err("Wait for running tasks before removing repositories.".into());
    }
    state.save(repo, false)
}
#[tauri::command]
async fn create(state: State<'_, App>, repo: String, branch: String) -> Reply<String> {
    if !state.repos.lock().unwrap().contains(&repo) {
        return Err("Unknown repository".into());
    }
    background(move || workspace::create(&repo, &branch)).await
}
#[tauri::command]
async fn inspect(state: State<'_, App>, path: String) -> Reply<Value> {
    state.check(&path)?;
    background(move || workspace::inspect(&path)).await
}
#[tauri::command]
async fn diff(state: State<'_, App>, path: String, file: String) -> Reply<String> {
    state.check(&path)?;
    background(move || workspace::diff(&path, &file)).await
}
#[tauri::command]
async fn decide(
    state: State<'_, App>,
    path: String,
    id: String,
    scope: String,
    mark: String,
) -> Reply<()> {
    state.check(&path)?;
    background(move || workspace::mark(&path, &id, &scope, &mark)).await
}
#[tauri::command]
async fn rex(state: State<'_, App>, path: String) -> Reply<()> {
    state.check(&path)?;
    background(move || workspace::open(&path)).await
}
#[tauri::command]
async fn models(state: State<'_, App>, path: String) -> Reply<Value> {
    state.check(&path)?;
    background(move || agent::models(path)).await
}
#[tauri::command]
fn send(
    state: State<App>,
    path: String,
    prompt: String,
    model: String,
    effort: String,
) -> Reply<()> {
    state.check(&path)?;
    state.agents.send(&path, prompt, &model, &effort)
}
#[tauri::command]
fn stop(state: State<App>, path: String) -> Reply<()> {
    state.agents.stop(&path)
}
fn preview(session: &Value) -> Option<&str> {
    session["error"].as_str().or_else(|| {
        let last = session["messages"].as_array()?.last()?;
        if last["role"] != "assistant" {
            return None;
        }
        last["text"].as_str()
    })
}

#[tauri::command]
async fn reviews(state: State<'_, App>) -> Reply<Vec<Value>> {
    let mut paths: Vec<_> = state.allowed.lock().unwrap().iter().cloned().collect();
    paths.sort();
    background(move || {
        let mut entries = vec![];
        for path in paths {
            let preview = match workspace::pending(&path) {
                Ok(0) => continue,
                Ok(1) => "1 open finding".to_owned(),
                Ok(n) => format!("{n} open findings"),
                Err(error) => format!("Review unavailable · {error}"),
            };
            entries.push(json!({"path":path, "preview":preview, "review":true}));
        }
        Ok(entries)
    })
    .await
}

#[tauri::command]
async fn activity(state: State<'_, App>, selected: String) -> Reply<Value> {
    let app = state.inner().clone();
    background(move || {
        let mut inbox = vec![];
        let mut running = vec![];
        let mut current = Value::Null;
        let paths = app.allowed.lock().unwrap().clone();
        for path in paths {
            let session = app.agents.snapshot(&path);
            if session["running"] == true {
                running.push(path.clone());
            } else if let Some(text) = preview(&session) {
                let excerpt: String = text.chars().take(180).collect();
                inbox.push(
                    json!({"path":path,"failed":session["error"].is_string(),"preview":excerpt}),
                );
            }
            if path == selected {
                current = session;
            }
        }
        inbox.sort_by_key(|i| (i["failed"] != true, i["path"].to_string()));
        running.sort();
        Ok(json!({"session":current,"inbox":inbox,"running":running}))
    })
    .await
}

fn main() {
    // Finder does not load the user's shell profile. Set PATH before starting any threads.
    let home = std::env::var("HOME").expect("Missing home directory");
    let path = std::env::var("PATH").unwrap_or_default();
    unsafe {
        std::env::set_var(
            "PATH",
            format!("{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:{path}"),
        )
    };
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            fs::create_dir_all(&dir)?;
            let repos = match fs::read(dir.join("repos.json")) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e.into()),
            };
            app.manage(Arc::new(Desktop {
                agents: Agents::new(dir.clone()),
                dir,
                repos: Mutex::new(repos),
                allowed: Mutex::default(),
            }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            catalog, register, forget, create, inspect, diff, decide, rex, models, send, stop,
            activity, reviews
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.state::<App>().agents.running()
            {
                api.prevent_close();
                rfd::MessageDialog::new()
                    .set_title("Codex is running")
                    .set_description("Stop active tasks or let them finish before closing bbui.")
                    .show();
            }
        })
        .build(tauri::generate_context!())
        .expect("Could not start bbui")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event
                && app.state::<App>().agents.running()
            {
                api.prevent_exit();
                rfd::MessageDialog::new()
                    .set_title("Codex is running")
                    .set_description("Stop active tasks or let them finish before quitting bbui.")
                    .show();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_prioritizes_errors_and_omits_unanswered_prompts() {
        let mut session = json!({"messages":[{"role":"user","text":"hello"}]});
        assert_eq!(preview(&session), None);
        session["messages"][0]["role"] = json!("assistant");
        assert_eq!(preview(&session), Some("hello"));
        session["error"] = json!("interrupted");
        assert_eq!(preview(&session), Some("interrupted"));
    }

    #[test]
    #[ignore = "requires an installed bb executable and git"]
    fn local_bb_checkout() {
        let dir = std::env::temp_dir().join(format!("bbui-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-b", "main"]);
        fs::write(dir.join("note"), "initial\n").unwrap();
        git(&["add", "note"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "initial",
        ]);
        fs::write(dir.join("note"), "next\n").unwrap();
        let repo = dir.to_str().unwrap();
        let desktop = Desktop {
            dir: dir.clone(),
            repos: Mutex::new(vec![repo.to_owned()]),
            allowed: Mutex::default(),
            agents: Agents::new(dir.clone()),
        };
        assert!(desktop.check(repo).is_err());
        assert_eq!(desktop.list()[0]["trees"][0]["dirty"], true);
        desktop.check(repo).unwrap();
        assert!(desktop.check("/").is_err());
        let details = workspace::inspect(repo).unwrap();
        assert!(details["error"].is_null(), "{details}");
        assert_eq!(details["files"][0]["path"], "note");
        assert!(workspace::diff(repo, "note").unwrap().contains("+next"));
        fs::remove_dir_all(dir).unwrap();
    }
}
