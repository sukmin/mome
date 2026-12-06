//! `cargo check` for the package a Rust file belongs to (서식 > Rust 검사): started in
//! the background, its errors and warnings read from cargo's JSON messages.
//!
//! mome runs the cargo that is installed; it is cargo that compiles, and that may
//! download the crates the package depends on.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// What is shown of cargo's own words when it fails without a compiler message.
const FAILURE_LINES: usize = 12;
/// How cargo's lines about its progress start; they say nothing of a failure.
const PROGRESS: [&str; 3] = ["Compiling", "Checking", "Blocking"];
/// How often the thread looks whether cargo has ended.
const POLL: Duration = Duration::from_millis(30);
/// How long the rest of cargo's output is waited for once cargo has ended.
const DRAIN: Duration = Duration::from_secs(2);

/// An error or a warning of the compiler.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    /// An error; otherwise a warning.
    pub error: bool,
    /// `mismatched types`
    pub message: String,
    /// `E0308`, or the name of the lint (`unused_variables`).
    pub code: Option<String>,
    /// The file it is in, if it is in one.
    pub file: Option<PathBuf>,
    /// One-based line and column (in characters) where it starts.
    pub line: usize,
    pub column: usize,
    /// The whole message as the compiler prints it.
    pub rendered: String,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// cargo ran: what the compiler said, and whether the package compiles.
    Checked { diagnostics: Vec<Diagnostic>, success: bool, took: Duration },
    /// cargo could not be run, or stopped without a compiler message: why.
    Failed(String),
}

/// A `cargo check` that is running.
pub struct Check {
    results: Receiver<Outcome>,
    shared: Arc<Mutex<Shared>>,
    pub started: Instant,
}

/// What the window and the thread that waits for cargo both hold.
#[derive(Default)]
struct Shared {
    process: Option<Child>,
    /// Stopped by hand, perhaps before cargo had started.
    stopped: bool,
}

