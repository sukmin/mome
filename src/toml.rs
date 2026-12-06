//! TOML (`Cargo.toml` and the like): which parts of the text are colored.
//!
//! Goes by the look of the text like the other languages here: table headers, the
//! keys before `=`, strings, numbers (dates and `true`/`false` with them) and comments.

use std::path::Path;

use crate::syntax::{Kind, Span};

/// Longer text is shown plain.
const MAX_TEXT_LEN: usize = 512 * 1024;

/// Whether `path` names a TOML file. `Cargo.lock` is written in TOML too.
pub fn is_toml(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        || path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Cargo.lock"))
}

/// The colored parts of `text`, ascending and not overlapping.
pub fn spans(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    if text.len() > MAX_TEXT_LEN {
        return spans;
    }
    let bytes = text.as_bytes();
    let mut push = |from: usize, to: usize, kind: Kind| {
        if from < to {
            spans.push(Span { range: from..to, kind });
        }
    };
    let line_end = |from: usize| bytes[from..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |n| from + n);
    let mut at = 0;
    // Only white space so far on this line: a `[` here starts a table header.
    let mut line_start = true;
    // How many brackets of arrays and inline tables are open: no header in there.
    let mut depth = 0usize;
    while at < bytes.len() {
        let byte = bytes[at];
        let first = std::mem::replace(&mut line_start, false);
        match byte {
            b'\n' => {
                line_start = true;
                at += 1;
            }
            b' ' | b'\t' | b'\r' => {
                line_start = first;
                at += 1;
            }
            b'#' => {
                let end = line_end(at);
                push(at, end, Kind::Comment);
                at = end;
            }
            b'"' | b'\'' => {
                let end = string_end(bytes, at);
                push(at, end, Kind::Quoted);
                at = end;
            }
            b'[' if first && depth == 0 => {
                // `[package]`, `[[bin]]`, `[target.'cfg(windows)'.dependencies]`: up to
                // the last bracket before a comment or the end of the line.
                let end = header_end(bytes, at, line_end(at));
                push(at, end, Kind::Flag);
                at = end.max(at + 1);
            }
            b'[' | b'{' => {
                depth += 1;
                at += 1;
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                at += 1;
            }
            _ if is_bare(byte) => {
                let end = at + bytes[at..].iter().position(|&b| !is_bare(b)).unwrap_or(bytes.len() - at);
                let word = &text[at..end];
                let after = bytes[end..].iter().position(|&b| b != b' ' && b != b'\t').map_or(bytes.len(), |n| end + n);
                if bytes.get(after) == Some(&b'=') {
                    if first {
                        // A new key: whatever was left open above is being typed.
                        depth = 0;
                    }
                    push(at, end, Kind::Keyword);
                } else if is_value(word) {
                    push(at, end, Kind::Number);
                }
                at = end;
            }
            _ => at += utf8_len(byte),
        }
    }
    spans
}

/// What a key or a value without quotes is made of (`serde_json`, `1.0.2`,
/// `1979-05-27T07:32:00Z`, `+1e-3`).
fn is_bare(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'+' | b':')
}

/// A bare word that is a value: a number, a date or time, `true`, `false`, `inf`, `nan`.
fn is_value(word: &str) -> bool {
    let unsigned = word.trim_start_matches(['+', '-']);
    matches!(unsigned, "true" | "false" | "inf" | "nan") || unsigned.starts_with(|c: char| c.is_ascii_digit())
}

/// Where the string that opens at `start` ends: after its closing quotes, or at the end
/// of the line (of the text, for one in triple quotes) if it is not closed yet.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let escapes = quote == b'"';
    let triple = bytes[start..].starts_with(&[quote; 3]);
    let mut at = start + if triple { 3 } else { 1 };
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if escapes => at += 1,
            b'\n' if !triple => return at,
            b if b == quote => {
                if !triple {
                    return at + 1;
                }
                if bytes[at..].starts_with(&[quote; 3]) {
                    // Up to two quotes may stand right before the closing three.
                    let run = bytes[at..].iter().take_while(|&&b| b == quote).count();
                    return at + run.min(5);
                }
            }
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

/// Where the table header that opens at `start` ends, within its line.
fn header_end(bytes: &[u8], start: usize, line_end: usize) -> usize {
    let mut at = start;
    let mut end = start;
    while at < line_end {
        match bytes[at] {
            b'#' => break,
            b'"' | b'\'' => {
                at = string_end(bytes, at).min(line_end);
                continue;
            }
            b']' => end = at + 1,
            _ => {}
        }
        at += 1;
    }
    end
}

