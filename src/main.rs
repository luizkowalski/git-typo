use anstream::eprintln;
use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::env;
use std::fmt::Display;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use toml_edit::{DocumentMut, Table, value};

const CONFIG_NAMES: [&str; 3] = ["typos.toml", "_typos.toml", ".typos.toml"];
const SCISSORS: &str = "------------------------ >8 ------------------------";
const EXECUTABLE: u32 = 0o755;
const PLAIN: Style = Style::new();
const GREEN: Style = AnsiColor::Green.on_default();
const YELLOW: Style = AnsiColor::Yellow.on_default();

type Typos = BTreeMap<String, Vec<String>>;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Finding {
    Typo {
        typo: String,
        corrections: Vec<String>,
    },
    #[serde(other)]
    Other,
}

enum Answer {
    AddWords,
    FixAndCommit,
    CommitAnyway,
    Stop,
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [command] if command == "install" => install().map(|()| ExitCode::SUCCESS),
        [command, path] if command == "check" => check(Path::new(path)),
        [flag] if flag == "--version" || flag == "-V" => {
            println!("git-typo {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(anyhow!(
            "usage: git-typo install | git-typo check <commit-message-file> | git-typo --version"
        )),
    };
    result.unwrap_or_else(|error| {
        say(PLAIN, format_args!("{error:#}"));
        ExitCode::FAILURE
    })
}

fn install() -> Result<()> {
    let path = hook_path()?;
    let executable = env::current_exe().context("finding the git-typo executable")?;
    let executable = executable
        .to_str()
        .context("executable path must be UTF-8")?;
    let script = format!("#!/bin/sh\nexec {} check \"$1\"\n", shell_quote(executable));

    if fs::read(&path).is_ok_and(|existing| existing == script.as_bytes()) {
        fs::set_permissions(&path, fs::Permissions::from_mode(EXECUTABLE))
            .with_context(|| format!("making {} executable", path.display()))?;
        say(
            PLAIN,
            format_args!("Hook already installed at {}", path.display()),
        );
        return Ok(());
    }
    let directory = path.parent().context("hook path has no parent")?;
    fs::create_dir_all(directory).with_context(|| format!("creating {}", directory.display()))?;
    let mut hook = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(EXECUTABLE)
        .open(&path)
    {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => bail!(
            "{} already exists. Add `git-typo check \"$1\" || exit 1` to it",
            path.display()
        ),
        result => result.with_context(|| format!("creating {}", path.display()))?,
    };
    hook.write_all(script.as_bytes())
        .context("writing the hook")?;
    say(PLAIN, format_args!("Installed {}", path.display()));
    Ok(())
}

fn hook_path() -> Result<PathBuf> {
    let output = Command::new("git")
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "hooks/commit-msg",
        ])
        .output()
        .context("running git")?;
    ensure!(
        output.status.success(),
        "finding the commit-msg hook: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let path = String::from_utf8(output.stdout).context("hook path must be UTF-8")?;
    Ok(PathBuf::from(path.trim_end_matches('\n')))
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn check(message: &Path) -> Result<ExitCode> {
    let config = CONFIG_NAMES
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .unwrap_or(Path::new(CONFIG_NAMES[0]));
    let text = fs::read_to_string(message)
        .with_context(|| format!("reading commit message {}", message.display()))?;
    let (body, tail) = split_at_scissors(&text);
    let Some(typos) = find_typos(config, body)? else {
        say(YELLOW, "typos is unavailable. Skipping spell check.");
        return Ok(ExitCode::SUCCESS);
    };
    if typos.is_empty() {
        say(GREEN, "No typos found.");
        return Ok(ExitCode::SUCCESS);
    }
    report(&typos);

    match ask(config).context("prompting for spelling exceptions")? {
        Answer::AddWords => {
            save_words(config, &typos)?;
            say(
                PLAIN,
                format_args!(
                    "Saved exceptions to {}. Stage that file separately if you want to share it.",
                    config.display()
                ),
            );
            Ok(ExitCode::SUCCESS)
        }
        Answer::FixAndCommit => {
            let fixed = fix_typos(config, body)?;
            fs::write(message, format!("{fixed}{tail}"))
                .with_context(|| format!("saving the fixed message to {}", message.display()))?;
            for (_, line) in body
                .lines()
                .zip(fixed.lines())
                .filter(|(old, new)| old != new)
            {
                say(PLAIN, format_args!("Fixed: {line}"));
            }
            let remaining = find_typos(config, &fixed)?.context("typos is unavailable")?;
            if remaining.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            report(&remaining);
            Ok(stop(message))
        }
        Answer::CommitAnyway => Ok(ExitCode::SUCCESS),
        Answer::Stop => Ok(stop(message)),
    }
}

fn say(style: Style, message: impl Display) {
    eprintln!("{style}git-typo: {message}{style:#}");
}

fn report(typos: &Typos) {
    for (typo, corrections) in typos {
        say(YELLOW, format_args!("{typo} → {}", corrections.join(", ")));
    }
}

fn stop(message: &Path) -> ExitCode {
    say(
        PLAIN,
        format_args!(
            "Commit stopped. Reuse the message with -e -F {} and keep any other original options.",
            message.display()
        ),
    );
    ExitCode::FAILURE
}

fn split_at_scissors(text: &str) -> (&str, &str) {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end().ends_with(SCISSORS) {
            return text.split_at(start);
        }
        start += line.len();
    }
    (text, "")
}

