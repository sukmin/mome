//! Indentation of Rust code as it is typed: where the cursor goes on a new line, and
//! where a closing bracket belongs.
//!
//! Like the colors, this goes by the look of the text and not by its meaning: a new
//! line starts under the one before it, one step further in after an opening bracket.

use crate::syntax::{Kind, Span};

/// One step of indentation, as rustfmt writes it.
const STEP: &str = "    ";

/// What the Enter key types at the end of `before` (all the text up to the cursor),
/// with `next` the character after the cursor: the text, and how many characters back
/// from its end the cursor belongs.
///
/// The new line starts where the current one does, and one step further in when the
/// code on the current line ends with an opening bracket. Between a pair of brackets
/// (`{|}`) the closing one moves down to a line of its own and the cursor stays on
/// the empty line between them.
pub fn line_break(before: &str, next: Option<char>) -> (String, usize) {
    let line = &before[line_start(before)..];
    let base = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    let Some(open) = last_code_char(before).filter(|&c| closer_of(c).is_some()) else {
        return (format!("\n{base}"), 0);
    };
    let step = if uses_tabs(before) { "\t" } else { STEP };
    if next == closer_of(open) {
        (format!("\n{base}{step}\n{base}"), 1 + base.chars().count())
    } else {
        (format!("\n{base}{step}"), 0)
    }
}

/// The indentation for the closing bracket `close` typed at the end of `before`, whose
/// last line is blank so far: that of the line with the bracket it closes. `None` if
/// there is no such bracket (or the text is too long to tell).
pub fn closing_indent(before: &str, close: char) -> Option<&str> {
    if before.len() > crate::rust::MAX_TEXT_LEN {
        return None; // Not analysed: brackets in strings and comments would count.
    }
    if open_at_end(before).is_some() {
        return None; // In a string or a comment: a bracket there is text.
    }
    let spans = crate::rust::spans(before);
    let mut not_code = spans.iter().filter(|span| is_not_code(span)).peekable();
    // The brackets still open, innermost last.
    let mut open: Vec<(usize, char)> = Vec::new();
    let mut resume = 0;
    for (at, c) in before.char_indices() {
        if at < resume {
            continue;
        }
        if let Some(span) = not_code.next_if(|span| span.range.start <= at) {
            resume = span.range.end;
            continue;
        }
        match c {
            '{' | '(' | '[' => open.push((at, c)),
            '}' | ')' | ']' => {
                open.pop();
            }
            _ => {}
        }
    }
    let &(at, opener) = open.last()?;
    if closer_of(opener) != Some(close) {
        return None;
    }
    let line = &before[line_start(&before[..at])..];
    Some(&line[..line.len() - line.trim_start_matches([' ', '\t']).len()])
}

/// Whether the lines around the end of `before` are indented with tabs.
fn uses_tabs(before: &str) -> bool {
    let line = &before[line_start(before)..];
    let base = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    base.contains('\t') || (base.is_empty() && (before.starts_with('\t') || before.contains("\n\t")))
}

/// What the Tab key types at the end of `before`: spaces up to the next step, or a
/// tab where the code is indented with tabs.
pub fn tab(before: &str) -> &'static str {
    if uses_tabs(before) {
        return "\t";
    }
    let column = before[line_start(before)..].chars().count();
    &STEP[column % STEP.len()..]
}

/// How many characters Backspace deletes at the end of `before`: in an indentation of
/// spaces, back to the step before; one anywhere else.
pub fn backspace(before: &str) -> usize {
    let line = &before[line_start(before)..];
    if line.is_empty() || !line.bytes().all(|b| b == b' ') {
        return 1;
    }
    (line.len() - 1) % STEP.len() + 1
}

