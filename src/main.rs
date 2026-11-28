use anstream::eprintln;
use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use toml_edit::{DocumentMut, Table, value};

const CONFIG_NAMES: [&str; 3] = ["typos.toml", "_typos.toml", ".typos.toml"];
const SCISSORS: &str = "------------------------ >8 ------------------------";
const EXECUTABLE: u32 = 0o755;
const GREEN: Style = AnsiColor::Green.on_default();
const YELLOW: Style = AnsiColor::Yellow.on_default();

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
    CommitAnyway,
    Stop,
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [command] if command == "install" => install().map(|()| ExitCode::SUCCESS),
        [command, path] if command == "check" => check(Path::new(path)),
        _ => Err(anyhow!(
            "usage: git-typo install | git-typo check <commit-message-file>"
        )),
    };
    result.unwrap_or_else(|error| {
        eprintln!("git-typo: {error:#}");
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
        eprintln!("git-typo: Hook already installed at {}", path.display());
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
            "{} already exists. Add `git-typo check \"$1\"` to it",
            path.display()
        ),
        result => result.with_context(|| format!("creating {}", path.display()))?,
    };
    hook.write_all(script.as_bytes())
        .context("writing the hook")?;
    eprintln!("git-typo: Installed {}", path.display());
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
    let existing_config = CONFIG_NAMES
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file());
    let Some(typos) = run_typos(existing_config, &message_body(message)?)? else {
        eprintln!("{YELLOW}git-typo: typos is unavailable. Skipping spell check.{YELLOW:#}");
        return Ok(ExitCode::SUCCESS);
    };
    if typos.is_empty() {
        eprintln!("{GREEN}git-typo: No typos found.{GREEN:#}");
        return Ok(ExitCode::SUCCESS);
    }
    for (typo, corrections) in &typos {
        eprintln!(
            "{YELLOW}git-typo: {typo} → {}{YELLOW:#}",
            corrections.join(", ")
        );
    }

    let config = existing_config.unwrap_or(Path::new(CONFIG_NAMES[0]));
    match ask(config).context("prompting for spelling exceptions")? {
        Answer::AddWords => {
            save_words(config, typos.keys().map(String::as_str))?;
            eprintln!(
                "git-typo: Saved exceptions to {}. Stage that file separately if you want to share it.",
                config.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Answer::CommitAnyway => Ok(ExitCode::SUCCESS),
        Answer::Stop => {
            eprintln!(
                "git-typo: Commit stopped. Reuse the message with -e -F {} and keep any other original options.",
                message.display()
            );
            Ok(ExitCode::FAILURE)
        }
    }
}

fn message_body(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("reading commit message {}", path.display()))?;
    let body: Vec<&str> = text
        .lines()
        .take_while(|line| !line.ends_with(SCISSORS))
        .collect();
    Ok(body.join("\n"))
}

fn run_typos(
    config: Option<&Path>,
    message: &str,
) -> Result<Option<BTreeMap<String, Vec<String>>>> {
    let mut command = Command::new("typos");
    command.args(["--isolated", "--format", "json", "--no-check-filenames"]);
    if let Some(config) = config {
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

    match output.status.code() {
        Some(0) => return Ok(Some(BTreeMap::new())),
        Some(2) => {}
        _ => bail!(
            "typos failed ({}): {}{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        ),
    }
    let mut typos = BTreeMap::new();
    for finding in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Finding>() {
        if let Finding::Typo { typo, corrections } = finding.context("parsing typos output")? {
            typos.insert(typo, corrections);
        }
    }
    ensure!(
        !typos.is_empty(),
        "typos reported errors without any spelling findings"
    );
    Ok(Some(typos))
}

fn ask(config: &Path) -> io::Result<Answer> {
    let Ok(mut tty) = OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        return Ok(Answer::Stop);
    };
    write!(
        tty,
        "[a]dd these words to {}, [c]ommit anyway, or [S]top? ",
        config.display()
    )?;
    tty.flush()?;
    let mut answer = String::new();
    BufReader::new(tty).read_line(&mut answer)?;
    Ok(match answer.trim().to_ascii_lowercase().as_str() {
        "a" | "add" => Answer::AddWords,
        "c" | "commit" => Answer::CommitAnyway,
        _ => Answer::Stop,
    })
}

fn save_words<'a>(path: &Path, words: impl Iterator<Item = &'a str>) -> Result<()> {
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
    for word in words {
        extend_words[word] = value(word);
    }
    fs::write(path, config.to_string())
        .with_context(|| format!("saving exceptions to {}", path.display()))
}
