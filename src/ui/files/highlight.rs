use crate::ui::view::{AMBER, BLUE, MUTED, SUCCESS, TEXT};
use crossterm::style::Color;
use regex::Regex;
use std::sync::LazyLock;

pub(super) const MAX_HIGHLIGHT_LINE: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language {
    CLike,
    Shell,
    Python,
    Config,
    Json,
    Css,
    Markdown,
}

impl Language {
    pub(super) fn for_path(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next()?;
        Some(match name {
            "Makefile" => Self::Config,
            "Dockerfile" => Self::Shell,
            "Gemfile" | "Rakefile" => Self::Python,
            _ => match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" | "go" | "rs"
                | "java" | "kt" | "scala" | "swift" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs"
                | "dart" | "zig" | "jsonc" | "json5" => Self::CLike,
                "sh" | "bash" | "zsh" | "zshrc" | "bashrc" | "profile" => Self::Shell,
                "py" | "rb" => Self::Python,
                "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "gitconfig" | "gitignore"
                | "env" | "properties" => Self::Config,
                "json" => Self::Json,
                "css" | "scss" | "less" => Self::Css,
                "md" | "markdown" => Self::Markdown,
                _ => return None,
            },
        })
    }

    fn word_color(self, word: &str, previous: char, rest: &str) -> Color {
        let is_const = match self {
            Self::CLike => matches!(
                word,
                "true" | "false" | "null" | "undefined" | "NaN" | "Infinity" | "nil" | "None"
            ),
            Self::Json => matches!(word, "true" | "false" | "null"),
            Self::Shell | Self::Python | Self::Config => matches!(
                word,
                "true" | "false" | "null" | "None" | "True" | "False" | "yes" | "no" | "on" | "off"
            ),
            _ => false,
        };
        if is_const {
            return AMBER;
        }
        let is_kw = previous != '.'
            && match self {
                Self::CLike => matches!(
                    word,
                    "break"
                        | "case"
                        | "catch"
                        | "class"
                        | "const"
                        | "continue"
                        | "debugger"
                        | "default"
                        | "delete"
                        | "do"
                        | "else"
                        | "export"
                        | "extends"
                        | "finally"
                        | "for"
                        | "function"
                        | "if"
                        | "import"
                        | "in"
                        | "instanceof"
                        | "let"
                        | "new"
                        | "of"
                        | "return"
                        | "static"
                        | "super"
                        | "switch"
                        | "this"
                        | "throw"
                        | "try"
                        | "typeof"
                        | "var"
                        | "void"
                        | "while"
                        | "with"
                        | "yield"
                        | "async"
                        | "await"
                        | "from"
                        | "as"
                        | "type"
                        | "interface"
                        | "enum"
                        | "implements"
                        | "private"
                        | "protected"
                        | "public"
                        | "readonly"
                        | "declare"
                        | "namespace"
                        | "abstract"
                        | "keyof"
                        | "satisfies"
                        | "func"
                        | "package"
                        | "go"
                        | "defer"
                        | "chan"
                        | "map"
                        | "struct"
                        | "range"
                        | "select"
                        | "fallthrough"
                        | "goto"
                        | "fn"
                        | "mut"
                        | "impl"
                        | "trait"
                        | "pub"
                        | "use"
                        | "mod"
                        | "match"
                        | "loop"
                        | "where"
                        | "self"
                        | "Self"
                        | "crate"
                        | "ref"
                        | "move"
                        | "unsafe"
                        | "dyn"
                        | "int"
                        | "long"
                        | "short"
                        | "char"
                        | "float"
                        | "double"
                        | "bool"
                        | "boolean"
                        | "byte"
                        | "unsigned"
                        | "signed"
                        | "sizeof"
                        | "typedef"
                        | "union"
                        | "extern"
                        | "auto"
                        | "register"
                        | "volatile"
                        | "inline"
                        | "override"
                        | "final"
                        | "virtual"
                        | "template"
                        | "typename"
                        | "using"
                        | "operator"
                        | "friend"
                        | "val"
                        | "fun"
                        | "object"
                        | "when"
                        | "is"
                ),
                Self::Shell => matches!(
                    word,
                    "if" | "then"
                        | "else"
                        | "elif"
                        | "fi"
                        | "for"
                        | "while"
                        | "until"
                        | "do"
                        | "done"
                        | "case"
                        | "esac"
                        | "in"
                        | "function"
                        | "return"
                        | "local"
                        | "export"
                        | "set"
                        | "unset"
                        | "source"
                        | "alias"
                        | "exit"
                        | "shift"
                        | "readonly"
                        | "declare"
                        | "eval"
                        | "exec"
                        | "trap"
                        | "break"
                        | "continue"
                ),
                Self::Python => matches!(
                    word,
                    "def"
                        | "class"
                        | "return"
                        | "import"
                        | "from"
                        | "as"
                        | "if"
                        | "elif"
                        | "else"
                        | "for"
                        | "while"
                        | "try"
                        | "except"
                        | "finally"
                        | "with"
                        | "lambda"
                        | "yield"
                        | "pass"
                        | "break"
                        | "continue"
                        | "raise"
                        | "global"
                        | "nonlocal"
                        | "assert"
                        | "del"
                        | "in"
                        | "is"
                        | "not"
                        | "and"
                        | "or"
                        | "async"
                        | "await"
                ),
                Self::Css => matches!(
                    word,
                    "important" | "media" | "import" | "supports" | "keyframes"
                ),
                _ => false,
            };
        if is_kw {
            BLUE
        } else if rest.trim_start().starts_with('(') {
            SUCCESS
        } else if matches!(self, Self::CLike | Self::Python)
            && word.as_bytes()[0].is_ascii_uppercase()
        {
            match word.as_bytes().get(1) {
                Some(c) if c.is_ascii_lowercase() => BLUE,
                Some(_)
                    if word
                        .bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_') =>
                {
                    AMBER
                }
                _ => TEXT,
            }
        } else {
            TEXT
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct HighlightState {
    block: bool,
    template: bool,
    fence: Option<&'static str>,
}

static MARKDOWN_INLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|\[[^\]]*\]\([^)]*\)").unwrap());

