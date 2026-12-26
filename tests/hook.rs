use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_git-typo");
const GIT_ENV: [(&str, &str); 2] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
];

struct Repo {
    directory: TempDir,
}

impl Repo {
    fn new() -> Result<Self> {
        let repo = Self {
            directory: tempfile::tempdir()?,
        };
        repo.run("git", &["init", "-q"])?;
        repo.run("git", &["config", "user.name", "Tester"])?;
        repo.run("git", &["config", "user.email", "tester@example.com"])?;
        repo.run(BINARY, &["install"])?;
        Ok(repo)
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn output(&self, program: &str, args: &[&str]) -> Result<Output> {
        Command::new(program)
            .args(args)
            .envs(GIT_ENV)
            .current_dir(self.path())
            .output()
            .with_context(|| format!("running {program} {args:?}"))
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<String> {
        let output = self.output(program, args)?;
        ensure!(
            output.status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    fn subject(&self) -> Result<String> {
        Ok(self
            .run("git", &["log", "-1", "--format=%s"])?
            .trim()
            .to_owned())
    }

    fn commit(&self, args: &[&str]) -> Result<(bool, String)> {
        run_in_terminal(self.git_commit(args)?, None)
    }

    fn commit_answering(&self, args: &[&str], answer: &[u8]) -> Result<(bool, String)> {
        run_in_terminal(self.git_commit(args)?, Some(answer))
    }

    fn git_commit(&self, args: &[&str]) -> Result<CommandBuilder> {
        let mut command = CommandBuilder::new(git()?);
        command.args(["commit", "--allow-empty"]);
        command.args(args);
        command.cwd(self.path());
        for (key, value) in GIT_ENV {
            command.env(key, value);
        }
        Ok(command)
    }
}

fn git() -> Result<PathBuf> {
    let path = env::var_os("PATH").context("PATH is unset")?;
    let git = env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .context("git is missing from PATH")?;
    Ok(git.canonicalize()?)
}

fn run_in_terminal(mut command: CommandBuilder, answer: Option<&[u8]>) -> Result<(bool, String)> {
    let terminal = native_pty_system().openpty(PtySize::default())?;
    command.set_controlling_tty(answer.is_some());
    let mut child = terminal.slave.spawn_command(command)?;
    drop(terminal.slave);

    let mut reader = terminal.master.try_clone_reader()?;
    let mut writer = terminal.master.take_writer()?;
    if let Some(answer) = answer {
        writer.write_all(answer)?;
        writer.flush()?;
    }
    let capture = thread::spawn(move || -> std::io::Result<String> {
        let mut output = Vec::new();
        reader.read_to_end(&mut output)?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    });

    let status = child.wait()?;
    let output = capture.join().expect("terminal capture thread panicked")?;
    Ok((status.success(), output))
}

#[test]
fn clean_message_is_committed() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit(&["-m", "Edit file"])?;
    assert!(success && output.contains("No typos found"), "{output}");
    assert_eq!(repo.subject()?, "Edit file");
    Ok(())
}

#[test]
fn missing_typos_allows_commit_with_warning() -> Result<()> {
    let repo = Repo::new()?;
    let empty_path = tempfile::tempdir()?;
    let mut command = repo.git_commit(&["-m", "editt file"])?;
    command.env("PATH", empty_path.path());
    let (success, output) = run_in_terminal(command, None)?;
    assert!(
        success && output.contains("typos is unavailable"),
        "{output}"
    );
    Ok(())
}

#[test]
fn without_a_terminal_typo_stops_commit_and_keeps_message() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit(&["-m", "editt file"])?;
    assert!(!success && output.contains("editt → edit"), "{output}");
    assert!(output.contains("-e -F"), "{output}");
    let text = fs::read_to_string(repo.path().join(".git/COMMIT_EDITMSG"))?;
    assert_eq!(text.trim(), "editt file");
    assert!(!repo.path().join("typos.toml").exists());
    Ok(())
}

#[test]
fn captured_output_stops_commit_without_prompting() -> Result<()> {
    let repo = Repo::new()?;
    let mut command = CommandBuilder::new("/bin/sh");
    command.args(["-c", "git commit --allow-empty -m 'editt file' 2>&1 | cat"]);
    command.cwd(repo.path());
    for (key, value) in GIT_ENV {
        command.env(key, value);
    }
    let (_, output) = run_in_terminal(command, Some(b"c\n"))?;
    assert!(output.contains("Commit stopped"), "{output}");
    assert!(!output.contains("[c]ommit anyway"), "{output}");
    assert!(!repo.output("git", &["rev-parse", "HEAD"])?.status.success());
    Ok(())
}

#[test]
fn approval_creates_config_with_extend_words_table() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"a\n")?;
    assert!(success, "{output}");
    let text = fs::read_to_string(repo.path().join("typos.toml"))?;
    assert_eq!(text, "[default.extend-words]\neditt = \"editt\"\n");
    Ok(())
}