/// Moves the lines the selection touches one step in, or `out`. `selection` is
/// (anchor, cursor) in bytes; the new text comes with the selection in it. `None` if
/// nothing changes.
///
/// A selection that ends at the start of a line does not touch that line, and blank
/// lines get no indentation.
pub fn shift_lines(text: &str, selection: (usize, usize), out: bool) -> Option<(String, (usize, usize))> {
    let (from, to) = (selection.0.min(selection.1), selection.0.max(selection.1));
    let first = line_start(&text[..from]);
    let last = if to > from && text[..to].ends_with('\n') { to - 1 } else { to };
    let end = text[last..].find('\n').map_or(text.len(), |n| last + n);
    let block = &text[first..end];
    let step = if block.split('\n').any(|line| line.starts_with('\t')) || (!out && uses_tabs(&text[..first])) {
        "\t"
    } else {
        STEP
    };
    let mut shifted = String::with_capacity(text.len() + 64);
    shifted.push_str(&text[..first]);
    // Where each of the two ends of the selection lands.
    let mut moved = selection;
    let mut at = first;
    for (n, line) in block.split('\n').enumerate() {
        if n > 0 {
            shifted.push('\n');
        }
        let removed = if !out {
            0
        } else if line.starts_with('\t') {
            1
        } else {
            line.bytes().take(STEP.len()).take_while(|&b| b == b' ').count()
        };
        let added = if out || line.trim().is_empty() { "" } else { step };
        for (end, was) in [(&mut moved.0, selection.0), (&mut moved.1, selection.1)] {
            if was > at + removed || (was > at && !out) || (was == at && !out && was != from) {
                // Behind what changes: along with it.
                *end = *end + added.len() - removed;
            } else if was > at {
                // In the indentation that goes: to where the line now starts.
                *end -= was - at;
            }
        }
        shifted.push_str(added);
        shifted.push_str(&line[removed..]);
        at += line.len() + 1;
    }
    shifted.push_str(&text[end..]);
    (shifted != text).then_some((shifted, moved))
}

/// What becomes of a character typed at the end of `before`, with `next` after the cursor.
#[derive(Debug, PartialEq)]
pub enum Typed {
    /// Typed as it is.
    Plain,
    /// Typed with this closing character after the cursor.
    Pair(char),
    /// Already there: the cursor steps over it.
    Over,
}

/// Brackets and double quotes come in pairs: an opening one brings its closing one
/// (where the cursor is not in front of other text), and a closing one typed in front
/// of the same one steps over it. Not in comments, nor brackets in strings.
pub fn typed(before: &str, c: char, next: Option<char>) -> Typed {
    let room = next.is_none_or(|next| next.is_whitespace() || matches!(next, ')' | ']' | '}' | ',' | ';'));
    match c {
        ')' | ']' | '}' if next == Some(c) => Typed::Over,
        // Not the bracket of a character (`'('`).
        '{' | '(' | '[' if room && !before.ends_with('\'') && open_at_end(before).is_none() => {
            Typed::Pair(closer_of(c).unwrap_or(c))
        }
        '"' => match open_at_end(before) {
            // Closing the string in front of its closing quote: not a quote that is
            // escaped, nor one a raw string goes on after.
            Some(Kind::Quoted) if next == Some('"') && open_at_end(&format!("{before}\"")).is_none() => Typed::Over,
            None if room && !before.ends_with(['\'', '\\', '"', '#']) => Typed::Pair('"'),
            _ => Typed::Plain,
        },
        _ => Typed::Plain,
    }
}

/// Whether the pair of characters around the cursor is one that [`typed`] makes:
/// Backspace between them takes both.
pub fn is_empty_pair(before: &str, next: Option<char>) -> bool {
    match before.chars().next_back() {
        // The quote that opens a string, in front of the one that closes it.
        Some('"') => {
            next == Some('"')
                // Not the quotes of `r#""#`, which would leave the `#`s behind.
                && !before[..before.len() - 1].ends_with('#')
                && open_at_end(before) == Some(Kind::Quoted)
                && open_at_end(&before[..before.len() - 1]).is_none()
        }
        Some(open) => next.is_some() && next == closer_of(open),
        None => false,
    }
}

