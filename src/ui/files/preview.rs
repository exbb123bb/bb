use super::highlight::{HighlightState, Language};
use super::tree::open_directory;
use crate::ui::view::TEXT;
use crossterm::style::Color;
use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

const MAX_BYTES: usize = 1_000_000;
const MAX_LINES: usize = 20_000;
/// Pre-highlight only the initial viewport on load; remaining lines highlight lazily on scroll.
const INITIAL_HIGHLIGHT_LINES: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    deleted: bool,
    len: u64,
    modified: Option<SystemTime>,
}

fn stat_stamp(repo: &str, path: &str, deleted: bool) -> Option<FileStamp> {
    if deleted {
        return Some(FileStamp {
            deleted: true,
            len: 0,
            modified: None,
        });
    }
    let meta = fs::symlink_metadata(Path::new(repo).join(path)).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(FileStamp {
        deleted: false,
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

#[derive(Debug)]
pub(crate) struct Preview {
    pub path: String,
    pub note: Option<String>,
    content: String,
    line_ranges: Vec<(usize, usize)>,
    language: Option<Language>,
    hl_state: HighlightState,
    highlights: Vec<Vec<(usize, Color)>>,
    stamp: Option<FileStamp>,
}

impl PartialEq for Preview {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.note == other.note
            && self.content == other.content
            && self.line_ranges == other.line_ranges
    }
}

impl Eq for Preview {}

impl Preview {
    #[cfg(test)]
    pub(crate) fn stub(path: &str, lines: Vec<String>) -> Self {
        let mut content = String::new();
        let mut line_ranges = Vec::with_capacity(lines.len());
        for line in lines {
            let start = content.len();
            content.push_str(&line);
            let end = content.len();
            line_ranges.push((start, end));
        }
        Self {
            path: path.into(),
            note: None,
            content,
            line_ranges,
            language: None,
            hl_state: HighlightState::default(),
            highlights: Vec::new(),
            stamp: None,
        }
    }

    pub(crate) fn line_count(&self) -> usize {
        self.line_ranges.len()
    }

    pub(crate) fn line_str(&self, index: usize) -> Option<&str> {
        let &(start, end) = self.line_ranges.get(index)?;
        self.content.get(start..end)
    }

    pub(crate) fn join_range(&self, start: usize, end_inclusive: usize) -> Option<String> {
        let slice = self.line_ranges.get(start..=end_inclusive)?;
        let total: usize = slice.iter().map(|(s, e)| e - s + 1).sum();
        let mut out = String::with_capacity(total);
        for (idx, &(s, e)) in slice.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&self.content[s..e]);
        }
        Some(out)
    }

    pub(crate) fn is_unchanged(&self, repo: &str, deleted: bool) -> bool {
        let Some(prev) = self.stamp else {
            return false;
        };
        stat_stamp(repo, &self.path, deleted) == Some(prev)
    }

    pub(crate) fn ensure_highlighted(&mut self, up_to_exclusive: usize) {
        let Some(language) = self.language else {
            return;
        };
        let target = up_to_exclusive.min(self.line_ranges.len());
        if self.highlights.len() >= target {
            return;
        }
        self.highlights.reserve(target - self.highlights.len());
        for idx in self.highlights.len()..target {
            let (s, e) = self.line_ranges[idx];
            let line = &self.content[s..e];
            self.highlights
                .push(self.hl_state.highlight(line, language));
        }
    }

    pub(crate) fn load(repo: &str, path: &str, deleted: bool) -> Self {
        let stamp = stat_stamp(repo, path, deleted);
        let result = if deleted {
            Err("Deleted")
        } else {
            read_content(repo, path)
        };
        let (content, line_ranges, note) = match result {
            Ok((content, line_ranges)) => (content, line_ranges, None),
            Err(note) => (String::new(), Vec::new(), Some(note.into())),
        };
        let language = if note.is_none() {
            Language::for_path(path)
        } else {
            None
        };
        let mut preview = Self {
            path: path.into(),
            note,
            content,
            line_ranges,
            language,
            hl_state: HighlightState::default(),
            highlights: Vec::new(),
            stamp,
        };
        preview.ensure_highlighted(INITIAL_HIGHLIGHT_LINES);
        preview
    }

    pub(crate) fn spans(&self, line: usize) -> Vec<(&str, Color)> {
        let Some(text) = self.line_str(line) else {
            return Vec::new();
        };
        let Some(highlights) = self.highlights.get(line).filter(|spans| !spans.is_empty()) else {
            return vec![(text, TEXT)];
        };
        let mut start = 0;
        highlights
            .iter()
            .map(|&(end, color)| {
                let part = &text[start..end];
                start = end;
                (part, color)
            })
            .collect()
    }
}

