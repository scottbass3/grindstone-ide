//! Merge of a file in three panes: ours, the result and theirs. It works like the merge tool of
//! IntelliJ IDEA.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{
        Editor, EditorState, InputEditsEvent, LineDecoration, LineDecorationProvider,
        OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane, Position,
        RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Redo, RopeExt as _, Undo,
    },
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, ContentMask, Context, Entity,
    EventEmitter, Hsla, InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _,
    PathBuilder, Pixels, Render, ScrollEvent, SharedString, Styled as _, Subscription, Window,
    actions, canvas, div, fill, point, px, size,
};
use grindstone_engine::{
    git::Versions,
    merge::{Edit, Kind, Merge, Pane, Side, State},
};

use crate::ui;

const PANES: [Pane; 3] = [Pane::Ours, Pane::Result, Pane::Theirs];
const SIDES: [Side; 2] = [Side::Ours, Side::Theirs];
const RESULT: usize = Pane::Result as usize;
/// Room between two panes, for the links and the buttons.
const GAP: Pixels = px(68.);
const BUTTON: Pixels = px(20.);

actions!(merge, [NextChange, PreviousChange]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f7", NextChange, Some("Merge")),
        KeyBinding::new("shift-f7", PreviousChange, Some("Merge")),
    ]);
}

pub enum MergeEvent {
    /// The text to write.
    Apply(String),
    Cancel,
}

/// A decision that did not change the text, which the editor cannot undo.
struct Decision {
    text: u64,
    before: Vec<State>,
    after: Vec<State>,
}

/// Where the panes are, as last painted.
#[derive(Clone, Copy, Default, PartialEq)]
struct Layout {
    bounds: Bounds<Pixels>,
    /// From the top of a pane to its first line, before any scrolling.
    padding: Pixels,
}

pub struct MergeView {
    /// Also read while the editors are painted.
    merge: Rc<RefCell<Merge>>,
    editors: [Entity<EditorState>; 3],
    names: [SharedString; 2],
    windows_lines: bool,
    words: [RangeDecorationCollection; 3],
    ruler: OverviewRulerDecorationCollection,
    /// The result, as `merge` knows it.
    text: String,
    start: (String, Vec<State>),
    /// Decisions made on each text, for them to come back with it.
    known: HashMap<u64, Vec<State>>,
    decisions: Vec<Decision>,
    undone: Vec<Decision>,
    /// Whether the edits of the result come from here.
    is_applying: bool,
    layout: Rc<Cell<Layout>>,
    scrolls: [f64; 3],
    /// The pane that the others follow.
    leader: Rc<Cell<Option<usize>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<MergeEvent> for MergeView {}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn color(kind: Kind, cx: &App) -> Hsla {
    match kind {
        Kind::Added => cx.theme().success,
        Kind::Modified => cx.theme().info,
        Kind::Deleted => cx.theme().muted_foreground,
        Kind::Conflict => cx.theme().danger,
    }
}

/// Whether a change is still to be shown in a pane.
fn is_open(merge: &Merge, ix: usize, pane: Pane) -> bool {
    match pane {
        Pane::Ours => !merge.is_side_resolved(ix, Side::Ours),
        Pane::Theirs => !merge.is_side_resolved(ix, Side::Theirs),
        Pane::Result => !merge.is_resolved(ix),
    }
}

/// The background of the lines that changed.
struct Lines {
    merge: Rc<RefCell<Merge>>,
    pane: Pane,
}

impl LineDecorationProvider for Lines {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let merge = self.merge.borrow();
        let mut decorations = Vec::new();
        for (ix, change) in merge.changes().iter().enumerate() {
            let lines = merge.lines(ix, self.pane);
            if is_open(&merge, ix, self.pane) {
                let color = color(change.kind, cx).opacity(0.16);
                let shown = lines.start.max(rows.start)..lines.end.min(rows.end);
                decorations
                    .extend(shown.map(|row| LineDecoration::new(row).with_background(color)));
            }
        }
        decorations
    }
}

