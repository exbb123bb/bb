use std::sync::OnceLock;

pub(super) fn failure_detail(detail: &str) -> String {
    static ESCAPES: OnceLock<regex::Regex> = OnceLock::new();
    let escapes = ESCAPES.get_or_init(|| {
        regex::Regex::new(
            r"(?:\x1b\[|\x{009b})[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[ -/]*[@-Z\\-_]",
        )
        .unwrap()
    });
    let clean: String = escapes
        .replace_all(detail, "")
        .chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || !ch.is_control())
        .collect();
    let lines: Vec<_> = clean
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let line = lines
        .iter()
        .rev()
        .find(|line| line.to_ascii_lowercase().starts_with("error:"))
        .or_else(|| lines.last())
        .copied()
        .unwrap_or("");
    let lower = line.to_ascii_lowercase();
    if lower.contains("you've hit your usage limit")
        || lower.contains("you’ve hit your usage limit")
    {
        return lower
            .find("try again ")
            .map(|i| format!("Usage limit reached. Try again {}", &line[i + 10..]))
            .unwrap_or_else(|| "Usage limit reached.".into());
    }
    let line = if lower.starts_with("error:") {
        line[6..].trim_start()
    } else {
        line
    };
    line.chars().take(220).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_errors_keep_the_last_meaningful_error() {
        assert_eq!(
            failure_detail("\x1b[31mERROR: failed\x1b[0m\nextra info"),
            "failed"
        );
        assert_eq!(
            failure_detail("Error: You've hit your usage limit. Try again tomorrow."),
            "Usage limit reached. Try again tomorrow."
        );
    }

    #[test]
    fn failure_detail_handles_curly_apostrophe_osc_controls_and_utf8_truncation() {
        assert_eq!(
            failure_detail("You\u{2019}ve hit your usage limit. Try again in 2 hours."),
            "Usage limit reached. Try again in 2 hours."
        );
        assert_eq!(
            failure_detail("You've hit your usage limit."),
            "Usage limit reached."
        );
        assert_eq!(
            failure_detail("error: first\nerror: second\ntrailing"),
            "second"
        );
        assert_eq!(failure_detail("line one\nline two"), "line two");
        assert_eq!(
            failure_detail("\x1b]0;window title\x07\x00hello\x01"),
            "hello"
        );
        assert_eq!(failure_detail("   \n\t  "), "");

        let exact_220 = "é".repeat(220);
        assert_eq!(failure_detail(&exact_220).chars().count(), 220);
        let over_220 = "é".repeat(221);
        assert_eq!(failure_detail(&over_220), exact_220);
    }
}