// Open each component relative to a pinned directory and refuse symlinks. Nonblocking
// open also protects against a regular file being replaced with a FIFO during selection.
fn open_worktree_file(repo: &str, path: &str) -> io::Result<File> {
    let path = Path::new(path);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid path"))?;
    let dir = open_directory(repo, path.parent().unwrap_or_else(|| Path::new("")))?;
    let flags = OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY;
    Ok(openat(&dir, name, flags, Mode::empty())?.into())
}

fn has_disallowed_control(text: &str) -> bool {
    text.bytes()
        .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7F)
        || (!text.is_ascii()
            && text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')))
}

type LoadedContent = (String, Vec<(usize, usize)>);

fn read_content(repo: &str, path: &str) -> Result<LoadedContent, &'static str> {
    let file = open_worktree_file(repo, path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            "Deleted"
        } else {
            "Unable to read file"
        }
    })?;
    let metadata = file.metadata().map_err(|_| "Unable to read file")?;
    if !metadata.is_file() {
        return Err("Not a regular file");
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err("Too large to show");
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(MAX_BYTES) + 1);
    file.take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "Unable to read file")?;
    if bytes.len() > MAX_BYTES {
        return Err("Too large to show");
    }
    if bytes.contains(&0) {
        return Err("Binary file");
    }
    let raw = String::from_utf8(bytes).map_err(|_| "Binary file")?;
    let content = if has_disallowed_control(&raw) {
        raw.chars()
            .map(|c| {
                if c.is_control() && !matches!(c, '\t' | '\n' | '\r') {
                    '\u{fffd}'
                } else {
                    c
                }
            })
            .collect()
    } else {
        raw
    };

    let trimmed = content.strip_suffix('\n').unwrap_or(&content);
    let base_ptr = content.as_ptr() as usize;
    let mut line_ranges = Vec::new();
    for line in trimmed.split('\n') {
        if line_ranges.len() == MAX_LINES {
            return Err("Too large to show");
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let start = line.as_ptr() as usize - base_ptr;
        line_ranges.push((start, start + line.len()));
    }
    Ok((content, line_ranges))
}

#[cfg(test)]
mod tests {
    use super::super::highlight::MAX_HIGHLIGHT_LINE;
    use super::*;
    use crate::ui::view::{AMBER, BLUE, MUTED, SUCCESS};
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn only_reads_regular_files_inside_the_worktree() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = root.path().to_str().unwrap();
        fs::write(outside.path().join("secret"), "secret").unwrap();
        symlink(outside.path(), root.path().join("external")).unwrap();
        symlink(outside.path().join("secret"), root.path().join("alias")).unwrap();
        nix::unistd::mkfifo(&root.path().join("fifo"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();

        for path in [
            "external/secret",
            "alias",
            "fifo",
            root.path().to_str().unwrap(),
            "../file",
        ] {
            let preview = Preview::load(repo, path, false);
            assert_eq!(preview.line_count(), 0, "{path}");
            assert!(preview.note.is_some(), "{path}");
        }
    }

    #[test]
    fn bounds_the_preview_and_reports_binary_and_deleted_files() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().to_str().unwrap();
        for (path, bytes, note) in [
            ("binary", vec![0], "Binary file"),
            ("large", vec![b'a'; MAX_BYTES + 1], "Too large to show"),
            (
                "many-lines",
                vec![b'\n'; MAX_LINES + 1],
                "Too large to show",
            ),
        ] {
            fs::write(root.path().join(path), bytes).unwrap();
            assert_eq!(Preview::load(repo, path, false).note.as_deref(), Some(note));
        }
        assert_eq!(
            Preview::load(repo, "absent", false).note.as_deref(),
            Some("Deleted")
        );
        assert_eq!(
            Preview::load(repo, "binary", true).note.as_deref(),
            Some("Deleted")
        );
    }