fn utf8_len(first: u8) -> usize {
    match first {
        b if b < 0x80 => 1,
        b if b >= 0xF0 => 4,
        b if b >= 0xE0 => 3,
        b if b >= 0xC0 => 2,
        _ => 1, // A continuation byte: never where a character starts, but move on.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    fn parts(text: &str) -> Vec<(&str, Kind)> {
        spans(text).into_iter().map(|span| (&text[span.range], span.kind)).collect()
    }

    #[test]
    fn toml_by_file_name() {
        for name in ["Cargo.toml", r"C:\프로젝트\rustfmt.TOML", "Cargo.lock", ".cargo/config.toml"] {
            assert!(is_toml(Path::new(name)), "{name}");
        }
        for name in ["toml", "Cargo.toml.bak", "package.lock", "main.rs"] {
            assert!(!is_toml(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn a_manifest() {
        let text = "[package]\nname = \"mome\" # 이름\nversion = \"0.1.11\"\nedition = 2021\n\n[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n";
        assert_eq!(
            parts(text),
            [
                ("[package]", Flag),
                ("name", Keyword),
                ("\"mome\"", Quoted),
                ("# 이름", Comment),
                ("version", Keyword),
                ("\"0.1.11\"", Quoted),
                ("edition", Keyword),
                ("2021", Number),
                ("[dependencies]", Flag),
                ("serde", Keyword),
                ("version", Keyword),
                ("\"1\"", Quoted),
                ("features", Keyword),
                ("\"derive\"", Quoted),
            ]
        );
    }

    #[test]
    fn headers() {
        assert_eq!(parts("[[bin]]"), [("[[bin]]", Flag)]);
        assert_eq!(parts("  [a.b] # c"), [("[a.b]", Flag), ("# c", Comment)]);
        assert_eq!(
            parts("[target.'cfg(windows)'.dependencies]\n"),
            [("[target.'cfg(windows)'.dependencies]", Flag)]
        );
        assert_eq!(parts("[profile.\"a]#b\".x]"), [("[profile.\"a]#b\".x]", Flag)]);
        // Being typed, and an array is not a header.
        assert_eq!(parts("[pack"), []);
        assert_eq!(parts("a = [1, 2]"), [("a", Keyword), ("1", Number), ("2", Number)]);
        assert_eq!(parts("a = [\n  [1],\n]\n[b]"), [("a", Keyword), ("1", Number), ("[b]", Flag)]);
        // A bracket still open stops at the next key.
        assert_eq!(parts("a = [\nb = 1\n[c]"), [("a", Keyword), ("b", Keyword), ("1", Number), ("[c]", Flag)]);
    }

    #[test]
    fn values() {
        assert_eq!(parts("a = true\nb = -1.5e3\nc = 1979-05-27T07:32:00Z"), [
            ("a", Keyword),
            ("true", Number),
            ("b", Keyword),
            ("-1.5e3", Number),
            ("c", Keyword),
            ("1979-05-27T07:32:00Z", Number),
        ]);
        assert_eq!(parts("opt-level = 3"), [("opt-level", Keyword), ("3", Number)]);
        assert_eq!(parts("a.b = +inf"), [("a.b", Keyword), ("+inf", Number)]);
        // Not a value that TOML knows: left plain.
        assert_eq!(parts("a = yes"), [("a", Keyword)]);
        assert_eq!(parts("\"quoted key\" = 1"), [("\"quoted key\"", Quoted), ("1", Number)]);
    }

    #[test]
    fn strings() {
        assert_eq!(parts(r#"a = "x \" # y" # z"#), [("a", Keyword), (r#""x \" # y""#, Quoted), ("# z", Comment)]);
        assert_eq!(parts(r"a = 'C:\dir\' # z"), [("a", Keyword), (r"'C:\dir\'", Quoted), ("# z", Comment)]);
        // Not closed: to the end of the line.
        assert_eq!(parts("a = \"x\nb = 1"), [("a", Keyword), ("\"x", Quoted), ("b", Keyword), ("1", Number)]);
        // Triple quotes go over lines, and may end in more quotes.
        assert_eq!(parts("a = \"\"\"x\n# y\"\"\"\nb = 1"), [
            ("a", Keyword),
            ("\"\"\"x\n# y\"\"\"", Quoted),
            ("b", Keyword),
            ("1", Number),
        ]);
        assert_eq!(parts("a = '''x''''' b"), [("a", Keyword), ("'''x'''''", Quoted)]);
        assert_eq!(parts("a = \"\"\"x"), [("a", Keyword), ("\"\"\"x", Quoted)]);
        assert_eq!(parts("설명 = \"한글 값\" # 주석"), [("\"한글 값\"", Quoted), ("# 주석", Comment)]);
    }

    /// Whatever the text, the parts are in order, apart, and whole characters.
    #[test]
    fn spans_are_sound_for_any_text() {
        let pieces = ["[", "]", "\"", "'", "#", "=", "\n", " ", "a", "1", "가", "\\", "\"\"\"", "'''", ".", "-", "{", "}", ","];
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for _ in 0..20_000 {
            let text: String = (0..next() % 24).map(|_| pieces[next() % pieces.len()]).collect();
            let mut last = 0;
            for span in spans(&text) {
                assert!(span.range.start >= last && span.range.start < span.range.end, "{text:?}");
                assert!(text.is_char_boundary(span.range.start) && text.is_char_boundary(span.range.end), "{text:?}");
                last = span.range.end;
            }
            assert!(last <= text.len());
        }
        assert_eq!(spans(&"a = 1\n".repeat(MAX_TEXT_LEN / 6 + 1)), []);
    }
}