/// Whether a bracket that is open at the end of `before`, and that `close` would
/// close, is not closed in `after` (the text from the cursor on). Typing `close` in
/// front of the same character then adds one instead of stepping over it: in
/// `f(g(x|)` the `)` that is there is `g`'s, and `f` wants one too.
pub fn closer_is_missing(before: &str, after: &str, close: char) -> bool {
    let text = format!("{before}{after}");
    // In a string or a comment brackets are text, and need not come in pairs.
    if text.len() > crate::rust::MAX_TEXT_LEN || open_at_end(before).is_some() {
        return false;
    }
    let spans = crate::rust::spans(&text);
    let mut not_code = spans.iter().filter(|span| is_not_code(span)).peekable();
    let mut open: Vec<char> = Vec::new();
    // How many of the brackets open at the cursor are still open.
    let mut kept = usize::MAX;
    let mut resume = 0;
    for (at, c) in text.char_indices() {
        if at >= before.len() {
            kept = kept.min(open.len());
        }
        if at < resume {
            continue;
        }
        if let Some(span) = not_code.next_if(|span| span.range.start <= at) {
            resume = span.range.end;
            continue;
        }
        match c {
            '{' | '(' | '[' => open.push(c),
            '}' | ')' | ']' if at < before.len() => {
                open.pop();
            }
            // After the cursor: as far as the brackets fit together.
            '}' | ')' | ']' if open.last().is_some_and(|&opener| closer_of(opener) == Some(c)) => {
                open.pop();
                kept = kept.min(open.len());
            }
            '}' | ')' | ']' => break,
            _ => {}
        }
    }
    open[..kept.min(open.len())].iter().any(|&opener| closer_of(opener) == Some(close))
}

/// The comment or string that is still open at the end of `before`, if any.
fn open_at_end(before: &str) -> Option<Kind> {
    // What follows is in it if it is open.
    let probe = format!("{before}x");
    let spans = crate::rust::spans(&probe);
    let last = spans.last().filter(|span| span.range.end == probe.len() && is_not_code(span))?;
    Some(if last.kind == Kind::Quoted { Kind::Quoted } else { Kind::Comment })
}

/// The bracket next to the cursor (at byte `cursor`) and the one it belongs with, as
/// byte offsets, the opening one first. The bracket before the cursor comes before the
/// one after it. Brackets in comments and strings are not brackets.
pub fn matching_brackets(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let is_bracket = |c: char| matches!(c, '{' | '}' | '(' | ')' | '[' | ']');
    let left = text[..cursor].chars().next_back().filter(|&c| is_bracket(c)).map(|c| cursor - c.len_utf8());
    let right = text[cursor..].chars().next().filter(|&c| is_bracket(c)).map(|_| cursor);
    if (left.is_none() && right.is_none()) || text.len() > crate::rust::MAX_TEXT_LEN {
        return None;
    }
    let spans = crate::rust::spans(text);
    let mut not_code = spans.iter().filter(|span| is_not_code(span)).peekable();
    let mut open: Vec<(usize, char)> = Vec::new();
    let mut resume = 0;
    let (mut of_left, mut of_right) = (None, None);
    for (at, c) in text.char_indices() {
        if at < resume {
            continue;
        }
        if let Some(span) = not_code.next_if(|span| span.range.start <= at) {
            resume = span.range.end;
            continue;
        }
        match c {
            '{' | '(' | '[' => open.push((at, c)),
            '}' | ')' | ']' => {
                if let Some((opened, opener)) = open.pop() {
                    if closer_of(opener) == Some(c) {
                        for (wanted, found) in [(left, &mut of_left), (right, &mut of_right)] {
                            if wanted == Some(opened) || wanted == Some(at) {
                                *found = Some((opened, at));
                            }
                        }
                    }
                }
                // Past the cursor with nothing of its brackets left open.
                if at >= cursor && open.last().is_none_or(|&(opened, _)| Some(opened) < left.or(right)) {
                    break;
                }
            }
            _ => {}
        }
    }
    of_left.or(of_right)
}

/// The bracket that closes `open`, if it is an opening bracket.
pub fn closer_of(open: char) -> Option<char> {
    match open {
        '{' => Some('}'),
        '(' => Some(')'),
        '[' => Some(']'),
        _ => None,
    }
}

fn is_not_code(span: &Span) -> bool {
    matches!(span.kind, Kind::Comment | Kind::Doc | Kind::Quoted)
}

/// Where the last line of `text` starts.
fn line_start(text: &str) -> usize {
    text.rfind('\n').map_or(0, |at| at + 1)
}

