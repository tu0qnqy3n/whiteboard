//! Text with inline formatting, independent of AppKit and GPUI.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Formatting as the source app had it. `Style::colors` adapts it to the dark board.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    #[serde(skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    /// 0xRRGGBB, like the background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // The signature serde asks for.
fn is_false(value: &bool) -> bool {
    !value
}

/// The style of the bytes from `start` to `end`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    #[serde(flatten)]
    pub style: Style,
}

/// The spans are sorted, do not overlap, and lie on character boundaries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RichText {
    pub text: String,
    pub spans: Vec<Span>,
}

const LIST_BULLETS: &str = "•◦▪▫■□●○⁃‣–-";
/// Below this difference between channels a color counts as gray.
const GRAY: u32 = 40;

impl Style {
    /// The text and background colors to show on the dark board. None means the default.
    pub fn colors(&self) -> (Option<u32>, Option<u32>) {
        // White, gray and dark backgrounds are the page of the source app, not a highlight.
        let background = self
            .background
            .filter(|color| chroma(*color) >= GRAY && luminance(*color) > 0.25);
        if background.is_some() {
            return (Some(self.color.unwrap_or(0)), background);
        }
        // Gray text is the source app's normal text, which may be black.
        let color = self
            .color
            .filter(|color| chroma(*color) >= GRAY)
            .map(lighten);
        (color, None)
    }
}

fn channels(color: u32) -> [u32; 3] {
    [color >> 16 & 0xff, color >> 8 & 0xff, color & 0xff]
}

fn chroma(color: u32) -> u32 {
    let [r, g, b] = channels(color);
    r.max(g).max(b) - r.min(g).min(b)
}

fn luminance(color: u32) -> f32 {
    let [r, g, b] = channels(color).map(|c| c as f32 / 255.0);
    0.299 * r + 0.587 * g + 0.114 * b
}

/// Mixes in just enough white to read the color on a dark background.
fn lighten(color: u32) -> u32 {
    const READABLE: f32 = 0.5;
    let luminance = luminance(color);
    if luminance >= READABLE {
        return color;
    }
    let white = (READABLE - luminance) / (1.0 - luminance);
    let mixed = channels(color).map(|c| (c as f32 + (255.0 - c as f32) * white).round() as u32);
    mixed[0] << 16 | mixed[1] << 8 | mixed[2]
}

impl RichText {
    pub fn plain(text: &str) -> Self {
        Self {
            text: text.replace("\r\n", "\n").replace('\r', "\n"),
            spans: Vec::new(),
        }
    }

    /// Joins the runs of a converted document and turns its layout characters into plain ones.
    pub fn from_runs(runs: &[(String, Style)]) -> Self {
        let all: String = runs.iter().map(|(text, _)| text.as_str()).collect();
        let mut styles = runs
            .iter()
            .flat_map(|(text, style)| text.chars().map(move |_| style));
        let mut chars: Vec<(char, &Style)> = Vec::new();
        let mut rest = all.chars().peekable();
        while let (Some(char), Some(style)) = (rest.next(), styles.next()) {
            match char {
                '\r' if rest.peek() == Some(&'\n') => {}
                '\r' | '\u{c}' | '\u{2028}' | '\u{2029}' => chars.push(('\n', style)),
                '\u{a0}' => chars.push((' ', style)),
                // Stands for a picture, which a text cannot hold.
                '\u{fffc}' => {}
                _ => chars.push((char, style)),
            }
        }
        let mut lines = Vec::new();
        for line in chars.split_inclusive(|(char, _)| *char == '\n') {
            match list_marker(line) {
                Some(end) => {
                    lines.extend_from_slice(&line[1..end]);
                    lines.push((' ', line[end].1));
                    lines.extend_from_slice(&line[end + 1..]);
                }
                None => lines.extend_from_slice(line),
            }
        }
        let blank = |(char, _): &(char, &Style)| char.is_whitespace();
        let end = lines.iter().rposition(|c| !blank(c)).map_or(0, |at| at + 1);
        let start = lines[..end]
            .iter()
            .position(|(char, _)| *char != '\n')
            .unwrap_or(0);
        Self::from_chars(lines[start..end].iter().copied())
    }

