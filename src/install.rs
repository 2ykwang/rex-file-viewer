//! Adds the plugin to the configuration of Rex, and removes it.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs, io, path};

use anyhow::{Context, Result, bail};
use regex_lite::Regex;
use serde::Deserialize;

use crate::cache::Cache;

const PLUGIN: &str = include_str!("plugin.lua");
const PLUGIN_NAME: &str = "rex-file-viewer.lua";
const DRAFT_NAME: &str = "rex-file-viewer-draft.lua";
const LOAD: &str = r#"require("rex-file-viewer").setup()"#;
const ACTION: &str = "rex_file_viewer";

/// A line that loads the plugin and does nothing else, so that nothing breaks without it.
const LOAD_LINE: &str = r#"^require\(["']rex-file-viewer["']\)\.setup *(\( *\)|\{[^{}]*\}|\( *\{[^{}]*\} *\)) *;? *(--([^\[].*)?)?$"#;
/// The plugin's name where `require` would have it.
const MENTION: &str = r#"["'\[]rex-file-viewer["'\]]"#;

/// What Rex found in its configuration file.
#[derive(Deserialize)]
struct Config {
    path: PathBuf,
    actions: Vec<Action>,
    diagnostics: Vec<Diagnostic>,
}

/// What the server has from its configuration file.
#[derive(Deserialize)]
struct Keymap {
    actions: Vec<Action>,
    /// The ones that win come first.
    bindings: Vec<Binding>,
}

#[derive(Deserialize)]
struct Action {
    name: String,
}

#[derive(Deserialize)]
struct Binding {
    keys: Vec<String>,
    action: String,
}

#[derive(Deserialize)]
struct Diagnostic {
    severity: String,
    /// The file and the line, unless the message says it.
    source: Option<String>,
    message: String,
}

pub fn install() -> Result<()> {
    let config = Config::check(None)?;
    let file = config.path.display();
    if let Some(folder) = config.path.parent() {
        fs::create_dir_all(folder)?;
    }
    let program = program()?;
    let quoted = serde_json::to_string(&program)?;
    let plugin = config.path.with_file_name(PLUGIN_NAME);
    fs::write(&plugin, PLUGIN.replace(r#""@PROGRAM@""#, &quoted))
        .with_context(|| format!("couldn't write {}", plugin.display()))?;

    // With the plugin in place, the file may already load it in its own way.
    let loaded = has_action(&Config::check(None)?.actions);
    if !loaded {
        config.add_plugin()?;
    }
    let keymap = reload()?;
    if keymap
        .as_ref()
        .is_some_and(|keymap| !has_action(&keymap.actions))
    {
        bail!(
            "the running Rex server didn't load rex-file-viewer from {file}. If it uses REX_CONFIG, \
             set that to the same path here and run this again"
        );
    }
    if loaded {
        let program = program.display();
        println!("Updated the plugin that {file} loads. It runs {program}.");
        return Ok(());
    }
    let replaced = keymap.as_ref().and_then(Keymap::replaced);
    let before = replaced
        .map(|binding| format!(" Cmd+E previously ran {}.", binding.action))
        .unwrap_or_default();
    println!("Added rex-file-viewer to {file}.\nPress Cmd+E in Rex to open it.{before}");
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let config = Config::check(None)?;
    let file = config.path.display();
    config.remove_plugin()?;
    let plugin = config.path.with_file_name(PLUGIN_NAME);
    match fs::remove_file(&plugin) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("couldn't delete {}", plugin.display()));
        }
        _ => {}
    }
    if let Some(cache) = Cache::of_user() {
        cache.delete()?;
    }
    reload()?;
    println!("Removed rex-file-viewer from {file}.");
    Ok(())
}

/// Where the program was started from. Homebrew has a link there that stays the same after an
/// upgrade, which `current_exe` would resolve on Linux.
fn program() -> Result<PathBuf> {
    let called = PathBuf::from(env::args_os().next().unwrap_or_default());
    let folders = env::var_os("PATH").unwrap_or_default();
    let found = if called.components().count() > 1 {
        called
    } else {
        env::split_paths(&folders)
            .map(|folder| folder.join(&called))
            .find(|file| file.is_file())
            .context("couldn't locate rex-file-viewer. Run it with its absolute path")?
    };
    Ok(path::absolute(found)?)
}

