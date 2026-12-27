# Development guide

## Build and test

You need macOS or Linux, [Rex](https://www.superlogical.com/rex), Git, Make, Python 3, a C compiler and stable Rust with rustfmt and Clippy.

```sh
cargo run
make check
```

`make check` runs rustfmt, Clippy and the tests. The [integration tests](../tests/rex.rs) start a Rex server in a temporary folder and don't touch your sessions or settings.

To try a build in Rex, run `make build` and `target/release/rex-file-viewer install`. The shortcut then runs that file. To switch back, run `rex-file-viewer install`.

Run `pre-commit install` to set up the commit and push hooks.

## How it works

[The installer](../src/install.rs) writes [the plugin](../src/plugin.lua) next to `init.lua`. It checks the new configuration on a temporary copy before adding the `setup` call.

The plugin registers a Rex action that toggles the viewer. It runs the installed program by its absolute path. In sessions on a remote host, it looks up `rex-file-viewer` on the host's `PATH` instead.

The event loop in [`window.rs`](../src/window.rs) handles input, updates [`App`](../src/app.rs) and renders the UI with [`ui.rs`](../src/ui.rs). Scans, searches and previews run in background threads.

1. [`cache.rs`](../src/cache.rs) loads the previous scan results at startup.
2. [`scanner.rs`](../src/scanner.rs) starts a full [scan](../src/scan.rs). It finds recently modified files, and asks [Git](../src/git.rs) for the changes since the merge base with the default branch. Results arrive one repository at a time.
3. [`watch.rs`](../src/watch.rs) tracks filesystem changes so that later scans can skip unaffected repositories.
4. [`tree.rs`](../src/tree.rs) builds the Files and Changes views. Files reads expanded directories from disk.
5. Search starts with the scan results. In Files, [`names.rs`](../src/names.rs) then searches all other file names.
6. [`preview`](../src/preview/mod.rs) renders files and diffs. New requests replace pending ones.

## What isn't shown

- `scan::walk` skips the dependency and build directories in `HIDDEN` and `SKIPPED`, and `watch.rs` ignores events from them. Search finds tracked files in both, and untracked files in `SKIPPED` unless Git ignores them. The Files view hides `HIDDEN` directories.
- Repositories more than one level deep are only checked for changes if Git wrote to them in the last week or the viewer saw a file change. In the others, search only finds tracked files. Either way, search leaves out ignored files, and both search and Changes leave out nested repositories. Open the repository directly to include them.
- In a worktree inside its own repository, search only finds new and changed files. The others would appear twice.
- Search lists all matching new and changed files, and up to 1,000 others.
- On Linux, a large workspace can exceed `fs.inotify.max_user_watches`. The viewer then rescans when it regains focus or you press `Ctrl+R`.

## Publish a release

The release workflow needs a `HOMEBREW_TAP_TOKEN` repository secret: a fine-grained token with read and write access to Contents in the [Homebrew tap](https://github.com/2ykwang/homebrew-2ykwang) only.

1. Set the version in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and commit both.
2. Push a tag with the same version, such as `v0.1.0`.

After CI passes, the [release workflow](../.github/workflows/release.yml) builds archives for macOS and Linux on ARM64 and x86-64, publishes them on GitHub Releases, then updates the formula with their checksums. If it fails for a temporary reason, re-run the failed jobs. If the code needs a fix, release a new version.

`make package` builds a local archive with third-party licenses.
