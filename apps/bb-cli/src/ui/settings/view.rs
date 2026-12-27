use super::{CONFIG_ROWS, ConfigField, Panel, Profiles, Role, Settings, s, usage::Usage};
use crate::ui::view::{
    AMBER, BLUE, ERROR, Frame, Hit, MENU_TOP, MUTED, SUCCESS, Surface::Plain, TEXT, truncate,
};
use unicode_width::UnicodeWidthStr;

const WIDE_THRESHOLD: usize = 84;
// Grouped profiles occupy y = 2..=10 (Review header + 3 rows + blank + Fix header + 3 rows),
// followed by a blank row at y = 11, then Usage header at y = 12 and rule at y = 13.
const NARROW_USAGE_HEADER: usize = MENU_TOP + CONFIG_ROWS.len() + 4;
const NARROW_USAGE_TOP: usize = NARROW_USAGE_HEADER + 2;

fn wide_split(w: usize) -> Option<usize> {
    (w >= WIDE_THRESHOLD).then(|| (w * 52 / 100).clamp(40, 62))
}

impl Frame {
    pub fn usage_height(&self) -> usize {
        if wide_split(self.w).is_some() {
            self.h.saturating_sub(MENU_TOP + 2)
        } else {
            self.h.saturating_sub(NARROW_USAGE_TOP + 2)
        }
    }

    pub fn usage_at(&self, x: usize, y: usize) -> bool {
        let height = self.usage_height();
        if height == 0 {
            return false;
        }
        if let Some(split) = wide_split(self.w) {
            x > split && (self.top..self.top + MENU_TOP + height).contains(&y)
        } else {
            (self.top + NARROW_USAGE_HEADER..self.top + NARROW_USAGE_TOP + height).contains(&y)
        }
    }
}

fn quota_label(
    label: &str,
    reset: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let Some(reset) = reset else {
        return label.to_owned();
    };
    let duration = reset.signed_duration_since(now);
    if duration <= chrono::TimeDelta::zero() {
        return format!("{label} (resetting)");
    }
    let minutes = (duration.num_seconds() + 30) / 60;
    let reset = match minutes {
        0..60 => format!("{minutes}m"),
        60..2880 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ => format!("{}d {}h", minutes / 1440, minutes / 60 % 24),
    };
    format!("{label} ({reset})")
}

fn usage_bar_parts(percent: f64, width: usize) -> (String, String, crossterm::style::Color) {
    let clamped = percent.clamp(0.0, 100.0);
    let fill = ((clamped / 100.0) * width as f64).round() as usize;
    let fill = fill.min(width);
    let color = if percent >= 90.0 {
        ERROR
    } else if percent >= 70.0 {
        AMBER
    } else {
        BLUE
    };
    (
        "━".repeat(fill),
        "─".repeat(width.saturating_sub(fill)),
        color,
    )
}

enum UsageRow {
    Blank,
    Provider(String),
    Metric {
        label: String,
        percent: String,
    },
    Bar {
        filled: String,
        track: String,
        color: crossterm::style::Color,
    },
    Status(String),
}

fn field_label(field: ConfigField) -> &'static str {
    match field {
        ConfigField::Runner => "Runner",
        ConfigField::Model => "Model",
        ConfigField::Effort => "Effort",
    }
}