    fn from_chars<'a>(chars: impl Iterator<Item = (char, &'a Style)>) -> Self {
        let mut rich = Self::default();
        let plain = Style::default();
        for (char, style) in chars {
            let start = rich.text.len();
            rich.text.push(char);
            let end = rich.text.len();
            if *style == plain {
                continue;
            }
            match rich.spans.last_mut() {
                Some(last) if last.end == start && last.style == *style => last.end = end,
                _ => rich.spans.push(Span {
                    start,
                    end,
                    style: style.clone(),
                }),
            }
        }
        rich
    }

    /// Prefers the plain text the source app wrote, which has the better line breaks and
    /// tabs, when both hold the same words.
    pub fn with_layout_of(self, plain: &str) -> Self {
        let plain = Self::plain(plain);
        if self.spans.is_empty() {
            return plain;
        }
        let none = Style::default();
        let mut spans = self.spans.iter().peekable();
        let mut words = Vec::new();
        for (at, char) in self.text.char_indices() {
            while spans.next_if(|span| span.end <= at).is_some() {}
            if !char.is_whitespace() {
                let style = spans.peek().filter(|span| span.start <= at);
                words.push((char, style.map_or(&none, |span| &span.style)));
            }
        }
        let same = plain.text.chars().filter(|char| !char.is_whitespace());
        if !same.eq(words.iter().map(|(char, _)| *char)) {
            return self;
        }
        let mut next = 0;
        Self::from_chars(plain.text.chars().map(|char| {
            if !char.is_whitespace() {
                next += 1;
                return (char, words[next - 1].1);
            }
            // Spaces join the words around them when those look alike.
            let around = next.checked_sub(1).map(|last| words[last].1);
            let style = around.filter(|style| words.get(next).is_some_and(|word| word.1 == *style));
            (char, style.unwrap_or(&none))
        }))
    }

    /// Drops blank lines at the start and all whitespace at the end. The first line keeps its
    /// indentation, so that pasted code stays aligned.
    pub fn trimmed(mut self) -> Self {
        let nothing = Self::default();
        let end = self.text.trim_end().len();
        self.insert(end..self.text.len(), &nothing);
        let first_word = end - self.text.trim_start().len();
        let start = self.text[..first_word].rfind('\n').map_or(0, |at| at + 1);
        self.insert(0..start, &nothing);
        self
    }

    /// Replaces a range, keeping the formatting of both sides.
    pub fn insert(&mut self, range: Range<usize>, new: &RichText) {
        let mut spans = Vec::new();
        for span in &self.spans {
            let mut keep = |start: usize, end: usize| {
                if start < end {
                    let style = span.style.clone();
                    spans.push(Span { start, end, style });
                }
            };
            keep(span.start, span.end.min(range.start));
            if span.end > range.end {
                let moved = |at: usize| at - range.end + range.start + new.text.len();
                keep(moved(span.start.max(range.end)), moved(span.end));
            }
        }
        spans.extend(new.spans.iter().map(|span| Span {
            start: range.start + span.start,
            end: range.start + span.end,
            style: span.style.clone(),
        }));
        spans.sort_by_key(|span| span.start);
        self.text.replace_range(range, &new.text);
        self.spans = spans;
    }

    /// Takes over a text edited elsewhere. What was typed looks like the text before it.
    pub fn edit(&mut self, text: String) {
        let old = std::mem::replace(&mut self.text, text);
        let new = &self.text;
        let same = |(a, b): &((usize, char), (usize, char))| a.1 == b.1;
        let first = old
            .char_indices()
            .zip(new.char_indices())
            .take_while(same)
            .last()
            .map_or(0, |((at, char), _)| at + char.len_utf8());
        let last: usize = old[first..]
            .chars()
            .rev()
            .zip(new[first..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(char, _)| char.len_utf8())
            .sum();
        let (old_end, new_end) = (old.len() - last, new.len() - last);
        for span in &mut self.spans {
            span.start = match span.start {
                at if at < first || (at == first && old_end > first) => at,
                at if at >= old_end => at - old_end + new_end,
                _ => new_end,
            };
            span.end = match span.end {
                at if at < first => at,
                // A link ends where it ended, other formatting goes on.
                at if at == first && (old_end > first || span.style.link.is_some()) => at,
                at if at >= old_end => at - old_end + new_end,
                _ => new_end,
            };
        }
        self.spans.retain(|span| span.start < span.end);
    }

    /// Drops spans that do not fit the text, as a file edited by hand could have.
    pub fn repair(text: &str, spans: &mut Vec<Span>) {
        let mut end = 0;
        spans.retain(|span| {
            let fits = span.start >= end && span.start < span.end;
            let fits = fits && text.get(span.start..span.end).is_some();
            if fits {
                end = span.end;
            }
            fits
        });
    }
}

