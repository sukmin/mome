//! Rust syntax colors for the text area.
//!
//! Only the words are read, not the grammar: comments (nested, and documentation
//! told apart), strings in all their spellings, characters as opposed to lifetimes,
//! numbers, keywords and attributes are what the compiler's lexer makes of them.
//! What a name stands for is guessed the way people write Rust: `Capitalized` is a
//! type, `ALL_CAPS` a constant, and a name before `(` or `!` a function or macro.

use std::ops::Range;
use std::path::Path;

use crate::syntax::{Kind, Span};

/// Bigger files stay plain: the colors are worked out for every layout.
pub(crate) const MAX_TEXT_LEN: usize = 512 * 1024;
/// An attribute still open after this many bytes is taken for one being typed.
const MAX_ATTRIBUTE: usize = 4096;
/// The longest character literal: `'\u{10FFFF}'`.
const MAX_CHAR_LITERAL: usize = 12;

/// Whether `path` names a Rust source file.
pub fn is_rust(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

/// The colored parts of `text`, ascending and not overlapping.
pub fn spans(text: &str) -> Vec<Span> {
    if text.len() > MAX_TEXT_LEN {
        return Vec::new();
    }
    let mut lexer = Lexer {
        text,
        bytes: text.as_bytes(),
        at: 0,
        spans: Vec::new(),
        after_dot: false,
        after_fn: false,
        attribute: None,
    };
    lexer.run();
    lexer.spans
}

/// Words that are always keywords. Not `union`, `macro_rules` and the like, which
/// are ordinary names almost everywhere (`a.union(&b)`).
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
    )
}

fn is_primitive(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "char"
            | "str"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
    )
}

