//! The loop: takes the keys, has the preview drawn, and draws the window.

use std::io::{self, stdout};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};
use std::{env, fs};

use anyhow::Result;
use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use ratatui::backend::CrosstermBackend;
use ratatui::{DefaultTerminal, Terminal};
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Picker, ProtocolType};

use crate::app::{Action, App};
use crate::cache::Cache;
use crate::names::Finder;
use crate::preview::Previews;
use crate::scanner::Scanner;
use crate::settings::Settings;
use crate::theme::Theme;
use crate::wanted::PATIENCE;
use crate::{system, terminal, theme, ui};

/// How long after a key what other threads found isn't listed yet. With very many files that takes
/// a while, and the next key would have to wait for it.
const TYPING: Duration = Duration::from_millis(250);
/// How often the answers of other threads are looked for while some are due.
const BUSY: Duration = Duration::from_millis(15);
/// How often the file that is shown is checked otherwise, and the ages are drawn again.
const IDLE: Duration = Duration::from_secs(1);

/// A home folder, or one around it, is too large to scan.
pub fn is_too_wide(root: &Path) -> bool {
    let home = env::var_os("HOME").and_then(|home| fs::canonicalize(home).ok());
    home.is_some_and(|home| home.starts_with(root)) || root.parent().is_none()
}

/// Shows a folder until the user quits.
pub fn run(root: PathBuf) -> Result<()> {
    let mut app = App::new(root.clone());
    app.has_editor = system::editor().is_some();
    if let Some(settings) = Settings::of_user() {
        match settings.list_share() {
            Ok(share) => app.list_share = share,
            Err(error) => app.say(format!("{error:#}.")),
        }
    }
    let scanner = if is_too_wide(&root) {
        app.problem = Some("Open a project instead of your home folder.");
        None
    } else {
        let cache = Cache::of_user();
        if let Some(cache) = &cache {
            app.restore(cache.read_opened(&root));
            app.update(cache.read(&root), None);
        }
        Some(Scanner::new(root.clone(), cache))
    };
    terminal::enter()?;
    // Before anything else reads what the terminal answers.
    let colors = terminal::colors().unwrap_or_default();
    let picker = picker();
    // Kitty finds a picture by the text color of its cells, so that has to stay exact.
    let is_exact = picker.protocol_type() == ProtocolType::Kitty || terminal::has_exact_colors();
    let theme = Theme::new(&colors, is_exact);
    let mut window = Window {
        terminal: Terminal::new(CrosstermBackend::new(stdout()))?,
        previews: Previews::new(theme, picker)?,
        theme,
        finder: Finder::new(root)?,
        scanner,
        app,
        has_focus: true,
        opening: Vec::new(),
        title: String::new(),
    };
    window.run()
}

/// How the terminal shows pictures.
fn picker() -> Picker {
    let options = QueryStdioOptions {
        kitty_compression: true,
        ..QueryStdioOptions::default()
    };
    Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks())
}

struct Window {
    terminal: DefaultTerminal,
    previews: Previews,
    theme: Theme,
    finder: Finder,
    scanner: Option<Scanner>,
    app: App,
    has_focus: bool,
    /// The programs that were started to open files.
    opening: Vec<Child>,
    /// The one that the terminal has.
    title: String,
}