impl Shared {
    fn kill(&mut self) {
        // cargo, and rustup's stand-in for it, take what they started with them.
        if let Some(child) = &mut self.process {
            let _ = child.kill();
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The folder of the package `file` belongs to: the nearest one, going up, that has
/// a `Cargo.toml`.
pub fn package_dir(file: &Path) -> Option<PathBuf> {
    file.ancestors().skip(1).find(|dir| dir.join("Cargo.toml").is_file()).map(Path::to_path_buf)
}

/// Starts `cargo check` in `dir`. `wake` is called (from another thread) when the
/// result is ready for [`Check::poll`].
pub fn start(dir: &Path, wake: impl FnOnce() + Send + 'static) -> Check {
    let (send, results) = mpsc::channel();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let started = Instant::now();
    let (dir, theirs) = (dir.to_path_buf(), shared.clone());
    std::thread::spawn(move || {
        let outcome = run(&dir, &theirs, started);
        // The window may have closed, or started another check, in the meantime.
        let _ = send.send(outcome);
        wake();
    });
    Check { results, shared, started }
}

impl Check {
    /// The result, once it is there.
    pub fn poll(&self) -> Option<Outcome> {
        match self.results.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Outcome::Failed("검사가 끝나지 못하고 중단되었습니다.".to_owned())),
        }
    }

    /// Ends cargo and the compilers it started.
    pub fn stop(&self) {
        let mut shared = lock(&self.shared);
        shared.stopped = true;
        shared.kill();
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `cargo` on the PATH, then where rustup puts it.
fn candidates() -> Vec<PathBuf> {
    let mut programs = vec![PathBuf::from("cargo")];
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(home) = cargo_home {
        programs.push(home.join("bin").join("cargo.exe"));
    }
    programs
}

fn spawn(dir: &Path) -> Result<Child, String> {
    for program in candidates() {
        let spawned = Command::new(&program)
            // The tests and examples too: they are code of the package like the rest.
            .args(["check", "--all-targets", "--message-format=json", "--color", "never"])
            .current_dir(dir)
            // rustup would otherwise download a toolchain the folder asks for.
            .env("RUSTUP_AUTO_INSTALL", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        match spawned {
            Ok(child) => return Ok(child),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("cargo를 실행하지 못했습니다({}): {err}", program.display())),
        }
    }
    Err("cargo를 찾을 수 없습니다. Rust 툴체인(rustup)을 설치하면 쓸 수 있습니다.".to_owned())
}

fn run(dir: &Path, shared: &Mutex<Shared>, started: Instant) -> Outcome {
    let mut child = match spawn(dir) {
        Ok(child) => child,
        Err(why) => return Outcome::Failed(why),
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    {
        let mut shared = lock(shared);
        shared.process = Some(child);
        if shared.stopped {
            shared.kill();
        }
    }
    // Both pipes are read as cargo writes: it blocks when either is full.
    let (messages, errors) = (collect(stdout), collect(stderr));
    // Until cargo ends, not until the pipes close: a program it left running (the
    // server of a compiler cache) can hold them open for as long as it likes.
    let status = loop {
        match lock(shared).process.as_mut().map(Child::try_wait) {
            Some(Ok(Some(status))) => break Some(status),
            Some(Ok(None)) => std::thread::sleep(POLL),
            _ => break None,
        }
    };
    let (messages, errors) = (messages.finish(), errors.finish());
    let (diagnostics, finished) = parse(&messages, dir);
    let success = finished.unwrap_or_else(|| status.is_some_and(|status| status.success()));
    if !success && diagnostics.iter().all(|diagnostic| !diagnostic.error) {
        // No error of the compiler's to show: cargo's own (a broken Cargo.toml, a
        // missing toolchain, stopped by hand).
        return Outcome::Failed(last_lines(&errors));
    }
    Outcome::Checked { diagnostics, success, took: started.elapsed() }
}

/// What a pipe of cargo's has given so far, read on a thread of its own.
struct Collected {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: Receiver<()>,
}

fn collect(pipe: Option<impl Read + Send + 'static>) -> Collected {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let (send, done) = mpsc::channel();
    let theirs = bytes.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 64 * 1024];
        if let Some(mut pipe) = pipe {
            while let Ok(read @ 1..) = pipe.read(&mut chunk) {
                theirs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).extend_from_slice(&chunk[..read]);
            }
        }
        let _ = send.send(());
    });
    Collected { bytes, done }
}

impl Collected {
    /// All of it; or, if the pipe is still open a while after cargo ended, what there is.
    fn finish(self) -> String {
        let _ = self.done.recv_timeout(DRAIN);
        let bytes = self.bytes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// The end of what cargo printed, without its progress lines.
fn last_lines(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty() && !PROGRESS.iter().any(|word| line.trim_start().starts_with(word)))
        .collect();
    if lines.is_empty() {
        return "cargo가 까닭을 알리지 않고 끝났습니다.".to_owned();
    }
    lines[lines.len().saturating_sub(FAILURE_LINES)..].join("\n")
}

/// The compiler's errors and warnings in cargo's JSON `messages` (one object a line),
/// each once, errors first; and whether the build succeeded, if cargo said. `dir` is
/// where cargo ran.
pub fn parse(messages: &str, dir: &Path) -> (Vec<Diagnostic>, Option<bool>) {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut finished = None;
    for line in messages.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value["reason"].as_str() {
            Some("build-finished") => finished = value["success"].as_bool(),
            Some("compiler-message") => {
                // A file checked for several targets (the program and its tests) says
                // the same thing each time.
                // Files are named from the workspace of the package the message is
                // about, which need not be the one checked (a package it depends on).
                let manifest = value["manifest_path"].as_str().map(Path::new);
                let package = manifest.and_then(Path::parent).unwrap_or(dir);
                if let Some(diagnostic) = diagnostic(&value["message"], package).filter(|d| seen.insert(d.clone())) {
                    diagnostics.push(diagnostic);
                }
            }
            _ => {}
        }
    }
    diagnostics.sort_by_key(|diagnostic| !diagnostic.error);
    (diagnostics, finished)
}

