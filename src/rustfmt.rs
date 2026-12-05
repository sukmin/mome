//! 서식 > Rust 코드 정리: hands the text to `rustfmt` from the Rust toolchain on this
//! computer and takes back what it makes of it, the way `cargo fmt` would format
//! the file (the package's edition, the folder's `rustfmt.toml`).

use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// rustfmt takes a fraction of a second; one that hangs must not hang the window.
const TIMEOUT: Duration = Duration::from_secs(10);
/// For a file that belongs to no package.
const DEFAULT_EDITION: &str = "2021";
/// What Cargo takes a package without `edition` to be written in.
const UNSET_EDITION: &str = "2015";
/// A `Cargo.toml` bigger than this is not read for its edition.
const MAX_MANIFEST: u64 = 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct Formatted {
    pub text: String,
    /// What rustfmt complained about although it formatted the rest.
    pub warning: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// There is no rustfmt on this computer (or not where it is looked for).
    Missing,
    /// The code cannot be read as Rust: what is wrong, and the one-based line and
    /// column (in characters) where.
    Syntax { message: String, at: Option<(usize, usize)> },
    /// Anything else, in words for the user.
    Failed(String),
}

/// Formats `text`, the contents of `file`.
pub fn format(text: &str, file: Option<&Path>) -> Result<Formatted, Error> {
    if text.trim().is_empty() {
        // rustfmt would make a line break of nothing.
        return Ok(Formatted { text: text.to_owned(), warning: None });
    }
    let dir = file.and_then(Path::parent).filter(|dir| dir.is_dir());
    let edition = match dir.and_then(edition_for) {
        Some(edition) => Some(edition),
        // No package: what the folder's `rustfmt.toml` says, if it says.
        None if dir.is_some_and(config_sets_edition) => None,
        None => Some(DEFAULT_EDITION.to_owned()),
    };
    let done = interpret(run(text, dir, edition.as_deref())?)?;
    if done.text.trim().is_empty() && !text.trim().is_empty() {
        // Whatever made it say so: never replace the code with nothing.
        return Err(Error::Failed("rustfmt가 빈 결과를 돌려주었습니다.".to_owned()));
    }
    Ok(done)
}

/// What a run of rustfmt left behind.
struct Output {
    success: bool,
    stdout: Vec<u8>,
    stderr: String,
}

/// Where rustfmt may be: on the PATH, or where rustup puts it.
fn candidates() -> Vec<PathBuf> {
    let mut programs = vec![PathBuf::from("rustfmt")];
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(home) = cargo_home {
        programs.push(home.join("bin").join("rustfmt.exe"));
    }
    programs
}

fn spawn(dir: Option<&Path>, edition: Option<&str>) -> Result<Child, Error> {
    for program in candidates() {
        let mut command = Command::new(&program);
        if let Some(edition) = edition {
            command.args(["--edition", edition]);
        }
        command
            .args(["--emit", "stdout", "--color", "never"])
            // rustup would otherwise download a toolchain the folder asks for and
            // this computer lacks; mome goes online only when told to.
            .env("RUSTUP_AUTO_INSTALL", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(dir) = dir {
            // Where rustfmt looks for `rustfmt.toml`, and rustup for the toolchain.
            command.current_dir(dir);
        }
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(Error::Failed(format!("rustfmt를 실행하지 못했습니다({}): {err}", program.display())));
            }
        }
    }
    Err(Error::Missing)
}