impl Config {
    /// Loads the account's configuration file, or another one, without applying it.
    fn check(path: Option<&Path>) -> Result<Self> {
        let mut arguments = vec!["config".as_ref(), "check".as_ref(), "--json".as_ref()];
        arguments.extend(path.map(Path::as_os_str));
        let output = rex(&arguments)?;
        serde_json::from_slice(&output.stdout)
            .with_context(|| String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }

    /// Tries other content for the file, which itself stays as it is.
    fn check_draft(&self, content: &str) -> Result<Self> {
        // Rex looks for modules beside the file that it loads.
        let draft = self.path.with_file_name(DRAFT_NAME);
        fs::write(&draft, content)
            .with_context(|| format!("couldn't write {}", draft.display()))?;
        let checked = Self::check(Some(&draft));
        fs::remove_file(&draft)?;
        checked
    }

    fn content(&self) -> Result<String> {
        match fs::read_to_string(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            content => content.with_context(|| format!("couldn't read {}", self.path.display())),
        }
    }

    fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        let errors = self.diagnostics.iter();
        errors.filter(|diagnostic| diagnostic.severity == "error")
    }

    fn add_plugin(&self) -> Result<()> {
        let content = self.content()?;
        let unfinished = !content.is_empty() && !content.ends_with('\n');
        let addition = format!("{}{LOAD}\n", if unfinished { "\n" } else { "" });

        let file = self.path.display();
        let by_hand =
            format!("Add this line to {file} yourself and run rex config reload:\n{LOAD}");
        let draft = self.check_draft(&format!("{content}{addition}"))?;
        if !has_action(&draft.actions) {
            let reason = match draft.errors().next() {
                Some(Diagnostic {
                    source: Some(source),
                    message,
                    ..
                }) => format!("{source}: {message}"),
                Some(Diagnostic { message, .. }) => message.clone(),
                None => "Rex doesn't reach it".to_owned(),
            };
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            let reason = reason.replace(DRAFT_NAME, &name);
            bail!("couldn't add rex-file-viewer to the end of the file: {reason}\n{by_hand}");
        }
        let mut options = OpenOptions::new();
        let opened = options.create(true).append(true).open(&self.path);
        if let Err(error) = opened.and_then(|mut file| file.write_all(addition.as_bytes())) {
            bail!("couldn't write {file}: {error}\n{by_hand}");
        }
        Ok(())
    }

    fn remove_plugin(&self) -> Result<()> {
        let content = self.content()?;
        let load_line = Regex::new(LOAD_LINE)?;
        let kept: String = content
            .split_inclusive('\n')
            .filter(|line| !load_line.is_match(line.trim()))
            .collect();
        let changed = kept != content;
        let draft = if changed {
            &self.check_draft(&kept)?
        } else {
            self
        };
        // An error can keep Rex from getting to the rest of the file.
        let mention = Regex::new(MENTION)?;
        let mentioned = kept
            .lines()
            .any(|line| mention.is_match(line) && !line.trim_start().starts_with("--"));
        let broken = draft.errors().any(|error| {
            let mut known = self.errors();
            known.all(|known| known.message != error.message)
        });
        let file = self.path.display();
        if mentioned || broken || has_action(&draft.actions) {
            bail!("remove the lines that load rex-file-viewer from {file}, then run this again");
        }
        if changed {
            fs::write(&self.path, kept).with_context(|| format!("couldn't write {file}"))?;
        }
        Ok(())
    }
}

impl Keymap {
    /// Finds what the shortcut did before.
    fn replaced(&self) -> Option<&Binding> {
        let (viewer, others): (Vec<_>, Vec<_>) = self
            .bindings
            .iter()
            .partition(|binding| binding.action == ACTION);
        let keys = &viewer.first()?.keys;
        others.into_iter().find(|binding| &binding.keys == keys)
    }
}

/// Applies the configuration. Returns what the server has now, or nothing when it isn't running.
fn reload() -> Result<Option<Keymap>> {
    rex(&["config", "reload"])?;
    let output = rex(&["keymap", "--json"])?;
    // It also fails when the file has errors, but prints the rest.
    Ok(serde_json::from_slice(&output.stdout).ok())
}

/// Runs the rex command. It fails when no server is running, instead of starting one.
fn rex(args: &[impl AsRef<OsStr>]) -> Result<Output> {
    Command::new("rex")
        .arg("--autostart=false")
        .args(args)
        .output()
        .context("couldn't run the rex command")
}

fn has_action(actions: &[Action]) -> bool {
    actions.iter().any(|action| action.name == ACTION)
}
