//! Three-way merge of a text. Its rules are those of the merge tool of IntelliJ IDEA.

use std::{
    hash::Hash,
    ops::Range,
    time::{Duration, Instant},
};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

/// Past it, differences are coarser but still right.
const PATIENCE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

impl Side {
    pub fn other(self) -> Self {
        match self {
            Self::Ours => Self::Theirs,
            Self::Theirs => Self::Ours,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Ours,
    Result,
    Theirs,
}

impl From<Side> for Pane {
    fn from(side: Side) -> Self {
        match side {
            Side::Ours => Self::Ours,
            Side::Theirs => Self::Theirs,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Added,
    Modified,
    Deleted,
    /// Both sides changed the same lines differently.
    Conflict,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub kind: Kind,
    base: Range<usize>,
    lines: [Range<usize>; 2],
    changed: [bool; 2],
    /// The two sides of a conflict put together, when they changed different words.
    combined: Option<Vec<String>>,
}

impl Change {
    pub fn is_changed_by(&self, side: Side) -> bool {
        self.changed[side as usize]
    }
}

/// What was decided about a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// Its lines in the result.
    lines: Range<usize>,
    resolved: [bool; 2],
    /// One side of the conflict is in the result: the other one goes below it.
    has_one: bool,
}

/// Lines of the result to replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub lines: Range<usize>,
    pub new: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Merge {
    base: Vec<String>,
    sides: [Vec<String>; 2],
    result: Vec<String>,
    changes: Vec<Change>,
    states: Vec<State>,
}

fn split(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_owned).collect()
}

impl Merge {
    /// The result starts as the base, before any change.
    pub fn new(base: &str, ours: &str, theirs: &str) -> Self {
        let (base, ours, theirs) = (split(base), split(ours), split(theirs));
        let changes: Vec<Change> = blocks(&base, &ours, &theirs)
            .into_iter()
            .map(|[in_base, in_ours, in_theirs]| {
                let (old, mine, other) = (
                    &base[in_base.clone()],
                    &ours[in_ours.clone()],
                    &theirs[in_theirs.clone()],
                );
                let changed = [mine != old, other != old];
                let new = if changed[0] { mine } else { other };
                let kind = if changed == [true, true] && mine != other {
                    Kind::Conflict
                } else if old.is_empty() {
                    Kind::Added
                } else if new.is_empty() {
                    Kind::Deleted
                } else {
                    Kind::Modified
                };
                let can_combine = kind == Kind::Conflict && !mine.is_empty() && !other.is_empty();
                let combined = can_combine
                    .then(|| combine(&old.join("\n"), &mine.join("\n"), &other.join("\n")))
                    .flatten()
                    .map(|text| split(&text));
                Change {
                    kind,
                    base: in_base,
                    lines: [in_ours, in_theirs],
                    changed,
                    combined,
                }
            })
            .collect();
        let states = changes
            .iter()
            .map(|change| State {
                lines: change.base.clone(),
                resolved: [false; 2],
                has_one: false,
            })
            .collect();
        Self {
            result: base.clone(),
            base,
            sides: [ours, theirs],
            changes,
            states,
        }
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn text(&self, pane: Pane) -> String {
        self.all_lines(pane).join("\n")
    }

    fn all_lines(&self, pane: Pane) -> &[String] {
        match pane {
            Pane::Ours => &self.sides[0],
            Pane::Result => &self.result,
            Pane::Theirs => &self.sides[1],
        }
    }

    /// The lines of a change in a pane.
    pub fn lines(&self, ix: usize, pane: Pane) -> Range<usize> {
        match pane {
            Pane::Ours => self.changes[ix].lines[0].clone(),
            Pane::Result => self.states[ix].lines.clone(),
            Pane::Theirs => self.changes[ix].lines[1].clone(),
        }
    }

    pub fn is_resolved(&self, ix: usize) -> bool {
        self.states[ix].resolved == [true; 2]
    }

    /// Whether there is nothing left to decide about what one side did.
    pub fn is_side_resolved(&self, ix: usize, side: Side) -> bool {
        self.states[ix].resolved[side as usize] || !self.changes[ix].is_changed_by(side)
    }

    /// Whether accepting the other side adds it below the one already there.
    pub fn has_one_side(&self, ix: usize) -> bool {
        self.states[ix].has_one && !self.is_resolved(ix)
    }

    /// Whether the result still has the lines of the base there.
    fn is_untouched(&self, ix: usize) -> bool {
        self.result.get(self.states[ix].lines.clone())
            == Some(&self.base[self.changes[ix].base.clone()])
    }

    /// Changes and conflicts left.
    pub fn left(&self) -> (usize, usize) {
        let left = (0..self.changes.len()).filter(|ix| !self.is_resolved(*ix));
        let (conflicts, changes): (Vec<_>, Vec<_>) =
            left.partition(|ix| self.changes[*ix].kind == Kind::Conflict);
        (changes.len(), conflicts.len())
    }

    fn replace(&mut self, ix: usize, lines: Range<usize>, new: Vec<String>) -> Option<Edit> {
        let state = &mut self.states[ix];
        let old = lines.len();
        state.lines.end = state.lines.end + new.len() - old;
        for later in &mut self.states[ix + 1..] {
            later.lines = later.lines.start + new.len() - old..later.lines.end + new.len() - old;
        }
        if self.result[lines.clone()] == new {
            return None;
        }
        self.result.splice(lines.clone(), new.iter().cloned());
        Some(Edit { lines, new })
    }

    /// Takes what one side did. The second side of a conflict goes below the first one.
    pub fn accept(&mut self, ix: usize, side: Side) -> Option<Edit> {
        let (change, state) = (&self.changes[ix], &mut self.states[ix]);
        if state.resolved[side as usize] {
            return None;
        }
        if !change.is_changed_by(side) {
            state.resolved = [true; 2];
            return None;
        }
        let new = self.sides[side as usize][change.lines[side as usize].clone()].to_vec();
        let mut lines = state.lines.clone();
        state.resolved[side as usize] = true;
        if change.kind != Kind::Conflict || change.lines[side.other() as usize].is_empty() {
            state.resolved = [true; 2];
        } else if state.has_one {
            lines.start = lines.end;
        } else {
            state.has_one = true;
        }
        self.replace(ix, lines, new)
    }

    /// Takes one side and gives up the other one.
    pub fn accept_only(&mut self, ix: usize, side: Side) -> Option<Edit> {
        let lines = self.states[ix].lines.clone();
        let new = self.sides[side as usize][self.changes[ix].lines[side as usize].clone()].to_vec();
        self.states[ix].resolved = [true; 2];
        self.states[ix].has_one = false;
        self.replace(ix, lines, new)
    }

    /// Gives up what one side did. The result does not change.
    pub fn ignore(&mut self, ix: usize, side: Side) {
        let state = &mut self.states[ix];
        if self.changes[ix].kind == Kind::Conflict {
            state.resolved[side as usize] = true;
        } else {
            state.resolved = [true; 2];
        }
    }

    /// Goes back to the base for a change, to decide again.
    pub fn revert(&mut self, ix: usize) -> Option<Edit> {
        let base = self.base[self.changes[ix].base.clone()].to_vec();
        let lines = self.states[ix].lines.clone();
        self.states[ix].resolved = [false; 2];
        self.states[ix].has_one = false;
        self.replace(ix, lines, base)
    }

    fn can_apply(&self, ix: usize, side: Option<Side>) -> bool {
        let change = &self.changes[ix];
        change.kind != Kind::Conflict
            && !self.is_resolved(ix)
            && side.is_none_or(|side| change.is_changed_by(side))
            && self.is_untouched(ix)
    }

    /// Whether `apply_all` has something to do.
    pub fn can_apply_all(&self, side: Option<Side>) -> bool {
        (0..self.changes.len()).any(|ix| self.can_apply(ix, side))
    }

    /// Takes every change without a conflict, of one side or of both.
    /// Edits are to be made in this order.
    pub fn apply_all(&mut self, side: Option<Side>) -> Vec<Edit> {
        let mut edits = Vec::new();
        for ix in 0..self.changes.len() {
            if self.can_apply(ix, side) {
                let ours = self.changes[ix].is_changed_by(Side::Ours);
                let side = side.unwrap_or(if ours { Side::Ours } else { Side::Theirs });
                edits.extend(self.accept(ix, side));
            }
        }
        edits
    }

    /// Whether the two sides of a conflict changed different words.
    pub fn can_combine(&self, ix: usize) -> bool {
        self.changes[ix].combined.is_some()
            && self.states[ix].resolved == [false; 2]
            && self.is_untouched(ix)
    }

    pub fn can_combine_all(&self) -> bool {
        (0..self.changes.len()).any(|ix| self.can_combine(ix))
    }

    /// Takes the words changed by both sides of a conflict.
    pub fn combine(&mut self, ix: usize) -> Option<Edit> {
        if !self.can_combine(ix) {
            return None;
        }
        let new = self.changes[ix].combined.clone()?;
        let lines = self.states[ix].lines.clone();
        self.states[ix].resolved = [true; 2];
        self.replace(ix, lines, new)
    }

    pub fn combine_all(&mut self) -> Vec<Edit> {
        (0..self.changes.len())
            .filter_map(|ix| self.combine(ix))
            .collect()
    }

    /// Follows an edit of the result made by the user, from positions as (line, column).
    /// `set_result` has to be called after the last one.
    pub fn edited(&mut self, start: (usize, usize), old: (usize, usize), new: (usize, usize)) {
        // Whole lines added, replaced or removed leave the line after them alone.
        let is_whole = start.1 == 0 && old.1 == 0 && new.1 == 0 && old.0 > start.0;
        let (first, last) = (start.0, if is_whole { old.0 } else { old.0 + 1 });
        let new_last = last + new.0 - old.0;
        for (change, state) in self.changes.iter().zip(&mut self.states) {
            let lines = &mut state.lines;
            let had_lines = lines.start < lines.end;
            if lines.end <= first {
                continue;
            }
            if lines.start >= last {
                lines.start = lines.start - last + new_last;
                lines.end = lines.end - last + new_last;
            } else if lines.start <= first && lines.end >= last {
                lines.end = lines.end - last + new_last;
            } else if lines.start < first {
                lines.end = first;
            } else if lines.end > last {
                *lines = new_last..lines.end - last + new_last;
            } else {
                *lines = lines.start.min(new_last)..lines.end.min(new_last);
            }
            // Deleted by hand.
            if change.kind == Kind::Deleted && had_lines && lines.start >= lines.end {
                state.resolved = [true; 2];
            }
        }
    }

    pub fn set_result(&mut self, text: &str) {
        self.result = split(text);
        let last = self.result.len();
        for state in &mut self.states {
            state.lines = state.lines.start.min(last)..state.lines.end.min(last);
        }
    }

    pub fn states(&self) -> &[State] {
        &self.states
    }

    /// Goes back to earlier decisions, along with the text they were made on.
    pub fn restore(&mut self, states: &[State], text: &str) {
        self.states = states.to_vec();
        self.set_result(text);
    }

    /// The place in a pane that faces a line of another one, for them to scroll together.
    pub fn facing(&self, line: f64, from: Pane, to: Pane) -> f64 {
        let (mut from_end, mut to_end) = (0, 0);
        for ix in 0..self.changes.len() {
            let (here, there) = (self.lines(ix, from), self.lines(ix, to));
            if line < here.start as f64 {
                break;
            }
            if line < here.end as f64 {
                let share = (line - here.start as f64) / here.len() as f64;
                return there.start as f64 + share * there.len() as f64;
            }
            (from_end, to_end) = (here.end, there.end);
        }
        to_end as f64 + line - from_end as f64
    }

    /// Bytes of a pane that differ inside a change, to show them.
    /// The result only has some as long as it is the base.
    pub fn words(&self, ix: usize, pane: Pane) -> Vec<Range<usize>> {
        let change = &self.changes[ix];
        if matches!(change.kind, Kind::Added | Kind::Deleted) || self.is_resolved(ix) {
            return Vec::new();
        }
        let text = |pane| self.all_lines(pane)[self.lines(ix, pane)].join("\n");
        let base = self.base[change.base.clone()].join("\n");
        let sides = [Side::Ours, Side::Theirs];
        let found = match pane {
            Pane::Result if !self.is_untouched(ix) => return Vec::new(),
            Pane::Result => {
                let changed = sides.into_iter().filter(|side| change.is_changed_by(*side));
                let words = changed.flat_map(|side| differences(&base, &text(side.into())).0);
                union(words.collect())
            }
            side => differences(&base, &text(side)).1,
        };
        let lines = self.all_lines(pane);
        let start: usize = lines[..self.lines(ix, pane).start]
            .iter()
            .map(|line| line.len() + 1)
            .sum();
        found
            .into_iter()
            .map(|range| range.start + start..range.end + start)
            .collect()
    }
}

fn union(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn diff<T: Hash + Eq + Ord>(old: &[T], new: &[T]) -> Vec<DiffOp> {
    let deadline = Some(Instant::now() + PATIENCE);
    capture_diff_slices_deadline(Algorithm::Patience, old, new, deadline)
}

/// What is not the same in the three texts, in the order base, ours and theirs.
/// Changes of the two sides that touch each other are in one block.
fn blocks<T: Hash + Eq + Ord>(base: &[T], ours: &[T], theirs: &[T]) -> Vec<[Range<usize>; 3]> {
    let same = |new: &[T]| -> Vec<(usize, usize, usize)> {
        diff(base, new)
            .into_iter()
            .filter_map(|op| match op {
                DiffOp::Equal {
                    old_index,
                    new_index,
                    len,
                } => Some((old_index, new_index, len)),
                _ => None,
            })
            .collect()
    };
    let (left, right) = (same(ours), same(theirs));
    let mut blocks = Vec::new();
    let mut at = [0; 3];
    let mut push = |from: [usize; 3], to: [usize; 3]| {
        if from != to {
            blocks.push([from[0]..to[0], from[1]..to[1], from[2]..to[2]]);
        }
    };
    let (mut i, mut j) = (0, 0);
    while let (Some(l), Some(r)) = (left.get(i), right.get(j)) {
        let (start, end) = (l.0.max(r.0), (l.0 + l.2).min(r.0 + r.2));
        if start < end {
            let next = [start, l.1 + start - l.0, r.1 + start - r.0];
            push(at, next);
            at = next.map(|line| line + end - start);
        }
        if l.0 + l.2 <= r.0 + r.2 {
            i += 1;
        } else {
            j += 1;
        }
    }
    push(at, [base.len(), ours.len(), theirs.len()]);
    blocks
}

/// Cuts a text into words, spaces and other characters. Numbers, versions, identifiers such as
/// `minecraft:stone` and paths are one word: half of one with half of another makes no sense.
fn words(text: &str) -> Vec<&str> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let mut end = first.len_utf8();
        if is_word(first) {
            let mut chars = rest.char_indices().skip(1).peekable();
            while let Some((at, c)) = chars.next() {
                let joins = matches!(c, '.' | ':' | '/' | '-' | '+')
                    && chars.peek().is_some_and(|(_, next)| is_word(*next));
                if !is_word(c) && !joins {
                    break;
                }
                end = at + c.len_utf8();
            }
        } else if first == ' ' || first == '\t' {
            end = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        }
        words.push(&rest[..end]);
        rest = &rest[end..];
    }
    words
}

/// Merges word by word, unless both sides changed the same place.
fn combine(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (base, ours, theirs) = (words(base), words(ours), words(theirs));
    let mut merged = String::new();
    let mut at = 0;
    for [in_base, in_ours, in_theirs] in blocks(&base, &ours, &theirs) {
        merged.extend(base[at..in_base.start].iter().copied());
        at = in_base.end;
        let (old, mine, other) = (&base[in_base], &ours[in_ours], &theirs[in_theirs]);
        let new = match () {
            () if other == old || mine == other => mine,
            () if mine == old => other,
            () => return None,
        };
        merged.extend(new.iter().copied());
    }
    merged.extend(base[at..].iter().copied());
    Some(merged)
}

/// Bytes that differ between two texts, word by word.
fn differences(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    fn starts(words: &[&str]) -> Vec<usize> {
        let mut at = 0;
        let mut starts = vec![0];
        starts.extend(words.iter().map(|word| {
            at += word.len();
            at
        }));
        starts
    }
    let (old, new) = (words(old), words(new));
    let (old_starts, new_starts) = (starts(&old), starts(&new));
    let mut found = (Vec::new(), Vec::new());
    for op in diff(&old, &new) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let bytes = |range: Range<usize>, starts: &[usize]| starts[range.start]..starts[range.end];
        let (before, after) = (
            bytes(op.old_range(), &old_starts),
            bytes(op.new_range(), &new_starts),
        );
        if !before.is_empty() {
            found.0.push(before);
        }
        if !after.is_empty() {
            found.1.push(after);
        }
    }
    (union(found.0), union(found.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\n";

    fn result(merge: &Merge) -> String {
        merge.text(Pane::Result)
    }

    /// The edits given to the editor have to lead to the same text.
    fn play(text: &str, edits: &[Edit]) -> String {
        let mut lines = split(text);
        for edit in edits {
            lines.splice(edit.lines.clone(), edit.new.iter().cloned());
        }
        lines.join("\n")
    }

    #[test]
    fn changes_are_sorted_by_kind() {
        let ours = "a = 9\nb = 2\nnew = 1\nc = 3\ne = 5\n";
        let theirs = "a = 8\nb = 2\nc = 3\nd = 4\ne = 6\n";
        let merge = Merge::new(BASE, ours, theirs);
        let kinds: Vec<_> = merge.changes().iter().map(|change| change.kind).collect();
        // What each side did to `d` and `e` touches, as for git.
        assert_eq!(kinds, [Kind::Conflict, Kind::Added, Kind::Conflict]);
        assert_eq!(merge.left(), (1, 2));

        let merge = Merge::new(BASE, "a = 1\nc = 3\nd = 4\ne = 5\n", BASE);
        assert_eq!(merge.changes()[0].kind, Kind::Deleted);
        assert!(merge.changes()[0].is_changed_by(Side::Ours));
        assert!(!merge.changes()[0].is_changed_by(Side::Theirs));
        assert_eq!(result(&merge), BASE);
        assert!(Merge::new(BASE, BASE, BASE).changes().is_empty());
    }

    #[test]
    fn changes_without_conflict_are_applied_together() {
        let ours = "a = 9\nb = 2\nc = 3\nd = 4\ne = 5\nf = 6\n";
        let theirs = "a = 1\nb = 2\nx = 0\ny = 0\nc = 3\ne = 5\nf = 6\n";
        let mut merge = Merge::new(BASE, ours, theirs);
        let mut only_ours = merge.clone();
        let edits = merge.apply_all(None);
        assert_eq!(
            result(&merge),
            "a = 9\nb = 2\nx = 0\ny = 0\nc = 3\ne = 5\nf = 6\n"
        );
        assert_eq!(play(BASE, &edits), result(&merge));
        assert_eq!(merge.left(), (0, 0));
        assert!(!merge.can_apply_all(None));

        // Both added the last line: it is taken from either side.
        only_ours.apply_all(Some(Side::Ours));
        assert_eq!(result(&only_ours), ours);
        assert_eq!(only_ours.left(), (2, 0));
        assert!(!only_ours.can_apply_all(Some(Side::Ours)));
    }

    #[test]
    fn a_conflict_takes_one_side_or_both() {
        let merge = Merge::new("a\nb\nc", "a\nours\nc", "a\ntheirs\nand more\nc");
        assert_eq!(merge.left(), (0, 1));

        let mut both = merge.clone();
        let first = both.accept(0, Side::Theirs).unwrap();
        assert!(both.has_one_side(0) && !both.is_resolved(0));
        assert_eq!(result(&both), "a\ntheirs\nand more\nc");
        let second = both.accept(0, Side::Ours).unwrap();
        assert_eq!(result(&both), "a\ntheirs\nand more\nours\nc");
        assert_eq!(play("a\nb\nc", &[first, second]), result(&both));
        assert!(both.is_resolved(0));
        assert_eq!(both.lines(0, Pane::Result), 1..4);
        both.revert(0);
        assert_eq!(result(&both), "a\nb\nc");
        assert_eq!(both.left(), (0, 1));

        let mut one = merge.clone();
        one.ignore(0, Side::Ours);
        assert!(!one.is_resolved(0));
        one.accept(0, Side::Theirs);
        assert_eq!(result(&one), "a\ntheirs\nand more\nc");
        assert!(one.is_resolved(0));

        let mut only = merge.clone();
        only.accept(0, Side::Ours);
        only.accept_only(0, Side::Theirs);
        assert_eq!(result(&only), "a\ntheirs\nand more\nc");

        let mut none = merge;
        none.ignore(0, Side::Ours);
        none.ignore(0, Side::Theirs);
        assert_eq!(result(&none), "a\nb\nc");
        assert!(none.is_resolved(0));
    }

    #[test]
    fn a_side_that_deleted_the_lines_leaves_nothing_to_add() {
        let mut merge = Merge::new("a\nb\nc", "a\nc", "a\nB\nc");
        assert_eq!(merge.changes()[0].kind, Kind::Conflict);
        assert!(!merge.can_combine(0));
        merge.accept(0, Side::Theirs);
        assert!(merge.is_resolved(0));
        merge.revert(0);
        merge.accept(0, Side::Ours);
        assert_eq!(result(&merge), "a\nc");
    }

    #[test]
    fn simple_conflicts_are_combined_by_words() {
        let combine = |base: &str, ours: &str, theirs: &str| {
            let mut merge = Merge::new(base, ours, theirs);
            merge.combine_all();
            merge.is_resolved(0).then(|| result(&merge))
        };
        assert_eq!(
            combine(
                "speed(4, 'slow')",
                "speed(8, 'slow')",
                "speed(4, 'fast') // tuned"
            )
            .as_deref(),
            Some("speed(8, 'fast') // tuned")
        );
        assert_eq!(combine("a = 1", "a = 2", "a = 3"), None);
        assert_eq!(combine("a = 1.5", "a = 2.5", "a = 1.7"), None);
        assert_eq!(
            combine("minecraft:stone", "create:stone", "minecraft:dirt"),
            None
        );
        assert_eq!(combine("a", "a b", "a c"), None);
    }

    #[test]
    fn changes_follow_what_is_typed() {
        let ours = "A\nb\nc\nd\nE\n";
        let mut merge = Merge::new("a\nb\nc\nd\ne\n", ours, "a\nb\nc\nd\ne\n");
        let lines = |merge: &Merge| (merge.lines(0, Pane::Result), merge.lines(1, Pane::Result));
        assert_eq!(lines(&merge), (0..1, 4..5));

        // Enter in the middle of `a`, which belongs to the first change.
        merge.edited((0, 1), (0, 1), (1, 0));
        merge.set_result("a\n\nb\nc\nd\ne\n");
        assert_eq!(lines(&merge), (0..2, 5..6));
        // Its own lines were edited: only an explicit choice replaces them.
        assert!(merge.can_apply_all(None));
        merge.apply_all(None);
        assert_eq!(result(&merge), "a\n\nb\nc\nd\nE\n");
        assert_eq!(merge.left(), (1, 0));

        // Three whole lines pasted between the two.
        merge.edited((3, 0), (3, 0), (6, 0));
        merge.set_result("a\n\nb\n1\n2\n3\nc\nd\nE\n");
        assert_eq!(lines(&merge), (0..2, 8..9));
        merge.accept(0, Side::Ours);
        assert_eq!(result(&merge), "A\nb\n1\n2\n3\nc\nd\nE\n");

        // Everything selected and deleted.
        merge.edited((0, 0), (8, 0), (0, 0));
        merge.set_result("");
        assert!(lines(&merge).0.end <= 1 && lines(&merge).1.end <= 1);
        merge.revert(0);
        merge.revert(1);
    }

    #[test]
    fn a_deletion_done_by_hand_is_resolved() {
        let mut merge = Merge::new("a\nb\nc", "a\nc", "a\nb\nc");
        merge.edited((1, 0), (2, 0), (1, 0));
        merge.set_result("a\nc");
        assert_eq!(merge.left(), (0, 0));
    }

    #[test]
    fn decisions_come_back_with_their_text() {
        let mut merge = Merge::new("a\nb\nc", "a\nx\nc", "a\ny\nz\nc");
        let (states, text) = (merge.states().to_vec(), result(&merge));
        merge.accept(0, Side::Theirs);
        merge.restore(&states, &text);
        assert_eq!(merge.left(), (0, 1));
        merge.accept(0, Side::Ours);
        assert_eq!(result(&merge), "a\nx\nc");
    }

    #[test]
    fn panes_scroll_together() {
        let ours = "a = 1\nnew\nnew\nnew\nb = 2\nc = 3\nd = 4\ne = 5\n";
        let merge = Merge::new(BASE, ours, BASE);
        let ours_to_result = |line| merge.facing(line, Pane::Ours, Pane::Result);
        assert_eq!(ours_to_result(0.5), 0.5);
        assert_eq!(ours_to_result(2.0), 1.0);
        assert_eq!(ours_to_result(5.0), 2.0);
        assert_eq!(merge.facing(2.0, Pane::Result, Pane::Ours), 5.0);
        assert_eq!(merge.facing(2.0, Pane::Theirs, Pane::Ours), 5.0);
    }

    #[test]
    fn words_that_differ_are_known() {
        let merge = Merge::new("x\nspeed = 4", "x\nspeed = 8", "x\nspeed = 4 # é");
        let shown = |pane| -> Vec<String> {
            let text = merge.text(pane);
            let words = merge.words(0, pane).into_iter();
            words.map(|range| text[range].to_owned()).collect()
        };
        assert_eq!(shown(Pane::Ours), ["8"]);
        assert_eq!(shown(Pane::Theirs), [" # é"]);
        assert_eq!(shown(Pane::Result), ["4"]);
    }
}
