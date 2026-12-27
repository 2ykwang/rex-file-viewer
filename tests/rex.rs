//! Installs the viewer into a Rex server of its own. Rex has to be installed, but the user's
//! sessions and configuration aren't involved.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, thread};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tempfile::TempDir;

const LOAD: &str = "require(\"rex-file-viewer\").setup()\n";

struct Rex {
    root: TempDir,
    server: Child,
}

impl Drop for Rex {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

impl Rex {
    fn start() -> Result<Self> {
        let root = tempfile::tempdir()?;
        // Homebrew links to its programs too.
        fs::create_dir(root.path().join("bin"))?;
        let program = env!("CARGO_BIN_EXE_rex-file-viewer");
        symlink(program, root.path().join("bin/rex-file-viewer"))?;
        fs::create_dir_all(root.path().join("config/rex"))?;
        fs::create_dir(root.path().join("project"))?;
        fs::write(root.path().join("project/notes.txt"), "remember\n")?;

        let server = isolated(&root, "rex")
            .args(["server", "run", "--listen", &address(&root), "--state-dir"])
            .arg(root.path().join("server"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("these tests need Rex, from https://www.superlogical.com/rex")?;
        let rex = Self { root, server };
        wait_for("the server", || Ok(rex.run(&["server", "status"]).ok()))?;
        Ok(rex)
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config/rex/init.lua")
    }

    fn plugin(&self) -> PathBuf {
        self.config().with_file_name("rex-file-viewer.lua")
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        output(
            isolated(&self.root, "rex")
                .arg("--autostart=false")
                .args(args),
        )
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.run(args)?)?)
    }

    fn viewer(&self, command: &str) -> Result<String> {
        output(isolated(&self.root, "rex-file-viewer").arg(command))
    }

    /// The keys that open the viewer.
    fn shortcuts(&self) -> Result<Vec<Value>> {
        let keymap = self.json(&["keymap", "--json"])?;
        let bindings = keymap["bindings"].as_array().context("no bindings")?;
        Ok(bindings
            .iter()
            .filter(|binding| binding["action"] == "rex_file_viewer")
            .map(|binding| binding["keys"][0].clone())
            .collect())
    }

    /// Creates a session with a shell in the project. Without a command, the shell would come from
    /// `login`, which gives it the account's own home folder.
    fn session(&self) -> Result<()> {
        let project = self.root.path().join("project");
        let project = project.to_str().context("not UTF-8")?;
        self.run(&["new", "main", "--cwd", project, "--", "sh"])?;
        Ok(())
    }

    fn press_shortcut(&self) -> Result<()> {
        self.run(&["do", "-s", "main", "rex_file_viewer"])?;
        Ok(())
    }

    fn panes(&self) -> Result<Vec<String>> {
        let blocks = self.json(&["api", "call", "-s", "main", "session.list_blocks"])?;
        let blocks = blocks["blocks"].as_array().context("no blocks")?;
        let names = blocks.iter().filter_map(|block| block["block_id"].as_str());
        Ok(names.map(str::to_owned).collect())
    }

    /// Waits until the pane in front lists the file of the project.
    fn wait_for_viewer(&self) -> Result<()> {
        wait_for("the viewer", || {
            let screen = self.run(&["capture", "-s", "main"])?;
            Ok((screen.contains("Files") && screen.contains("notes.txt")).then_some(()))
        })
    }
}

/// A command that only sees the server and the files in the folder.
fn isolated(root: &TempDir, program: impl AsRef<OsStr>) -> Command {
    let mut folders = vec![root.path().join("bin")];
    folders.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", env::join_paths(folders).unwrap_or_default())
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .env("REX_SERVER", address(root))
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null());
    command
}

fn address(root: &TempDir) -> String {
    format!("unix://{}", root.path().join("rex.sock").display())
}

fn output(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if let Some(result) = check()? {
            return Ok(result);
        }
        thread::sleep(Duration::from_millis(20));
    }
    bail!("timed out waiting for {what}")
}

#[test]
fn installs_with_one_line_and_uninstalls_without_a_trace() -> Result<()> {
    let rex = Rex::start()?;
    let original = "-- My settings\nrex.bind(\"cmd+k\", \"pane.zoom\")\n";
    let target = rex.root.path().join("dotfiles.lua");
    fs::write(&target, original)?;
    symlink(&target, rex.config())?;

    for _ in 0..2 {
        rex.viewer("install")?;
        assert_eq!(fs::read_to_string(&target)?, format!("{original}{LOAD}"));
        assert!(rex.config().is_symlink());
        assert_eq!(rex.shortcuts()?, ["cmd+e"]);
    }
    // An upgrade replaces what the link leads to.
    let link = rex.root.path().join("bin/rex-file-viewer");
    let link = link.to_str().context("not UTF-8")?;
    assert!(fs::read_to_string(rex.plugin())?.contains(link));

    rex.viewer("uninstall")?;
    assert_eq!(fs::read_to_string(&target)?, original);
    assert!(rex.config().is_symlink());
    assert!(!rex.plugin().exists());
    assert!(rex.shortcuts()?.is_empty());
    Ok(())
}