fn scan_config_key(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < b.len() && b[i] == b'-' {
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    let key_start = i;
    while i < b.len()
        && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'.' | b'-' | b'[' | b']' | b'"'))
    {
        i += 1;
    }
    if i == key_start {
        return None;
    }
    let key_end = i;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    (i < b.len() && matches!(b[i], b':' | b'=')).then_some(key_end)
}

fn scan_shell_var(rest: &str) -> Option<usize> {
    let b = rest.as_bytes();
    if b.first() != Some(&b'$') || b.len() < 2 {
        return None;
    }
    let mut i = 1;
    if b[i] == b'{' {
        let rel = b[i + 1..].iter().position(|&c| c == b'}')?;
        i = i + 1 + rel + 1;
    } else if b[i].is_ascii_alphanumeric()
        || matches!(b[i], b'_' | b'@' | b'#' | b'?' | b'*' | b'!' | b'$' | b'-')
    {
        i += 1;
    } else {
        return None;
    }
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    Some(i)
}

fn scan_number(rest: &str) -> Option<usize> {
    let b = rest.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() {
        return None;
    }
    let mut i;
    if b.len() >= 3 && b[0] == b'0' && b[1] == b'x' && (b[2].is_ascii_hexdigit() || b[2] == b'_') {
        i = 3;
        while i < b.len() && (b[i].is_ascii_hexdigit() || b[i] == b'_') {
            i += 1;
        }
    } else {
        i = 1;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
        if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
            i += 2;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < b.len() && matches!(b[j], b'+' | b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                i = j + 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
        }
    }
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    Some(i)
}

fn is_markdown_header(line: &str) -> bool {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && i < 3 && b[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i] == b'#' && i - start < 6 {
        i += 1;
    }
    i > start && i < b.len() && b[i].is_ascii_whitespace()
}

fn scan_markdown_list(line: &str) -> usize {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= b.len() {
        return 0;
    }
    if matches!(b[i], b'-' | b'*' | b'+') {
        i += 1;
    } else if b[i].is_ascii_digit() {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i < b.len() && matches!(b[i], b'.' | b')') {
            i += 1;
        } else {
            return 0;
        }
    } else {
        return 0;
    }
    if i < b.len() && b[i].is_ascii_whitespace() {
        i + 1
    } else {
        0
    }
}

fn quoted_end(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (index, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == quote {
            return Some(index + 1);
        }
    }
    None
}

fn span(out: &mut Vec<(usize, Color)>, end: usize, color: Color) {
    if let Some((last_end, last_color)) = out.last_mut() {
        if *last_end == end {
            return;
        }
        if *last_color == color {
            *last_end = end;
            return;
        }
    }
    if end > 0 {
        out.push((end, color));
    }
}

