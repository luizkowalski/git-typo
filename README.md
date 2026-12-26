# git-typo

Catch typos in your commit messages before they land in history.

```console
$ git commit -m "editt file"
git-typo: editt → edit
[a]dd these words to typos.toml, [f]ix and commit, [c]ommit anyway, or [S]top?
```

git-typo is a Git `commit-msg` hook. It checks each message with [typos](https://github.com/crate-ci/typos).

## Install

Install `typos`

```sh
brew install typos-cli
```

then `git-typo`

```sh
curl -fsSL https://raw.githubusercontent.com/luizkowalski/git-typo/main/install.sh | sh
```

This puts `git-typo` in `~/.local/bin`. To use another directory, set `GIT_TYPO_BIN_DIR`:

```sh
curl -fsSL https://raw.githubusercontent.com/luizkowalski/git-typo/main/install.sh | GIT_TYPO_BIN_DIR=/usr/local/bin sh
```

Then turn on the hook in each repository you want checked:

```sh
cd your-repo
git-typo install
```

Prebuilt binaries exist for macOS (Apple Silicon and Intel) and Linux x86-64. On other platforms, build from source with `cargo install --git https://github.com/luizkowalski/git-typo --locked`.

## What happens when you commit

- **No typos:** you see `No typos found.` and the commit goes through.
- **Typos found:** you see each typo with its suggested fix, and you choose:
  - `a`: add the words to the repository's typos config and commit. git-typo uses the first of `typos.toml`, `_typos.toml`, or `.typos.toml` that exists, or creates `typos.toml`. Commit that file to share the exceptions with your team.
  - `f`: replace each typo with its suggested fix and commit. If a typo has several candidates (like `abd` → `and`, `bad`), git-typo fixes the rest, saves the message, and stops so you can pick.
  - `c`: commit anyway and change nothing.
  - `s` or Enter: stop the commit. Your message is saved. Edit and retry with `git commit -e -F .git/COMMIT_EDITMSG`.
- **typos is not installed:** you get a warning and the commit goes through.

Without a terminal, or when another program captures the output (a GUI client, lazygit, or a script, for example), a commit with typos stops without asking.

In lazygit, the typos appear in the command log. Press `c` to edit your message and try again, or `w` to commit without the hook.

## Update

Run the install command again. Your hooks keep working because they point at the same binary. Run `git-typo --version` to see which version is installed.

## Uninstall

```sh
rm ~/.local/bin/git-typo
rm your-repo/.git/hooks/commit-msg
```

## Already have a commit-msg hook?

`git-typo install` does not overwrite an existing hook. Add this line to your hook instead:

```sh
git-typo check "$1" || exit 1
```

## Releasing

Bump `version` in `Cargo.toml` and run `cargo check` to update `Cargo.lock`. Commit both files and push them to `main`. When CI passes, create a release on GitHub with a new `v<version>` tag. The release workflow builds the binaries and attaches them to the release, where the install script downloads them. The workflow fails if the tag does not match the version in `Cargo.toml`.