#[test]
fn approval_updates_existing_config_and_allows_future_commits() -> Result<()> {
    let repo = Repo::new()?;
    let config = repo.path().join("_typos.toml");
    let original = "# Keep this\n[default.extend-words]\nteh = \"teh\"\n";
    fs::write(&config, original)?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"a\n")?;
    assert!(success && output.contains("editt → edit"), "{output}");
    let text = fs::read_to_string(config)?;
    assert!(text.contains(original), "{text}");
    assert!(text.contains("editt = \"editt\""), "{text}");
    let (success, output) = repo.commit(&["-m", "editt again"])?;
    assert!(success && output.contains("No typos found"), "{output}");
    Ok(())
}

#[test]
fn approval_updates_the_target_of_a_symlinked_config() -> Result<()> {
    let repo = Repo::new()?;
    let shared_dir = tempfile::tempdir()?;
    let shared = shared_dir.path().join("shared.toml");
    fs::write(&shared, "[default.extend-words]\nteh = \"teh\"\n")?;
    let config = repo.path().join("typos.toml");
    symlink(&shared, &config)?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"a\n")?;
    assert!(success, "{output}");
    assert!(config.is_symlink());
    let text = fs::read_to_string(shared)?;
    assert!(text.contains("editt = \"editt\""), "{text}");
    Ok(())
}

#[test]
fn verbatim_comment_line_is_checked() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) =
        repo.commit(&["--cleanup=verbatim", "-m", "Edit file\n\n# editt file"])?;
    assert!(!success && output.contains("editt → edit"), "{output}");
    Ok(())
}

#[test]
fn verbose_diff_is_not_checked() -> Result<()> {
    let repo = Repo::new()?;
    repo.run("git", &["config", "core.editor", "true"])?;
    fs::write(repo.path().join("notes.txt"), "editt file\n")?;
    repo.run("git", &["add", "notes.txt"])?;
    let (success, output) = repo.commit(&["--verbose", "--edit", "-m", "Edit file"])?;
    assert!(success && output.contains("No typos found"), "{output}");
    Ok(())
}

#[test]
fn committing_anyway_keeps_the_message_and_config() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"c\n")?;
    assert!(success, "{output}");
    assert_eq!(repo.subject()?, "editt file");
    assert!(!repo.path().join("typos.toml").exists());
    Ok(())
}

#[test]
fn clean_message_is_reported_in_green() -> Result<()> {
    let repo = Repo::new()?;
    let (_, output) = repo.commit(&["-m", "Edit file"])?;
    assert!(
        output.contains("\x1b[32mgit-typo: No typos found."),
        "{output:?}"
    );
    Ok(())
}

#[test]
fn typos_are_reported_in_yellow() -> Result<()> {
    let repo = Repo::new()?;
    let (_, output) = repo.commit(&["-m", "editt file"])?;
    assert!(
        output.contains("\x1b[33mgit-typo: editt → edit"),
        "{output:?}"
    );
    Ok(())
}

