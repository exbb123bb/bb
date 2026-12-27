#[derive(Clone, Debug)]
enum Token {
    Literal(String),
    AnyChar,
    Star,
    DoubleStarSlash,
    DoubleStar,
}

/// Pure-Rust compiled glob pattern with exact parity to Git/SDK glob semantics:
/// `**/` matches zero or more path segments (`(?:.*/)?`), `**` matches any chars (`.*`),
/// `*` matches any chars except `/` (`[^/]*`), `?` matches one char except `/` (`[^/]`),
/// and all other characters (including `[`, `]`, `{`, `}`) are matched literally.
#[derive(Clone, Debug)]
pub struct CompiledGlob {
    kind: GlobKind,
}

#[derive(Clone, Debug)]
enum GlobKind {
    Any,
    Exact(String),
    PrefixDir(String),
    AnyDirSuffix(String),
    RootSuffix(String),
    General(Vec<Token>),
}

impl CompiledGlob {
    pub fn compile(glob: &str) -> Result<Self, String> {
        let glob = glob.trim();
        if glob.is_empty() {
            return Err("glob pattern cannot be empty".into());
        }
        if glob == "**" {
            return Ok(Self {
                kind: GlobKind::Any,
            });
        }
        if !glob.contains(['*', '?']) {
            return Ok(Self {
                kind: GlobKind::Exact(glob.to_owned()),
            });
        }
        if let Some(prefix) = glob.strip_suffix("/**")
            && !prefix.contains(['*', '?'])
        {
            return Ok(Self {
                kind: GlobKind::PrefixDir(format!("{prefix}/")),
            });
        }
        if let Some(suffix) = glob.strip_prefix("**/*")
            && !suffix.contains(['*', '?', '/'])
        {
            return Ok(Self {
                kind: GlobKind::AnyDirSuffix(suffix.to_owned()),
            });
        }
        if let Some(suffix) = glob.strip_prefix('*')
            && !suffix.contains(['*', '?', '/'])
        {
            return Ok(Self {
                kind: GlobKind::RootSuffix(suffix.to_owned()),
            });
        }

        let mut tokens = Vec::new();
        let mut lit = String::new();
        let mut chars = glob.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' if chars.next_if_eq(&'*').is_some() => {
                    if !lit.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut lit)));
                    }
                    if chars.next_if_eq(&'/').is_some() {
                        tokens.push(Token::DoubleStarSlash);
                    } else if !matches!(tokens.last(), Some(Token::DoubleStar)) {
                        tokens.push(Token::DoubleStar);
                    }
                }
                '*' => {
                    if !lit.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut lit)));
                    }
                    if !matches!(tokens.last(), Some(Token::Star | Token::DoubleStar)) {
                        tokens.push(Token::Star);
                    }
                }
                '?' => {
                    if !lit.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut lit)));
                    }
                    tokens.push(Token::AnyChar);
                }
                c => lit.push(c),
            }
        }
        if !lit.is_empty() {
            tokens.push(Token::Literal(lit));
        }
        Ok(Self {
            kind: GlobKind::General(tokens),
        })
    }

    #[inline]
    pub fn is_match_normalized(&self, path: &str) -> bool {
        match &self.kind {
            GlobKind::Any => true,
            GlobKind::Exact(s) => path == s,
            GlobKind::PrefixDir(prefix) => path.starts_with(prefix.as_str()),
            GlobKind::AnyDirSuffix(suffix) => path.ends_with(suffix.as_str()),
            GlobKind::RootSuffix(suffix) => !path.contains('/') && path.ends_with(suffix.as_str()),
            GlobKind::General(tokens) => match_tokens(tokens, path),
        }
    }
}

fn match_tokens(tokens: &[Token], text: &str) -> bool {
    let Some((first, rest)) = tokens.split_first() else {
        return text.is_empty();
    };
    match first {
        Token::Literal(s) => text
            .strip_prefix(s.as_str())
            .is_some_and(|rem| match_tokens(rest, rem)),
        Token::AnyChar => {
            let mut chars = text.chars();
            matches!(chars.next(), Some(c) if c != '/') && match_tokens(rest, chars.as_str())
        }
        Token::Star => {
            if rest.is_empty() {
                return !text.contains('/');
            }
            // Match zero or more non-'/' characters.
            let seg_end = text.find('/').unwrap_or(text.len());
            if match_tokens(rest, text) {
                return true;
            }
            for (idx, c) in text[..seg_end].char_indices() {
                if match_tokens(rest, &text[idx + c.len_utf8()..]) {
                    return true;
                }
            }
            false
        }
        Token::DoubleStar => {
            if rest.is_empty() {
                return true;
            }
            if match_tokens(rest, text) {
                return true;
            }
            for (idx, c) in text.char_indices() {
                if match_tokens(rest, &text[idx + c.len_utf8()..]) {
                    return true;
                }
            }
            false
        }
        Token::DoubleStarSlash => {
            // `(?:.*/)?`: matches empty string OR any prefix ending with '/'.
            if match_tokens(rest, text) {
                return true;
            }
            let bytes = text.as_bytes();
            let mut pos = 0;
            while let Some(rel) = bytes[pos..].iter().position(|&b| b == b'/') {
                let next = pos + rel + 1;
                if match_tokens(rest, &text[next..]) {
                    return true;
                }
                pos = next;
            }
            false
        }
    }
}

pub fn compile(glob: &str) -> Result<CompiledGlob, String> {
    CompiledGlob::compile(glob)
}

#[cfg(test)]
pub fn compile_all(globs: &[String]) -> Vec<CompiledGlob> {
    globs.iter().filter_map(|glob| compile(glob).ok()).collect()
}

#[derive(Clone, Debug, Default)]
pub struct GlobSet(Vec<CompiledGlob>);

impl GlobSet {
    pub fn compile(globs: &[String]) -> Self {
        let patterns = globs
            .iter()
            .filter_map(|glob| CompiledGlob::compile(glob).ok())
            .collect();
        Self(patterns)
    }

    pub fn from_compiled(patterns: Vec<CompiledGlob>) -> Self {
        Self(patterns)
    }

    #[inline]
    pub fn is_match(&self, path: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let normalized = path.trim_start_matches("./").trim_start_matches('/');
        self.0.iter().any(|g| g.is_match_normalized(normalized))
    }

    #[inline]
    pub fn is_match_normalized(&self, path: &str) -> bool {
        self.0.iter().any(|g| g.is_match_normalized(path))
    }
}

#[cfg(test)]
pub fn matches_any(path: &str, patterns: &[CompiledGlob]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let normalized = path.trim_start_matches("./").trim_start_matches('/');
    patterns.iter().any(|g| g.is_match_normalized(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_nested_wildcards_and_single_chars() {
        let patterns = compile_all(&[
            "src/**/*.rs".into(),
            "docs/adr/**".into(),
            "*.md".into(),
            "a?c.txt".into(),
        ]);
        assert!(matches_any("src/main.rs", &patterns));
        assert!(matches_any("src/adr/model.rs", &patterns));
        assert!(matches_any("/src/adr/model.rs", &patterns));
        assert!(matches_any("./src/adr/model.rs", &patterns));
        assert!(matches_any("docs/adr/20261222-test.md", &patterns));
        assert!(matches_any("README.md", &patterns));
        assert!(!matches_any("sub/README.md", &patterns));
        assert!(matches_any("abc.txt", &patterns));
        assert!(!matches_any("a/c.txt", &patterns));
    }

    #[test]
    fn compile_rejects_empty_glob() {
        assert!(compile("").is_err());
        assert!(compile("   ").is_err());
    }
}