fn diagnostic(message: &serde_json::Value, dir: &Path) -> Option<Diagnostic> {
    let error = match message["level"].as_str()? {
        "warning" => false,
        level if level.starts_with("error") => true,
        _ => return None,
    };
    let text = message["message"].as_str()?;
    let spans = message["spans"].as_array().map(Vec::as_slice).unwrap_or_default();
    let span = spans.iter().find(|span| span["is_primary"] == true).or(spans.first());
    if span.is_none() && (text.starts_with("aborting due to") || text.contains("warning emitted") || text.contains("warnings emitted")) {
        return None; // The compiler's closing count, not a problem of its own.
    }
    let number = |key: &str| span.and_then(|span| span[key].as_u64()).map_or(0, |n| n as usize);
    let (line, column) = (number("line_start"), number("column_start"));
    Some(Diagnostic {
        error,
        message: text.to_owned(),
        code: message["code"]["code"].as_str().map(str::to_owned),
        file: span.and_then(|span| span["file_name"].as_str()).map(|name| locate(name, dir)),
        line,
        column,
        rendered: message["rendered"].as_str().unwrap_or(text).trim_end().to_owned(),
    })
}

/// The file the compiler calls `name`: relative to the workspace, which is `dir` or
/// a folder above it.
fn locate(name: &str, dir: &Path) -> PathBuf {
    let name = Path::new(name);
    if name.is_absolute() {
        return name.to_path_buf();
    }
    dir.ancestors()
        .map(|root| root.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| dir.join(name))
}