/// Reads `pipe` to its end on a thread of its own.
fn read_all(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

fn run(text: &str, dir: Option<&Path>, edition: Option<&str>) -> Result<Output, Error> {
    let late = || Error::Failed(format!("rustfmt가 {}초 안에 끝나지 않아 그만두었습니다.", TIMEOUT.as_secs()));
    let mut child = spawn(dir, edition)?;
    // Written and read on threads: rustfmt may fill one pipe while we wait on another.
    let stdin = child.stdin.take();
    let input = text.as_bytes().to_vec();
    std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(&input);
        }
    });
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(late());
            }
            Err(err) => return Err(Error::Failed(format!("rustfmt를 기다리지 못했습니다: {err}"))),
        }
    };
    // The pipes close with the process, unless something it started still holds them.
    let grace = Duration::from_secs(2);
    let stdout = stdout.recv_timeout(grace).map_err(|_| late())?;
    let stderr = stderr.recv_timeout(grace).map_err(|_| late())?;
    Ok(Output {
        success: status.success(),
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn interpret(output: Output) -> Result<Formatted, Error> {
    let text = String::from_utf8(output.stdout).ok().map(|text| crate::encoding::normalize_newlines(&text));
    let complaint = complaint(&output.stderr);
    if output.success {
        return match text {
            Some(text) => Ok(Formatted { text, warning: None }),
            None => Err(Error::Failed("rustfmt가 돌려준 결과를 읽지 못했습니다.".to_owned())),
        };
    }
    // Code it could not read is not printed at all. Printed code with an error means
    // it formatted what it could and left something as it was (white space at the
    // end of a line inside a macro, say).
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        return Ok(Formatted { text, warning: complaint });
    }
    let message = complaint.unwrap_or_else(|| "rustfmt가 이유를 알리지 않고 실패했습니다.".to_owned());
    Err(match position(&output.stderr) {
        Some(at) => Error::Syntax { message, at: Some(at) },
        None if output.stderr.contains("-->") => Error::Syntax { message, at: None },
        // Not about the code (a bad `rustfmt.toml`, a toolchain that is not
        // installed): the lines after the first say what to do about it.
        None => Error::Failed(first_lines(&output.stderr).unwrap_or(message)),
    })
}

/// The start of what rustfmt (or rustup) wrote: a few lines, not a screenful.
fn first_lines(stderr: &str) -> Option<String> {
    const LINES: usize = 4;
    const CHARS: usize = 600;
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|line| !line.is_empty()).take(LINES).collect();
    let text: String = lines.join("\n").chars().take(CHARS).collect();
    (!text.is_empty()).then_some(text)
}

/// The first error in what rustfmt wrote, without its `error[E0765]: ` label.
fn complaint(stderr: &str) -> Option<String> {
    let lines = || stderr.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines().find(|line| line.starts_with("error")).or_else(|| lines().next())?;
    let message = match line.strip_prefix("error") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, message)| message),
        None => line,
    };
    Some(message.trim().to_owned())
}

/// Line and column of the first ` --> <stdin>:3:11` in what rustfmt wrote.
fn position(stderr: &str) -> Option<(usize, usize)> {
    let (_, rest) = stderr.split_once("--> <stdin>:")?;
    let (line, rest) = rest.split_once(':')?;
    let column: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((line.parse().ok()?, column.parse().ok()?))
}

/// The edition of the package a file in `dir` belongs to, which is what `cargo fmt`
/// passes to rustfmt (rustfmt alone would take every file for Rust 2015).
fn edition_for(dir: &Path) -> Option<String> {
    let mut from_workspace = false;
    for dir in dir.ancestors() {
        let manifest = dir.join("Cargo.toml");
        let small = std::fs::metadata(&manifest).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_MANIFEST);
        let Some(found) = small.then(|| std::fs::read_to_string(&manifest).ok()).flatten().map(|text| editions(&text))
        else {
            continue;
        };
        if !from_workspace {
            match found.package {
                Some(PackageEdition::Is(edition)) => return Some(edition),
                Some(PackageEdition::Unset) => return Some(UNSET_EDITION.to_owned()),
                Some(PackageEdition::Workspace) => from_workspace = true,
                // A workspace without a package of its own.
                None => {}
            }
        }
        if found.workspace.is_some() {
            return found.workspace;
        }
    }
    None
}

/// Whether the `rustfmt.toml` that rustfmt would use in `dir` (the nearest one) sets
/// the edition.
fn config_sets_edition(dir: &Path) -> bool {
    let nearest = dir
        .ancestors()
        .flat_map(|dir| [dir.join("rustfmt.toml"), dir.join(".rustfmt.toml")])
        .find(|path| path.is_file());
    nearest.and_then(|path| std::fs::read_to_string(path).ok()).is_some_and(|config| {
        config.lines().any(|line| line.split_once('=').is_some_and(|(key, _)| key.trim() == "edition"))
    })
}

#[derive(Debug, PartialEq)]
enum PackageEdition {
    Is(String),
    /// `edition.workspace = true`: the workspace's manifest says.
    Workspace,
    /// A package that does not say.
    Unset,
}

/// What a `Cargo.toml` says about editions.
#[derive(Debug, Default, PartialEq)]
struct Editions {
    /// `[package] edition`; `None` if there is no package.
    package: Option<PackageEdition>,
    /// `[workspace.package] edition`.
    workspace: Option<String>,
}

