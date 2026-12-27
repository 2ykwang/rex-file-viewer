use ratatui::buffer::Buffer;
use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl From<Rgb> for Color {
    fn from(Rgb(red, green, blue): Rgb) -> Self {
        Self::Rgb(red, green, blue)
    }
}

impl Rgb {
    /// This color with a share of another, from 0 to 1.
    fn mix(self, other: Self, share: f32) -> Self {
        let mix = |from: u8, to: u8| {
            let (from, to) = (f32::from(from), f32::from(to));
            (from + (to - from) * share).round() as u8
        };
        Self(
            mix(self.0, other.0),
            mix(self.1, other.1),
            mix(self.2, other.2),
        )
    }

    /// How bright it looks, from 0 to 1, as WCAG defines it.
    fn luminance(self) -> f32 {
        let linear = |channel: u8| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.0) + 0.7152 * linear(self.1) + 0.0722 * linear(self.2)
    }

    /// From 1 for the same brightness to 21 for black on white.
    fn contrast(self, other: Self) -> f32 {
        let (one, two) = (self.luminance() + 0.05, other.luminance() + 0.05);
        one.max(two) / one.min(two)
    }
}

/// The colors a terminal says it uses. Any of them may be missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TerminalColors {
    pub background: Option<Rgb>,
    pub foreground: Option<Rgb>,
    pub red: Option<Rgb>,
    pub green: Option<Rgb>,
    pub yellow: Option<Rgb>,
    pub blue: Option<Rgb>,
}

struct Palette {
    background: Rgb,
    foreground: Rgb,
    red: Rgb,
    green: Rgb,
    yellow: Rgb,
    blue: Rgb,
}

const DARK: Palette = Palette {
    background: Rgb(0x16, 0x18, 0x1d),
    foreground: Rgb(0xd3, 0xd7, 0xde),
    red: Rgb(0xe0, 0x6c, 0x75),
    green: Rgb(0x8f, 0xbf, 0x7a),
    yellow: Rgb(0xdd, 0xb2, 0x6b),
    blue: Rgb(0x74, 0xad, 0xea),
};
const LIGHT: Palette = Palette {
    background: Rgb(0xfa, 0xfa, 0xfa),
    foreground: Rgb(0x2c, 0x30, 0x38),
    red: Rgb(0xc4, 0x37, 0x40),
    green: Rgb(0x3b, 0x86, 0x3a),
    yellow: Rgb(0x94, 0x66, 0x00),
    blue: Rgb(0x2a, 0x6b, 0xcc),
};

/// Less than this is hard to read as text.
const READABLE: f32 = 4.0;

/// The four tints of a diff, as terminals with 256 colors have them. The closest ones to the exact
/// tints would all be the same gray.
const DARK_TINTS: [u8; 4] = [22, 28, 52, 88];
const LIGHT_TINTS: [u8; 4] = [194, 157, 224, 217];

/// How bright the steps from 0 to 5 of a channel are among the 256 colors.
const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The closest of the colors from 16 to 255, which are the same in every terminal.
fn closest(color: Rgb) -> u8 {
    let distance = |Rgb(red, green, blue): Rgb| {
        let square = |one: u8, two: u8| u32::from(one.abs_diff(two)).pow(2);
        square(color.0, red) + square(color.1, green) + square(color.2, blue)
    };
    let step = |channel: u8| (0..6).min_by_key(|&step| STEPS[step].abs_diff(channel));
    let [red, green, blue] = [color.0, color.1, color.2].map(|channel| step(channel).unwrap_or(0));
    let cube = Rgb(STEPS[red], STEPS[green], STEPS[blue]);
    let mean = (u32::from(color.0) + u32::from(color.1) + u32::from(color.2)) / 3;
    let gray = (mean.saturating_sub(3) / 10).min(23) as u8;
    let level = 8 + gray * 10;
    if distance(Rgb(level, level, level)) < distance(cube) {
        232 + gray
    } else {
        (16 + 36 * red + 6 * green + blue) as u8
    }
}