impl HighlightState {
    pub(super) fn highlight(&mut self, line: &str, language: Language) -> Vec<(usize, Color)> {
        if line.len() > MAX_HIGHLIGHT_LINE {
            return Vec::new();
        }
        if language == Language::Markdown {
            return self.markdown(line);
        }
        let mut out = Vec::new();
        let mut pos = 0;
        if language == Language::Config
            && let Some(key_end) = scan_config_key(line)
        {
            pos = key_end;
            span(&mut out, pos, BLUE);
        }
        while pos < line.len() {
            let rest = &line[pos..];
            let previous = line[..pos].chars().next_back().unwrap_or(' ');
            let first = rest.chars().next().unwrap();
            let (len, color) = self.token(rest, first, previous, language);
            pos += len;
            span(&mut out, pos, color);
        }
        out
    }

    fn token(
        &mut self,
        rest: &str,
        first: char,
        previous: char,
        language: Language,
    ) -> (usize, Color) {
        if self.block {
            let end = rest.find("*/").map(|index| index + 2);
            self.block = end.is_none();
            return (end.unwrap_or(rest.len()), MUTED);
        }
        if self.template {
            let end = quoted_end(rest, '`');
            self.template = end.is_none();
            return (end.unwrap_or(rest.len()), SUCCESS);
        }
        if (language == Language::CLike && rest.starts_with("//"))
            || (matches!(
                language,
                Language::Shell | Language::Python | Language::Config
            ) && first == '#'
                && previous.is_whitespace())
        {
            return (rest.len(), MUTED);
        }
        if matches!(language, Language::CLike | Language::Css) && rest.starts_with("/*") {
            self.block = true;
            return (2, MUTED);
        }
        if first == '"'
            || (first == '\'' && language != Language::Json)
            || (first == '`' && language == Language::CLike)
        {
            let end = quoted_end(&rest[1..], first).map(|end| end + 1);
            self.template = first == '`' && end.is_none();
            let len = end.unwrap_or(rest.len());
            let color = if language == Language::Json && rest[len..].trim_start().starts_with(':') {
                BLUE
            } else {
                SUCCESS
            };
            return (len, color);
        }
        if language == Language::Shell
            && first == '$'
            && let Some(end) = scan_shell_var(rest)
        {
            return (end, AMBER);
        }
        if first.is_ascii_digit()
            && !(previous.is_ascii_alphanumeric() || matches!(previous, '_' | '$'))
            && let Some(end) = scan_number(rest)
        {
            return (end, AMBER);
        }
        if first.is_ascii_alphabetic() || matches!(first, '_' | '$' | '@') {
            let bytes = rest.as_bytes();
            let mut end = 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'$'))
            {
                end += 1;
            }
            return (
                end,
                language.word_color(&rest[..end], previous, &rest[end..]),
            );
        }
        (first.len_utf8(), TEXT)
    }

    fn markdown(&mut self, line: &str) -> Vec<(usize, Color)> {
        let start = line.trim_start();
        let fence = ["```", "~~~"]
            .into_iter()
            .find(|fence| start.starts_with(fence));
        if fence.is_some() || self.fence.is_some() {
            self.fence = match (self.fence, fence) {
                (Some(open), Some(close)) if open == close => None,
                (None, open) => open,
                (open, _) => open,
            };
            return vec![(line.len(), SUCCESS)];
        }
        if is_markdown_header(line) {
            return vec![(line.len(), BLUE)];
        }
        if start.starts_with('>') {
            return vec![(line.len(), MUTED)];
        }
        let mut out = Vec::new();
        let start = scan_markdown_list(line);
        span(&mut out, start, BLUE);
        for token in MARKDOWN_INLINE.find_iter(&line[start..]) {
            if let Some(cut) = token
                .as_str()
                .find("](")
                .filter(|_| token.as_str().starts_with('['))
            {
                span(&mut out, start + token.start() + cut + 1, TEXT);
                span(&mut out, start + token.end(), SUCCESS);
            } else {
                span(&mut out, start + token.start(), TEXT);
                let color = if token.as_str().starts_with('`') {
                    SUCCESS
                } else {
                    BLUE
                };
                span(&mut out, start + token.end(), color);
            }
        }
        span(&mut out, line.len(), TEXT);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_for_path_maps_special_filenames_and_extensions() {
        assert!(Language::for_path("Makefile") == Some(Language::Config));
        assert!(Language::for_path("dir/Dockerfile") == Some(Language::Shell));
        assert!(Language::for_path("Gemfile") == Some(Language::Python));
        assert!(Language::for_path("app.py") == Some(Language::Python));
        assert!(Language::for_path("run.sh") == Some(Language::Shell));
        assert!(Language::for_path("config.toml") == Some(Language::Config));
        assert!(Language::for_path("data.json") == Some(Language::Json));
        assert!(Language::for_path("style.css") == Some(Language::Css));
        assert!(Language::for_path("README.md") == Some(Language::Markdown));
        assert!(Language::for_path("notes.txt").is_none());
    }
}