fn editions(manifest: &str) -> Editions {
    let mut found = Editions::default();
    let mut table = "";
    for line in manifest.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            table = header.trim_start_matches('[').split(']').next().unwrap_or_default().trim();
            if table == "package" {
                found.package.get_or_insert(PackageEdition::Unset);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (table, key.trim()) {
            // Not a year in quotes: `{ workspace = true }`.
            ("package", "edition") => {
                found.package = Some(year(value).map_or(PackageEdition::Workspace, PackageEdition::Is));
            }
            ("package", "edition.workspace") => found.package = Some(PackageEdition::Workspace),
            ("workspace.package", "edition") => found.workspace = year(value).or(found.workspace),
            _ => {}
        }
    }
    found
}

/// The year in `"2021"` (a comment may follow it).
fn year(value: &str) -> Option<String> {
    let digits: String = value.trim().strip_prefix(['"', '\''])?.chars().take_while(char::is_ascii_digit).collect();
    (digits.len() == 4).then_some(digits)
}

/// Where the cursor at character index `cursor` of `old` belongs in `new`, the same
/// code laid out differently: behind the same code, going by the characters before
/// the cursor that are not white space.
pub fn follow_cursor(old: &str, cursor: usize, new: &str) -> usize {
    let mut before = Vec::new();
    // The cursor is at the start of a word (or of the text) rather than behind one.
    let mut after_space = true;
    for c in old.chars().take(cursor) {
        after_space = c.is_whitespace();
        if !after_space {
            before.push(c);
        }
    }
    // The characters of `new` that are not white space, and where they are.
    let solid: Vec<(usize, char)> = new.chars().enumerate().filter(|(_, c)| !c.is_whitespace()).collect();
    let count = code_end(&before, &solid);
    match (after_space, solid.get(count)) {
        // Stay in front of the word, wherever it has moved to.
        (true, Some(&(next, _))) => next,
        _ => count.checked_sub(1).map_or(0, |last| solid[last].0 + 1),
    }
}

