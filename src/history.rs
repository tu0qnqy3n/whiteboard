//! The states of a text during one edit. The editor has its own undo, but it knows only the
//! letters: this brings back the formatting that goes with them, and has the steps that change
//! only the formatting.

use crate::richtext::RichText;

const LIMIT: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Undo,
    Redo,
}

struct State {
    text: RichText,
    /// Only the formatting differs from the state before, so the editor has no step for it.
    restyled: bool,
    /// An input method is still changing it. The editor undoes the whole word at once.
    open: bool,
}

#[derive(Default)]
pub struct History {
    states: Vec<State>,
    now: usize,
}

impl History {
    pub fn start(&mut self, text: RichText) {
        self.states.clear();
        self.now = 0;
        self.push(text, false, false);
    }

    /// The editor changed the text.
    pub fn record(&mut self, text: RichText, composing: bool) {
        match self.states.get_mut(self.now) {
            Some(state) if state.open => {
                state.text = text;
                state.open = composing;
            }
            Some(state) if state.text == text => {}
            _ => self.push(text, false, composing),
        }
        if !composing {
            self.close();
        }
    }

    /// The input method is done with its word.
    pub fn close(&mut self) {
        let Some(state) = self.states.get_mut(self.now) else {
            return;
        };
        state.open = false;
        // A canceled word is not a step in the editor either.
        if self.now > 0
            && !self.states[self.now].restyled
            && self.states[self.now].text.text == self.states[self.now - 1].text.text
        {
            self.states.truncate(self.now);
            self.now -= 1;
        }
    }

    pub fn record_restyled(&mut self, text: RichText) {
        self.push(text, true, false);
    }

    fn push(&mut self, text: RichText, restyled: bool, open: bool) {
        self.states.truncate(self.now + 1);
        self.states.push(State {
            text,
            restyled,
            open,
        });
        if self.states.len() > LIMIT {
            self.states.remove(0);
        }
        self.now = self.states.len() - 1;
    }

    /// Follows the editor to the text its undo or redo gave. One step of the editor can be many
    /// states here, as it joins the letters typed in a row.
    pub fn follow(&mut self, step: Step, text: &str) -> Option<RichText> {
        let found = match step {
            Step::Undo => self
                .states
                .iter()
                .take(self.now)
                .rposition(|state| state.text.text == text),
            Step::Redo => self
                .states
                .iter()
                .skip(self.now + 1)
                .position(|state| state.text.text == text)
                .map(|at| self.now + 1 + at),
        }?;
        self.now = found;
        Some(self.states[found].text.clone())
    }

    /// Undoes or redoes a change of only the formatting, if that is the next step.
    pub fn restyle(&mut self, step: Step) -> Option<RichText> {
        self.now = match step {
            Step::Undo if self.states.get(self.now)?.restyled => self.now.checked_sub(1)?,
            Step::Redo if self.states.get(self.now + 1)?.restyled => self.now + 1,
            _ => return None,
        };
        Some(self.states[self.now].text.clone())
    }

    /// The last change was one of only the formatting. The editor may still have an older step to
    /// redo, which no longer fits.
    pub fn ends_restyled(&self) -> bool {
        self.now + 1 == self.states.len() && self.states.last().is_some_and(|state| state.restyled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::richtext::Transform;

    fn bold(text: &str) -> RichText {
        let mut bold = RichText::plain(text);
        let change = bold.transform(0..1, Transform::Bold).unwrap();
        bold.insert(change.range, &change.new);
        bold
    }

    #[test]
    fn steps_keep_their_order() {
        let mut history = History::default();
        history.start(RichText::plain("a"));
        history.record_restyled(bold("a"));
        for text in ["ab", "abc", "ab", "a"] {
            history.record(bold(text), false);
        }
        // The text is as it was after the restyling, but that is not the last step.
        assert_eq!(history.restyle(Step::Undo), None);
        assert_eq!(history.follow(Step::Undo, "abc"), Some(bold("abc")));
        assert_eq!(history.follow(Step::Undo, "a"), Some(bold("a")));
        assert_eq!(history.restyle(Step::Undo), Some(RichText::plain("a")));
        assert_eq!(history.restyle(Step::Undo), None);
        assert_eq!(history.restyle(Step::Redo), Some(bold("a")));
        assert_eq!(history.restyle(Step::Redo), None);
        assert_eq!(history.follow(Step::Redo, "abc"), Some(bold("abc")));
        // A new change drops what could be redone.
        history.record(bold("abcd"), false);
        assert_eq!(history.follow(Step::Redo, "a"), None);
    }

    #[test]
    fn an_input_method_word_is_one_state() {
        let mut history = History::default();
        history.start(RichText::plain("a"));
        history.record_restyled(bold("a"));
        history.record(bold("a v"), true);
        history.record(bold("a vi"), true);
        history.record(bold("a vị"), false);
        assert_eq!(history.states.len(), 3);
        // This one is canceled.
        history.record(bold("a vị t"), true);
        history.record(bold("a vị"), false);
        assert_eq!(history.states.len(), 3);
        assert_eq!(history.follow(Step::Undo, "a"), Some(bold("a")));
        assert_eq!(history.restyle(Step::Undo), Some(RichText::plain("a")));
    }
}