impl MergeView {
    pub fn new(
        versions: &Versions,
        language: &'static str,
        names: [String; 2],
        apply_non_conflicting: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let merge = Merge::new(&versions.base, &versions.ours, &versions.theirs);
        let editors = PANES.map(|pane| {
            let text = merge.text(pane);
            cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language)
                    .line_number(true)
                    .folding(false)
                    .soft_wrap(false)
                    // Line numbers face the result.
                    .gutter_side(match pane {
                        Pane::Ours => gpui_kit::base::Side::Right,
                        _ => gpui_kit::base::Side::Left,
                    })
                    .default_value(text)
            })
        });
        let merge = Rc::new(RefCell::new(merge));
        let words = [0, 1, 2].map(|at| {
            let lines = Rc::new(Lines {
                merge: merge.clone(),
                pane: PANES[at],
            });
            editors[at].update(cx, |editor, cx| {
                editor.create_line_decorations_collection(lines, cx);
                editor.create_range_decorations_collection(Vec::new(), cx)
            })
        });
        let ruler = editors[RESULT].update(cx, |editor, cx| {
            editor.create_overview_ruler_decorations_collection(Vec::new(), cx)
        });
        let mut subscriptions: Vec<_> = (0..3)
            .map(|at| cx.observe(&editors[at], move |this, _, cx| this.follow(at, cx)))
            .collect();
        subscriptions.push(cx.subscribe(&editors[RESULT], Self::edited));
        let text = merge.borrow().text(Pane::Result);
        let states = merge.borrow().states().to_vec();
        let mut this = Self {
            merge,
            editors,
            names: names.map(SharedString::from),
            windows_lines: versions.windows_lines,
            words,
            ruler,
            text: text.clone(),
            start: (text, states),
            known: HashMap::new(),
            decisions: Vec::new(),
            undone: Vec::new(),
            is_applying: false,
            layout: Rc::default(),
            scrolls: [0.; 3],
            leader: Rc::default(),
            _subscriptions: subscriptions,
        };
        if apply_non_conflicting {
            this.run(window, cx, |merge| merge.apply_all(None));
            this.start = (this.text.clone(), this.merge.borrow().states().to_vec());
        }
        this.remember(cx);
        // The first change is shown once the panes have a size.
        cx.on_next_frame(window, |_, window, cx| {
            cx.on_next_frame(window, |this, window, cx| {
                if let Some(line) = this.lines_left().first() {
                    this.show(*line, window, cx);
                }
            });
        });
        this
    }

    /// Whether closing would lose something.
    pub fn is_modified(&self) -> bool {
        self.text != self.start.0 || self.merge.borrow().states() != self.start.1
    }

    /// Makes decisions, as one step to undo.
    fn run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        decide: impl FnOnce(&mut Merge) -> Vec<Edit>,
    ) {
        let before = self.merge.borrow().states().to_vec();
        let edits = decide(&mut self.merge.borrow_mut());
        let after = self.merge.borrow().states().to_vec();
        if edits.is_empty() {
            if before != after {
                let text = hash(&self.text);
                self.undone.clear();
                self.decisions.push(Decision {
                    text,
                    before,
                    after,
                });
            }
        } else {
            self.is_applying = true;
            let scroll = self.scrolls[RESULT];
            self.editors[RESULT].update(cx, |editor, cx| {
                editor.begin_undo_group();
                for edit in edits {
                    let edit = text_edit(edit, editor.text().lines_len());
                    editor.apply_lsp_edits(&vec![edit], window, cx);
                }
                editor.end_undo_group();
                // An edit moves the caret, which would be scrolled to.
                editor.set_scroll_y_f64(-scroll, cx);
            });
            self.text = self.merge.borrow().text(Pane::Result);
            self.scroll(RESULT, scroll, cx);
            // The events of these edits come before this.
            cx.defer_in(window, |this, _, _| this.is_applying = false);
        }
        self.remember(cx);
    }

    /// Follows what the user types, undoes and does again.
    fn edited(&mut self, _: Entity<EditorState>, event: &InputEditsEvent, cx: &mut Context<Self>) {
        let Some((_, last)) = event.edits().last() else {
            return;
        };
        let text = last.to_string();
        if self.is_applying || text == self.text {
            return;
        }
        let mut merge = self.merge.borrow_mut();
        if let Some(states) = self.known.get(&hash(&text)) {
            merge.restore(states, &text);
        } else {
            for (edit, _) in event.edits() {
                let at = |point: gpui_kit::component::input::Point| (point.row, point.column);
                merge.edited(
                    at(edit.start_position),
                    at(edit.old_end_position),
                    at(edit.new_end_position),
                );
            }
            merge.set_result(&text);
        }
        drop(merge);
        self.text = text;
        self.scroll(RESULT, self.scrolls[RESULT], cx);
        self.remember(cx);
    }

    fn remember(&mut self, cx: &mut Context<Self>) {
        let merge = self.merge.borrow();
        self.known.insert(hash(&self.text), merge.states().to_vec());
        for (at, pane) in PANES.into_iter().enumerate() {
            let words = (0..merge.changes().len())
                .filter(|ix| is_open(&merge, *ix, pane))
                .flat_map(|ix| {
                    let color = color(merge.changes()[ix].kind, cx).opacity(0.28);
                    let words = merge.words(ix, pane).into_iter();
                    words.map(move |range| {
                        RangeDecoration::new(range)
                            .with_style(RangeDecorationStyle::Fill)
                            .with_color(color)
                    })
                })
                .collect();
            self.words[at].set(words, cx);
        }
        let starts: Vec<usize> = std::iter::once(0)
            .chain(self.text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let offset = |line: usize| starts.get(line).copied().unwrap_or(self.text.len());
        let marks = (0..merge.changes().len())
            .filter(|ix| !merge.is_resolved(*ix))
            .map(|ix| {
                let lines = merge.lines(ix, Pane::Result);
                OverviewRulerDecoration::new(offset(lines.start)..offset(lines.end))
                    .with_lane(OverviewRulerLane::Full)
                    .with_color(color(merge.changes()[ix].kind, cx))
            })
            .collect();
        self.ruler.set(marks, cx);
        drop(merge);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        let text = hash(&self.text);
        let is_last = |decision: &mut Decision| {
            decision.text == text && self.merge.borrow().states() == decision.after
        };
        if let Some(decision) = self.decisions.pop_if(is_last) {
            self.merge
                .borrow_mut()
                .restore(&decision.before, &self.text);
            self.undone.push(decision);
            self.remember(cx);
            cx.stop_propagation();
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        let text = hash(&self.text);
        let is_next = |decision: &mut Decision| {
            decision.text == text && self.merge.borrow().states() == decision.before
        };
        if let Some(decision) = self.undone.pop_if(is_next) {
            self.merge.borrow_mut().restore(&decision.after, &self.text);
            self.decisions.push(decision);
            self.remember(cx);
            cx.stop_propagation();
        }
    }

    /// Scrolls the other panes along with the one the user scrolls.
    fn follow(&mut self, at: usize, cx: &mut Context<Self>) {
        cx.notify();
        let scroll = -self.editors[at].read(cx).scroll_y_f64();
        if self.leader.get() == Some(at) && (scroll - self.scrolls[at]).abs() > 0.5 {
            self.scroll(at, scroll, cx);
        }
    }

    fn scroll(&mut self, from: usize, scroll: f64, cx: &mut Context<Self>) {
        self.scrolls[from] = scroll;
        let Some(height) = self.editors[from].read(cx).line_height() else {
            return;
        };
        let height = f64::from(f32::from(height));
        let room = f64::from(f32::from(self.layout.get().bounds.size.height));
        // The lines at a third of the panes face each other, or the first ones at the top.
        let anchor = scroll.min(room / 3.);
        let line = (scroll + anchor) / height;
        for to in (0..3).filter(|to| *to != from) {
            let line = self.merge.borrow().facing(line, PANES[from], PANES[to]);
            self.scrolls[to] = self.editors[to].update(cx, |editor, cx| {
                let last = (editor.content_height_f64() - room).max(0.);
                let scroll = (line * height - anchor).clamp(0., last);
                editor.set_scroll_y_f64(-scroll, cx);
                scroll
            });
        }
    }

    /// Shows the next change left, or the previous one.
    fn go(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.editors[RESULT].read(cx).cursor_position().line as usize;
        let left = self.lines_left();
        let next = match forward {
            true => left.iter().find(|start| **start > line).or(left.first()),
            false => left.iter().rfind(|start| **start < line).or(left.last()),
        };
        if let Some(line) = next {
            self.show(*line, window, cx);
        }
    }

    /// Where the changes to decide about are in the result.
    fn lines_left(&self) -> Vec<usize> {
        let merge = self.merge.borrow();
        (0..merge.changes().len())
            .filter(|ix| !merge.is_resolved(*ix))
            .map(|ix| merge.lines(ix, Pane::Result).start)
            .collect()
    }

    fn show(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.leader.set(None);
        let room = f64::from(f32::from(self.layout.get().bounds.size.height));
        let scroll = self.editors[RESULT].update(cx, |editor, cx| {
            editor.focus(window, cx);
            editor.set_cursor_position(Position::new(line as u32, 0), window, cx);
            let height = editor.line_height().map_or(0., |h| f64::from(f32::from(h)));
            let last = (editor.content_height_f64() - room).max(0.);
            let scroll = (line as f64 * height - room / 3.).clamp(0., last);
            editor.set_scroll_y_f64(-scroll, cx);
            scroll
        });
        self.scroll(RESULT, scroll, cx);
        cx.notify();
    }

    fn finish(&self, text: &str, cx: &mut Context<Self>) {
        cx.emit(MergeEvent::Apply(if self.windows_lines {
            text.replace('\n', "\r\n")
        } else {
            text.to_owned()
        }));
    }

    /// Asks before losing what was done, if anything was.
    fn confirm_loss(
        &mut self,
        title: &'static str,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        agreed: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if !self.is_modified() {
            return agreed(self, cx);
        }
        let this = cx.weak_entity();
        ui::confirm(
            title,
            "What you did in the result is lost.",
            action,
            window,
            cx,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| agreed(this, cx));
            },
        );
    }

    fn accept_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let title = match side {
            Side::Ours => "Use the whole file of ours?",
            Side::Theirs => "Use the whole file of theirs?",
        };
        self.confirm_loss(title, "Use it", window, cx, move |this, cx| {
            let text = this.merge.borrow().text(side.into());
            this.finish(&text, cx);
        });
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left = self.merge.borrow().left();
        if left == (0, 0) {
            return self.finish(&self.text, cx);
        }
        let this = cx.weak_entity();
        ui::confirm(
            format!("Apply with {} left?", describe(left)),
            "There, the file keeps what the result shows now: without a decision, that is the \
             version before both sides changed it.",
            "Apply",
            window,
            cx,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.finish(&this.text, cx));
            },
        );
    }

    fn render_tools(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let merge = self.merge.borrow();
        let left = merge.left();
        let apply = |id, name: Option<&str>, label, tooltip, side: Option<Side>| {
            Button::new(id)
                .xsmall()
                .when_some(name, |button, name| button.icon(icon(name)))
                .label(label)
                .tooltip(tooltip)
                .disabled(!merge.can_apply_all(side))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run(window, cx, |merge| merge.apply_all(side));
                }))
        };
        let status = if left == (0, 0) {
            div()
                .text_color(cx.theme().success)
                .child("Every change is processed: apply the result")
        } else {
            div().child(format!("{} left", describe(left)))
        };
        h_flex()
            .flex_none()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                Button::new("previous-change")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronUp)
                    .accessibility_label("Previous change")
                    .tooltip("Previous change (Shift+F7)")
                    .disabled(left == (0, 0))
                    .on_click(cx.listener(|this, _, window, cx| this.go(false, window, cx))),
            )
            .child(
                Button::new("next-change")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronDown)
                    .accessibility_label("Next change")
                    .tooltip("Next change (F7)")
                    .disabled(left == (0, 0))
                    .on_click(cx.listener(|this, _, window, cx| this.go(true, window, cx))),
            )
            .child(ui::note("Apply non-conflicting:", cx).ml_2())
            .child(apply(
                "apply-ours",
                Some("chevrons-right"),
                "Ours",
                "Apply our changes that are not in conflict",
                Some(Side::Ours),
            ))
            .child(apply(
                "apply-all",
                None,
                "All",
                "Apply every change that is not in conflict",
                None,
            ))
            .child(apply(
                "apply-theirs",
                Some("chevrons-left"),
                "Theirs",
                "Apply their changes that are not in conflict",
                Some(Side::Theirs),
            ))
            .child(
                Button::new("combine-all")
                    .xsmall()
                    .ml_2()
                    .icon(icon("wand-sparkles"))
                    .label("Resolve simple conflicts")
                    .tooltip("Where both sides changed different words of the same lines")
                    .disabled(!merge.can_combine_all())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run(window, cx, Merge::combine_all);
                    })),
            )
            .child(div().flex_1())
            .child(status)
    }

    /// The buttons of the changes, between the panes.
    fn render_actions(&self, side: Side, cx: &Context<Self>) -> impl IntoElement + use<> {
        let merge = self.merge.borrow();
        let layout = self.layout.get();
        let editor = self.editors[side as usize * 2].read(cx);
        let height = editor.line_height().unwrap_or(BUTTON);
        let top = |pane: Pane, line: usize| {
            layout.padding + height * line as f32 - px(self.scrolls[pane as usize] as f32)
                + (height - BUTTON) / 2.
        };
        let is_shown = |top: Pixels| top > -BUTTON && top < layout.bounds.size.height;
        let mut buttons: Vec<AnyElement> = Vec::new();
        let is_ours = side == Side::Ours;
        let whose = if is_ours { "our" } else { "their" };
        // From the pane of the side towards the result.
        let place = |button: Button, top: Pixels, slot: f32| {
            let holder = div().absolute().top(top).size(BUTTON);
            let from = px(3.) + BUTTON * slot;
            let holder = match is_ours {
                true => holder.left(from),
                false => holder.right(from),
            };
            holder.child(button.ghost().xsmall()).into_any_element()
        };
        for (ix, change) in merge.changes().iter().enumerate() {
            let here = top(side.into(), merge.lines(ix, side.into()).start);
            let there = top(Pane::Result, merge.lines(ix, Pane::Result).start);
            if is_open(&merge, ix, side.into()) && !merge.is_resolved(ix) && is_shown(here) {
                let is_conflict = change.kind == Kind::Conflict;
                let accept = match (merge.has_one_side(ix), is_conflict) {
                    (true, _) => format!("Add {whose} lines below. Ctrl+click: use them alone"),
                    (_, true) => format!("Accept {whose} lines. Ctrl+click: ignore the other side"),
                    _ => format!("Accept {whose} change"),
                };
                let accept_icon = match (merge.has_one_side(ix), is_ours) {
                    (true, _) => Icon::from(IconName::ArrowDown),
                    (_, true) => icon("chevrons-right"),
                    _ => icon("chevrons-left"),
                };
                let ignore = format!("Ignore {whose} change");
                buttons.push(place(
                    Button::new((
                        if is_ours {
                            "ignore-ours"
                        } else {
                            "ignore-theirs"
                        },
                        ix,
                    ))
                    .icon(IconName::Close)
                    .accessibility_label(format!("{ignore} {}", ix + 1))
                    .tooltip(ignore)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(window, cx, |merge| {
                            merge.ignore(ix, side);
                            Vec::new()
                        });
                    })),
                    here,
                    0.,
                ));
                buttons.push(place(
                    Button::new((
                        if is_ours {
                            "accept-ours"
                        } else {
                            "accept-theirs"
                        },
                        ix,
                    ))
                    .icon(accept_icon)
                    .accessibility_label(format!("Accept {whose} change {}", ix + 1))
                    .tooltip(accept)
                    .on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| {
                            let is_alone = event.modifiers().secondary(cx);
                            this.run(window, cx, |merge| {
                                let edit = match is_alone {
                                    true => merge.accept_only(ix, side),
                                    false => merge.accept(ix, side),
                                };
                                edit.into_iter().collect()
                            });
                        },
                    )),
                    here,
                    1.,
                ));
            }
            // What concerns the whole change is on one side only.
            if is_ours != change.is_changed_by(Side::Ours) || !is_shown(there) {
                continue;
            }
            if merge.can_combine(ix) {
                buttons.push(place(
                    Button::new(("combine", ix))
                        .icon(icon("wand-sparkles"))
                        .accessibility_label(format!("Resolve simple conflict {}", ix + 1))
                        .tooltip("Take the words changed by both sides")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run(window, cx, |merge| merge.combine(ix).into_iter().collect());
                        })),
                    there,
                    2.1,
                ));
            } else if merge.is_resolved(ix) {
                buttons.push(place(
                    Button::new(("revert", ix))
                        .icon(IconName::Undo2)
                        .accessibility_label(format!("Revert change {}", ix + 1))
                        .tooltip("Decide again about this change")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run(window, cx, |merge| merge.revert(ix).into_iter().collect());
                        })),
                    there,
                    2.1,
                ));
            }
        }
        div()
            .relative()
            .flex_none()
            .w(GAP)
            .h_full()
            .overflow_hidden()
            .children(buttons)
    }

    /// What ties the panes together, painted over them.
    fn render_links(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (merge, editors) = (self.merge.clone(), self.editors.clone());
        let (layout, leader) = (self.layout.clone(), self.leader.clone());
        let this = cx.entity_id();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let panes = editors.each_ref().map(|editor| Place::of(editor.read(cx)));
                let [Some(ours), Some(result), Some(theirs)] = panes else {
                    return;
                };
                let padding = result.first
                    - bounds.top()
                    - px(editors[RESULT].read(cx).scroll_y_f64() as f32);
                let new = Layout { bounds, padding };
                if layout.replace(new) != new {
                    window.on_next_frame(move |_, cx| cx.notify(this));
                }
                let middles = [ours.right + GAP / 2., result.right + GAP / 2.];
                window.on_mouse_event(move |event: &ScrollEvent, phase, _, _| {
                    if phase.capture() && bounds.contains(&event.position) {
                        let x = event.position.x;
                        leader.set(Some(middles.iter().filter(|middle| x > **middle).count()));
                    }
                });
                let places = [ours, result, theirs];
                let mask = Some(ContentMask { bounds });
                window.with_content_mask(mask, |window| {
                    let merge = merge.borrow();
                    for (ix, change) in merge.changes().iter().enumerate() {
                        for side in SIDES {
                            if change.is_changed_by(side) {
                                let is_open = is_open(&merge, ix, side.into());
                                let color = color(change.kind, cx);
                                paint_link(
                                    &merge, ix, side, &places, is_open, color, bounds, window,
                                );
                            }
                        }
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}

/// Where the lines of a pane are on the screen.
#[derive(Clone, Copy)]
struct Place {
    left: Pixels,
    right: Pixels,
    /// Top of the first line, even when it is scrolled away.
    first: Pixels,
    height: Pixels,
}

impl Place {
    fn of(editor: &EditorState) -> Option<Self> {
        let height = editor.line_height()?;
        let rows = editor.visible_row_range()?;
        let (row, bounds) = rows
            .into_iter()
            .find_map(|row| Some((row, editor.row_bounds(row)?)))?;
        Some(Self {
            left: bounds.left(),
            right: bounds.right(),
            first: bounds.top() - height * row as f32,
            height,
        })
    }

    /// Top and bottom of some lines. No line at all is still a thin one, to be seen.
    fn span(&self, lines: &Range<usize>) -> (Pixels, Pixels) {
        let top = self.first + self.height * lines.start as f32;
        let bottom = self.first + self.height * lines.end as f32;
        if lines.start == lines.end {
            (top - px(1.), bottom + px(1.))
        } else {
            (top, bottom)
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn paint_link(
    merge: &Merge,
    ix: usize,
    side: Side,
    places: &[Place; 3],
    is_open: bool,
    color: Hsla,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let (from, to) = (&places[side as usize * 2], &places[RESULT]);
    let (side_lines, result_lines) = (merge.lines(ix, side.into()), merge.lines(ix, Pane::Result));
    let (from_y, to_y) = (from.span(&side_lines), to.span(&result_lines));
    let is_hidden =
        |(top, bottom): (Pixels, Pixels)| bottom < bounds.top() || top > bounds.bottom();
    if is_hidden(from_y) && is_hidden(to_y) {
        return;
    }
    let (from_x, to_x) = match side {
        Side::Ours => (from.right, to.left),
        Side::Theirs => (from.left, to.right),
    };
    let middle = (from_x + to_x) / 2.;
    let curve = |path: &mut PathBuilder, start: Pixels, end: (Pixels, Pixels)| {
        path.cubic_bezier_to(
            point(end.0, end.1),
            point(middle, start),
            point(middle, end.1),
        );
    };
    let mut line = |place: &Place, y: Pixels, color: Hsla| {
        let origin = point(place.left, y);
        window.paint_quad(fill(
            Bounds::new(origin, size(place.right - place.left, px(1.))),
            color,
        ));
    };
    if is_open {
        for (place, lines, (top, _)) in [(from, &side_lines, from_y), (to, &result_lines, to_y)] {
            if lines.start == lines.end {
                line(place, top, color.opacity(0.6));
                line(place, top + px(1.), color.opacity(0.6));
            }
        }
        let mut path = PathBuilder::fill();
        path.move_to(point(from_x, from_y.0));
        curve(&mut path, from_y.0, (to_x, to_y.0));
        path.line_to(point(to_x, to_y.1));
        curve(&mut path, to_y.1, (from_x, from_y.1));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color.opacity(0.22));
        }
        return;
    }
    let color = color.opacity(0.35);
    for (place, (top, bottom)) in [(from, from_y), (to, to_y)] {
        line(place, top, color);
        line(place, bottom - px(1.), color);
    }
    for (start, end) in [(from_y.0, to_y.0), (from_y.1 - px(1.), to_y.1 - px(1.))] {
        let half = px(0.5);
        let mut path = PathBuilder::stroke(px(1.));
        path.move_to(point(from_x, start + half));
        curve(&mut path, start + half, (to_x, end + half));
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

fn icon(name: &str) -> Icon {
    Icon::empty().path(format!("icons/{name}.svg"))
}

fn describe((changes, conflicts): (usize, usize)) -> String {
    match (changes, conflicts) {
        (0, _) => ui::count(conflicts, "conflict"),
        (_, 0) => ui::count(changes, "change"),
        _ => format!(
            "{} and {}",
            ui::count(changes, "change"),
            ui::count(conflicts, "conflict")
        ),
    }
}

/// The same edit for the editor, whose text has `count` lines.
fn text_edit(edit: Edit, count: usize) -> lsp_types::TextEdit {
    let Range { start, end } = edit.lines;
    let mut text = edit.new.join("\n");
    let at = |line: usize| Position::new(line as u32, 0);
    // Columns are clamped to the line.
    let end_of = |line: usize| Position::new(line as u32, u32::MAX);
    let is_empty = edit.new.is_empty();
    let range = if end < count {
        if !is_empty {
            text.push('\n');
        }
        lsp_types::Range::new(at(start), at(end))
    } else if start > 0 {
        if !is_empty {
            text.insert(0, '\n');
        }
        lsp_types::Range::new(end_of(start - 1), end_of(count - 1))
    } else {
        lsp_types::Range::new(at(0), end_of(count - 1))
    };
    lsp_types::TextEdit::new(range, text)
}

impl Render for MergeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [ours, theirs] = self.names.clone();
        let title = |text: String| {
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .py_1()
                .truncate()
                .child(text)
        };
        let gap = || div().flex_none().w(GAP);
        let titles = h_flex()
            .flex_none()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(title(format!("Ours: {ours}")))
            .child(gap())
            .child(title("Result".to_owned()))
            .child(gap())
            .child(title(format!("Theirs: {theirs}")));
        let labels = ["Ours", "Result", "Theirs"];
        let panes = [0, 1, 2].map(|at| {
            let (by_mouse, by_key) = (self.leader.clone(), self.leader.clone());
            div()
                .id(labels[at])
                .flex_1()
                .min_w_0()
                .h_full()
                .capture_any_mouse_down(move |_, _, _| by_mouse.set(Some(at)))
                .capture_key_down(move |_, _, _| by_key.set(Some(at)))
                .child(
                    Editor::new(&self.editors[at])
                        .h_full()
                        .appearance(false)
                        .readonly(at != RESULT)
                        .aria_label(labels[at])
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size),
                )
        });
        let [left, middle, right] = panes;
        let side_button = |id, label, side| {
            Button::new(id)
                .small()
                .label(label)
                .tooltip("Use the whole file of this side")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.accept_side(side, window, cx);
                }))
        };
        v_flex()
            .size_full()
            .key_context("Merge")
            .on_action(cx.listener(|this, _: &NextChange, window, cx| this.go(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousChange, window, cx| this.go(false, window, cx)),
            )
            .capture_action(cx.listener(Self::undo))
            .capture_action(cx.listener(Self::redo))
            .child(self.render_tools(cx))
            .child(titles)
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(left)
                    .child(self.render_actions(Side::Ours, cx))
                    .child(middle)
                    .child(self.render_actions(Side::Theirs, cx))
                    .child(right)
                    .child(self.render_links(cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(side_button("accept-ours", "Accept ours", Side::Ours))
                    .child(side_button("accept-theirs", "Accept theirs", Side::Theirs))
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-merge")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let title = "Close without applying?";
                                this.confirm_loss(title, "Close", window, cx, |_, cx| {
                                    cx.emit(MergeEvent::Cancel);
                                });
                            })),
                    )
                    .child(
                        Button::new("apply-merge")
                            .small()
                            .primary()
                            .label("Apply")
                            .tooltip("Write the result and mark the conflict as resolved")
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}
