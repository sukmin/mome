//! Syntax colors for the text area: which language a file is written in, and what
//! the colored parts of its text are.

use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Comment,
    /// Documentation comments (Rust's `///`, `//!`, `/** */`).
    Doc,
    /// Dockerfile instructions and the words that act like them; Rust keywords.
    Keyword,
    /// Dockerfile `--from=` style flags and parser directives; Rust attributes.
    Flag,
    /// Strings (also characters, and here-document bodies).
    Quoted,
    /// Dockerfile `$NAME`; Rust lifetimes and loop labels.
    Variable,
    /// Numbers, and names written like constants (`MAX_LEN`).
    Number,
    /// Names written like types (`String`, `Option`), and the built-in types.
    Type,
    /// Names of functions where they are defined or called, and macros.
    Function,
}

#[derive(Debug, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub kind: Kind,
}

/// A language whose syntax is colored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Language {
    Dockerfile,
    Rust,
    Toml,
}

impl Language {
    /// The language of the file at `path`, going by its name.
    pub fn of(path: &Path) -> Option<Self> {
        if crate::rust::is_rust(path) {
            Some(Self::Rust)
        } else if crate::toml::is_toml(path) {
            Some(Self::Toml)
        } else if crate::dockerfile::is_dockerfile(path) {
            Some(Self::Dockerfile)
        } else {
            None
        }
    }

    /// The colored parts of `text`, ascending and not overlapping.
    pub fn spans(self, text: &str) -> Vec<Span> {
        match self {
            Self::Dockerfile => crate::dockerfile::spans(text),
            Self::Rust => crate::rust::spans(text),
            Self::Toml => crate::toml::spans(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_by_file_name() {
        assert_eq!(Language::of(Path::new(r"C:\프로젝트\src\main.rs")), Some(Language::Rust));
        assert_eq!(Language::of(Path::new("build.RS")), Some(Language::Rust));
        assert_eq!(Language::of(Path::new("Dockerfile")), Some(Language::Dockerfile));
        // The extension decides.
        assert_eq!(Language::of(Path::new("dockerfile.rs")), Some(Language::Rust));
        assert_eq!(Language::of(Path::new("Cargo.toml")), Some(Language::Toml));
        for name in ["메모.txt", "rs", "main.rs.bak", "notes.md", "toml"] {
            assert_eq!(Language::of(Path::new(name)), None, "{name}");
        }
    }
}