#[test]
fn installs_without_a_configuration_file() -> Result<()> {
    let rex = Rex::start()?;
    rex.viewer("install")?;
    assert_eq!(fs::read_to_string(rex.config())?, LOAD);
    assert_eq!(rex.shortcuts()?, ["cmd+e"]);
    Ok(())
}

#[test]
fn keeps_settings_that_already_load_it() -> Result<()> {
    let rex = Rex::start()?;
    for (settings, keys) in [
        (
            "require(\"rex-file-viewer\").setup{\n  key = \"cmd+p\",\n}\n",
            &["cmd+p"][..],
        ),
        (
            "require(\"rex-file-viewer\").setup{ key = false }\n",
            &[][..],
        ),
    ] {
        fs::write(rex.config(), settings)?;
        rex.viewer("install")?;
        assert_eq!(fs::read_to_string(rex.config())?, settings);
        assert_eq!(rex.shortcuts()?, keys);
    }
    Ok(())
}

#[test]
fn says_which_shortcut_it_replaces() -> Result<()> {
    let rex = Rex::start()?;
    fs::write(rex.config(), "rex.bind(\"cmd+e\", \"pane.zoom\")\n")?;
    let output = rex.viewer("install")?;
    assert!(
        output.contains("Cmd+E previously ran pane.zoom."),
        "{output}"
    );
    Ok(())
}

#[test]
fn leaves_a_file_alone_that_the_line_would_not_work_in() -> Result<()> {
    let rex = Rex::start()?;
    for settings in ["return {}\n", "rex.bind(\n"] {
        fs::write(rex.config(), settings)?;
        let error = rex.viewer("install").err().context("it installed")?;
        let error = error.to_string();
        assert!(error.contains("syntax error"), "{error}");
        assert!(!error.contains("draft"), "{error}");
        assert!(error.ends_with(LOAD), "{error}");
        assert_eq!(fs::read_to_string(rex.config())?, settings);
    }
    Ok(())
}

#[test]
fn removes_only_lines_that_nothing_else_needs() -> Result<()> {
    let rex = Rex::start()?;
    let zoom = "rex.bind(\"cmd+k\", \"pane.zoom\")\n";
    for line in [
        "require(\"rex-file-viewer\").setup{ key = \"cmd+p\", editor = \"code --wait\" }",
        "  require(\"rex-file-viewer\").setup({ key = false }) -- no shortcut",
        "require('rex-file-viewer').setup();",
    ] {
        fs::write(rex.config(), format!("{zoom}{line}\n{zoom}"))?;
        rex.viewer("install")?;
        rex.viewer("uninstall")?;
        assert_eq!(fs::read_to_string(rex.config())?, format!("{zoom}{zoom}"));
    }

    rex.viewer("install")?;
    for settings in [
        "require(\"rex-file-viewer\").setup{\n  key = \"cmd+p\",\n}\n",
        // Rex doesn't get past the first line.
        "require(\"missing\")\nrequire(\"rex-file-viewer\").setup{\n  key = \"cmd+p\",\n}\n",
        "require(\"rex-file-viewer\").setup() --[[\nrex.bind(\"cmd+k\", \"pane.split\")\n--]]\n",
        "require(\"rex-file-viewer\").setup() rex.bind(\"cmd+k\", \"pane.split\")\n",
    ] {
        fs::write(rex.config(), settings)?;
        assert!(rex.viewer("uninstall").is_err(), "{settings}");
        assert_eq!(fs::read_to_string(rex.config())?, settings);
        assert!(rex.plugin().exists());
    }
    Ok(())
}

#[test]
fn the_shortcut_opens_and_closes_the_viewer_but_no_shell() -> Result<()> {
    let rex = Rex::start()?;
    rex.viewer("install")?;
    rex.session()?;
    let shell = rex.panes()?;
    rex.press_shortcut()?;
    rex.wait_for_viewer()?;
    assert_eq!(rex.panes()?.len(), 2);
    rex.press_shortcut()?;
    assert_eq!(rex.panes()?, shell);

    rex.run(&["send", "-s", "main", "rex-file-viewer\r"])?;
    rex.wait_for_viewer()?;
    rex.press_shortcut()?;
    assert_eq!(rex.panes()?.len(), 2);
    rex.press_shortcut()?;
    assert_eq!(rex.panes()?, shell);
    Ok(())
}

#[test]
fn opens_files_in_the_editor_of_the_settings() -> Result<()> {
    let rex = Rex::start()?;
    let opened = rex.root.path().join("opened");
    let editor = format!("sh -c 'echo \"$1\" > {}' sh", opened.display());
    fs::write(
        rex.config(),
        format!("require(\"rex-file-viewer\").setup{{ editor = [[{editor}]] }}\n"),
    )?;
    for profile in [".zprofile", ".profile"] {
        fs::write(rex.root.path().join(profile), "export VISUAL=false\n")?;
    }
    rex.viewer("install")?;
    rex.session()?;
    rex.press_shortcut()?;
    rex.wait_for_viewer()?;
    rex.run(&["send-key", "-s", "main", "ctrl+o"])?;
    let path = wait_for("the editor", || {
        Ok(fs::read_to_string(&opened)
            .ok()
            .filter(|path| !path.is_empty()))
    })?;
    assert!(path.ends_with("project/notes.txt\n"), "{path}");
    Ok(())
}