fn run_typos(config: &Path, args: &[&str], message: &str) -> Result<Option<Vec<u8>>> {
    let mut command = Command::new("typos");
    command
        .args(["--isolated", "--no-check-filenames"])
        .args(args);
    if config.is_file() {
        command.arg("--config").arg(config);
    }
    let spawned = command
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("running typos"),
    };
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(message.as_bytes())
        .context("sending the message to typos")?;
    let output = child.wait_with_output().context("running typos")?;
    ensure!(
        matches!(output.status.code(), Some(0 | 2)),
        "typos failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(Some(output.stdout))
}

fn find_typos(config: &Path, message: &str) -> Result<Option<Typos>> {
    let Some(stdout) = run_typos(config, &["--format", "json"], message)? else {
        return Ok(None);
    };
    let mut typos = Typos::new();
    for finding in serde_json::Deserializer::from_slice(&stdout).into_iter::<Finding>() {
        if let Finding::Typo { typo, corrections } = finding.context("parsing typos output")? {
            typos.insert(typo, corrections);
        }
    }
    Ok(Some(typos))
}

fn fix_typos(config: &Path, message: &str) -> Result<String> {
    let stdout = run_typos(config, &["--format", "silent", "--write-changes"], message)?
        .context("typos is unavailable")?;
    let fixed = String::from_utf8(stdout).context("typos returned a message that is not UTF-8")?;
    ensure!(
        fixed.lines().count() == message.lines().count(),
        "typos returned a fixed message with a different number of lines"
    );
    Ok(fixed)
}

fn ask(config: &Path) -> io::Result<Answer> {
    if !io::stderr().is_terminal() {
        return Ok(Answer::Stop);
    }
    let Ok(mut tty) = OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        return Ok(Answer::Stop);
    };
    write!(
        tty,
        "[a]dd these words to {}, [f]ix and commit, [c]ommit anyway, or [S]top? ",
        config.display()
    )?;
    tty.flush()?;
    let mut answer = String::new();
    BufReader::new(tty).read_line(&mut answer)?;
    Ok(match answer.trim().to_ascii_lowercase().as_str() {
        "a" | "add" => Answer::AddWords,
        "f" | "fix" => Answer::FixAndCommit,
        "c" | "commit" => Answer::CommitAnyway,
        _ => Answer::Stop,
    })
}

fn save_words(path: &Path, typos: &Typos) -> Result<()> {
    let mut config: DocumentMut = match fs::read_to_string(path) {
        Ok(contents) => contents
            .parse()
            .with_context(|| format!("parsing {}", path.display()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => DocumentMut::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let mut default = Table::new();
    default.set_implicit(true);
    let extend_words =
        config["default"].or_insert(default.into())["extend-words"].or_insert(Table::new().into());
    for word in typos.keys() {
        extend_words[word] = value(word);
    }
    fs::write(path, config.to_string())
        .with_context(|| format!("saving exceptions to {}", path.display()))
}