/// Draws with the 256 colors that nearly every terminal has.
pub fn reduce(buffer: &mut Buffer) {
    let reduced = |color| match color {
        Color::Rgb(red, green, blue) => Color::Indexed(closest(Rgb(red, green, blue))),
        color => color,
    };
    for cell in &mut buffer.content {
        (cell.fg, cell.bg) = (reduced(cell.fg), reduced(cell.bg));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub is_dark: bool,
    /// The terminal shows any color, and not only 256.
    pub is_exact: bool,
    /// Surfaces, from the back to the front.
    pub page: Color,
    pub panel: Color,
    pub raised: Color,
    pub chosen: Color,
    pub line: Color,
    /// Text, from what is read first to what is read last.
    pub strong: Color,
    pub text: Color,
    pub soft: Color,
    pub faint: Color,
    pub ghost: Color,
    pub accent: Color,
    pub added: Color,
    pub changed: Color,
    pub removed: Color,
    pub added_line: Color,
    pub added_word: Color,
    pub removed_line: Color,
    pub removed_word: Color,
}

impl Theme {
    /// Shades of the terminal's own colors, so it looks like the rest of the screen.
    pub fn new(terminal: &TerminalColors, is_exact: bool) -> Self {
        let is_dark = terminal
            .background
            .is_none_or(|background| background.luminance() < 0.18);
        let own = if is_dark { DARK } else { LIGHT };
        // Without a background there's no telling what the other colors are readable on.
        let known = terminal.background.map(|_| terminal);
        let back = terminal.background.unwrap_or(own.background);
        let pick = |color: Option<Rgb>, own: Rgb| {
            color
                .filter(|color| color.contrast(back) >= READABLE)
                .unwrap_or(own)
        };
        let fore = pick(known.and_then(|colors| colors.foreground), own.foreground);
        let red = pick(known.and_then(|colors| colors.red), own.red);
        let green = pick(known.and_then(|colors| colors.green), own.green);
        let yellow = pick(known.and_then(|colors| colors.yellow), own.yellow);
        let blue = pick(known.and_then(|colors| colors.blue), own.blue);
        let end = if is_dark {
            Rgb(255, 255, 255)
        } else {
            Rgb(0, 0, 0)
        };
        let surface = |share| back.mix(fore, share).into();
        let text = |share| fore.mix(back, share).into();
        let tint = |color: Rgb, share| back.mix(color, share).into();
        let [added_line, added_word, removed_line, removed_word] = if is_exact {
            [
                tint(green, 0.13),
                tint(green, 0.34),
                tint(red, 0.13),
                tint(red, 0.36),
            ]
        } else if is_dark {
            DARK_TINTS.map(Color::Indexed)
        } else {
            LIGHT_TINTS.map(Color::Indexed)
        };
        Self {
            is_dark,
            is_exact,
            page: known.map_or(back.into(), |_| Color::Reset),
            panel: surface(0.035),
            raised: surface(0.09),
            chosen: tint(blue, 0.24),
            line: surface(0.22),
            strong: fore.mix(end, 0.6).into(),
            text: fore.into(),
            soft: text(0.14),
            // Gray on white looks fainter than gray on black.
            faint: text(if is_dark { 0.36 } else { 0.3 }),
            ghost: text(if is_dark { 0.5 } else { 0.44 }),
            accent: blue.into(),
            added: green.into(),
            changed: yellow.into(),
            removed: red.into(),
            added_line,
            added_word,
            removed_line,
            removed_word,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(color: Color) -> Rgb {
        let Color::Rgb(red, green, blue) = color else {
            unreachable!("{color}");
        };
        Rgb(red, green, blue)
    }

    /// The text and what it's shown on.
    fn check(theme: &Theme) {
        for color in [theme.strong, theme.text, theme.soft, theme.faint] {
            assert!(
                rgb(color).contrast(rgb(theme.panel)) > READABLE,
                "{theme:?}"
            );
        }
        for color in [
            theme.ghost,
            theme.accent,
            theme.added,
            theme.changed,
            theme.removed,
        ] {
            assert!(
                rgb(color).contrast(rgb(theme.panel)) > 2.9,
                "{color} in {theme:?}"
            );
        }
        assert!(rgb(theme.strong).contrast(rgb(theme.chosen)) > READABLE);
    }

    #[test]
    fn a_terminal_that_says_nothing_gets_a_dark_page_of_its_own() {
        let theme = Theme::new(&TerminalColors::default(), true);
        assert!(theme.is_dark);
        assert_eq!(theme.page, DARK.background.into());
        check(&theme);
    }

    #[test]
    fn colors_that_are_hard_to_read_on_the_background_are_replaced() {
        let terminal = TerminalColors {
            background: Some(Rgb(0xff, 0xff, 0xff)),
            foreground: Some(Rgb(0x33, 0x33, 0x33)),
            yellow: Some(Rgb(0xff, 0xe0, 0x40)),
            blue: Some(Rgb(0x10, 0x50, 0xc0)),
            ..TerminalColors::default()
        };
        let theme = Theme::new(&terminal, true);
        assert!(!theme.is_dark);
        assert_eq!(theme.page, Color::Reset);
        assert_eq!(theme.changed, LIGHT.yellow.into());
        assert_eq!(theme.accent, Color::Rgb(0x10, 0x50, 0xc0));
        check(&theme);
    }

    #[test]
    fn a_terminal_with_256_colors_gets_the_closest_ones() {
        let closest = [
            (Rgb(0, 0, 0), 16),
            (Rgb(255, 255, 255), 231),
            (Rgb(255, 0, 0), 196),
            (Rgb(0x5f, 0x87, 0xaf), 67),
            (Rgb(29, 31, 36), 234),
            (Rgb(238, 238, 238), 255),
            (Rgb(250, 250, 250), 231),
        ];
        for (color, index) in closest {
            assert_eq!(super::closest(color), index, "{color:?}");
        }
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 1, 1));
        buffer[(0, 0)].set_fg(Color::Rgb(255, 0, 0));
        reduce(&mut buffer);
        assert_eq!(buffer[(0, 0)].fg, Color::Indexed(196));
        assert_eq!(buffer[(0, 0)].bg, Color::Reset);
        let theme = Theme::new(&TerminalColors::default(), false);
        assert_ne!(theme.added_line, theme.removed_line);
    }
}
