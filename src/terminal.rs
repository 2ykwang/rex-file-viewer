//! Setting up the terminal, and asking it for its colors.

use std::fs::OpenOptions;
use std::io::{self, Write, stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, panic, thread};

use crossterm::cursor::{SetCursorStyle, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
};
use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::read;

use crate::theme::{Rgb, TerminalColors};

/// Clicks, drags and the wheel only. Each movement of the mouse would be an event otherwise.
const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

/// The text color, the background, and red to blue. Every terminal answers the last question.
const COLORS: &str = "\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b]4;1;?\x1b\\\x1b]4;2;?\x1b\\\
    \x1b]4;3;?\x1b\\\x1b]4;4;?\x1b\\\x1b[c";
const PATIENCE: Duration = Duration::from_millis(500);

static IS_ENTERED: AtomicBool = AtomicBool::new(false);

pub fn enter() -> io::Result<()> {
    enable_raw_mode()?;
    IS_ENTERED.store(true, Ordering::Relaxed);
    execute!(
        stdout(),
        EnterAlternateScreen,
        SetCursorStyle::SteadyBar,
        EnableBracketedPaste,
        EnableFocusChange,
        Print(MOUSE_ON),
    )
}

/// Gives the terminal back. Doing it twice is fine.
pub fn leave() -> io::Result<()> {
    if !IS_ENTERED.swap(false, Ordering::Relaxed) {
        return Ok(());
    }
    execute!(
        stdout(),
        Print(MOUSE_OFF),
        DisableFocusChange,
        DisableBracketedPaste,
        SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen,
        Show,
    )?;
    disable_raw_mode()
}

/// Makes a crash readable. One in a thread that draws a preview is shown in its place instead.
pub fn restore_on_panic() {
    let main = thread::current().id();
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if thread::current().id() == main {
            let _ = leave();
            report(info);
        }
    }));
}

/// Whether the terminal says that it shows more than 256 colors.
pub fn has_exact_colors() -> bool {
    env::var("COLORTERM").is_ok_and(|colors| ["truecolor", "24bit"].contains(&&*colors))
}

/// Asks for the terminal's colors, which needs raw mode and nobody else reading the answers.
pub fn colors() -> io::Result<TerminalColors> {
    let mut terminal = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    terminal.write_all(COLORS.as_bytes())?;
    let start = Instant::now();
    let mut answers = Vec::new();
    while !is_complete(&answers) {
        let left = PATIENCE.saturating_sub(start.elapsed());
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        if poll(&mut [PollFd::new(&terminal, PollFlags::IN)], Some(&left))? == 0 {
            break;
        }
        let mut bytes = [0; 512];
        let count = read(&terminal, &mut bytes)?;
        if count == 0 {
            break;
        }
        answers.extend_from_slice(&bytes[..count]);
    }
    Ok(parse(&String::from_utf8_lossy(&answers)))
}

/// Whether the answer to the last question is there: `ESC [ ? ... c`.
fn is_complete(answers: &[u8]) -> bool {
    let start = answers.windows(3).rposition(|bytes| bytes == b"\x1b[?");
    start.is_some_and(|start| answers[start..].contains(&b'c'))
}

fn parse(answers: &str) -> TerminalColors {
    let mut colors = TerminalColors::default();
    for answer in answers.split("\x1b]").skip(1) {
        let Some((name, color)) = answer.split_once(";rgb:") else {
            continue;
        };
        let color = parse_color(color);
        match name {
            "10" => colors.foreground = color,
            "11" => colors.background = color,
            "4;1" => colors.red = color,
            "4;2" => colors.green = color,
            "4;3" => colors.yellow = color,
            "4;4" => colors.blue = color,
            _ => {}
        }
    }
    colors
}

/// Reads `rrrr/gggg/bbbb`, where each part has one to four digits.
fn parse_color(text: &str) -> Option<Rgb> {
    let mut channels = text.split('/').map(|channel| {
        let is_digit = |letter: &char| letter.is_ascii_hexdigit();
        let digits: String = channel.chars().take_while(is_digit).take(4).collect();
        let most = 16_u32.pow(digits.len() as u32) - 1;
        let value = u32::from_str_radix(&digits, 16).ok()?;
        u8::try_from(value * 255 / most).ok()
    });
    Some(Rgb(channels.next()??, channels.next()??, channels.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_in_any_length_and_with_either_ending() {
        let answers = "\x1b]10;rgb:3333/2222/1111\x1b\\\x1b]11;rgb:fb/f7/ef\x07\
            \x1b]4;1;rgb:cccc/6666/6666\x1b\\\x1b[?62;22c";
        let colors = parse(answers);
        assert_eq!(colors.foreground, Some(Rgb(0x33, 0x22, 0x11)));
        assert_eq!(colors.background, Some(Rgb(0xfb, 0xf7, 0xef)));
        assert_eq!(colors.red, Some(Rgb(0xcc, 0x66, 0x66)));
        assert_eq!(colors.green, None);
    }

    #[test]
    fn the_answers_end_with_the_one_every_terminal_gives() {
        assert!(!is_complete(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\"));
        assert!(!is_complete(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\\x1b[?62;2"));
        assert!(is_complete(b"\x1b[?62;22c"));
        assert_eq!(parse("\x1b[?1;2c"), TerminalColors::default());
        assert_eq!(
            parse("\x1b]11;rgb:zz/\x07\x1b[?1;2c"),
            TerminalColors::default()
        );
    }
}
