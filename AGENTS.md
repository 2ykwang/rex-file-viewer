Keep this file to constraints that the code doesn't show. Document the architecture in `docs/development.md`.

# Responsiveness

- Don't read files, run Git or render previews on the main thread. Respond to keypresses within 50 ms, even during scans.
- Don't scan on a timer. Scan only after filesystem changes, `Ctrl+R` or regained focus, and keep idle CPU usage under 1%.

# Git and files

- Outside tests, run Git only through `run` in `src/git.rs`. It disables optional locks and `core.fsmonitor`.
- Never write to the folder being viewed.
- Bump `VERSION` in `src/cache.rs` whenever the cache format changes.

# UI

- Pass text from files and Git through `text::lines_of` before drawing it. It strips control characters.
- Measure text with `unicode-width` and compare names with `query::comparable`. Hangul and emoji are two columns wide, and macOS may store names in decomposed form.
- Don't use ratatui's `Terminal::clear`. It fails in terminals that don't report the cursor position.
- Use `Ctrl` for new list shortcuts. Unmodified letters go to search.
- When you change a shortcut, update `hints` in `src/ui.rs` and the docs.

# Plugin

- Use only the `rex` command and Rex's documented Lua API.
- Keep the program compatible with older versions of `rex-file-viewer.lua`. Homebrew upgrades leave the installed plugin in place.

# Tests

- Isolate tests from the user's Git config, cache, editor, apps and Rex server. Use `Folder` from `src/scan.rs`, `Cache::in_folder` and `Rex` from `tests/rex.rs`. Check the returned `Action` instead of running it.
- Use `git::command` in tests too. Inside a hook, plain `git` can write to this repository instead of the test's.
- Run `make check` before you finish.

# Commits and pull requests

- Write commit subjects and PR titles as capitalized imperative sentences without a prefix or trailing period.
- Follow `.github/PULL_REQUEST_TEMPLATE.md` and keep it short.
