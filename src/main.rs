mod app;
mod cache;
mod git;
mod install;
mod names;
mod preview;
mod query;
mod scan;
mod scanner;
mod settings;
mod system;
mod terminal;
mod text;
mod theme;
mod tree;
mod ui;
mod wanted;
mod watch;
mod window;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use anyhow::{Context, Result, bail};

const HELP: &str = "\
Preview recently modified files and Git diffs.

Usage:
  rex-file-viewer [FOLDER]   Open FOLDER or the current directory
  rex-file-viewer install    Install the Rex plugin (Cmd+E by default)
  rex-file-viewer uninstall  Remove the plugin and its cache

Options:
  -h, --help     Print this help
  -V, --version  Print the version";

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rex-file-viewer: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let folder = args.next().unwrap_or_else(|| ".".into());
    if args.next().is_some() {
        bail!("expected at most one argument\n\n{HELP}");
    }
    match folder.to_str() {
        Some("install") => return install::install(),
        Some("uninstall") => return install::uninstall(),
        Some("-h" | "--help") => {
            println!("{HELP}");
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("rex-file-viewer {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    let folder = Path::new(&folder);
    let folder = fs::canonicalize(folder).with_context(|| folder.display().to_string())?;
    if !folder.is_dir() {
        bail!("{} isn't a folder", folder.display());
    }
    let root = root_of(&folder);
    terminal::restore_on_panic();
    let result = window::run(root);
    terminal::leave()?;
    result
}

/// The repository that a folder is part of. A folder that its repository ignores is a place of its
/// own, and so is one in a home folder that is a repository.
fn root_of(folder: &Path) -> PathBuf {
    let is_shown = |folder: &&Path| git::is_repository(folder) && !window::is_too_wide(folder);
    let repository = folder.ancestors().find(is_shown);
    match repository {
        Some(repository) if repository == folder || !git::ignores(folder) => repository.to_owned(),
        _ => folder.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_in_a_repository_opens_the_repository_unless_it_is_ignored() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("src/deep")).unwrap();
        fs::create_dir_all(repo.join("src/marked/.git")).unwrap();
        fs::create_dir_all(repo.join("runs/1")).unwrap();
        fs::write(repo.join(".gitignore"), "runs\n").unwrap();
        let made = git::command(&repo).args(["init", "-q"]).status().unwrap();
        assert!(made.success());
        assert_eq!(root_of(&repo), repo);
        assert_eq!(root_of(&repo.join("src/deep")), repo);
        assert_eq!(root_of(&repo.join("src/marked")), repo);
        assert_eq!(root_of(&repo.join("runs/1")), repo.join("runs/1"));
        assert_eq!(root_of(&root), root);
    }
}