fn draw_profiles(
    f: &mut Frame,
    settings: &Settings,
    profiles: &Profiles,
    col_w: usize,
    hit_w: usize,
) {
    let bottom = f.h.saturating_sub(2);
    let right_edge = col_w.saturating_sub(2);
    let groups = [("Review", MENU_TOP, 0..3), ("Fix", MENU_TOP + 5, 3..6)];

    for (heading, header_y, range) in groups {
        if header_y >= bottom {
            break;
        }
        f.bold(true);
        f.line_ellipsis(2, header_y, col_w.saturating_sub(4), heading, TEXT, None);
        f.bold(false);

        for (offset, i) in range.enumerate() {
            let y = header_y + 1 + offset;
            if y >= bottom {
                break;
            }
            let (role, field, _) = CONFIG_ROWS[i];
            let active = settings.pos == i;
            let saved = &settings.config[role.key()];
            let resolved = profiles.profile(role);
            let (badge, color) = match field {
                ConfigField::Runner => {
                    let val = s(&saved["runner"]);
                    let res = resolved.runner.as_str();
                    if !res.is_empty() && res != val {
                        (format!("{val} (env: {res})"), AMBER)
                    } else {
                        (val.to_owned(), BLUE)
                    }
                }
                ConfigField::Model => {
                    let val = s(&saved["model"]);
                    if val.is_empty() {
                        ("default".into(), MUTED)
                    } else {
                        (val.to_owned(), TEXT)
                    }
                }
                ConfigField::Effort => {
                    let val = s(&saved["effort"]);
                    if val.is_empty() {
                        ("default".into(), MUTED)
                    } else {
                        (val.to_owned(), TEXT)
                    }
                }
            };

            f.surface(Plain);
            f.row_indicator(0, y, active, true, Some(Hit::Row(i)));
            let label = field_label(field);
            let label_color = if active { TEXT } else { MUTED };
            let max_badge_w = right_edge.saturating_sub(2 + label.width() + 2);
            let badge_clipped = truncate(&badge, max_badge_w);
            let badge_w = badge_clipped.width();
            let label_w = right_edge.saturating_sub(2 + badge_w + 1);
            f.bold(active);
            f.line_ellipsis(2, y, label_w, label, label_color, Some(Hit::Row(i)));
            if badge_w > 0 {
                let bx = right_edge.saturating_sub(badge_w);
                if bx > 2 + label.width() {
                    f.line(bx, y, badge_w, &badge_clipped, color, Some(Hit::Row(i)));
                }
            }
            f.bold(false);
            f.add_hit(0, hit_w, y, Hit::Row(i));
        }
    }
}

fn draw_usage(f: &mut Frame, usage: &mut Usage, x: usize, top: usize, avail_w: usize) {
    let height = f.usage_height();
    if height == 0 || avail_w == 0 {
        return;
    }
    let bar_w = avail_w.min(36);
    let mut rows = Vec::new();
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
    for (provider, limits) in crate::providers::usage::Provider::ALL
        .into_iter()
        .zip(&usage.limits)
    {
        if limits.is_empty() {
            continue;
        }
        if !rows.is_empty() {
            rows.push(UsageRow::Blank);
        }
        rows.push(UsageRow::Provider(format!(
            "{} quota used",
            provider.name()
        )));
        for limit in limits {
            let percent = limit.percent();
            let (filled, track, color) = usage_bar_parts(percent, bar_w);
            let percent_str = format!("{percent:.0}%");
            let label = truncate(
                &quota_label(&limit.label, limit.resets_at, now),
                bar_w.saturating_sub(percent_str.width() + 1),
            );
            rows.push(UsageRow::Metric {
                label,
                percent: percent_str,
            });
            rows.push(UsageRow::Bar {
                filled,
                track,
                color,
            });
        }
    }
    if rows.is_empty() || usage.loading() {
        let status = if usage.loading() {
            "Refreshing quotas…"
        } else {
            "No quota data available."
        };
        rows.push(UsageRow::Status(status.to_owned()));
    }
    usage.offset = usage.offset.min(rows.len().saturating_sub(height));
    f.surface(Plain);
    for (index, row) in rows.iter().skip(usage.offset).take(height).enumerate() {
        let y = top + index;
        match row {
            UsageRow::Blank => {}
            UsageRow::Provider(title) => {
                f.bold(true);
                f.line_ellipsis(x, y, avail_w, title, BLUE, None);
                f.bold(false);
            }
            UsageRow::Metric { label, percent } => {
                let pw = percent.width();
                let label_w = bar_w.saturating_sub(pw + 1);
                f.line_ellipsis(x, y, label_w, label, TEXT, None);
                let px = x + bar_w.saturating_sub(pw);
                f.line(px, y, pw, percent, MUTED, None);
            }
            UsageRow::Bar {
                filled,
                track,
                color,
            } => {
                let fw = filled.width();
                if fw > 0 {
                    f.line(x, y, fw, filled, *color, None);
                }
                if !track.is_empty() {
                    f.dim(true);
                    f.line(x + fw, y, track.width(), track, MUTED, None);
                    f.dim(false);
                }
            }
            UsageRow::Status(status) => {
                f.line_ellipsis(x, y, avail_w, status, MUTED, None);
            }
        }
    }
    if rows.len() > height {
        f.scrollbar(f.w.saturating_sub(1), top, height, rows.len(), usage.offset);
    }
}