/// Whether two paths name the same file, however they are written.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MISMATCH: &str = r#"{"reason":"compiler-message","package_id":"x","target":{"name":"x"},"message":{"rendered":"error[E0308]: mismatched types\n --> src\\main.rs:3:18\n","$message_type":"diagnostic","children":[],"code":{"code":"E0308","explanation":"..."},"level":"error","message":"mismatched types","spans":[{"byte_end":40,"byte_start":35,"column_end":23,"column_start":18,"expansion":null,"file_name":"src\\main.rs","is_primary":true,"label":"expected `u8`, found `&str`","line_end":3,"line_start":3},{"byte_end":30,"byte_start":28,"column_end":14,"column_start":12,"file_name":"src\\main.rs","is_primary":false,"line_end":3,"line_start":3}]}}"#;
    const UNUSED: &str = r#"{"reason":"compiler-message","message":{"rendered":"warning: unused variable: `값`\n","code":{"code":"unused_variables","explanation":null},"level":"warning","message":"unused variable: `값`","spans":[{"column_end":10,"column_start":9,"file_name":"src\\lib.rs","is_primary":true,"line_end":8,"line_start":7}]}}"#;

    #[test]
    fn reads_the_compilers_messages() {
        let dir = Path::new(r"C:\없는\폴더");
        let messages = [
            r#"{"reason":"compiler-artifact","target":{"name":"x"}}"#,
            UNUSED,
            MISMATCH,
            // The same again for another target, and the compiler's closing lines.
            MISMATCH,
            r#"{"reason":"compiler-message","message":{"rendered":"error: aborting due to 1 previous error\n","code":null,"level":"error","message":"aborting due to 1 previous error","spans":[]}}"#,
            r#"{"reason":"compiler-message","message":{"rendered":"warning: 1 warning emitted\n","code":null,"level":"warning","message":"1 warning emitted","spans":[]}}"#,
            r#"{"reason":"compiler-message","message":{"level":"note","message":"a note","spans":[]}}"#,
            "not json at all",
            r#"{"reason":"build-finished","success":false}"#,
        ]
        .join("\n");
        let (diagnostics, finished) = parse(&messages, dir);
        assert_eq!(finished, Some(false));
        assert_eq!(diagnostics.len(), 2);
        // Errors first.
        let error = &diagnostics[0];
        assert!(error.error);
        assert_eq!(error.message, "mismatched types");
        assert_eq!(error.code.as_deref(), Some("E0308"));
        assert_eq!(error.file.as_deref(), Some(dir.join(r"src\main.rs").as_path()));
        assert_eq!((error.line, error.column), (3, 18));
        assert!(error.rendered.starts_with("error[E0308]") && !error.rendered.ends_with('\n'));
        let warning = &diagnostics[1];
        assert!(!warning.error);
        assert_eq!(warning.message, "unused variable: `값`");
        assert_eq!((warning.line, warning.column), (7, 9));
    }

    #[test]
    fn a_message_without_a_place_is_kept() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"linking with `link.exe` failed","spans":[]}}"#;
        let (diagnostics, finished) = parse(line, Path::new("."));
        assert_eq!(finished, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!((diagnostics[0].file.as_ref(), diagnostics[0].line), (None, 0));
        assert_eq!(diagnostics[0].rendered, "linking with `link.exe` failed");
        assert_eq!(parse("", Path::new(".")), (Vec::new(), None));
    }

    #[test]
    fn files_are_found_from_the_workspace_down() {
        let root = std::env::temp_dir().join(format!("mome-cargo-test-{}", std::process::id()));
        let member = root.join("member");
        std::fs::create_dir_all(member.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"member\"]\n").unwrap();
        std::fs::write(member.join("Cargo.toml"), "[package]\nname = \"member\"\n").unwrap();
        std::fs::write(member.join("src").join("lib.rs"), "").unwrap();
        let file = member.join("src").join("lib.rs");
        assert_eq!(package_dir(&file), Some(member.clone()));
        assert_eq!(package_dir(&member.join("Cargo.toml")), Some(member.clone()));
        // The compiler names files from the workspace's folder, or from the package's.
        assert_eq!(locate(r"member\src\lib.rs", &member), root.join(r"member\src\lib.rs"));
        assert_eq!(locate(r"src\lib.rs", &member), file);
        assert_eq!(locate(r"src\gone.rs", &member), member.join(r"src\gone.rs"));
        assert_eq!(locate(r"C:\elsewhere\a.rs", &member), Path::new(r"C:\elsewhere\a.rs"));
        // A message about the package at the top of the workspace, while a member with
        // a file of the same name is checked: the file is that package's.
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src").join("lib.rs"), "").unwrap();
        let about = |manifest: &Path| {
            serde_json::json!({
                "reason": "compiler-message",
                "manifest_path": manifest,
                "message": {
                    "level": "warning",
                    "message": "unused",
                    "spans": [{ "file_name": "src\\lib.rs", "is_primary": true, "line_start": 1, "column_start": 1 }],
                },
            })
            .to_string()
        };
        let messages = [about(&root.join("Cargo.toml")), about(&member.join("Cargo.toml"))].join("\n");
        let files: Vec<_> = parse(&messages, &member).0.into_iter().map(|d| d.file.unwrap()).collect();
        assert_eq!(files, [root.join(r"src\lib.rs"), file.clone()]);
        assert!(same_file(&file, &member.join("src").join("..").join("src").join("LIB.rs")));
        assert!(!same_file(&file, &member.join("Cargo.toml")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cargos_own_failure_is_its_last_lines() {
        let stderr = "   Compiling a v0.1.0\n    Checking b v0.1.0\nerror: failed to parse manifest at `C:\\x\\Cargo.toml`\n\nCaused by:\n  missing field `name`\n";
        assert_eq!(last_lines(stderr), "error: failed to parse manifest at `C:\\x\\Cargo.toml`\nCaused by:\n  missing field `name`");
        assert_eq!(last_lines("\n   Compiling a\n"), "cargo가 까닭을 알리지 않고 끝났습니다.");
        let long: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        assert_eq!(last_lines(&long).lines().count(), FAILURE_LINES);
        assert!(last_lines(&long).ends_with("line 30"));
    }

    /// What the cargo of this computer says of a package with `main` as its
    /// `src\main.rs`; `None` without a cargo.
    fn checked(name: &str, main: &str) -> Option<(Vec<Diagnostic>, bool)> {
        let dir = std::env::temp_dir().join(format!("mome-cargo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let manifest = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n");
        std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        std::fs::write(dir.join("src").join("main.rs"), main).unwrap();
        let check = start(&dir, || {});
        let outcome = loop {
            match check.poll() {
                Some(outcome) => break outcome,
                None if check.started.elapsed() > Duration::from_secs(120) => panic!("cargo check did not finish"),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        drop(check);
        let _ = std::fs::remove_dir_all(&dir);
        match outcome {
            Outcome::Failed(why) if why.starts_with("cargo를 찾을 수 없습니다") => None,
            Outcome::Failed(why) => panic!("{why}"),
            Outcome::Checked { diagnostics, success, .. } => Some((diagnostics, success)),
        }
    }

    /// Checks real packages with the cargo of this computer; passes without one.
    #[test]
    fn checks_a_real_package() {
        let Some((diagnostics, success)) = checked("broken", "fn main() {\n    let n: u8 = \"글\";\n}\n") else {
            return;
        };
        assert!(!success);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let error = &diagnostics[0];
        assert!(error.error);
        assert_eq!((error.message.as_str(), error.code.as_deref()), ("mismatched types", Some("E0308")));
        assert_eq!((error.line, error.column), (2, 17));
        assert!(error.file.as_ref().is_some_and(|file| file.ends_with(r"src\main.rs")));
        assert!(error.rendered.contains("expected `u8`"), "{}", error.rendered);

        // Warnings only: the package compiles. Said once, though checked for two targets.
        let (diagnostics, success) = checked("untidy", "fn main() {\n    let 값 = 1;\n}\n").unwrap();
        assert!(success);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(!diagnostics[0].error);
        assert!(diagnostics[0].message.starts_with("unused variable"), "{}", diagnostics[0].message);
        assert_eq!((diagnostics[0].line, diagnostics[0].column), (2, 9));

        let (diagnostics, success) = checked("fine", "fn main() {}\n").unwrap();
        assert!(success && diagnostics.is_empty(), "{diagnostics:?}");
    }

    /// Stopping ends what cargo started too: here a build script that never ends.
    #[test]
    fn stopping_ends_the_processes_cargo_started() {
        let dir = std::env::temp_dir().join(format!("mome-cargo-stop-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let manifest = "[package]\nname = \"endless\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";
        std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        let mark = dir.join("running");
        let script = format!(
            "fn main() {{\n    std::fs::write(r\"{}\", \"\").unwrap();\n    loop {{\n        std::thread::sleep(std::time::Duration::from_secs(1));\n    }}\n}}\n",
            mark.display()
        );
        std::fs::write(dir.join("build.rs"), script).unwrap();

        let check = start(&dir, || {});
        let early = loop {
            if mark.exists() {
                break None;
            }
            match check.poll() {
                Some(outcome) => break Some(outcome),
                None if check.started.elapsed() > Duration::from_secs(120) => panic!("the build script did not start"),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        if let Some(outcome) = early {
            let _ = std::fs::remove_dir_all(&dir);
            // Only without a cargo may it end before the script runs.
            assert!(matches!(&outcome, Outcome::Failed(why) if why.starts_with("cargo를 찾을 수 없습니다")), "{outcome:?}");
            return;
        }
        check.stop();
        // The pipes close when the last of the processes is gone.
        let stopped = Instant::now();
        while check.poll().is_none() {
            assert!(stopped.elapsed() < Duration::from_secs(20), "cargo went on after it was stopped");
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(check);
        // Nothing runs from the folder any more: the script's program can be deleted.
        let removed = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::remove_dir_all(&dir).is_ok() || !dir.exists()
        });
        assert!(removed, "a process of the check is still running");
    }

    #[test]
    fn a_broken_manifest_is_cargos_failure() {
        let dir = std::env::temp_dir().join(format!("mome-cargo-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package\n").unwrap();
        let outcome = run(&dir, &Mutex::new(Shared::default()), Instant::now());
        let _ = std::fs::remove_dir_all(&dir);
        let Outcome::Failed(why) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(why.starts_with("cargo를 찾을 수 없습니다") || why.contains("Cargo.toml"), "{why}");
    }
}