/// The last character of code on the last line of `before`: not white space, not in
/// a comment, and `None` too if the line ends inside a string.
fn last_code_char(before: &str) -> Option<char> {
    let start = line_start(before);
    let spans = crate::rust::spans(before);
    let mut end = before.len();
    loop {
        end = start + before[start..end].trim_end().len();
        let last = before[start..end].chars().next_back()?;
        // The colored part the last character is in, if any.
        let inside = spans
            .iter()
            .rev()
            .find(|span| span.range.start < end)
            .filter(|span| span.range.end >= end);
        match inside.map(|span| (span.kind, span.range.start)) {
            Some((Kind::Comment | Kind::Doc, from)) if from >= start => end = from,
            Some((Kind::Comment | Kind::Doc | Kind::Quoted, _)) => return None,
            _ => return Some(last),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Enter makes of `text`, where `|` stands for the cursor.
    fn enter(text: &str) -> String {
        let (before, after) = text.split_once('|').unwrap();
        let (typed, back) = line_break(before, after.chars().next());
        let cursor = typed.char_indices().nth(typed.chars().count() - back).map_or(typed.len(), |(at, _)| at);
        format!("{before}{}|{}{after}", &typed[..cursor], &typed[cursor..])
    }

    #[test]
    fn a_new_line_starts_under_the_one_before() {
        assert_eq!(enter("let a = 1;|"), "let a = 1;\n|");
        assert_eq!(enter("fn f() {\n    let a = 1;|\n}"), "fn f() {\n    let a = 1;\n    |\n}");
        assert_eq!(enter("\tlet a;|"), "\tlet a;\n\t|");
        assert_eq!(enter("        한글();|"), "        한글();\n        |");
        // In the middle of a line: what follows the cursor comes along.
        assert_eq!(enter("    foo(a, |b);"), "    foo(a, \n    |b);");
        // In the indentation: the code keeps the place it had.
        assert_eq!(enter("    |    x();"), "    \n    |    x();");
        assert_eq!(enter("|    x();"), "\n|    x();");
        assert_eq!(enter("|"), "\n|");
    }

    #[test]
    fn an_opening_bracket_takes_the_new_line_one_step_in() {
        assert_eq!(enter("fn main() {|"), "fn main() {\n    |");
        assert_eq!(enter("    if a {|"), "    if a {\n        |");
        assert_eq!(enter("    let v = vec![|"), "    let v = vec![\n        |");
        assert_eq!(enter("    foo(|"), "    foo(\n        |");
        assert_eq!(enter("    if a {   |"), "    if a {   \n        |");
        // With tabs where the file has tabs.
        assert_eq!(enter("\tif a {|"), "\tif a {\n\t\t|");
        assert_eq!(enter("fn a() {\n\tb();\n}\nfn c() {|"), "fn a() {\n\tb();\n}\nfn c() {\n\t|");
        // A comment after the bracket does not hide it.
        assert_eq!(enter("    if a { // 왜|"), "    if a { // 왜\n        |");
        assert_eq!(enter("    if a { /* a */ /* b */|"), "    if a { /* a */ /* b */\n        |");
        // Brackets that are not code.
        assert_eq!(enter("    // see {|"), "    // see {\n    |");
        assert_eq!(enter("    let s = \"{|"), "    let s = \"{\n    |");
        assert_eq!(enter("    let c = '{';|"), "    let c = '{';\n    |");
        assert_eq!(enter("    /* a\n    b {|"), "    /* a\n    b {\n    |");
        // Closed again on the same line.
        assert_eq!(enter("    foo(a);|"), "    foo(a);\n    |");
        assert_eq!(enter("    if a { b }|"), "    if a { b }\n    |");
    }

    #[test]
    fn between_brackets_the_closing_one_moves_down() {
        assert_eq!(enter("fn main() {|}"), "fn main() {\n    |\n}");
        assert_eq!(enter("    foo(|)"), "    foo(\n        |\n    )");
        assert_eq!(enter("    let v = [|];"), "    let v = [\n        |\n    ];");
        assert_eq!(enter("\tif a {|}"), "\tif a {\n\t\t|\n\t}");
        assert_eq!(enter("    if a { |}"), "    if a { \n        |\n    }");
        // Not its own bracket, or not right at the cursor.
        assert_eq!(enter("    foo({|)"), "    foo({\n        |)");
        assert_eq!(enter("    foo(|a)"), "    foo(\n        |a)");
        // The bracket of the line before stays where it is.
        assert_eq!(enter("    foo(a,|)"), "    foo(a,\n    |)");
    }

    /// The indentation `close` gets at the end of `before`, `-` if it is left alone.
    fn closing(before: &str, close: char) -> &str {
        closing_indent(before, close).unwrap_or("-")
    }

    #[test]
    fn a_closing_bracket_goes_under_the_line_it_closes() {
        assert_eq!(closing("fn main() {\n    a();\n    ", '}'), "");
        assert_eq!(closing("fn main() {\n    if a {\n        b();\n        ", '}'), "    ");
        assert_eq!(closing("fn main() {\n    if a {\n        b();\n    }\n    ", '}'), "");
        assert_eq!(closing("    foo(\n        a,\n        ", ')'), "    ");
        assert_eq!(closing("\tlet v = [\n\t\t1,\n\t\t", ']'), "\t");
        // The bracket is found past brackets that are not code.
        assert_eq!(closing("  if a { // }\n    let s = \"}}\";\n    let c = '}';\n    /* } */\n    ", '}'), "  ");
        assert_eq!(closing("    r#\"{\"#;\n  m! {\n", '}'), "  ");
        // Nothing open, or something else is.
        assert_eq!(closing("fn main() {\n}\n    ", '}'), "-");
        assert_eq!(closing("    ", ')'), "-");
        assert_eq!(closing("fn main() {\n    foo(\n        ", '}'), "-");
        // In a string or a comment that is still open the bracket is text: left alone.
        assert_eq!(closing("  fn f() {\n    let s = \"a\n        ", '}'), "-");
        assert_eq!(closing("  fn f() {\n    let s = r#\"\n    {\n        ", '}'), "-");
        assert_eq!(closing("  fn f() {\n    /* a\n        ", '}'), "-");
        assert_eq!(closing("  fn f() {\n    // a\n        ", '}'), "  ");
    }

    #[test]
    fn a_closing_bracket_is_added_where_one_is_missing() {
        let missing = |text: &str, close: char| {
            let (before, after) = text.split_once('|').unwrap();
            closer_is_missing(before, after, close)
        };
        // All that is open is closed: the one that is there is stepped over.
        assert!(!missing("f(|)", ')'));
        assert!(!missing("fn a() {\n    f(g(x|))\n}", ')'));
        assert!(!missing("fn a() {\n    f(|)\n", ')'));
        assert!(!missing("v[f(|)]", ')'));
        assert!(!missing("v[f(x)|]", ']'));
        assert!(!missing("f(|) // )", ')'));
        // The one that is there belongs to the inner bracket.
        assert!(missing("f(g(x|)", ')'));
        assert!(missing("fn a() {\n    f(g(x|);\n}", ')'));
        assert!(missing("fn a() {\n    f(g(x|)\n}", ')'));
        assert!(missing("fn a() {\n    if b {\n        c();\n    |}", '}'));
        assert!(missing("f(g(x|) // )", ')'));
        assert!(missing("f(g(x|) + \")\"", ')'));
        // A bracket of another kind left open says nothing of this one.
        assert!(!missing("mod m {\n    fn a() {\n        f(|)\n    }\n", ')'));
        assert!(!missing("|)", ')'));
        assert!(!missing("|", ')'));
        // Not for the brackets in a string.
        assert!(!missing("f(\"(|)\"", ')'));
        assert!(!missing("f( // (|)", ')'));
    }

    #[test]
    fn tab_goes_to_the_next_step() {
        assert_eq!(tab(""), "    ");
        assert_eq!(tab("fn a() {\n"), "    ");
        assert_eq!(tab("    let a"), "   ");
        assert_eq!(tab("    let ab"), "  ");
        assert_eq!(tab("    let abc"), " ");
        assert_eq!(tab("    let abcd"), "    ");
        assert_eq!(tab("    한글"), "  ");
        // Tabs where the code has tabs.
        assert_eq!(tab("\tlet a"), "\t");
        assert_eq!(tab("fn a() {\n\tb();\n"), "\t");
        assert_eq!(tab("    a();\n"), "    ");
    }

    #[test]
    fn backspace_takes_a_step_of_indentation() {
        assert_eq!(backspace("fn a() {\n        "), 4);
        assert_eq!(backspace("fn a() {\n      "), 2);
        assert_eq!(backspace("fn a() {\n     "), 1);
        assert_eq!(backspace("    "), 4);
        assert_eq!(backspace(" "), 1);
        // Not after code, not tabs, not at the start of a line.
        assert_eq!(backspace("    a    "), 1);
        assert_eq!(backspace("\t\t"), 1);
        assert_eq!(backspace("\t    "), 1);
        assert_eq!(backspace("a\n"), 1);
        assert_eq!(backspace(""), 1);
    }

    /// Shifts the lines of `text`, in which `[` and `]` are the ends of the selection
    /// (`]` first if the cursor is at its start, `|` for a cursor alone).
    fn shifted(text: &str, out: bool) -> String {
        let clean: String = text.chars().filter(|c| !"[]|".contains(*c)).collect();
        let offset = |mark: char| {
            let at = text.find(mark)?;
            Some(at - text[..at].matches(['[', ']', '|']).count())
        };
        let selection = match offset('|') {
            Some(at) => (at, at),
            None => (offset('[').unwrap(), offset(']').unwrap()),
        };
        let Some((mut new, (anchor, cursor))) = shift_lines(&clean, selection, out) else {
            return "-".to_owned();
        };
        if anchor == cursor {
            new.insert(cursor, '|');
        } else {
            let (low, high) = if anchor < cursor { ('[', ']') } else { (']', '[') };
            new.insert(anchor.max(cursor), high);
            new.insert(anchor.min(cursor), low);
        }
        new
    }

    #[test]
    fn selected_lines_move_a_step() {
        assert_eq!(shifted("a\n[b\nc]\nd", false), "a\n[    b\n    c]\nd");
        assert_eq!(shifted("a\nb[b\nc]c\nd", false), "a\n    b[b\n    c]c\nd");
        assert_eq!(shifted("a\nb]b\nc[c\nd", false), "a\n    b]b\n    c[c\nd");
        // Up to the start of a line: that line is not touched. Blank lines stay blank.
        assert_eq!(shifted("[a\n\nb\n]c", false), "[    a\n\n    b\n]c");
        assert_eq!(shifted("\t[a\nb]", false), "\t\t[a\n\tb]");
        assert_eq!(shifted("\tx\n[a\nb]", false), "\tx\n[\ta\n\tb]");
        assert_eq!(shifted("[\n]", false), "-");
        // Out: a step, or what there is of one.
        assert_eq!(shifted("    [a\n        b]\nc", true), "[a\n    b]\nc");
        assert_eq!(shifted("  [a\n\tb\n c]", true), "[a\nb\nc]");
        assert_eq!(shifted("   [ a\nb]", true), "[a\nb]");
        assert_eq!(shifted("  [  ]  a", true), "[]  a".replace("[]", "|"));
        assert_eq!(shifted("[a\nb]", true), "-");
        // Without a selection: the line the cursor is on.
        assert_eq!(shifted("a\n        b|c\nd", true), "a\n    b|c\nd");
        assert_eq!(shifted("a\n  |      bc", true), "a\n|    bc");
        assert_eq!(shifted("a\n|    bc", true), "a\n|bc");
        assert_eq!(shifted("a|", true), "-");
        assert_eq!(shifted("    한[글\n    둘]", true), "한[글\n둘]");
    }

    #[test]
    fn brackets_and_quotes_come_in_pairs() {
        use Typed::*;
        assert_eq!(typed("fn a", '(', None), Pair(')'));
        assert_eq!(typed("fn a() ", '{', Some('\n')), Pair('}'));
        assert_eq!(typed("f(", '[', Some(')')), Pair(']'));
        assert_eq!(typed("let s = ", '"', Some(';')), Pair('"'));
        assert_eq!(typed("f(b", '"', Some(')')), Pair('"'));
        // In front of other text only the one typed.
        assert_eq!(typed("f", '(', Some('a')), Plain);
        assert_eq!(typed("let s = ", '"', Some('a')), Plain);
        // Over the one that is there.
        assert_eq!(typed("f(a", ')', Some(')')), Over);
        assert_eq!(typed("f(a", ')', Some(']')), Plain);
        assert_eq!(typed("f(a", ')', None), Plain);
        assert_eq!(typed("let s = \"a", '"', Some('"')), Over);
        assert_eq!(typed("let s = \"", '"', Some('"')), Over);
        assert_eq!(typed("let s = \"a\\", '"', Some('"')), Plain);
        // A backslash that is itself escaped, and one in a raw string, escape nothing.
        assert_eq!(typed("let s = \"a\\\\", '"', Some('"')), Over);
        assert_eq!(typed("let s = r\"C:\\", '"', Some('"')), Over);
        assert_eq!(typed("let s = r#\"a", '"', Some('"')), Plain);
        // The brackets of characters are not opened.
        assert_eq!(typed("let c = '", '(', Some(';')), Plain);
        assert_eq!(typed("match c { '", '{', None), Plain);
        assert_eq!(typed("let c = b'", '[', None), Plain);
        assert_eq!(typed("fn a<'a>", '(', None), Pair(')'));
        // Closing a string, and where a quote is no string.
        assert_eq!(typed("let s = \"a", '"', None), Plain);
        assert_eq!(typed("let c = '", '"', Some('\'')), Plain);
        assert_eq!(typed("let s = \"a\"", '"', None), Plain);
        assert_eq!(typed("r#", '"', None), Plain);
        // Not in comments and strings.
        assert_eq!(typed("// see ", '(', None), Plain);
        assert_eq!(typed("// say ", '"', None), Plain);
        assert_eq!(typed("/* a\n", '{', None), Plain);
        assert_eq!(typed("let s = \"a ", '{', Some('"')), Plain);
        assert_eq!(typed("/* a */ ", '{', None), Pair('}'));
        assert_eq!(typed("let s = \"a\"; ", '[', None), Pair(']'));
        assert_eq!(typed("a", 'x', None), Plain);
        assert_eq!(typed("a", '\'', None), Plain);
    }

    #[test]
    fn empty_pairs() {
        assert!(is_empty_pair("f(", Some(')')));
        assert!(is_empty_pair("{", Some('}')));
        assert!(is_empty_pair("let s = \"", Some('"')));
        assert!(!is_empty_pair("f(", Some(']')));
        assert!(!is_empty_pair("f(", None));
        assert!(!is_empty_pair("f(a", Some(')')));
        assert!(!is_empty_pair("\"a\\\"", Some('"')));
        // The quote that ends a string, in front of the one that starts the next.
        assert!(!is_empty_pair("f(\"a\"", Some('"')));
        assert!(is_empty_pair("f(\"a\", \"", Some('"')));
        assert!(!is_empty_pair("let s = r#\"", Some('"')));
        assert!(!is_empty_pair("", Some(')')));
    }

    /// The pair for the cursor at `|`, shown as the text with `<` and `>` in place of
    /// the two brackets.
    fn pair(text: &str) -> String {
        let cursor = text.find('|').unwrap();
        let clean = text.replace('|', "");
        match matching_brackets(&clean, cursor) {
            Some((open, close)) => {
                let mut marked = clean.clone();
                marked.replace_range(close..close + 1, ">");
                marked.replace_range(open..open + 1, "<");
                marked
            }
            None => "-".to_owned(),
        }
    }

    #[test]
    fn the_bracket_at_the_cursor_and_its_other_half() {
        assert_eq!(pair("fn a(|) {}"), "fn a<> {}");
        assert_eq!(pair("fn a()| {}"), "fn a<> {}");
        assert_eq!(pair("fn a() |{ b[0] }"), "fn a() < b[0] >");
        assert_eq!(pair("fn a() { b[0] }|"), "fn a() < b[0] >");
        assert_eq!(pair("a(b(c)|)"), "a(b<c>)");
        assert_eq!(pair("a(b(c))|"), "a<b(c)>");
        assert_eq!(pair("a|(b(c))"), "a<b(c)>");
        assert_eq!(pair("한(글[0|])"), "한(글<0>)");
        // No bracket there, or no other half.
        assert_eq!(pair("a|b()"), "-");
        assert_eq!(pair("a(|b"), "-");
        assert_eq!(pair("a)|"), "-");
        assert_eq!(pair("a(|]"), "-");
        assert_eq!(pair("|"), "-");
        // Not what is in strings and comments, and not across them.
        assert_eq!(pair("f(|\")\", 1)"), "f<\")\", 1>");
        assert_eq!(pair("let s = \"(|)\";"), "-");
        assert_eq!(pair("// (|)"), "-");
        assert_eq!(pair("m!{| /* } */ '}' }"), "m!< /* } */ '}' >");
        // The one before the cursor first.
        assert_eq!(pair("a()|()"), "a<>()");
        assert_eq!(pair("a(|(b))"), "a<(b)>");
    }

    #[test]
    fn long_text_is_left_alone() {
        let long = format!("fn f() {{\n{}    ", "    let a = \"{\";\n".repeat(40_000));
        assert!(long.len() > 512 * 1024);
        assert_eq!(closing_indent(&long, '}'), None);
        // The line break needs only the line.
        assert_eq!(line_break(&long, None), ("\n    ".to_owned(), 0));
    }
}