impl Settings {
    pub(in crate::ui) fn draw(&mut self, f: &mut Frame, profiles: &Profiles) -> &'static str {
        let (w, h) = (f.w, f.h);
        if let Some(m) = &self.model_edit {
            let role_label = match m.role {
                Role::Review => "Review",
                Role::Fix => "Fix",
            };
            f.text_dialog(&format!("{role_label} · Custom model"), &m.text, m.cursor);
            if h > 7 {
                f.line_ellipsis(
                    2,
                    5,
                    w.saturating_sub(4),
                    "Leave blank for default",
                    MUTED,
                    None,
                );
            }
            return "Enter save · Esc cancel";
        }
        match self.panel {
            Panel::Config => {
                let bottom = h.saturating_sub(2);
                if let Some(split) = wide_split(w) {
                    f.bold(true);
                    f.line_ellipsis(
                        2,
                        0,
                        split.saturating_sub(3),
                        "Repository profiles",
                        BLUE,
                        None,
                    );
                    f.line_ellipsis(
                        split + 3,
                        0,
                        w.saturating_sub(split + 4),
                        "Provider quotas",
                        BLUE,
                        None,
                    );
                    f.bold(false);
                    f.rule_h(0, 1, w);
                    f.border(split, 1, "┬", false);
                    for y in MENU_TOP..bottom {
                        f.border(split, y, "│", false);
                    }
                    draw_profiles(f, self, profiles, split, split);
                    let ux = split + 3;
                    let avail_w = w.saturating_sub(ux + 2);
                    draw_usage(f, &mut self.usage, ux, MENU_TOP, avail_w);
                } else {
                    f.dialog_title("Repository profiles", BLUE);
                    draw_profiles(f, self, profiles, w.min(68), w);
                    if f.usage_height() > 0 {
                        f.surface(Plain);
                        f.bold(true);
                        f.line_ellipsis(
                            2,
                            NARROW_USAGE_HEADER,
                            w.saturating_sub(4),
                            "Provider quotas",
                            BLUE,
                            None,
                        );
                        f.bold(false);
                        f.rule_h(0, NARROW_USAGE_HEADER + 1, w);
                        draw_usage(f, &mut self.usage, 2, NARROW_USAGE_TOP, w.saturating_sub(4));
                    }
                }
                if self.usage.loading() {
                    "Enter edit · Refreshing quotas… · PgUp/PgDn scroll quotas"
                } else {
                    "Enter edit · u refresh quotas · PgUp/PgDn scroll quotas"
                }
            }
            Panel::ConfigPick => {
                let (role, field, label) = CONFIG_ROWS[self.config_row];
                let runner = s(&self.config[role.key()]["runner"]);
                let heading =
                    if field == ConfigField::Model && self.models_loading && runner != "claude" {
                        format!("Settings · {label} · loading models…")
                    } else {
                        format!("Settings · {label}")
                    };
                f.dialog_title(&heading, BLUE);
                let rows = self
                    .config_choices
                    .iter()
                    .map(|c| {
                        (
                            c.label.clone(),
                            c.current.then(|| ("Current".into(), SUCCESS)),
                        )
                    })
                    .collect();
                f.menu(self.pos, rows);
                "Enter select · Esc back"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_labels_format_reset_countdowns() {
        let now = chrono::DateTime::UNIX_EPOCH;
        assert_eq!(quota_label("Weekly", None, now), "Weekly");
        assert_eq!(quota_label("Weekly", Some(now), now), "Weekly (resetting)");
        let label_at =
            |seconds| quota_label("Weekly", chrono::DateTime::from_timestamp(seconds, 0), now);
        assert_eq!(label_at(-10), "Weekly (resetting)");
        assert_eq!(label_at(29), "Weekly (0m)");
        assert_eq!(label_at(30), "Weekly (1m)");
        assert_eq!(label_at(60), "Weekly (1m)");
        assert_eq!(label_at(59 * 60 + 29), "Weekly (59m)");
        assert_eq!(label_at(59 * 60 + 30), "Weekly (1h 0m)");
        assert_eq!(label_at(3700), "Weekly (1h 2m)");
        assert_eq!(label_at(2879 * 60), "Weekly (47h 59m)");
        assert_eq!(label_at(2880 * 60), "Weekly (2d 0h)");
    }

    #[test]
    fn frame_usage_height_and_usage_at_bounds_narrow_and_wide() {
        // Narrow layout (w < 84)
        let short = Frame {
            w: 80,
            h: NARROW_USAGE_TOP + 2,
            ..Frame::default()
        };
        assert_eq!(short.usage_height(), 0);
        assert!(!short.usage_at(10, NARROW_USAGE_HEADER));

        let tall_narrow = Frame {
            w: 80,
            h: NARROW_USAGE_TOP + 6,
            top: 2,
            ..Frame::default()
        };
        assert_eq!(tall_narrow.usage_height(), 4);
        assert!(!tall_narrow.usage_at(10, tall_narrow.top + NARROW_USAGE_HEADER - 1));
        assert!(tall_narrow.usage_at(10, tall_narrow.top + NARROW_USAGE_HEADER));
        assert!(tall_narrow.usage_at(10, tall_narrow.top + NARROW_USAGE_TOP + 3));
        assert!(!tall_narrow.usage_at(10, tall_narrow.top + NARROW_USAGE_TOP + 4));

        // Wide layout (w >= 84): split = (100 * 52 / 100).clamp(40, 62) = 52
        let wide = Frame {
            w: 100,
            h: 20,
            top: 2,
            ..Frame::default()
        };
        assert_eq!(wide_split(100), Some(52));
        assert_eq!(wide.usage_height(), 16);
        assert!(!wide.usage_at(52, 4));
        assert!(wide.usage_at(53, 2));
        assert!(wide.usage_at(53, 19));
        assert!(!wide.usage_at(53, 20));
    }

    #[test]
    fn usage_bar_parts_split_fill_and_track_with_color_thresholds() {
        assert_eq!(
            usage_bar_parts(50.0, 20),
            ("━".repeat(10), "─".repeat(10), BLUE)
        );
        assert_eq!(
            usage_bar_parts(69.9, 20),
            ("━".repeat(14), "─".repeat(6), BLUE)
        );
        assert_eq!(
            usage_bar_parts(70.0, 20),
            ("━".repeat(14), "─".repeat(6), AMBER)
        );
        assert_eq!(
            usage_bar_parts(89.9, 20),
            ("━".repeat(18), "─".repeat(2), AMBER)
        );
        assert_eq!(
            usage_bar_parts(90.0, 20),
            ("━".repeat(18), "─".repeat(2), ERROR)
        );
        // Wider bar adapts cleanly
        let (filled, track, color) = usage_bar_parts(25.0, 32);
        assert_eq!(filled.chars().count(), 8);
        assert_eq!(track.chars().count(), 24);
        assert_eq!(color, BLUE);
    }

    #[test]
    fn grouped_profiles_wide_and_narrow_layouts_and_env_override_badge() {
        use crate::domain::Agent;

        let mut settings = Settings {
            config: serde_json::json!({
                "review": {"runner": "claude", "model": "", "effort": ""},
                "fix": {"runner": "claude", "model": "opus", "effort": "high"}
            }),
            ..Settings::default()
        };

        let mut profiles = Profiles::default();
        profiles.set_profile(
            Role::Review,
            Agent {
                runner: "codex".into(),
                model: String::new(),
                effort: String::new(),
            },
        );

        // Wide layout renders split divider, grouped headers, badges, and row hits in left column.
        let mut wide = Frame {
            w: 100,
            h: 24,
            top: 2,
            ..Frame::default()
        };
        settings.draw(&mut wide, &profiles);
        let out_wide = wide.render_text();
        assert!(out_wide.contains("Review"));
        assert!(out_wide.contains("Fix"));
        assert!(out_wide.contains("Runner"));
        assert!(out_wide.contains("Model"));
        assert!(out_wide.contains("Effort"));
        assert!(out_wide.contains("claude (env: codex)"));
        assert!(out_wide.contains("opus"));
        assert!(out_wide.contains("No quota data available."));
        assert!(out_wide.contains("┬"));
        assert!(out_wide.contains("│"));
        // Row 0 is at frame y = 3 (screen y = 5), Row 3 is at frame y = 8 (screen y = 10).
        assert_eq!(wide.hit(5, 5), Some(Hit::Row(0)));
        assert_eq!(wide.hit(5, 10), Some(Hit::Row(3)));
        // Right column does not trigger profile row hits.
        assert_eq!(wide.hit(60, 5), None);

        // Narrow layout stacks Usage below grouped profiles without vertical divider.
        let mut narrow = Frame {
            w: 80,
            h: 30,
            top: 2,
            ..Frame::default()
        };
        settings.draw(&mut narrow, &profiles);
        let out_narrow = narrow.render_text();
        assert!(out_narrow.contains("claude (env: codex)"));
        assert!(out_narrow.contains("No quota data available."));
        assert!(!out_narrow.contains("┬"));
        assert_eq!(narrow.hit(5, 5), Some(Hit::Row(0)));
        assert_eq!(narrow.hit(5, 10), Some(Hit::Row(3)));
    }
}