    #[test]
    fn highlights_across_lines_while_preserving_the_display_text() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().to_str().unwrap();
        fs::write(
            root.path().join("script.js"),
            "/* відкрито\r\nclosed */ const value = `first\nsecond` + 42;\u{1b}\n",
        )
        .unwrap();
        let preview = Preview::load(repo, "script.js", false);
        assert!(preview.note.is_none());
        assert_eq!(preview.line_count(), 3);
        assert_eq!(preview.spans(0), vec![("/* відкрито", MUTED)]);
        assert_eq!(preview.spans(1)[0], ("closed */", MUTED));
        assert!(preview.spans(1).contains(&("const", BLUE)));
        assert_eq!(preview.spans(2)[0], ("second`", SUCCESS));
        assert!(preview.spans(2).contains(&("42", AMBER)));
        assert!(preview.line_str(2).unwrap().ends_with('\u{fffd}'));
        for index in 0..preview.line_count() {
            assert_eq!(
                preview
                    .spans(index)
                    .iter()
                    .map(|(text, _)| *text)
                    .collect::<String>(),
                preview.line_str(index).unwrap()
            );
        }
    }

    #[test]
    fn highlights_python_shell_config_json_css_and_markdown() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().to_str().unwrap();

        fs::write(
            root.path().join("app.py"),
            "def foo(x): return True # note\n",
        )
        .unwrap();
        let py = Preview::load(repo, "app.py", false);
        assert!(py.spans(0).contains(&("def", BLUE)));
        assert!(py.spans(0).contains(&("foo", SUCCESS)));
        assert!(py.spans(0).contains(&("True", AMBER)));
        assert!(py.spans(0).contains(&("# note", MUTED)));

        fs::write(root.path().join("run.sh"), "export PATH=$HOME/bin # env\n").unwrap();
        let sh = Preview::load(repo, "run.sh", false);
        assert!(sh.spans(0).contains(&("export", BLUE)));
        assert!(sh.spans(0).contains(&("$HOME", AMBER)));
        assert!(sh.spans(0).contains(&("# env", MUTED)));

        fs::write(root.path().join("cfg.toml"), "enabled = true # flag\n").unwrap();
        let cfg = Preview::load(repo, "cfg.toml", false);
        assert_eq!(cfg.spans(0)[0], ("enabled", BLUE));
        assert!(cfg.spans(0).contains(&("true", AMBER)));

        fs::write(
            root.path().join("data.json"),
            "{\"key\": \"val\", \"n\": false}\n",
        )
        .unwrap();
        let json = Preview::load(repo, "data.json", false);
        assert!(json.spans(0).contains(&("\"key\"", BLUE)));
        assert!(json.spans(0).contains(&("\"val\"", SUCCESS)));
        assert!(json.spans(0).contains(&("false", AMBER)));

        fs::write(
            root.path().join("style.css"),
            "/* c */ @media { width: 10px; }\n",
        )
        .unwrap();
        let css = Preview::load(repo, "style.css", false);
        assert_eq!(css.spans(0)[0], ("/* c */", MUTED));
        assert!(css.spans(0).contains(&("10px", AMBER)));

        fs::write(
            root.path().join("doc.md"),
            "# Title\n> quote\n- see [docs](https://example.com) and `code`\n```\n~~~still fenced\n```\n~~~\ninside tilde\n~~~\n",
        )
        .unwrap();
        let md = Preview::load(repo, "doc.md", false);
        assert_eq!(md.spans(0), vec![("# Title", BLUE)]);
        assert_eq!(md.spans(1), vec![("> quote", MUTED)]);
        assert!(md.spans(2).contains(&("- ", BLUE)));
        assert!(md.spans(2).contains(&("(https://example.com)", SUCCESS)));
        assert!(md.spans(2).contains(&("`code`", SUCCESS)));
        assert_eq!(md.spans(4), vec![("~~~still fenced", SUCCESS)]);
        assert_eq!(md.spans(7), vec![("inside tilde", SUCCESS)]);
    }

    #[test]
    fn skips_highlighting_over_max_line_rejects_invalid_utf8_and_handles_oob_spans() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().to_str().unwrap();

        let long_line = format!("const x = {};\n", "1".repeat(MAX_HIGHLIGHT_LINE));
        fs::write(root.path().join("long.js"), &long_line).unwrap();
        let preview = Preview::load(repo, "long.js", false);
        assert_eq!(preview.spans(0), vec![(preview.line_str(0).unwrap(), TEXT)]);
        assert!(preview.spans(99).is_empty());

        fs::write(root.path().join("bad-utf8"), [0xff, 0xfe, 0x61]).unwrap();
        assert_eq!(
            Preview::load(repo, "bad-utf8", false).note.as_deref(),
            Some("Binary file")
        );
    }
}
