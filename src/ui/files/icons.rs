use crossterm::style::Color;

// Seti glyphs from Nerd Fonts, colored with the terminal palette.
const BLUE: Color = Color::Blue;
const GREEN: Color = Color::DarkGreen;
const DEFAULT: Color = Color::Reset;
const IGNORE: Color = Color::DarkGrey;
const RED: Color = Color::DarkRed;
const MAGENTA: Color = Color::Magenta;
const DARK_MAGENTA: Color = Color::DarkMagenta;
const YELLOW: Color = Color::DarkYellow;

pub(super) fn file(name: &str) -> (&'static str, Color) {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        ".gitignore" | ".gitconfig" | ".gitkeep" | ".gitattributes" | ".gitmodules"
        | "commit_editmsg" | "merge_msg" => return ("\u{e65d}", IGNORE),
        "readme" | "readme.md" | "readme.txt" => return ("\u{e66a}", BLUE),
        "license" | "license.md" | "license.txt" => return ("\u{e60a}", YELLOW),
        ".editorconfig" => return ("\u{e652}", DEFAULT),
        ".jshintrc" | ".jscsrc" => return ("\u{e60c}", BLUE),
        "mime.types" => return ("\u{e615}", DEFAULT),
        "dockerfile" | "containerfile" => return ("\u{e650}", BLUE),
        "makefile" | "gnumakefile" => return ("\u{e673}", RED),
        _ => {}
    }

    let (stem, extension) = name.rsplit_once('.').unwrap_or(("", ""));
    match extension {
        "config" | "cfg" | "conf" | "toml" | "direnv" | "env" | "static" | "slugignore"
        | "htaccess" | "ini" => ("\u{e615}", DEFAULT),
        "js" | "cjs" | "mjs" if stem.ends_with(".spec") || stem.ends_with(".test") => {
            ("\u{e60c}", RED)
        }
        "map" if stem.ends_with(".js") || stem.ends_with(".cjs") || stem.ends_with(".mjs") => {
            ("\u{e60c}", YELLOW)
        }
        "js" | "cjs" | "mjs" | "es" | "es5" | "es6" | "es7" => ("\u{e60c}", YELLOW),
        "json" | "jsonc" | "cson" => ("\u{eb0f}", YELLOW),
        "lua" => ("\u{e620}", BLUE),
        "markdown" | "md" => ("\u{e609}", BLUE),
        "py" | "pyi" => ("\u{e606}", BLUE),
        "rs" => ("\u{e68b}", DEFAULT),
        "sql" => ("\u{e64d}", MAGENTA),
        "soql" => ("\u{e64d}", BLUE),
        "sh" | "zsh" | "fish" | "zshrc" | "bashrc" | "bash" => ("\u{e691}", GREEN),
        "yml" | "yaml" => ("\u{e6a8}", DARK_MAGENTA),
        "svg" => ("\u{e698}", DARK_MAGENTA),
        "avif" | "bmp" | "gif" | "ico" | "jpeg" | "jpg" | "png" | "tif" | "tiff" | "webp" => {
            ("\u{e60d}", DARK_MAGENTA)
        }
        "ts" | "cts" | "mts" => ("\u{e628}", BLUE),
        "jsx" | "tsx" => ("\u{e625}", BLUE),
        "css" => ("\u{e614}", DARK_MAGENTA),
        "sass" | "scss" => ("\u{e603}", MAGENTA),
        "htm" | "html" => ("\u{e60e}", RED),
        "xml" => ("\u{e619}", RED),
        "go" => ("\u{e627}", BLUE),
        "java" => ("\u{e66d}", RED),
        "kt" | "kts" => ("\u{e634}", RED),
        "c" | "h" => ("\u{e649}", BLUE),
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => ("\u{e646}", BLUE),
        "cs" => ("\u{e648}", BLUE),
        "rb" => ("\u{e605}", MAGENTA),
        "php" => ("\u{e608}", DARK_MAGENTA),
        "swift" => ("\u{e699}", RED),
        "zig" => ("\u{e6a9}", RED),
        _ => ("\u{f15b}", DEFAULT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_special_names_and_javascript_suffixes() {
        assert_eq!(file("README.md"), ("\u{e66a}", BLUE));
        assert_eq!(file(".gitignore"), ("\u{e65d}", IGNORE));
        assert_eq!(file(".editorconfig"), ("\u{e652}", DEFAULT));
        assert_eq!(file("main.spec.mjs"), ("\u{e60c}", RED));
        assert_eq!(file("main.test.cjs.map"), ("\u{e60c}", YELLOW));
    }

    #[test]
    fn distinguishes_json_images_and_unknown_files() {
        assert_eq!(file("package.json"), ("\u{eb0f}", YELLOW));
        assert_eq!(file("logo.PNG"), ("\u{e60d}", DARK_MAGENTA));
        assert_eq!(file("unknown.blob"), ("\u{f15b}", DEFAULT));
        assert_eq!(file("lua"), ("\u{f15b}", DEFAULT));
    }
}