#[test]
fn declining_leaves_the_commit_uncreated() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"s\n")?;
    assert!(!success && output.contains("Commit stopped"), "{output}");
    assert!(!repo.path().join("typos.toml").exists());
    assert!(!repo.output("git", &["rev-parse", "HEAD"])?.status.success());
    Ok(())
}

#[test]
fn existing_hook_is_preserved() -> Result<()> {
    let repo = Repo::new()?;
    let hook = repo.path().join(".git/hooks/commit-msg");
    let replacement = "#!/bin/sh\nexit 0\n";
    fs::write(&hook, replacement)?;
    let output = repo.output(BINARY, &["install"])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already exists"));
    assert_eq!(fs::read_to_string(hook)?, replacement);
    Ok(())
}

#[test]
fn reinstall_restores_hook_execution() -> Result<()> {
    let repo = Repo::new()?;
    let hook = repo.path().join(".git/hooks/commit-msg");
    fs::set_permissions(hook, fs::Permissions::from_mode(0o644))?;
    repo.run(BINARY, &["install"])?;
    let (success, output) = repo.commit(&["-m", "Edit file"])?;
    assert!(success && output.contains("No typos found"), "{output}");
    Ok(())
}

#[test]
fn fixing_corrects_the_message_and_commits() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit_answering(&["-m", "editt file"], b"f\n")?;
    assert!(success && output.contains("[f]ix"), "{output}");
    assert_eq!(repo.subject()?, "edit file");
    assert!(!repo.path().join("typos.toml").exists());
    Ok(())
}

#[test]
fn fixing_stops_on_typos_without_a_single_correction() -> Result<()> {
    let repo = Repo::new()?;
    let (success, output) = repo.commit_answering(&["-m", "abd editt"], b"f\n")?;
    assert!(!success && output.contains("abd → and, bad"), "{output}");
    let text = fs::read_to_string(repo.path().join(".git/COMMIT_EDITMSG"))?;
    assert_eq!(text.trim(), "abd edit");
    assert!(!repo.output("git", &["rev-parse", "HEAD"])?.status.success());
    Ok(())
}

#[test]
fn fixing_leaves_the_verbose_diff_untouched() -> Result<()> {
    let repo = Repo::new()?;
    repo.run("git", &["config", "core.editor", "true"])?;
    fs::write(repo.path().join("notes.txt"), "teh value\n")?;
    repo.run("git", &["add", "notes.txt"])?;
    let (success, output) =
        repo.commit_answering(&["--verbose", "--edit", "-m", "editt file"], b"f\n")?;
    assert!(success, "{output}");
    assert_eq!(repo.subject()?, "edit file");
    let committed = repo.run("git", &["log", "-1", "--format=%B"])?;
    assert!(!committed.contains("teh value"), "{committed}");
    let text = fs::read_to_string(repo.path().join(".git/COMMIT_EDITMSG"))?;
    assert!(text.contains("+teh value"), "{text}");
    Ok(())
}

#[test]
fn fixing_keeps_words_the_config_allows() -> Result<()> {
    let repo = Repo::new()?;
    fs::write(
        repo.path().join("_typos.toml"),
        "[default.extend-words]\nteh = \"teh\"\n",
    )?;
    let (success, output) = repo.commit_answering(&["-m", "editt teh"], b"f\n")?;
    assert!(success, "{output}");
    assert_eq!(repo.subject()?, "edit teh");
    Ok(())
}

fn outside_repo(args: &[&str]) -> Result<Output> {
    let directory = tempfile::tempdir()?;
    Ok(Command::new(BINARY)
        .args(args)
        .current_dir(directory.path())
        .output()?)
}

#[test]
fn version_flags_print_the_package_version() -> Result<()> {
    for flag in ["--version", "-V"] {
        let output = outside_repo(&[flag])?;
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{flag}: {output:?}"
        );
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("git-typo {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
    Ok(())
}

#[test]
fn version_flag_with_extra_arguments_shows_usage() -> Result<()> {
    let output = outside_repo(&["--version", "extra"])?;
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("git-typo --version"));
    Ok(())
}
