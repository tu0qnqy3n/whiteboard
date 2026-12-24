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
    /// Shown in a monospaced font.
    #[serde(skip_serializing_if = "is_false")]
    pub code: bool,
    /// Text typed right after it does not continue it, because its end was marked.
    #[serde(skip_serializing_if = "is_false")]
    pub closed: bool,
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

/// What can be done to a highlighted part of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transform {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Code,
    Bullets,
    Numbers,
    Uppercase,
    Lowercase,
    Capitalize,
    Clear,
}

/// A replacement for a part of a text.
#[derive(Debug, PartialEq)]
pub struct Change {
    pub range: Range<usize>,
    pub new: RichText,
    /// What is highlighted afterwards, or where the caret is.
    pub selection: Range<usize>,
}

/// The start of a list item, like "• " or "1. ".
#[derive(Clone, Copy, Debug, PartialEq)]
enum Marker {
    Bullet(char),
    Number(u32, char),
}

impl Marker {
    fn next(self) -> Self {
        match self {
            Self::Number(number, end) => Self::Number(number + 1, end),
            bullet => bullet,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Bullet(bullet) => format!("{bullet} "),
            Self::Number(number, end) => format!("{number}{end} "),
        }
    }
}

/// The marker of a line that is a list item, and the bytes it takes, with its space.
fn list_item(line: &str) -> Option<(Marker, Range<usize>)> {
    let rest = line.trim_start_matches([' ', '\t']);
    let start = line.len() - rest.len();
    let (marker, _) = rest.split_once(' ')?;
    let range = start..start + marker.len() + 1;
    let mut chars = marker.chars();
    if let (Some(bullet), None) = (chars.next(), chars.next())
        && (bullet == '*' || LIST_BULLETS.contains(bullet))
    {
        return Some((Marker::Bullet(bullet), range));
    }
    let end = marker.chars().last().filter(|end| ".)".contains(*end))?;
    let digits = &marker[..marker.len() - 1];
    let valid = (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    let number = digits.parse().ok().filter(|_| valid)?;
    Some((Marker::Number(number, end), range))
}

const LIST_BULLETS: &str = "•◦▪▫■□●○⁃‣–-";
/// Below this difference between channels a color counts as gray.
const GRAY: u32 = 40;

impl Style {
    fn ends(&self) -> bool {
        self.closed || self.link.is_some()
    }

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
                // Links and closed formatting end where they ended, the rest goes on.
                at if at == first && (old_end > first || span.style.ends()) => at,
                at if at >= old_end => at - old_end + new_end,
                _ => new_end,
            };
        }
        self.spans.retain(|span| span.start < span.end);
    }

    /// The Markdown that ends at `caret`: its range, and the formatted text that replaces it.
    /// Only the marker just typed counts, so code that looks like Markdown can be pasted.
    pub fn markdown_before(&self, caret: usize) -> Option<(Range<usize>, RichText)> {
        let before = self.text.get(..caret)?;
        let line = before.rfind('\n').map_or(0, |at| at + 1);
        if before.ends_with("```") {
            return self.code_block(before);
        }
        if before.ends_with('`') {
            return self.inline_code(before, line, self.text[caret..].starts_with('`'));
        }
        if before.ends_with(')') {
            return self.markdown_link(before, line);
        }
        let format: (&str, fn(&mut Style)) = [
            ("**", (|style| style.bold = true) as fn(&mut Style)),
            ("__", |style| style.italic = true),
            ("~~", |style| style.strikethrough = true),
        ]
        .into_iter()
        .find(|(marker, _)| before.ends_with(marker))?;
        let (marker, apply) = format;
        let end = caret - marker.len();
        let (start, _) = before[line..end].rmatch_indices(marker).find(|(at, _)| {
            let start = line + at;
            is_content(&before[start + marker.len()..end]) && self.can_open(start, line)
        })?;
        let start = line + start;
        (!self.is_code(end)).then(|| {
            let content = self.restyled(start + marker.len()..end, |style| {
                apply(style);
                style.closed = true;
            });
            (start..caret, content)
        })
    }

    fn code_block(&self, before: &str) -> Option<(Range<usize>, RichText)> {
        let end = before.len() - 3;
        let start = before[..end].rfind("```")?;
        let content = &before[start + 3..end];
        let content = content.strip_prefix('\n').unwrap_or(content);
        let content = content.strip_suffix('\n').unwrap_or(content);
        let valid = !content.trim().is_empty() && !content.starts_with('`');
        (valid && !content.ends_with('`')).then(|| (start..before.len(), code(content)))
    }

    fn inline_code(
        &self,
        before: &str,
        line: usize,
        more: bool,
    ) -> Option<(Range<usize>, RichText)> {
        let end = before.len() - 1;
        let start = line + before[line..end].rfind('`')?;
        let content = &before[start + 1..end];
        let valid = !more && is_content(content) && self.can_open(start, line);
        valid.then(|| (start..before.len(), code(content)))
    }

    fn markdown_link(&self, before: &str, line: usize) -> Option<(Range<usize>, RichText)> {
        let end = before.len() - 1;
        let middle = line + before[line..end].rfind("](")?;
        let start = line + before[line..middle].rfind('[')?;
        let link = web_address(&before[middle + 2..end])?;
        let valid = is_content(&before[start + 1..middle]) && self.can_open(start, line);
        valid.then(|| {
            let label = self.restyled(start + 1..middle, |style| style.link = Some(link.clone()));
            (start..before.len(), label)
        })
    }

    /// Whether Markdown can start here: not inside a word, nor in code that may still be open.
    fn can_open(&self, at: usize, line: usize) -> bool {
        let before = &self.text[..at];
        !before.ends_with(char::is_alphanumeric)
            && before.matches("```").count().is_multiple_of(2)
            && before[line..].matches('`').count().is_multiple_of(2)
            && !self.is_code(at)
    }

    fn is_code(&self, at: usize) -> bool {
        let mut spans = self.spans.iter();
        spans.any(|span| span.style.code && (span.start..span.end).contains(&at))
    }

    /// A copy of a part of the text, with its style changed.
    fn restyled(&self, range: Range<usize>, change: impl Fn(&mut Style)) -> Self {
        let styled: Vec<(char, Style)> = self.text[range.clone()]
            .char_indices()
            .map(|(at, char)| {
                let at = range.start + at;
                let span = self.spans.iter().find(|s| (s.start..s.end).contains(&at));
                let mut style = span.map_or_else(Style::default, |span| span.style.clone());
                change(&mut style);
                (char, style)
            })
            .collect();
        Self::from_chars(styled.iter().map(|(char, style)| (*char, style)))
    }

    /// Whether all of the range already has what this transform gives it.
    pub fn has(&self, range: Range<usize>, transform: Transform) -> bool {
        let is_set: fn(&Style) -> bool = match transform {
            Transform::Bold => |style| style.bold,
            Transform::Italic => |style| style.italic,
            Transform::Underline => |style| style.underline,
            Transform::Strikethrough => |style| style.strikethrough,
            Transform::Code => |style| style.code,
            Transform::Bullets | Transform::Numbers => {
                let bullets = transform == Transform::Bullets;
                let mut lines = self.lines(range).into_iter().peekable();
                return lines.peek().is_some()
                    && lines.all(|line| {
                        list_item(&self.text[line]).is_some_and(|(marker, _)| {
                            matches!(marker, Marker::Bullet(_)) == bullets
                        })
                    });
            }
            _ => return false,
        };
        let mut chars = self.text[range.clone()]
            .char_indices()
            .filter(|(_, char)| !char.is_whitespace())
            .map(|(at, _)| range.start + at)
            .peekable();
        chars.peek().is_some()
            && chars.all(|at| {
                let mut spans = self.spans.iter();
                spans.any(|span| (span.start..span.end).contains(&at) && is_set(&span.style))
            })
    }

    /// Changes a highlighted part. Formatting that all of it has is taken away. Returns None if
    /// nothing changes.
    pub fn transform(&self, range: Range<usize>, transform: Transform) -> Option<Change> {
        let on = !self.has(range.clone(), transform);
        let new = match transform {
            Transform::Bullets | Transform::Numbers => return self.list(range, transform, on),
            Transform::Uppercase => {
                self.recased(range.clone(), |_, char| char.to_uppercase().collect())
            }
            Transform::Lowercase => {
                self.recased(range.clone(), |_, char| char.to_lowercase().collect())
            }
            Transform::Capitalize => self.recased(range.clone(), |before, char| {
                let starts = before.is_none_or(|before| {
                    before.is_whitespace()
                        || before == '“'
                        || (before.is_ascii_punctuation() && before != '\'')
                });
                if starts {
                    char.to_uppercase().collect()
                } else {
                    char.to_lowercase().collect()
                }
            }),
            _ => self.restyled(range.clone(), |style| {
                match transform {
                    Transform::Bold => style.bold = on,
                    Transform::Italic => style.italic = on,
                    Transform::Underline => style.underline = on,
                    Transform::Strikethrough => style.strikethrough = on,
                    Transform::Code => style.code = on,
                    _ => {
                        *style = Style {
                            link: style.link.take(),
                            ..Style::default()
                        }
                    }
                }
                // Like Markdown, it ends where it was made to end.
                style.closed = false;
                style.closed = *style != Style::default();
            }),
        };
        if new == self.restyled(range.clone(), |_| ()) {
            return None;
        }
        let selection = range.start..range.start + new.text.len();
        Some(Change {
            range,
            new,
            selection,
        })
    }

    /// Changes the letters of a part, given the one before each.
    fn recased(
        &self,
        range: Range<usize>,
        change: impl Fn(Option<char>, char) -> String,
    ) -> RichText {
        let old = self.restyled(range.clone(), |_| ());
        let none = Style::default();
        let mut before = self.text[..range.start].chars().next_back();
        let mut chars = Vec::new();
        for (at, char) in old.text.char_indices() {
            let span = old.spans.iter().find(|s| (s.start..s.end).contains(&at));
            let style = span.map_or(&none, |span| &span.style);
            chars.extend(change(before, char).chars().map(|char| (char, style)));
            before = Some(char);
        }
        Self::from_chars(chars.into_iter())
    }

    /// The lines a range touches, without the blank ones.
    fn lines(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let mut start = self.text[..range.start].rfind('\n').map_or(0, |at| at + 1);
        let mut lines = Vec::new();
        for line in self.text[start..].split('\n') {
            let end = start + line.len();
            if start > range.start && start >= range.end {
                break;
            }
            if !line.trim().is_empty() {
                lines.push(start..end);
            }
            start = end + 1;
        }
        lines
    }

    /// Makes list items of the lines a range touches, or plain lines again.
    fn list(&self, range: Range<usize>, transform: Transform, on: bool) -> Option<Change> {
        let mut marker = match transform {
            Transform::Bullets => Marker::Bullet('•'),
            _ => Marker::Number(1, '.'),
        };
        let mut edits = Vec::new();
        for line in self.lines(range) {
            let text = &self.text[line.clone()];
            let indent = text.len() - text.trim_start().len();
            let old = list_item(text).map_or(indent..indent, |(_, old)| old);
            let new = if on { marker.text() } else { String::new() };
            edits.push((line.start + old.start..line.start + old.end, new));
            marker = marker.next();
        }
        let end = self.lines_end(edits.last()?.0.end);
        let mut change = self.edited(edits, end)?;
        change.selection = change.range.start..change.range.start + change.new.text.len();
        Some(change)
    }

    fn lines_end(&self, at: usize) -> usize {
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |n| at + n)
    }

    /// Makes several edits, which are in order, and covers the text from the first one to `end`.
    fn edited(&self, edits: Vec<(Range<usize>, String)>, end: usize) -> Option<Change> {
        let start = edits.first()?.0.start;
        let rest = self.text.len() - end;
        let mut new = self.clone();
        for (range, text) in edits.into_iter().rev() {
            new.insert(range, &Self::plain(&text));
        }
        let new_end = new.text.len() - rest;
        Some(Change {
            range: start..end,
            new: new.restyled(start..new_end, |_| ()),
            selection: new_end..new_end,
        })
    }

    /// Carries on a list while it is typed: "- " at the start of a line becomes a bullet, a new
    /// line gets the next marker, and a new line after an empty item ends the list.
    pub fn list_before(&self, caret: usize) -> Option<Change> {
        let before = self.text.get(..caret)?;
        let start_of = |end: usize| before[..end].rfind('\n').map_or(0, |at| at + 1);
        if before.ends_with(' ') {
            let start = start_of(caret);
            let (marker, range) = list_item(&before[start..])?;
            let typed = matches!(marker, Marker::Bullet('-' | '*')) && start + range.end == caret;
            let old = start + range.start..caret;
            return (typed && !self.is_code(old.start))
                .then(|| self.edited(vec![(old, Marker::Bullet('•').text())], caret))
                .flatten();
        }
        let line_end = before.strip_suffix('\n')?.len();
        let start = start_of(line_end);
        let line = &before[start..line_end];
        let (marker, range) = list_item(line)?;
        if self.is_code(start + range.start) {
            return None;
        }
        let after = self.lines_end(caret);
        if line[range.end..].trim().is_empty() && self.text[caret..after].trim().is_empty() {
            return self.edited(vec![(start..caret, String::new())], caret);
        }
        let indent = &line[..range.start];
        let mut marker = marker.next();
        let new = format!("{indent}{}", marker.text());
        let selection = caret + new.len();
        let mut edits = vec![(caret..caret, new)];
        let (mut end, mut next) = (caret, after + 1);
        // The items below move up by one.
        while let Marker::Number(..) = marker
            && let Some(rest) = self.text.get(next..)
        {
            let line = rest.split('\n').next().unwrap_or_default();
            let Some((Marker::Number(..), old)) = list_item(line) else {
                break;
            };
            if line[..old.start] != *indent {
                break;
            }
            marker = marker.next();
            end = next + old.end;
            edits.push((next + old.start..end, marker.text()));
            next += line.len() + 1;
        }
        let mut change = self.edited(edits, end)?;
        change.selection = selection..selection;
        Some(change)
    }

    /// Drops list items without a text from the end.
    pub fn without_empty_items(mut self) -> Self {
        loop {
            let end = self.text.trim_end_matches('\n').len();
            let start = self.text[..end].rfind('\n').map_or(0, |at| at + 1);
            let line = &self.text[start..end];
            match list_item(line) {
                Some((_, range)) if line[range.end..].trim().is_empty() => {
                    self.insert(start.saturating_sub(1)..self.text.len(), &Self::default());
                }
                _ => return self,
            }
        }
    }

    /// The link at this byte of the text.
    pub fn link_at(&self, at: usize) -> Option<&str> {
        let mut spans = self.spans.iter();
        let span = spans.find(|span| (span.start..span.end).contains(&at))?;
        span.style.link.as_deref()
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

fn is_content(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(char::is_whitespace)
        && !text.ends_with(char::is_whitespace)
}

fn code(text: &str) -> RichText {
    let style = Style {
        code: true,
        closed: true,
        ..Style::default()
    };
    RichText::from_chars(text.chars().map(|char| (char, &style)))
}

/// Whether a link is safe to open: it leads to a web page or a mail, not to a file or an app.
pub fn is_web_link(link: &str) -> bool {
    ["https://", "http://", "mailto:"].iter().any(|scheme| {
        link.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// The address typed in a Markdown link. The scheme may be left out, as in `example.com`.
fn web_address(typed: &str) -> Option<String> {
    let balanced = typed.matches('(').count() == typed.matches(')').count();
    if !balanced || typed.contains(char::is_whitespace) {
        return None;
    }
    if is_web_link(typed) {
        return Some(typed.to_owned());
    }
    let host = typed.split(['/', '?', '#']).next()?;
    let (name, domain) = host.rsplit_once('.')?;
    (!name.is_empty() && !domain.is_empty() && !typed.contains("://"))
        .then(|| format!("https://{typed}"))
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
    fn transforming_a_part() {
        use Transform::*;
        // `[` and `]` surround what is highlighted, before and after.
        for (before, transform, after) in [
            ("a [b] c", Bold, "a [*b*] c"),
            ("a *[b]* c", Bold, "a [b] c"),
            ("a [*b* c]", Bold, "a [*b c*]"),
            ("*a [b] c*", Clear, "*a *[b]* c*"),
            ("[*straße* đậm]", Uppercase, "[*STRASSE* ĐẬM]"),
            ("[ĐẬM]", Lowercase, "[đậm]"),
            ("[don't STOP me-now]", Capitalize, "[Don't Stop Me-Now]"),
            ("a[bc de]", Capitalize, "a[bc De]"),
            ("x\na[b\n\n  c]d\ny", Bullets, "x\n[• ab\n\n  • cd]\ny"),
            ("[• a\n- *b*]", Numbers, "[1. a\n2. *b*]"),
            ("[1. a\n2. b]", Numbers, "[a\nb]"),
            ("[a\n]b", Bullets, "[• a]\nb"),
        ] {
            let part = |marked: &str| {
                let plain = marked.replace('*', "");
                let start = plain.find('[').unwrap();
                let range = start..plain.find(']').unwrap() - 1;
                (rich(&marked.replace(['[', ']'], "")), range)
            };
            let (mut text, range) = part(before);
            let change = text.transform(range, transform).unwrap();
            text.insert(change.range, &change.new);
            // How the text goes on when it is typed is not visible here.
            let all = 0..text.text.len();
            let text = text.restyled(all, |style| style.closed = false);
            assert_eq!((text, change.selection), part(after), "{before}");
        }
        assert_eq!(rich("A").transform(0..1, Uppercase), None);
        assert_eq!(rich("a").transform(0..1, Clear), None);
        assert_eq!(rich("\n \n").transform(0..3, Bullets), None);
        assert!(rich("*a* *b*").has(0..3, Bold));
        assert!(!rich("*a* b").has(0..3, Bold));
    }

    #[test]
    fn typing_lists() {
        // `|` is the caret.
        for (before, after) in [
            ("- |", Some("• |")),
            ("a\n  * |b", Some("a\n  • |b")),
            ("a - |", None),
            ("1. |", None),
            ("• a\n|", Some("• a\n• |")),
            ("  - a\n|b", Some("  - a\n  - |b")),
            ("1. a\n|", Some("1. a\n2. |")),
            ("9) a\n|b\n10) *c*\nd", Some("9) a\n10) |b\n11) *c*\nd")),
            ("• a\n• \n|", Some("• a\n|")),
            ("2. \n|\nb", Some("|\nb")),
            ("• \n|a", Some("• \n• |a")),
            ("a\n|", None),
            ("\n|• a", None),
            ("2026 a\n|", None),
            ("", None),
        ] {
            let caret = |marked: &str| marked.replace('*', "").find('|').unwrap_or(0);
            // The star that is typed as a bullet is not the mark of bold text.
            let star = before.contains("* |");
            let (mut text, at) = if star {
                let plain = before.replace('|', "");
                (RichText::plain(&plain), before.find('|').unwrap())
            } else {
                (rich(&before.replace('|', "")), caret(before))
            };
            let change = text.list_before(at);
            assert_eq!(change.is_some(), after.is_some(), "{before:?}");
            if let (Some(change), Some(after)) = (change, after) {
                text.insert(change.range, &change.new);
                let expected = (rich(&after.replace('|', "")), caret(after));
                assert_eq!((text, change.selection.start), expected, "{before:?}");
            }
        }
        for (text, kept) in [("• a\n• ", "• a"), ("1. ", ""), ("a\n• b", "a\n• b")] {
            assert_eq!(rich(text).without_empty_items().text, kept);
        }
    }

    /// Types a text one character at a time, as the editor does.
    fn typed(keys: &str) -> RichText {
        let mut rich = RichText::default();
        for char in keys.chars() {
            rich.edit(format!("{}{char}", rich.text));
            if let Some((range, new)) = rich.markdown_before(rich.text.len()) {
                rich.insert(range, &new);
            }
        }
        rich
    }

    #[test]
    fn typing_markdown() {
        // The formatted part comes with its style: b, i, s, c (code) or the link.
        for (keys, text, formatted) in [
            ("a **đậm** b", "a đậm b", vec![("đậm", "b")]),
            ("__i__", "i", vec![("i", "i")]),
            ("~~s~~.", "s.", vec![("s", "s")]),
            ("`x = 1` y", "x = 1 y", vec![("x = 1", "c")]),
            ("**a __b__**", "a b", vec![("a ", "b"), ("b", "bi")]),
            ("`__init__`", "__init__", vec![("__init__", "c")]),
            (
                "```\na\n__b__\n``` c",
                "a\n__b__ c",
                vec![("a\n__b__", "c")],
            ),
            ("[x](a.vn) y", "x y", vec![("x", "https://a.vn")]),
            ("[x](http://a/(b))", "x", vec![("x", "http://a/(b)")]),
            ("**a** **b**", "a b", vec![("a", "b"), ("b", "b")]),
            // Not Markdown.
            ("** a **", "** a **", vec![]),
            ("****", "****", vec![]),
            ("**a\nb**", "**a\nb**", vec![]),
            ("2**3**4", "2**3**4", vec![]),
            ("``````", "``````", vec![]),
            ("f[i](x)", "f[i](x)", vec![]),
            ("[x](file:///a.b)", "[x](file:///a.b)", vec![]),
        ] {
            let rich = typed(keys);
            let found: Vec<_> = rich
                .spans
                .iter()
                .map(|span| {
                    let style = &span.style;
                    let flags = [
                        (style.bold, "b"),
                        (style.italic, "i"),
                        (style.strikethrough, "s"),
                        (style.code, "c"),
                    ];
                    let mut name: String = flags.iter().filter(|f| f.0).map(|f| f.1).collect();
                    name.push_str(style.link.as_deref().unwrap_or_default());
                    (&rich.text[span.start..span.end], name)
                })
                .collect();
            let formatted: Vec<_> = formatted
                .into_iter()
                .map(|(text, name)| (text, name.to_owned()))
                .collect();
            assert_eq!((rich.text.as_str(), found), (text, formatted), "{keys}");
        }
    }

    #[test]
    fn markdown_in_the_middle_of_a_text() {
        let mut rich = RichText::plain("é **a** b");
        let (range, new) = rich.markdown_before("é **a**".len()).unwrap();
        rich.insert(range, &new);
        assert_eq!(rich.text, "é a b");
        assert_eq!((rich.spans[0].start, rich.spans[0].end), (3, 4));
        assert!(rich.markdown_before(rich.text.len()).is_none());
        assert!(rich.markdown_before(1).is_none(), "inside a character");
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
