use super::shell_quote;
use anyhow::{Result, ensure};
use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalApp {
    Tmux,
    Kitty,
    WezTerm,
    Alacritty,
    Ghostty,
    AppleTerminal,
    Warp,
    ITerm,
}

impl TerminalApp {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
            Self::Kitty => "kitty",
            Self::WezTerm => "wezterm",
            Self::Alacritty => "alacritty",
            Self::Ghostty => "ghostty",
            Self::AppleTerminal => "terminal",
            Self::Warp => "warp",
            Self::ITerm => "iterm",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
            Self::Kitty => "kitty",
            Self::WezTerm => "WezTerm",
            Self::Alacritty => "Alacritty",
            Self::Ghostty => "Ghostty",
            Self::AppleTerminal => "Terminal",
            Self::Warp => "Warp",
            Self::ITerm => "iTerm",
        }
    }
}

pub fn detect_terminal_app_from_env(
    tmux: Option<&str>,
    kitty_window_id: Option<&str>,
    term_program: Option<&str>,
) -> Option<TerminalApp> {
    if tmux.is_some_and(|v| !v.is_empty()) {
        return Some(TerminalApp::Tmux);
    }
    if kitty_window_id.is_some_and(|v| !v.is_empty()) {
        return Some(TerminalApp::Kitty);
    }
    match term_program?.to_ascii_lowercase().as_str() {
        "tmux" => Some(TerminalApp::Tmux),
        "kitty" => Some(TerminalApp::Kitty),
        "wezterm" => Some(TerminalApp::WezTerm),
        "alacritty" => Some(TerminalApp::Alacritty),
        "ghostty" => Some(TerminalApp::Ghostty),
        "apple_terminal" => Some(TerminalApp::AppleTerminal),
        "warpterminal" | "warp" => Some(TerminalApp::Warp),
        "iterm.app" | "iterm2" => Some(TerminalApp::ITerm),
        _ => None,
    }
}

pub fn detect_terminal_app() -> Option<TerminalApp> {
    let tmux = env::var("TMUX").ok();
    let kitty = env::var("KITTY_WINDOW_ID").ok();
    let term_program = env::var("TERM_PROGRAM").ok();
    detect_terminal_app_from_env(tmux.as_deref(), kitty.as_deref(), term_program.as_deref())
}

pub fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn shell_cd_command(path: &str) -> String {
    format!("cd {}", shell_quote(path))
}

/// Pure command planner for opening a path in a detected terminal emulator.
pub fn terminal_command(
    term: TerminalApp,
    path: &str,
    is_macos: bool,
) -> Option<(&'static str, Vec<String>)> {
    match term {
        TerminalApp::Tmux => Some(("tmux", vec!["new-window".into(), "-c".into(), path.into()])),
        TerminalApp::Kitty => Some((
            "kitty",
            vec![
                "@".into(),
                "launch".into(),
                "--type=tab".into(),
                "--cwd".into(),
                path.into(),
            ],
        )),
        TerminalApp::WezTerm => Some((
            "wezterm",
            vec!["cli".into(), "spawn".into(), "--cwd".into(), path.into()],
        )),
        TerminalApp::Alacritty => Some((
            "alacritty",
            vec![
                "msg".into(),
                "create-window".into(),
                "--working-directory".into(),
                path.into(),
            ],
        )),
        TerminalApp::Ghostty => {
            is_macos.then(|| ("open", vec!["-a".into(), "Ghostty".into(), path.into()]))
        }
        TerminalApp::AppleTerminal => {
            is_macos.then(|| ("open", vec!["-a".into(), "Terminal".into(), path.into()]))
        }
        TerminalApp::Warp => {
            is_macos.then(|| ("open", vec!["-a".into(), "Warp".into(), path.into()]))
        }
        TerminalApp::ITerm => is_macos.then(|| {
            let cd = applescript_escape(&shell_cd_command(path));
            let script = format!(
                concat!(
                    "tell application \"iTerm2\"\n",
                    "  if (count of windows) > 0 then\n",
                    "    tell current window\n",
                    "      create tab with default profile\n",
                    "      tell current session to write text \"{cd}\"\n",
                    "    end tell\n",
                    "  else\n",
                    "    create window with default profile\n",
                    "    tell current session of current window to write text \"{cd}\"\n",
                    "  end if\n",
                    "end tell",
                ),
                cd = cd
            );
            ("osascript", vec!["-e".into(), script])
        }),
    }
}

