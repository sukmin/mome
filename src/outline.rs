//! The outline of a Rust file: its functions, types, `impl` blocks and the like, to
//! jump to (편집 > 이 파일의 목록).
//!
//! Like the colors, this reads the words and brackets of the code, not their meaning.

use crate::syntax::{Kind, Span};

/// An `impl` header is cut off after this many characters.
const MAX_LABEL_CHARS: usize = 70;

#[derive(Debug, PartialEq)]
pub struct Item {
    /// How many braces deep the item is: 0 at the top of the file, 1 in an `impl`.
    pub depth: usize,
    /// `fn main`, `struct Point`, `impl Display for Point`.
    pub label: String,
    /// One-based.
    pub line: usize,
    /// Character index of the item's name, where the cursor goes.
    pub at: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Other(char),
}

/// The items of the Rust code in `text`, in the order they are written. Empty for
/// text too long to analyse.
pub fn items(text: &str) -> Vec<Item> {
    let tokens = tokens(text);
    let mut items = Vec::new();
    let mut depth = 0usize;
    // Lines and characters before `counted`, to place the items without rescanning.
    let (mut counted, mut line, mut chars) = (0, 1, 0);
    let mut place = |byte: usize| {
        let passed = &text[counted..byte];
        line += passed.bytes().filter(|&b| b == b'\n').count();
        chars += passed.chars().count();
        counted = byte;
        (line, chars)
    };
    for (n, &(at, token)) in tokens.iter().enumerate() {
        let word = match token {
            Token::Other('{') => {
                depth += 1;
                continue;
            }
            Token::Other('}') => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Token::Other(_) => continue,
            Token::Word(word) => word,
        };
        let before = n.checked_sub(1).map(|n| tokens[n].1);
        let after = |skip: usize| tokens.get(n + 1 + skip).copied();
        let named = |skip: usize| match after(skip) {
            Some((at, Token::Word(name))) => Some((at, format!("{word} {name}"))),
            _ => None,
        };
        let found = match word {
            "fn" | "struct" | "enum" | "trait" | "mod" | "type" => named(0),
            "static" => match after(0) {
                Some((_, Token::Word("mut"))) => named(1),
                _ => named(0),
            },
            // Not `*const T`, `<const N: usize>`, `const fn` or a `const { }` block.
            "const" if !matches!(before, Some(Token::Other('*' | '<' | ','))) => match after(0) {
                Some((_, Token::Word("fn" | "unsafe" | "async" | "extern" | "_"))) => None,
                _ => named(0),
            },
            // The block, not `impl Trait` where a type goes.
            "impl" if matches!(before, None | Some(Token::Other('}' | ';' | '{') | Token::Word("unsafe"))) => {
                let end = tokens[n..]
                    .iter()
                    .find(|(_, token)| matches!(token, Token::Other('{' | ';') | Token::Word("where")))
                    .map_or(text.len(), |&(at, _)| at);
                Some((at, shorten(&text[at..end])))
            }
            "macro_rules" => match (after(0), after(1)) {
                (Some((_, Token::Other('!'))), Some((at, Token::Word(name)))) => Some((at, format!("macro_rules! {name}"))),
                _ => None,
            },
            _ => None,
        };
        if let Some((name_at, label)) = found {
            let (line, at) = place(name_at);
            items.push(Item { depth, label, line, at });
        }
    }
    items
}

/// The words and the other characters of the code in `text`, with where they start.
/// Not what is in comments, strings and attributes, nor lifetimes (`'static`).
fn tokens(text: &str) -> Vec<(usize, Token<'_>)> {
    let mut tokens = Vec::new();
    if text.len() > crate::rust::MAX_TEXT_LEN {
        return tokens;
    }
    let spans = crate::rust::spans(text);
    let mut skipped = spans.iter().filter(|span| is_skipped(span)).peekable();
    let mut resume = 0;
    let mut word_start: Option<usize> = None;
    for (at, c) in text.char_indices().chain([(text.len(), ' ')]) {
        let skip = at < resume || skipped.peek().is_some_and(|span| span.range.start <= at);
        // `r#type` is one name.
        let raw = c == '#'
            && word_start.is_some_and(|start| &text[start..at] == "r")
            && text[at + 1..].starts_with(|next: char| next.is_alphanumeric() || next == '_');
        let in_word = !skip && (c.is_alphanumeric() || c == '_' || raw);
        if !in_word {
            if let Some(start) = word_start.take() {
                tokens.push((start, Token::Word(&text[start..at])));
            }
        }
        if at < resume {
            continue;
        }
        if let Some(span) = skipped.next_if(|span| span.range.start <= at) {
            resume = span.range.end;
            continue;
        }
        if in_word {
            word_start.get_or_insert(at);
        } else if !c.is_whitespace() {
            tokens.push((at, Token::Other(c)));
        }
    }
    tokens
}