/// The index of the tab after a list marker, for a line like "\t•\tItem" or "\t1.\tItem".
fn list_marker(line: &[(char, &Style)]) -> Option<usize> {
    if line.first()?.0 != '\t' {
        return None;
    }
    let end = 1 + line[1..].iter().position(|(char, _)| *char == '\t')?;
    let marker: String = line[1..end].iter().map(|(char, _)| char).collect();
    let numbered = marker
        .strip_suffix(['.', ')'])
        .is_some_and(|n| (1..=4).contains(&n.len()) && n.chars().all(|c| c.is_alphanumeric()));
    let mut chars = marker.chars();
    let bullet = chars.next().is_some_and(|c| LIST_BULLETS.contains(c)) && chars.next().is_none();
    (bullet || numbered).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bold() -> Style {
        Style {
            bold: true,
            ..Style::default()
        }
    }

    fn link() -> Style {
        Style {
            link: Some("https://a.b".into()),
            ..Style::default()
        }
    }

    /// `*` starts and ends bold text.
    fn rich(marked: &str) -> RichText {
        let runs: Vec<_> = marked
            .split('*')
            .enumerate()
            .map(|(i, text)| {
                let style = if i % 2 == 1 { bold() } else { Style::default() };
                (text.to_owned(), style)
            })
            .collect();
        let chars = runs
            .iter()
            .flat_map(|(t, s)| t.chars().map(move |c| (c, s)));
        RichText::from_chars(chars)
    }

    #[test]
    fn converted_documents() {
        for (runs, expected) in [
            (vec![("a ", false), ("b", true)], "a *b*"),
            (vec![("\n", false), ("Title\n\n", true)], "*Title*"),
            (vec![("\t•\tOne\n\t1.\tTwo\n", false)], "• One\n1. Two"),
            (vec![("\tif a:\t#", false)], "\tif a:\t#"),
            (vec![("a\u{a0}b\r\nc\u{2028}d\u{fffc}", false)], "a b\nc\nd"),
            (vec![], ""),
        ] {
            let runs: Vec<_> = runs
                .into_iter()
                .map(|(text, b)| (text.to_owned(), if b { bold() } else { Style::default() }))
                .collect();
            assert_eq!(RichText::from_runs(&runs), rich(expected));
        }
    }

    #[test]
    fn trimming_keeps_the_first_indentation() {
        for (text, expected) in [
            ("*một* hai", "*một* hai"),
            (" \n\n\t*a*:\n\n\t\tb \n\t\n", "\t*a*:\n\n\t\tb"),
            ("*\n\nđậm \n*", "*đậm*"),
            ("  a\u{a0}", "  a"),
            (" \n ", ""),
            ("", ""),
        ] {
            assert_eq!(rich(text).trimmed(), rich(expected));
        }
    }

    #[test]
    fn plain_layout_wins_when_the_words_match() {
        for (converted, plain, expected) in [
            ("*x*\ny", "x\ty", "*x*\ty"),
            ("*một hai*", "một\r\nhai", "*một\nhai*"),
            ("• *One*", "One", "• *One*"),
            ("no style", "no\tstyle", "no\tstyle"),
        ] {
            assert_eq!(rich(converted).with_layout_of(plain), rich(expected));
        }
    }

    #[test]
    fn typing_keeps_the_formatting() {
        for (before, text, expected) in [
            ("a *bold* c", "a boldly c", "a *boldly* c"),
            ("a *bold* c", "a xbold c", "a x*bold* c"),
            ("a *bold* c", "a c", "a c"),
            ("a *bold* c", "a bXd c", "a *bXd* c"),
            ("a *bold* c", "a bo", "a *bo*"),
            // Telex turns the last letter into another one.
            ("*vie*", "viê", "*viê*"),
            ("*đậm* x", "đậm xy", "*đậm* xy"),
            ("*a*", "", ""),
        ] {
            let mut value = rich(before);
            value.edit(text.into());
            assert_eq!(value, rich(expected), "{before} -> {text}");
        }
        let mut value = RichText::from_runs(&[("site".into(), link())]);
        value.edit("site x".into());
        assert_eq!(value.spans[0].end, 4);
    }

    #[test]
    fn inserting_formatted_text() {
        for (before, range, new, expected) in [
            ("ab", 1..1, "*X*", "a*X*b"),
            ("*ab*", 1..1, "X", "*a*X*b*"),
            ("*ab* c", 0..4, "x*Y*", "x*Y*"),
            ("*a* b *c*", 2..3, "*é*", "*a* *é* *c*"),
            ("", 0..0, "*é*", "*é*"),
        ] {
            let mut value = rich(before);
            value.insert(range, &rich(new));
            assert_eq!(value, rich(expected), "{before}");
        }
    }

    #[test]
    fn colors_stay_readable() {
        let colors = |color, background| {
            Style {
                color,
                background,
                ..Style::default()
            }
            .colors()
        };
        assert_eq!(colors(Some(0), None), (None, None));
        assert_eq!(colors(Some(0x333333), Some(0xffffff)), (None, None));
        assert_eq!(colors(Some(0x9cdcfe), Some(0x1f1f1f)).0, Some(0x9cdcfe));
        assert_eq!(colors(None, Some(0xffff00)), (Some(0), Some(0xffff00)));
        let blue = colors(Some(0x0000ee), None).0.unwrap();
        assert!(luminance(blue) > 0.49 && blue & 0xff > 0xee);
    }

    #[test]
    fn broken_spans_are_dropped() {
        let span = |start, end| Span {
            start,
            end,
            style: bold(),
        };
        let mut spans = vec![span(0, 1), span(2, 4), span(3, 5), span(5, 5), span(4, 99)];
        RichText::repair("éabcde", &mut spans);
        assert_eq!(spans, [span(2, 4)]);
    }
}
