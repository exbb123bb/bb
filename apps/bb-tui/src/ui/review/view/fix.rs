use super::*;

pub(super) fn draw(f: &mut Frame, ui: &mut Ui) -> &'static str {
    let w = f.w;
    let mut hint = "j/k move · Enter select";
    let rows = items(&ui.review.preview["findings"]);
    let eligible = crate::fix::queued(rows).len();
    let hidden = rows
        .iter()
        .filter(|r| {
            r["mark"] == "queued"
                && !ui.review.filter.is_empty()
                && r["reviewer"] != ui.review.filter
        })
        .count();
    let mut text = format!(
        "Fix · {} · {eligible} eligible · {hidden} hidden by filter\n{}\n",
        s(&ui.review.preview["mode"]),
        profile(&ui.review.profile)
    );
    for r in rows.iter().filter(|r| r["mark"] == "queued") {
        text += &format!(
            "{}  {}{}  {}\n",
            s(&r["key"]),
            location(r),
            flags(r),
            s(&r["note"])
        );
    }
    if ui.review.panel == Panel::Receipt {
        let state = s(&ui
            .snapshot
            .comparison(ui.review.preview_mode.expect("fix preview mode"))["fix"]);
        text = format!(
            "{}\nChild · {state}\nCheck host and claim before retrying.\n{text}",
            ui.review.receipt
        );
        f.dialog_title("Fix receipt", BLUE);
    } else if !ui.review.hosts.is_empty() && eligible > 0 {
        let label = ui
            .review
            .hosts
            .get(ui.review.host)
            .map_or("Choose host", launch::Host::label);
        let mut px = 2;
        if ui.review.host < ui.review.hosts.len()
            && let Some(nx) = f.accent_pill((px, 1), w.saturating_sub(2), 'Y', "Launch fix")
        {
            px = nx + 2;
        }
        let _ = f.key_hint((px, 1), w.saturating_sub(2), 'h', label, TEXT);
        text = format!("Host · {label}\n{text}");
        hint = "Y confirm · h host · j/k scroll";
    } else {
        f.dialog_title("Fix preview", BLUE);
        hint = "Launch unavailable";
        if ui.review.hosts.is_empty() {
            text += "No local Rex or hc host available\n";
        }
    }
    if eligible > 0
        && (ui.review.hosts.is_empty()
            || (ui.review.panel == Panel::Receipt
                && (ui.review.fallback
                    || s(&ui
                        .snapshot
                        .comparison(ui.review.preview_mode.expect("fix preview mode"))["fix"])
                    .contains("failed"))))
    {
        text += &format!(
            "\nManual command\n{}",
            launch::fallback(&ui.review.preview, &ui.review.profile)
        );
    }
    f.scroll(2, 3, w.saturating_sub(4), &text, &mut ui.review.pos);
    hint
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_hides_launch_fix_pill_until_host_is_selected() {
        let mut ui = Ui::default();
        ui.review.panel = Panel::Preview;
        ui.review.preview = json!({
            "mode": "branch",
            "findings": [{"key": "k1", "mark": "queued", "revision": "r1"}]
        });
        ui.review.hosts = vec![launch::Host::Rex(None), launch::Host::Herdr];
        ui.review.host = ui.review.hosts.len(); // unselected

        let mut f = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        draw(&mut f, &mut ui);
        assert!(
            (0..80).all(|x| f.hit(x, 1) != Some(Hit::Key('Y'))),
            "Launch fix pill should be hidden when host is unselected"
        );

        ui.review.host = 0;
        let mut f2 = Frame {
            w: 80,
            h: 20,
            ..Frame::default()
        };
        draw(&mut f2, &mut ui);
        assert!(
            (0..80).any(|x| f2.hit(x, 1) == Some(Hit::Key('Y'))),
            "Launch fix pill should appear once a host is selected"
        );
    }
}