fn is_skipped(span: &Span) -> bool {
    matches!(span.kind, Kind::Comment | Kind::Doc | Kind::Quoted | Kind::Flag | Kind::Variable)
}

/// On one line, without runs of white space, and not too long.
fn shorten(header: &str) -> String {
    let joined = header.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= MAX_LABEL_CHARS {
        return joined;
    }
    let mut short: String = joined.chars().take(MAX_LABEL_CHARS).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The items as "depth label @line".
    fn outline(text: &str) -> Vec<String> {
        items(text)
            .iter()
            .map(|item| format!("{} {} @{}", item.depth, item.label, item.line))
            .collect()
    }

    #[test]
    fn items_of_a_file() {
        let text = "\
//! fn not_this() {}
use std::fmt;

pub const MAX: usize = 3;
static mut COUNT: u8 = 0;
type Pair = (u8, u8);

#[derive(Debug)]
pub struct 점 {
    x: i32,
}

pub(crate) enum Shape { Dot, Line }

trait Area {
    type Unit;
    fn area(&self) -> f64;
}

impl<T: fmt::Debug> Area
    for Vec<T>
where
    T: Clone,
{
    type Unit = u8;
    pub fn area(&self) -> f64 { 0.0 }
}

mod tests {
    fn helper() {
        fn inner() {}
    }
}

macro_rules! twice { ($e:expr) => {} }
";
        assert_eq!(
            outline(text),
            [
                "0 const MAX @4",
                "0 static COUNT @5",
                "0 type Pair @6",
                "0 struct 점 @9",
                "0 enum Shape @13",
                "0 trait Area @15",
                "1 type Unit @16",
                "1 fn area @17",
                "0 impl<T: fmt::Debug> Area for Vec<T> @20",
                "1 type Unit @25",
                "1 fn area @26",
                "0 mod tests @29",
                "1 fn helper @30",
                "2 fn inner @31",
                "0 macro_rules! twice @35",
            ]
        );
    }

    #[test]
    fn the_cursor_goes_to_the_name() {
        let text = "// 주석\nfn 함수() {}\nstruct A;";
        let found = items(text);
        let chars: Vec<char> = text.chars().collect();
        assert_eq!(chars[found[0].at..found[0].at + 2], ['함', '수']);
        assert_eq!(chars[found[1].at], 'A');
        assert_eq!((found[0].line, found[1].line), (2, 3));
    }

    #[test]
    fn words_that_are_not_items() {
        // Types, pointers, generics, blocks and what is not code.
        let text = "\
fn a(f: fn(u8) -> u8, p: *const u8, x: impl Copy) -> impl Copy { x }
struct B<const N: usize, T>([T; N]);
const fn c() {}
const _: () = ();
fn d() { let s = \"fn e() {}\"; let t: &'static str = s; const { 1 }; }
/* struct F; */
#[cfg(feature = \"mod g\")]
unsafe impl Send for B<1, u8> {}
fn r#type() {}
";
        assert_eq!(
            outline(text),
            [
                "0 fn a @1",
                "0 struct B @2",
                "0 fn c @3",
                "0 fn d @5",
                "0 impl Send for B<1, u8> @8",
                "0 fn r#type @9",
            ]
        );
        assert_eq!(outline(""), [] as [&str; 0]);
        assert_eq!(outline("fn"), [] as [&str; 0]);
        assert_eq!(outline("}}} fn a() {}"), ["0 fn a @1"]);
    }

    #[test]
    fn long_headers_are_cut() {
        let text = format!("impl Trait for {} {{}}", "Long".repeat(40));
        let label = &items(&text)[0].label;
        assert_eq!(label.chars().count(), MAX_LABEL_CHARS + 1);
        assert!(label.starts_with("impl Trait for LongLong") && label.ends_with('…'));
        // Too long to analyse.
        let long = "fn a() {}\n".repeat(crate::rust::MAX_TEXT_LEN / 10 + 1);
        assert_eq!(items(&long), []);
    }
}