impl Window {
    fn run(&mut self) -> Result<()> {
        // Starts to listen for changes of size. One right after the first draw would be missed otherwise.
        event::poll(Duration::ZERO)?;
        let mut woken = Instant::now();
        let mut last_event: Option<Instant> = None;
        loop {
            let is_typing = last_event.is_some_and(|last| last.elapsed() < TYPING);
            if let Some(scanner) = &mut self.scanner {
                scanner.turn(&mut self.app, self.has_focus, is_typing);
            }
            let patience = PATIENCE.saturating_sub(woken.elapsed());
            self.finder.turn(&mut self.app, is_typing, patience);
            self.check_opening();
            self.draw(woken)?;
            if !is_typing {
                self.name_window()?;
            }
            let is_scanning = self.scanner.as_ref().is_some_and(Scanner::is_running);
            let wait = if self.previews.is_waiting() {
                BUSY
            } else if is_typing {
                TYPING
            } else if is_scanning || self.app.is_searching {
                BUSY
            } else {
                IDLE
            };
            let has_event = event::poll(wait)?;
            woken = Instant::now();
            if has_event {
                last_event = Some(woken);
                // All that came in is worth one draw.
                loop {
                    if self.handle(event::read()?)? {
                        return Ok(());
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
    }

    /// Not while the keys move past other files, or the title would flicker.
    fn name_window(&mut self) -> io::Result<()> {
        let title = self.app.title();
        if title != self.title {
            execute!(stdout(), SetTitle(&title))?;
            self.title = title;
        }
        Ok(())
    }

    fn draw(&mut self, woken: Instant) -> io::Result<()> {
        let area = self.terminal.get_frame().area();
        self.app.prepare(area);
        let request = self.app.request();
        let is_resizing = self.app.resizing.is_some();
        if let Some(request) = &request {
            // Sending a picture takes long, so it's only fitted again when the line is let go.
            if !(is_resizing && request.is_picture()) {
                self.previews.ask(request);
            }
        }
        // The line should follow the mouse even when the preview can't.
        let patience = if is_resizing { PATIENCE / 4 } else { PATIENCE };
        self.previews.take(patience.saturating_sub(woken.elapsed()));
        let content = request
            .as_ref()
            .and_then(|request| self.previews.get(request));
        self.app
            .limit_scroll(content.map_or(0, |content| content.len()));
        let (app, theme) = (&self.app, &self.theme);
        execute!(stdout(), BeginSynchronizedUpdate)?;
        self.terminal.draw(|frame| {
            ui::draw(frame, app, theme, content);
            if !theme.is_exact {
                theme::reduce(frame.buffer_mut());
            }
        })?;
        execute!(stdout(), EndSynchronizedUpdate)
    }

    fn check_opening(&mut self) {
        self.opening.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) if status.success() => false,
            _ => {
                self.app.say("This couldn't be opened.");
                false
            }
        });
    }

    /// Returns whether to quit.
    fn handle(&mut self, event: Event) -> Result<bool> {
        let action = match event {
            Event::Key(key) => self.app.key(key),
            Event::Mouse(mouse) => self.app.mouse(mouse),
            Event::Paste(text) => {
                self.app.paste(&text);
                None
            }
            Event::FocusGained => {
                self.has_focus = true;
                if let Some(scanner) = &mut self.scanner {
                    scanner.come_back();
                }
                None
            }
            Event::FocusLost => {
                self.has_focus = false;
                None
            }
            Event::Resize(..) => {
                self.terminal.autoresize()?;
                None
            }
        };
        match action {
            None => {}
            Some(Action::Quit) => return Ok(true),
            Some(Action::Scan) => {
                if let Some(scanner) = &mut self.scanner {
                    scanner.restart();
                }
                self.finder.restart();
            }
            Some(Action::Keep(share)) => {
                let kept = Settings::of_user().map(|settings| settings.keep_list_share(share));
                if let Some(Err(error)) = kept {
                    self.app.say(format!("{error:#}."));
                }
            }
            Some(Action::KeepOpened(opened)) => {
                if let Some(cache) = Cache::of_user() {
                    let _ = cache.write_opened(&self.app.root, &opened);
                }
            }
            Some(Action::Copy(path)) => {
                execute!(stdout(), CopyToClipboard::to_clipboard_from(path))?;
                self.app.say("Copied the path.");
            }
            Some(Action::Open(path)) => match system::open(&path) {
                Ok(child) => {
                    self.opening.push(child);
                    self.app.say("Opening it in its app.");
                }
                Err(error) => self.app.say(format!("This can't be opened: {error}.")),
            },
            Some(Action::Edit(path)) => self.edit(&path)?,
        }
        Ok(false)
    }

    fn edit(&mut self, path: &Path) -> io::Result<()> {
        let Some(editor) = system::editor() else {
            self.app
                .say("Set $EDITOR, or \"editor\" in the plugin's setup.");
            return Ok(());
        };
        terminal::leave()?;
        let result = system::edit(&editor, path);
        terminal::enter()?;
        // The screen is empty now. `clear` would wait for the terminal to say where the cursor is.
        self.terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
        self.previews.clear();
        // The editor may have set its own.
        self.title.clear();
        if let Err(error) = result {
            self.app
                .say(format!("{} can't be started: {error}.", editor[0]));
        }
        Ok(())
    }
}