pub fn try_open_in_terminal(term: TerminalApp, path: &str) -> bool {
    let Some((bin, args)) = terminal_command(term, path, cfg!(target_os = "macos")) else {
        return false;
    };
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn run_shell(path: &Path) -> Result<()> {
    run_shell_with_output(path, false)
}

pub fn run_shell_with_output(path: &Path, json_output: bool) -> Result<()> {
    let shell = env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let mut command = Command::new(&shell);
    command.current_dir(path);
    if json_output {
        command.stdout(Stdio::from(std::io::stderr()));
    }
    let status = command.status()?;
    ensure!(
        status.success(),
        "Shell exited with status {}",
        status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string())
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_terminal_apps_from_env() {
        assert_eq!(
            detect_terminal_app_from_env(Some("/tmp/tmux-501/default,1,0"), None, Some("ghostty")),
            Some(TerminalApp::Tmux)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, Some("42"), None),
            Some(TerminalApp::Kitty)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("ghostty")),
            Some(TerminalApp::Ghostty)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("iTerm.app")),
            Some(TerminalApp::ITerm)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("Apple_Terminal")),
            Some(TerminalApp::AppleTerminal)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("WezTerm")),
            Some(TerminalApp::WezTerm)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("Alacritty")),
            Some(TerminalApp::Alacritty)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("WarpTerminal")),
            Some(TerminalApp::Warp)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("vscode")),
            None
        );
        assert_eq!(detect_terminal_app_from_env(None, None, None), None);
    }

    #[test]
    fn detect_terminal_app_handles_empty_vars_case_and_aliases() {
        assert_eq!(
            detect_terminal_app_from_env(Some(""), Some(""), Some("WARP")),
            Some(TerminalApp::Warp)
        );
        assert_eq!(
            detect_terminal_app_from_env(Some(""), Some(""), Some("iTerm2")),
            Some(TerminalApp::ITerm)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("TMUX")),
            Some(TerminalApp::Tmux)
        );
        assert_eq!(
            detect_terminal_app_from_env(None, None, Some("KITTY")),
            Some(TerminalApp::Kitty)
        );
    }

    #[test]
    fn terminal_command_builds_platform_commands_and_escapes_paths() {
        assert_eq!(
            terminal_command(TerminalApp::Tmux, "/tmp/wt", false),
            Some((
                "tmux",
                vec!["new-window".into(), "-c".into(), "/tmp/wt".into()]
            ))
        );
        assert_eq!(
            terminal_command(TerminalApp::Kitty, "/tmp/wt", false),
            Some((
                "kitty",
                vec![
                    "@".into(),
                    "launch".into(),
                    "--type=tab".into(),
                    "--cwd".into(),
                    "/tmp/wt".into(),
                ]
            ))
        );
        assert_eq!(
            terminal_command(TerminalApp::Ghostty, "/tmp/wt", false),
            None
        );
        assert_eq!(
            terminal_command(TerminalApp::Ghostty, "/tmp/wt", true),
            Some((
                "open",
                vec!["-a".into(), "Ghostty".into(), "/tmp/wt".into()]
            ))
        );
        let (bin, args) = terminal_command(TerminalApp::ITerm, "/tmp/it's", true).unwrap();
        assert_eq!(bin, "osascript");
        assert_eq!(args[0], "-e");
        assert!(args[1].contains("cd '/tmp/it'\\\"'\\\"'s'"));
    }

    #[test]
    fn shell_cd_and_applescript_escaping() {
        assert_eq!(
            shell_cd_command("/tmp/it's a dir"),
            "cd '/tmp/it'\"'\"'s a dir'"
        );
        assert_eq!(applescript_escape(r#"cd "a\b""#), r#"cd \"a\\b\""#);
    }
}
