use super::super::view::{
    AMBER, BLUE, ERROR, Frame, Hit, MUTED, SUCCESS, Surface::Plain, TEXT, status_badge, truncate,
    wrap,
};
use super::*;
mod actions;
mod coverage;
mod detail;
mod fix;
mod list;
use unicode_width::UnicodeWidthStr;

fn severity_style(severity: &str) -> (&'static str, crossterm::style::Color) {
    match severity {
        "critical" => ("Critical", ERROR),
        "major" => ("Major", AMBER),
        "minor" => ("Minor", BLUE),
        _ => ("Info", MUTED),
    }
}

fn decision_style(mark: &str) -> Option<(&'static str, crossterm::style::Color, bool)> {
    match mark {
        "queued" => Some(("queued", SUCCESS, true)),
        "dismissed" => Some(("dismissed", MUTED, false)),
        "fixing" => Some(("fixing", BLUE, true)),
        "fixed" => Some(("fixed", SUCCESS, false)),
        _ => None,
    }
}

fn mode_status(data: &Snapshot, mode: Mode) -> (String, crossterm::style::Color) {
    let snap = data.comparison(mode);
    let jobs = items(&snap["reviewers"]);
    let running = jobs.iter().filter(|r| r["running"] == true).count();
    let failed = jobs.iter().filter(|r| r["failure"].is_string()).count();
    let (mut label, mut color) = if running > 0 {
        (format!("{running} running"), BLUE)
    } else if failed > 0 {
        (format!("{failed} failed"), ERROR)
    } else if jobs.iter().any(|r| r["ran"] == true && r["stale"] != true) {
        ("Complete".into(), SUCCESS)
    } else if jobs.iter().any(|r| r["stale"] == true) {
        ("Stale".into(), AMBER)
    } else if snap["error"].is_string() {
        return (s(&snap["error"]).into(), MUTED);
    } else if data.is_loading() {
        return ("Loading…".into(), MUTED);
    } else if jobs.is_empty() {
        ("No reviewers".into(), MUTED)
    } else {
        ("No reviews".into(), MUTED)
    };
    if let Some(untracked) = snap["coverage"]["untrackedCount"]
        .as_u64()
        .filter(|&n| n > 0)
    {
        label.push_str(&format!(" · {untracked} untracked"));
        if color == SUCCESS || color == MUTED {
            color = AMBER;
        }
    }
    (label, color)
}

fn profile(p: &Agent) -> String {
    [&p.runner, &p.model, &p.effort]
        .map(|v| if v.is_empty() { "default" } else { v.as_str() })
        .join(" · ")
}

fn flags(r: &Value) -> String {
    format!(
        "{}{}",
        if r["stale"] == true { " · stale" } else { "" },
        if r["unavailable"] == true {
            " · unavailable"
        } else {
            ""
        }
    )
}

fn location(r: &Value) -> String {
    format!(
        "{}{}",
        s(&r["file"]),
        r["line"]
            .as_u64()
            .map(|l| format!(":{l}"))
            .unwrap_or_default()
    )
}

fn job_row(r: Job<'_>) -> (String, &'static str, crossterm::style::Color) {
    let (state, color) = if r.running {
        (r.phase, BLUE)
    } else if r.failure.is_some() {
        ("Failed", ERROR)
    } else if !r.ran {
        ("Not run", MUTED)
    } else if r.stale {
        ("Stale", AMBER)
    } else {
        ("Current", SUCCESS)
    };
    let action = if r.running {
        "Cancel"
    } else if r.ran {
        "Re-run"
    } else {
        "Run"
    };
    let failure = r.failure.unwrap_or_default();
    let name = r.name.strip_prefix("reviewer-").unwrap_or(r.name);
    let left = format!("{name} · {state}  {failure}");
    (left, action, color)
}

pub(in crate::ui) fn draw_panel(f: &mut Frame, ui: &mut Ui) -> &'static str {
    let mut hint = "j/k move · Enter select";
    if ui.review.panel == Panel::List && ui.review.draft.is_none() {
        list::draw(f, ui);
        return hint;
    }
    if let Some(d) = &ui.review.draft {
        f.text_dialog(
            &format!("Note · {} · {}", d.row.mode.as_str(), d.row.identity().1),
            &d.text,
            d.cursor,
        );
        hint = "Esc save · Ctrl-G discard";
    } else {
        match ui.review.panel {
            Panel::List => unreachable!(),
            Panel::Actions => {
                f.dialog_title("Actions", BLUE);
                f.menu(
                    ui.review.pos,
                    ACTIONS
                        .iter()
                        .map(|(key, label)| (format!("{key}   {label}"), None))
                        .collect(),
                );
            }
            Panel::Modes => {
                f.dialog_title("Run selected · choose comparison", BLUE);
                let labels = ["Branch", "Last commit", "Uncommitted"];
                f.menu(
                    ui.review.pos,
                    MODES
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let (status, color) = mode_status(&ui.snapshot, *m);
                            (labels[i].to_owned(), Some((status, color)))
                        })
                        .collect(),
                );
                hint = "Enter run · Esc cancel";
            }
            Panel::Queues => {
                f.dialog_title("Choose a queue to preview", BLUE);
                f.menu(
                    ui.review.pos,
                    ui.review
                        .choices
                        .iter()
                        .map(|n| {
                            (
                                if n.is_empty() {
                                    "All".into()
                                } else {
                                    n.clone()
                                },
                                None,
                            )
                        })
                        .collect(),
                );
            }
            Panel::Preview | Panel::Receipt => hint = fix::draw(f, ui),
            Panel::Coverage => hint = coverage::draw(f, ui),
        }
    }

    hint
}
