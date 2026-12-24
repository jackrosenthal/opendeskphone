//! What the display shows during the recovery.

use alloc::format;
use alloc::string::{String, ToString};
use core::net::Ipv4Addr;

use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::error::Error;

/// The step at which the recovery is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step<'a> {
    NoLink,
    /// For an answer of the server.
    Waiting {
        server: Ipv4Addr,
        /// The server may have any of them.
        files: &'a [&'a str],
    },
    Loading {
        file: &'a str,
        progress: Progress,
    },
    Verifying,
    Installing {
        percent: u32,
    },
    /// The phone restarts next.
    Restarting,
    /// After an error, until somebody unplugs the phone.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Percent(u32),
    /// Of a file whose length is not known.
    Megabytes(usize),
}

pub struct View<'a> {
    pub model: &'a str,
    pub step: Step<'a>,
    /// Why the last try failed.
    pub error: Option<&'a Error>,
}

/// How a display shows the text.
pub struct Style<'a, C> {
    pub font: &'a MonoFont<'a>,
    pub background: C,
    pub foreground: C,
    pub error: C,
    /// Pixels at the left and at the right.
    pub margin: i32,
}

impl<'a> Step<'a> {
    pub(crate) fn loading(file: &'a str, len: usize, total: Option<usize>) -> Step<'a> {
        let progress = match total {
            Some(total) => {
                let percent = len as u64 * 100 / total.max(1) as u64;
                Progress::Percent(percent.min(100) as u32)
            }
            None => Progress::Megabytes(len >> 20),
        };
        Step::Loading { file, progress }
    }

    /// The lines, and the percentage.
    fn text(&self) -> (String, Option<u32>) {
        let text = match *self {
            Step::NoLink => "No link".to_string(),
            Step::Waiting { server, files } => {
                format!("Waiting for {server}: {}", names(files))
            }
            Step::Loading {
                file,
                progress: Progress::Percent(percent),
            } => return (format!("Loading {file}: {percent}%"), Some(percent)),
            Step::Loading {
                file,
                progress: Progress::Megabytes(n),
            } => format!("Loading {file}: {n} MB"),
            Step::Verifying => "Verifying".to_string(),
            Step::Installing { percent } => {
                return (
                    format!("Installing: {percent}%\nDo not remove power"),
                    Some(percent),
                );
            }
            Step::Restarting => "Restarting".to_string(),
            Step::Stopped => "Stopped".to_string(),
        };
        (text, None)
    }
}

pub(crate) fn names(files: &[&str]) -> String {
    match cfg!(feature = "several") {
        true => files.join(", "),
        false => files.first().copied().unwrap_or_default().to_string(),
    }
}

/// Splits `text` at spaces into lines of at most `columns` characters.
fn wrap(text: &str, columns: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    core::iter::from_fn(move || {
        rest = rest.trim_start_matches(' ');
        if rest.is_empty() {
            return None;
        }
        let end = rest.find('\n').unwrap_or(rest.len());
        let limit = rest
            .char_indices()
            .nth(columns)
            .map_or(rest.len(), |(at, _)| at);
        let cut = if end <= limit {
            end
        } else {
            match rest[..limit].rfind(' ') {
                Some(at) if !rest[limit..].starts_with(' ') => at,
                _ => limit,
            }
        };
        let (line, next) = rest.split_at(cut);
        rest = next.strip_prefix('\n').unwrap_or(next);
        Some(line)
    })
}

/// Draws the whole picture, on a display of at least 132x64 pixels.
pub fn draw<D: DrawTarget>(
    target: &mut D,
    style: &Style<'_, D::Color>,
    view: &View<'_>,
) -> Result<(), D::Error> {
    let size = target.bounding_box().size;
    let (width, height) = (size.width as i32, size.height as i32);
    let (left, inner) = (style.margin, width - 2 * style.margin);
    let character = style.font.character_size;
    let line_height = character.height as i32;
    let columns = (inner / character.width as i32) as usize;
    let fill = |target: &mut D, x, y, w: i32, h: i32, color| {
        target.fill_solid(
            &Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32)),
            color,
        )
    };
    let write = |target: &mut D, line: &str, x, y, color, alignment| {
        let layout = TextStyleBuilder::new()
            .alignment(alignment)
            .baseline(Baseline::Top)
            .build();
        let font = MonoTextStyle::new(style.font, color);
        Text::with_text_style(line, Point::new(x, y), font, layout)
            .draw(target)
            .map(|_| ())
    };
    let (background, foreground) = (style.background, style.foreground);

    target.clear(background)?;
    write(target, "Recovery", left, 0, foreground, Alignment::Left)?;
    // The last pixel is at the right margin.
    let right = left + inner - 1;
    write(target, view.model, right, 0, foreground, Alignment::Right)?;
    fill(target, left, line_height, inner, 1, foreground)?;

    let (text, percent) = view.step.text();
    let error = view.error.map(|e| e.to_string()).unwrap_or_default();
    let top = line_height + 2;
    let lines = |text| wrap(text, columns).count() as i32;
    let bar = if percent.is_some() { 1 } else { 0 };
    let used = lines(&text) + bar + lines(&error);
    // Displays with room get some between the parts.
    let gap = ((height - top - used * line_height) / 4).clamp(0, line_height);
    // The error matters more than the step.
    let room = (height - top) / line_height - bar - lines(&error);
    let mut y = top + gap;
    for (i, line) in wrap(&text, columns).take(room.max(1) as usize).enumerate() {
        write(target, line, left, y, foreground, Alignment::Left)?;
        y += line_height;
        if i == 0
            && let Some(percent) = percent
        {
            let bar = line_height * 2 / 3;
            let done = (inner - 4) * percent.min(100) as i32 / 100;
            fill(target, left, y + 1, inner, bar, foreground)?;
            fill(target, left + 1, y + 2, inner - 2, bar - 2, background)?;
            fill(target, left + 2, y + 3, done, bar - 4, foreground)?;
            y += line_height;
        }
    }
    y += gap;
    for line in wrap(&error, columns) {
        write(target, line, left, y, style.error, Alignment::Left)?;
        y += line_height;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_at_spaces() {
        let lines = |text| wrap(text, 8).collect::<std::vec::Vec<_>>();
        assert_eq!(lines("the file is bad"), ["the file", "is bad"]);
        assert_eq!(lines("a\nlong line"), ["a", "long", "line"]);
        assert_eq!(lines("12345678\n9"), ["12345678", "9"]);
        assert_eq!(lines("a verylongword"), ["a", "verylong", "word"]);
        assert_eq!(lines(""), [""; 0]);
    }
}