/// How many of the `solid` characters come before the place where the code in
/// `before` ends. rustfmt mostly moves white space, so that is usually as many as
/// there are in `before`; but it also adds and drops commas and braces and sorts
/// `use` lines, so the last few characters are looked for near there first.
fn code_end(before: &[char], solid: &[(usize, char)]) -> usize {
    let expected = before.len().min(solid.len());
    for context in [24, 12, 6, 3] {
        let needle = &before[before.len().saturating_sub(context)..];
        if needle.is_empty() {
            break;
        }
        let nearest = solid
            .windows(needle.len())
            .enumerate()
            .filter(|(_, window)| window.iter().map(|&(_, c)| c).eq(needle.iter().copied()))
            .map(|(start, _)| start + needle.len())
            .min_by_key(|end| end.abs_diff(expected));
        if let Some(end) = nearest {
            return end;
        }
    }
    expected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(success: bool, stdout: &str, stderr: &str) -> Output {
        Output {
            success,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn takes_what_rustfmt_printed() {
        let done = interpret(output(true, "fn main() {}\r\n", "")).unwrap();
        assert_eq!(done, Formatted { text: "fn main() {}\n".to_owned(), warning: None });
        // Formatted, with something left as it was.
        let stderr = "error[internal]: left behind trailing whitespace\n --> <stdin>:3:3:8\n  |\n";
        let done = interpret(output(false, "fn main() {}\n", stderr)).unwrap();
        assert_eq!(done.text, "fn main() {}\n");
        assert_eq!(done.warning.as_deref(), Some("left behind trailing whitespace"));
        // Not text at all.
        let broken = Output { success: true, stdout: vec![0xFF, 0xFE], stderr: String::new() };
        assert!(matches!(interpret(broken), Err(Error::Failed(_))));
    }

    #[test]
    fn says_where_the_code_is_wrong() {
        let stderr = "error: expected expression, found `;`\n --> <stdin>:2:11\n  |\n2 |   let x = ;\n  |           ^ expected expression\n\n";
        assert_eq!(
            interpret(output(false, "", stderr)),
            Err(Error::Syntax { message: "expected expression, found `;`".to_owned(), at: Some((2, 11)) })
        );
        let stderr = "error[E0765]: unterminated double quote string\n --> <stdin>:1:20\n";
        assert_eq!(
            interpret(output(false, "", stderr)),
            Err(Error::Syntax { message: "unterminated double quote string".to_owned(), at: Some((1, 20)) })
        );
        // Not about the code.
        assert_eq!(
            interpret(output(false, "", "Invalid value for `--edition`\n")),
            Err(Error::Failed("Invalid value for `--edition`".to_owned()))
        );
        assert_eq!(
            interpret(output(false, "\n", "error: toolchain 'nightly-x' is not installed\nhelp: run `rustup toolchain install`\n")),
            Err(Error::Failed("error: toolchain 'nightly-x' is not installed\nhelp: run `rustup toolchain install`".to_owned()))
        );
        let long = "error: a\n\n  b  \nc\nd\ne\n";
        assert_eq!(interpret(output(false, "", long)), Err(Error::Failed("error: a\nb\nc\nd".to_owned())));
        assert!(matches!(interpret(output(false, "", "")), Err(Error::Failed(_))));
    }

    #[test]
    fn reads_editions_from_a_manifest() {
        let package = |edition| Editions { package: Some(edition), workspace: None };
        assert_eq!(editions("[package]\nname = \"a\"\nedition = \"2021\" # 주석\n"), package(PackageEdition::Is("2021".to_owned())));
        assert_eq!(editions("[package]\nedition='2018'\n[dependencies]\nedition = \"2024\"\n"), package(PackageEdition::Is("2018".to_owned())));
        assert_eq!(editions("[package]\nname = \"a\"\n"), package(PackageEdition::Unset));
        assert_eq!(editions("[package]\nedition.workspace = true\n"), package(PackageEdition::Workspace));
        assert_eq!(editions(" [package]\r\nedition = { workspace = true }\r\n"), package(PackageEdition::Workspace));
        assert_eq!(
            editions("[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nedition = \"2024\"\n"),
            Editions { package: None, workspace: Some("2024".to_owned()) }
        );
        assert_eq!(
            editions("[package]\nedition.workspace = true\n[workspace.package]\nedition = \"2021\"\n[[bin]]\nname = \"b\"\n"),
            Editions { package: Some(PackageEdition::Workspace), workspace: Some("2021".to_owned()) }
        );
        assert_eq!(editions("# 빈 파일\n"), Editions::default());
    }

    #[test]
    fn finds_the_edition_of_the_package() {
        let root = std::env::temp_dir().join(format!("mome-rustfmt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("혼자/Cargo.toml", "[package]\nname = \"a\"\nedition = \"2018\"\n");
        write("혼자/src/깊이/mod.rs", "");
        write("옛것/Cargo.toml", "[package]\nname = \"a\"\n");
        write("묶음/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n[workspace.package]\nedition = \"2024\"\n");
        write("묶음/a/Cargo.toml", "[package]\nname = \"a\"\nedition.workspace = true\n");
        write("묶음/a/src/lib.rs", "");
        write("묶음/b/Cargo.toml", "[package]\nname = \"b\"\nedition = \"2021\"\n");
        write("묶음/도구/x.rs", "");
        assert_eq!(edition_for(&root.join("혼자/src/깊이")).as_deref(), Some("2018"));
        assert_eq!(edition_for(&root.join("옛것")).as_deref(), Some("2015"));
        assert_eq!(edition_for(&root.join("묶음/a/src")).as_deref(), Some("2024"));
        assert_eq!(edition_for(&root.join("묶음/b")).as_deref(), Some("2021"));
        // In the workspace's folder but in none of its packages.
        assert_eq!(edition_for(&root.join("묶음/도구")).as_deref(), Some("2024"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_cursor_follows_the_code() {
        let old = "fn main(){let x=1;\n      println!(\"{}\",x);}";
        let new = "fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}\n";
        // All ASCII here, so byte and character indices agree.
        let follow = |cursor: usize| follow_cursor(old, cursor, new);
        // In front of a word and behind it.
        assert_eq!(follow(old.find("println").unwrap()), new.find("println").unwrap());
        assert_eq!(follow(old.find("println").unwrap() + 7), new.find("println").unwrap() + 7);
        // Behind `x=1`, which is spread out now.
        assert_eq!(follow(old.find("x=1").unwrap() + 3), new.find("x = 1").unwrap() + 5);
        // Right behind the brace, where the line now ends.
        assert_eq!(follow(old.find("let").unwrap()), new.find('{').unwrap() + 1);
        assert_eq!(follow_cursor(old, 0, new), 0);
        assert_eq!(follow_cursor(old, old.len(), new), new.trim_end().len());
        // Counted in characters, and past the end stays at the end.
        assert_eq!(follow_cursor("가 나", 2, "가\n\n  나"), 5);
        assert_eq!(follow_cursor("가 나", 3, "가\n\n  나"), 6);
        assert_eq!(follow_cursor("가 나 다", 5, "가"), 1);
        assert_eq!(follow_cursor("", 0, ""), 0);
        assert_eq!(follow_cursor("a", 1, ""), 0);
        assert_eq!(follow_cursor("  a", 1, "a"), 0);
    }

    /// rustfmt adds and drops commas and braces and sorts lines; the cursor stays
    /// behind the code it was behind.
    #[test]
    fn the_cursor_follows_code_that_changed() {
        let behind = |old: &str, new: &str, code: &str, new_code: &str| {
            let cursor = old[..old.find(code).unwrap() + code.len()].chars().count();
            let expected = new[..new.find(new_code).unwrap() + new_code.len()].chars().count();
            assert_eq!(follow_cursor(old, cursor, new), expected, "{code}");
        };
        // A comma added before the cursor.
        let old = "fn f() { match x { 1 => a(), _ => b() } let 값값 = 1; }";
        let new = "fn f() {\n    match x {\n        1 => a(),\n        _ => b(),\n    }\n    let 값값 = 1;\n}\n";
        behind(old, new, "let 값값", "let 값값");
        behind(old, new, "let 값", "let 값");
        // Braces and a comma dropped, lines sorted.
        let old = "use b::{c};\nuse a::{d, e};\nfn f() { g((1, 2,)); h(v) }";
        let new = "use a::{d, e};\nuse b::c;\nfn f() {\n    g((1, 2));\n    h(v)\n}\n";
        behind(old, new, "h(v", "h(v");
        behind(old, new, "use a::{d", "use a::{d");
        // Right behind what was dropped: as near as the count gets.
        behind(old, new, "(1, 2,", "(1, 2));");
        let (old, new) = ("mod zeta;\nmod alpha;\n", "mod alpha;\nmod zeta;\n");
        behind(old, new, "mod zeta;", "mod zeta;");
        behind(old, new, "mod alpha", "mod alpha");
    }

    #[test]
    fn nothing_to_format_stays_as_it_is() {
        for text in ["", "\n", "  \n\n"] {
            assert_eq!(format(text, None), Ok(Formatted { text: text.to_owned(), warning: None }));
        }
    }

    #[test]
    fn the_folders_rustfmt_toml_may_set_the_edition() {
        let root = std::env::temp_dir().join(format!("mome-rustfmt-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("정함/깊이")).unwrap();
        std::fs::create_dir_all(root.join("안 정함")).unwrap();
        std::fs::write(root.join("정함/rustfmt.toml"), "max_width = 80\nedition = \"2024\"\n").unwrap();
        std::fs::write(root.join("안 정함/.rustfmt.toml"), "# edition = \"2024\"\nmax_width = 80\n").unwrap();
        assert!(config_sets_edition(&root.join("정함/깊이")));
        assert!(!config_sets_edition(&root.join("안 정함")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With the real rustfmt, where there is one.
    #[test]
    fn formats_with_the_real_rustfmt() {
        let done = match format("fn main(){let 값=1;\nprintln!(\"{}\",값);}\n", None) {
            Err(Error::Missing) => return, // No Rust toolchain on this computer.
            other => other.unwrap(),
        };
        assert_eq!(done.text, "fn main() {\n    let 값 = 1;\n    println!(\"{}\", 값);\n}\n");
        assert_eq!(done.warning, None);
        // Wrong code: where, counted in characters.
        match format("fn main() {\n    let 값 = ;\n}\n", None) {
            Err(Error::Syntax { message, at }) => {
                assert_eq!(at, Some((2, 13)));
                assert!(message.contains("expected expression"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        // Rust 2021 by default: `async` is a keyword, which Rust 2015 does not know.
        assert!(format("async fn f() {}\n", None).is_ok());
        // The folder's package decides, as with `cargo fmt`.
        let root = std::env::temp_dir().join(format!("mome-rustfmt-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        std::fs::write(root.join("rustfmt.toml"), "tab_spaces = 2\n").unwrap();
        let file = root.join("src").join("main.rs");
        assert!(matches!(format("async fn f() {}\n", Some(&file)), Err(Error::Syntax { .. })));
        assert_eq!(format("fn f(){g();}\n", Some(&file)).unwrap().text, "fn f() {\n  g();\n}\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