/// Bytes that can start a name. Everything outside ASCII counts (`한글` is a name),
/// so that a name never ends inside a character.
fn starts_name(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn continues_name(c: u8) -> bool {
    starts_name(c) || c.is_ascii_digit()
}

/// `MAX_LEN`, `PI2`: capitals with digits and underscores, more than one letter long.
fn is_constant(word: &str) -> bool {
    word.len() > 1 && word.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

/// An attribute being read.
struct Attribute {
    start: usize,
    /// How many spans there were before it.
    first_span: usize,
    /// Brackets open inside it, its own included.
    depth: usize,
}

struct Lexer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    spans: Vec<Span>,
    /// The last thing read was a single `.`: a number here is a tuple field (`x.0`).
    after_dot: bool,
    /// The last thing read was `fn`: the name here is a function being defined.
    after_fn: bool,
    attribute: Option<Attribute>,
}

impl Lexer<'_> {
    fn push(&mut self, range: Range<usize>, kind: Kind) {
        if !range.is_empty() {
            self.spans.push(Span { range, kind });
        }
    }

    fn peek(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    fn run(&mut self) {
        self.shebang();
        while self.at < self.bytes.len() {
            if self.attribute.as_ref().is_some_and(|a| self.at - a.start > MAX_ATTRIBUTE) {
                self.attribute = None;
            }
            let start = self.at;
            let c = self.bytes[start];
            if c.is_ascii_whitespace() {
                self.at += 1;
                continue; // `fn` and its name can be lines apart.
            }
            let after_dot = std::mem::take(&mut self.after_dot);
            let after_fn = std::mem::take(&mut self.after_fn);
            match c {
                b'/' if self.peek(start + 1) == Some(b'/') => self.line_comment(),
                b'/' if self.peek(start + 1) == Some(b'*') => self.block_comment(),
                b'"' => self.string(start, start),
                b'\'' => self.quote(start, start),
                b'0'..=b'9' => self.number(after_dot),
                c if starts_name(c) => self.word(after_dot, after_fn),
                b'.' => {
                    // Two or more are a range (`0..10`), after which a number is whole.
                    let dots = self.bytes[start..].iter().take_while(|&&c| c == b'.').count();
                    self.after_dot = dots == 1;
                    self.at += dots;
                }
                b'#' => {
                    let bracket = start + 1 + usize::from(self.peek(start + 1) == Some(b'!'));
                    if self.attribute.is_none() && self.peek(bracket) == Some(b'[') {
                        self.attribute = Some(Attribute {
                            start,
                            first_span: self.spans.len(),
                            depth: 0,
                        });
                    }
                    self.at = bracket; // The bracket is counted when it is read.
                }
                b'[' => {
                    if let Some(attribute) = &mut self.attribute {
                        attribute.depth += 1;
                    }
                    self.at += 1;
                }
                b']' => {
                    self.at += 1;
                    if let Some(attribute) = &mut self.attribute {
                        attribute.depth = attribute.depth.saturating_sub(1);
                        if attribute.depth == 0 {
                            self.close_attribute();
                        }
                    }
                }
                _ => self.at += 1,
            }
        }
    }

    /// `#!/usr/bin/env …` on the first line, unless it turns out to start `#![…]`.
    fn shebang(&mut self) {
        let Some(rest) = self.text.strip_prefix("#!") else {
            return;
        };
        if !rest.trim_start().starts_with('[') {
            let end = self.text.find('\n').unwrap_or(self.text.len());
            self.push(0..end, Kind::Comment);
            self.at = end;
        }
    }

    /// The attribute's closing bracket has been read: it takes its own color, around
    /// the strings and comments in it. Until then (while it is being typed) what is
    /// in it is colored like any other code.
    fn close_attribute(&mut self) {
        let Some(attribute) = self.attribute.take() else {
            return;
        };
        let inside: Vec<Span> = self.spans.drain(attribute.first_span..).collect();
        let mut from = attribute.start;
        for span in inside {
            if matches!(span.kind, Kind::Quoted | Kind::Comment | Kind::Doc) {
                self.push(from..span.range.start, Kind::Flag);
                from = span.range.end;
                self.spans.push(span);
            }
        }
        self.push(from..self.at, Kind::Flag);
    }

    fn line_comment(&mut self) {
        let start = self.at;
        let end = self.text[start..].find('\n').map_or(self.text.len(), |n| start + n);
        // `///` and `//!` document; `////` is a ruler, not documentation.
        let doc = match self.peek(start + 2) {
            Some(b'/') => self.peek(start + 3) != Some(b'/'),
            Some(b'!') => true,
            _ => false,
        };
        self.push(start..end, if doc { Kind::Doc } else { Kind::Comment });
        self.at = end;
    }

    /// Block comments nest; one never closed runs to the end.
    fn block_comment(&mut self) {
        let start = self.at;
        // `/** … */` and `/*! … */` document; `/**/` and `/*** … */` do not.
        let doc = match self.peek(start + 2) {
            Some(b'*') => !matches!(self.peek(start + 3), Some(b'*' | b'/')),
            Some(b'!') => true,
            _ => false,
        };
        let mut depth = 0usize;
        let mut i = start;
        while i < self.bytes.len() {
            match (self.bytes[i], self.peek(i + 1)) {
                (b'/', Some(b'*')) => {
                    depth += 1;
                    i += 2;
                }
                (b'*', Some(b'/')) => {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                }
                _ => i += 1,
            }
        }
        let end = i.min(self.bytes.len());
        self.push(start..end, if doc { Kind::Doc } else { Kind::Comment });
        self.at = end;
    }

    /// A string whose opening quote is at `quote`, colored from `start` (where its
    /// `b` or `c` is, if it has one). One never closed runs to the end.
    fn string(&mut self, start: usize, quote: usize) {
        let mut i = quote + 1;
        while i < self.bytes.len() {
            match self.bytes[i] {
                b'"' => {
                    i += 1;
                    break;
                }
                b'\\' => i += 2,
                _ => i += 1,
            }
        }
        let end = i.min(self.bytes.len());
        self.push(start..end, Kind::Quoted);
        self.at = end;
    }

    /// The raw string whose `#`s or quote start at `at` (after its `r`, `br` or `cr`
    /// at `start`). Returns false if there is none (`r#name` is a name).
    fn raw_string(&mut self, start: usize, at: usize) -> bool {
        let hashes = self.bytes[at..].iter().take_while(|&&c| c == b'#').count();
        let quote = at + hashes;
        if self.peek(quote) != Some(b'"') {
            return false;
        }
        let mut i = quote + 1;
        let end = loop {
            match self.bytes[i..].iter().position(|&c| c == b'"') {
                Some(n) => {
                    let after = i + n + 1;
                    let closing = self.bytes[after..].iter().take(hashes).take_while(|&&c| c == b'#').count();
                    if closing == hashes {
                        break after + hashes;
                    }
                    i = after;
                }
                None => break self.bytes.len(),
            }
        };
        self.push(start..end, Kind::Quoted);
        self.at = end;
        true
    }

    /// What starts with the `'` at `quote`: a character (colored from `start`, where
    /// its `b` is if it has one), a lifetime or loop label, or nothing in particular.
    fn quote(&mut self, start: usize, quote: usize) {
        if let Some(end) = self.char_literal_end(quote) {
            self.push(start..end, Kind::Quoted);
            self.at = end;
            return;
        }
        if start < quote {
            self.at = quote; // The `b` was a name after all.
            return;
        }
        let name = quote + 1;
        if self.peek(name).is_some_and(starts_name) {
            let end = self.name_end(name);
            self.push(quote..end, Kind::Variable);
            self.at = end;
        } else {
            self.at = quote + 1;
        }
    }

    /// Where the character literal opened at `quote` ends, if it is one: `'a'`,
    /// `'가'`, `'\n'`, `'\u{1F980}'`, as opposed to the lifetime `'a`.
    fn char_literal_end(&self, quote: usize) -> Option<usize> {
        let c = self.text[quote + 1..].chars().next()?;
        if c == '\\' {
            // The character after the backslash is part of the escape, also a quote.
            let mut i = quote + 3;
            while i < self.bytes.len() && i - quote < MAX_CHAR_LITERAL {
                match self.bytes[i] {
                    b'\'' => return Some(i + 1),
                    b'\n' => return None,
                    _ => i += 1,
                }
            }
            return None;
        }
        let after = quote + 1 + c.len_utf8();
        (c != '\'' && c != '\n' && self.peek(after) == Some(b'\'')).then_some(after + 1)
    }

    fn name_end(&self, start: usize) -> usize {
        start + self.bytes[start..].iter().take_while(|&&c| continues_name(c)).count()
    }

    fn number(&mut self, tuple_field: bool) {
        let bytes = self.bytes;
        let start = self.at;
        let digits = |from: usize| from + bytes[from..].iter().take_while(|&&c| c.is_ascii_digit() || c == b'_').count();
        let mut i = digits(start);
        let radix = bytes[start] == b'0' && i == start + 1 && matches!(self.peek(i), Some(b'x' | b'o' | b'b'));
        // In `x.0.1` the second dot starts another field, not a fraction.
        if !tuple_field && !radix {
            if self.peek(i) == Some(b'.') {
                match self.peek(i + 1) {
                    Some(c) if c.is_ascii_digit() => i = digits(i + 1),
                    // A range (`1..2`) or a method (`1.max(2)`).
                    Some(c) if c == b'.' || starts_name(c) => {}
                    _ => i += 1, // `1.`
                }
            }
            if matches!(self.peek(i), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(self.peek(i + 1), Some(b'+' | b'-')));
                if self.peek(i + 1 + sign).is_some_and(|c| c.is_ascii_digit()) {
                    i = digits(i + 1 + sign);
                }
            }
        }
        if !tuple_field {
            // Hexadecimal digits and the like, and a suffix such as `u8` or `f32`.
            i += bytes[i..].iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_').count();
        }
        self.push(start..i, Kind::Number);
        self.at = i;
    }

    fn word(&mut self, after_dot: bool, after_fn: bool) {
        let start = self.at;
        let end = self.name_end(start);
        let word = &self.text[start..end];
        let next = self.peek(end);
        // Letters in front of a string or character belong to it.
        match (word, next) {
            ("b" | "c", Some(b'"')) => return self.string(start, end),
            ("b", Some(b'\'')) => return self.quote(start, end),
            ("r" | "br" | "cr", Some(b'"' | b'#')) => {
                if self.raw_string(start, end) {
                    return;
                }
                // `r#type`: a name that would otherwise be a keyword.
                if word == "r" && self.peek(end + 1).is_some_and(starts_name) {
                    self.at = self.name_end(end + 1);
                    return;
                }
            }
            _ => {}
        }
        self.at = end;
        let capital = word.as_bytes()[0].is_ascii_uppercase();
        let kind = if is_keyword(word) {
            self.after_fn = word == "fn";
            Kind::Keyword
        } else if after_fn {
            Kind::Function
        } else if next == Some(b'!') && self.peek(end + 1) != Some(b'=') {
            self.at = end + 1; // The `!` is part of the macro's name.
            Kind::Function
        } else if is_primitive(word) && !after_dot {
            Kind::Type
        } else if capital && is_constant(word) {
            Kind::Number
        } else if capital {
            Kind::Type
        } else if next == Some(b'(') || self.text[end..].starts_with("::<") {
            Kind::Function
        } else {
            return;
        };
        self.push(start..self.at, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::Kind::*;

    fn parts(text: &str) -> Vec<(&str, Kind)> {
        spans(text).into_iter().map(|s| (&text[s.range], s.kind)).collect()
    }

    #[test]
    fn recognises_file_names() {
        for name in ["main.rs", "lib.RS", "build.rs", "한글.rs"] {
            assert!(is_rust(Path::new(name)), "{name}");
            assert!(is_rust(&Path::new(r"C:\프로젝트\src").join(name)), "{name}");
        }
        for name in ["main.rs.bak", "rs", ".rs.txt", "main.rsx", "Cargo.toml", "메모.txt"] {
            assert!(!is_rust(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn keywords_and_names() {
        assert_eq!(
            parts("pub fn 더하기(a: i32) -> Option<u8> { let mut x = a; }"),
            [
                ("pub", Keyword),
                ("fn", Keyword),
                ("더하기", Function),
                ("i32", Type),
                ("Option", Type),
                ("u8", Type),
                ("let", Keyword),
                ("mut", Keyword),
            ]
        );
        // Words that only start or end like a keyword are names.
        assert_eq!(parts("let letter = iffy + r#type + union;"), [("let", Keyword)]);
        assert_eq!(parts("impl Self for self"), [("impl", Keyword), ("Self", Keyword), ("for", Keyword), ("self", Keyword)]);
        // `fn` as a type names nothing.
        assert_eq!(parts("f: fn(u8)"), [("fn", Keyword), ("u8", Type)]);
        assert_eq!(parts("fn\n  이름 ()"), [("fn", Keyword), ("이름", Function)]);
    }

    #[test]
    fn calls_macros_types_and_constants() {
        assert_eq!(
            parts("let v = Vec::new(); v.push(MAX_LEN); println!(\"{}\", T::default());"),
            [
                ("let", Keyword),
                ("Vec", Type),
                ("new", Function),
                ("push", Function),
                ("MAX_LEN", Number),
                ("println!", Function),
                ("\"{}\"", Quoted),
                ("T", Type),
                ("default", Function),
            ]
        );
        assert_eq!(parts("iter.collect::<Vec<_>>()"), [("collect", Function), ("Vec", Type)]);
        // Not a macro: a comparison.
        assert_eq!(parts("a!=b"), []);
        assert_eq!(parts("macro_rules! m { }"), [("macro_rules!", Function)]);
        assert_eq!(parts("Some(x) | Err(E2)"), [("Some", Type), ("Err", Type), ("E2", Number)]);
        // A field that happens to be called like a type.
        assert_eq!(parts("self.str + x.f32"), [("self", Keyword)]);
    }

    #[test]
    fn comments_and_documentation() {
        assert_eq!(parts("a // 주석\nb"), [("// 주석", Comment)]);
        assert_eq!(parts("/// 문서\n//! 안쪽 문서\n//// 줄"), [("/// 문서", Doc), ("//! 안쪽 문서", Doc), ("//// 줄", Comment)]);
        assert_eq!(parts("a /* b /* 겹친 */ c */ d"), [("/* b /* 겹친 */ c */", Comment)]);
        assert_eq!(parts("/** 문서 */ /*! 안쪽 */ /**/ /*** 줄 */"), [
            ("/** 문서 */", Doc),
            ("/*! 안쪽 */", Doc),
            ("/**/", Comment),
            ("/*** 줄 */", Comment),
        ]);
        // Never closed: to the end.
        assert_eq!(parts("a /* b\nlet c"), [("/* b\nlet c", Comment)]);
        // Nothing in a comment means anything.
        assert_eq!(parts("// \"문자열\" let 'a\nlet"), [("// \"문자열\" let 'a", Comment), ("let", Keyword)]);
    }

    #[test]
    fn strings() {
        assert_eq!(parts(r#"let s = "a \" // b";"#), [("let", Keyword), (r#""a \" // b""#, Quoted)]);
        assert_eq!(parts("\"여러\n줄\" x"), [("\"여러\n줄\"", Quoted)]);
        assert_eq!(parts(r#"b"바이트" c"문자열" bc"x""#), [(r#"b"바이트""#, Quoted), (r#"c"문자열""#, Quoted), (r#""x""#, Quoted)]);
        assert_eq!(parts(r##"r"a\" r#"b "c" d"# br#"e"# cr"f" x"##), [
            (r#"r"a\""#, Quoted),
            (r##"r#"b "c" d"#"##, Quoted),
            (r##"br#"e"#"##, Quoted),
            (r#"cr"f""#, Quoted),
        ]);
        // The closing quote needs as many `#` as the opening one.
        assert_eq!(parts(r###"r##"a"# b"## c"###), [(r###"r##"a"# b"##"###, Quoted)]);
        // Never closed: to the end.
        assert_eq!(parts("let s = \"a\nfn b"), [("let", Keyword), ("\"a\nfn b", Quoted)]);
        assert_eq!(parts("r#\"a\nfn b"), [("r#\"a\nfn b", Quoted)]);
        assert_eq!(parts("\"a\\"), [("\"a\\", Quoted)]);
    }

    #[test]
    fn characters_and_lifetimes() {
        assert_eq!(parts(r"'a' '가' '\n' '\'' '\\' '\u{1F980}' b'x' b'\0'"), [
            ("'a'", Quoted),
            ("'가'", Quoted),
            (r"'\n'", Quoted),
            (r"'\''", Quoted),
            (r"'\\'", Quoted),
            (r"'\u{1F980}'", Quoted),
            ("b'x'", Quoted),
            (r"b'\0'", Quoted),
        ]);
        assert_eq!(
            parts("fn f<'a>(x: &'a str, y: &'static T, z: &'_ u8)"),
            [
                ("fn", Keyword),
                ("f", Function),
                ("'a", Variable),
                ("'a", Variable),
                ("str", Type),
                ("'static", Variable),
                ("T", Type),
                ("'_", Variable),
                ("u8", Type),
            ]
        );
        assert_eq!(parts("'밖: loop { break '밖; }"), [("'밖", Variable), ("loop", Keyword), ("break", Keyword), ("'밖", Variable)]);
        // A quote that opens nothing.
        assert_eq!(parts("' x"), []);
        assert_eq!(parts("'\\"), []);
        assert_eq!(parts("'"), []);
        // `b` as a name before a lifetime.
        assert_eq!(parts("b'a"), [("'a", Variable)]);
    }

    #[test]
    fn numbers() {
        for number in ["0", "42", "1_000", "0xFF_u8", "0o17", "0b1010", "3.14", "1e10", "2.5E-3", "1f32", "7usize", "1."] {
            assert_eq!(parts(number), [(number, Number)], "{number}");
        }
        // Ranges, methods and tuple fields are not fractions.
        assert_eq!(parts("0..10"), [("0", Number), ("10", Number)]);
        assert_eq!(parts("1..=2.5"), [("1", Number), ("2.5", Number)]);
        assert_eq!(parts("1.max(2)"), [("1", Number), ("max", Function), ("2", Number)]);
        assert_eq!(parts("x.0.1"), [("0", Number), ("1", Number)]);
        assert_eq!(parts("x.0 .1e3"), [("0", Number), ("1", Number)]);
        // Part of a name.
        assert_eq!(parts("x1 + _2"), []);
    }

    #[test]
    fn attributes() {
        assert_eq!(parts("#[derive(Debug, Clone)]\nstruct A;"), [("#[derive(Debug, Clone)]", Flag), ("struct", Keyword), ("A", Type)]);
        assert_eq!(parts("#![allow(dead_code)]"), [("#![allow(dead_code)]", Flag)]);
        assert_eq!(
            parts("#[cfg(feature = \"a]b\")] // 끝\nfn f() {}"),
            [
                ("#[cfg(feature = ", Flag),
                ("\"a]b\"", Quoted),
                (")]", Flag),
                ("// 끝", Comment),
                ("fn", Keyword),
                ("f", Function),
            ]
        );
        // Brackets inside, and over several lines.
        assert_eq!(parts("#[a(b = [1, 2],\n  c)] x"), [("#[a(b = [1, 2],\n  c)]", Flag)]);
        // Still being typed: what follows keeps its own colors.
        assert_eq!(
            parts("#[derive(Debug\nfn f() {}"),
            [("derive", Function), ("Debug", Type), ("fn", Keyword), ("f", Function)]
        );
        // Not attributes.
        assert_eq!(parts("# [a]"), []);
        assert_eq!(parts("a[0] #"), [("0", Number)]);
    }

    #[test]
    fn a_long_unclosed_attribute_is_given_up() {
        let text = format!("#[a\n{}]\nfn f() {{}}", "let x = [1];\n".repeat(MAX_ATTRIBUTE / 8));
        let found = parts(&text);
        assert_eq!(found.first(), Some(&("let", Keyword)));
        assert_eq!(&found[found.len() - 2..], [("fn", Keyword), ("f", Function)]);
    }

    #[test]
    fn shebang_line() {
        assert_eq!(parts("#!/usr/bin/env run\nfn main() {}"), [("#!/usr/bin/env run", Comment), ("fn", Keyword), ("main", Function)]);
        // An attribute written apart: not a shebang, and not worth its own color.
        assert_eq!(parts("#! [a]\nlet"), [("let", Keyword)]);
        assert_eq!(parts("\n#!/x"), []);
    }

    #[test]
    fn crlf_changes_nothing() {
        assert_eq!(parts("// 주석\r\nlet a = 1;\r\n"), [("// 주석\r", Comment), ("let", Keyword), ("1", Number)]);
    }

    #[test]
    fn too_big_stays_plain() {
        assert_eq!(parts(&"let a;\n".repeat(MAX_TEXT_LEN / 7 + 1)), []);
    }

    /// This very file, colored: the spans must be clean and cover what they should.
    #[test]
    fn colors_real_code() {
        let text = include_str!("rust.rs");
        let found = spans(text);
        let mut last = 0;
        for span in &found {
            assert!(span.range.start >= last && span.range.end > span.range.start);
            assert!(text.get(span.range.clone()).is_some());
            last = span.range.end;
        }
        let count = |kind: Kind, part: &str| found.iter().filter(|s| s.kind == kind && &text[s.range.clone()] == part).count();
        assert!(count(Keyword, "fn") > 20);
        assert!(count(Function, "is_keyword") >= 2);
        assert_eq!(count(Flag, "#[cfg(test)]"), 1);
        assert!(count(Number, "MAX_TEXT_LEN") >= 3);
        assert!(count(Type, "Kind") > 20);
        // Code inside strings and comments stays what it is.
        assert_eq!(count(Keyword, "union"), 0);
        assert!(found.iter().filter(|s| s.kind == Doc).count() > 20);
    }

    /// Text made of awkward pieces in pseudo-random order must give clean spans too.
    #[test]
    fn random_text_gives_clean_spans() {
        const PIECES: &[&str] = &[
            "\n", "\r\n", " ", "\t", "\\", "\"", "'", "#", "#[", "#![", "[", "]", "!", "!=", "(", ")", ".", "..", "/", "//",
            "///", "/*", "*/", "/**", "*", "r", "r#", "br", "b", "c", "0", "0x", "1.", "1e", "e+", "_", "fn", "let", "Self",
            "a", "A", "AB", "'a", "'a'", "'\\", "'\\''", "::<", "가", "\u{1F980}", "\u{3000}", "é",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for _ in 0..20_000 {
            let text: String = (0..next() % 40).map(|_| PIECES[next() % PIECES.len()]).collect();
            let mut last = 0;
            for span in spans(&text) {
                assert!(span.range.start >= last && span.range.end > span.range.start, "{text:?}");
                assert!(text.get(span.range.clone()).is_some(), "{text:?}");
                last = span.range.end;
            }
        }
    }

    /// Whatever has been typed so far, ranges must be valid to slice with.
    #[test]
    fn every_prefix_gives_clean_spans() {
        let text = concat!(
            "#!/usr/bin/env 실행\n#![allow(unused)]\n//! 모듈 문서 \u{1F980}\n",
            "#[derive(Debug)] /* 겹친 /* 주석 */ 끝 */\n",
            "pub fn 함수<'a>(값: &'a str) -> Option<u8> {\n",
            "    let 글자 = ['가', '\\n', '\\u{AC00}', b'x'];\n",
            "    let s = r#\"날 \"문자열\"\"#; let t = b\"바이트\\\"\";\n",
            "    println!(\"{}\", 0xFF_u8 as f32 * 1.5e-3 + x.0.1 as f32);\n",
            "    '밖: loop { break '밖; }\n}\n",
        );
        for (cut, _) in text.char_indices() {
            let prefix = &text[..cut];
            let mut last = 0;
            for span in spans(prefix) {
                assert!(span.range.start >= last && span.range.end > span.range.start, "{prefix:?}");
                assert!(prefix.is_char_boundary(span.range.start), "{prefix:?}");
                assert!(prefix.is_char_boundary(span.range.end), "{prefix:?}");
                last = span.range.end;
            }
            assert!(last <= cut, "{prefix:?}");
        }
    }
}
