//! What is left to other programs, and where the user's files are.

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The viewer's folder among the user's caches or settings. There is none without a home folder.
pub fn own_folder(variable: &str, usual: &str) -> Option<PathBuf> {
    let folder = |name| env::var_os(name).filter(|value| !value.is_empty());
    let parent = folder(variable)
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(folder("HOME")?).join(usual)))?;
    Some(parent.join("rex-file-viewer"))
}

/// The user's editor and its arguments, as in `code --wait` or `emacsclient -a ""`.
pub fn editor() -> Option<Vec<String>> {
    let set = ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|name| env::var(name).ok());
    let mut words = set.filter_map(|line| shlex::split(&line));
    words.find(|words| !words.is_empty())
}

/// Runs an editor in this terminal, and waits until it's closed.
pub fn edit(editor: &[String], path: &Path) -> io::Result<()> {
    let [program, args @ ..] = editor else {
        return Ok(());
    };
    Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .map(drop)
}

/// Shows a file in the app the system has for it. In Rex that's the system the window is on, which
/// may not be the one that the file is on.
pub fn open(path: &Path) -> io::Result<Child> {
    let mut command = if env::var_os("REX_BLOCK").is_some() {
        let mut rex = Command::new("rex");
        rex.arg("open");
        rex
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    let command = command.arg(path).stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}
