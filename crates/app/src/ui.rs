//! Pieces shared by the views.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    notification::Notification,
    spinner::Spinner,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Task, Window, div,
};
use grindstone_engine::Progress;

/// Work in the background. A view only does one at a time.
pub struct Job {
    label: SharedString,
    progress: Arc<Mutex<(usize, usize, String)>>,
    _refresh: Task<()>,
}

pub trait Worker: Sized + 'static {
    fn job(&mut self) -> &mut Option<Job>;
}

pub fn run<V: Worker, T: Send + 'static>(
    view: &mut V,
    label: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<V>,
    work: impl FnOnce(Progress) -> Result<T> + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) {
    if let Some(job) = view.job() {
        let message = format!("Wait for this to finish first: {}", job.label);
        window.push_notification(Notification::warning(message), cx);
        return;
    }
    let progress = Arc::new(Mutex::new((0, 0, String::new())));
    let refresh = cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    });
    *view.job() = Some(Job {
        label: label.into(),
        progress: progress.clone(),
        _refresh: refresh,
    });
    cx.notify();
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_spawn(async move {
                work(&|done, total, what| {
                    *progress.lock().unwrap() = (done, total, what.to_owned());
                })
            })
            .await;
        let _ = this.update_in(cx, |this, window, cx| {
            *this.job() = None;
            match result {
                Ok(value) => done(this, value, window, cx),
                Err(error) => fail(&format!("{error:#}"), window, cx),
            }
            cx.notify();
        });
    })
    .detach();
}

impl Job {
    pub fn is(&self, label: &str) -> bool {
        self.label == label
    }

    pub fn render(&self) -> impl IntoElement + use<> {
        let (done, total, what) = self.progress.lock().unwrap().clone();
        let mut text = self.label.to_string();
        if total > 0 {
            text += &format!(" ({done}/{total})");
        }
        if !what.is_empty() {
            text += &format!(": {what}");
        }
        h_flex()
            .gap_2()
            .min_w_0()
            .child(Spinner::new().small())
            .child(div().min_w_0().truncate().child(text))
    }
}

pub fn fail(message: &str, window: &mut Window, cx: &mut App) {
    let note = Notification::error(message.to_owned()).autohide(false);
    window.push_notification(note, cx);
}

pub fn inform(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::success(message), cx);
}

/// Asks before something that cannot be undone from the application.
pub fn confirm(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    agreed: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, description) = (title.into(), description.into());
    let agreed = std::rc::Rc::new(agreed);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let agreed = agreed.clone();
        dialog
            .confirm()
            .title(title.clone())
            .description(description.clone())
            .ok_text(action)
            .on_ok(move |_, window, cx| {
                agreed(window, cx);
                true
            })
    });
}

/// Asks for one line of text. An empty answer is refused.
#[allow(clippy::too_many_arguments)]
pub fn ask(
    title: &'static str,
    description: &'static str,
    placeholder: &'static str,
    value: String,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    answered: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let refuse_empty = move |text: String, window: &mut Window, cx: &mut App| {
        let is_answer = !text.is_empty();
        if is_answer {
            answered(text, window, cx);
        }
        is_answer
    };
    ask_text(
        title,
        description,
        placeholder,
        value,
        action,
        window,
        cx,
        refuse_empty,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn ask_or_empty(
    title: &'static str,
    description: &'static str,
    placeholder: &'static str,
    value: String,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    answered: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let accept = move |text: String, window: &mut Window, cx: &mut App| {
        answered(text, window, cx);
        true
    };
    ask_text(
        title,
        description,
        placeholder,
        value,
        action,
        window,
        cx,
        accept,
    );
}

/// `answered` tells whether the dialog can close.
#[allow(clippy::too_many_arguments)]
fn ask_text(
    title: &'static str,
    description: &'static str,
    placeholder: &'static str,
    value: String,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    answered: impl Fn(String, &mut Window, &mut App) -> bool + 'static,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    });
    let answered = std::rc::Rc::new(answered);
    let focus = std::cell::Cell::new(true);
    window.open_alert_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let (answered, answer) = (answered.clone(), input.clone());
        dialog
            .confirm()
            .title(title)
            .description(description)
            .child(Input::new(&input).aria_label(title))
            .ok_text(action)
            .on_ok(move |_, window, cx| {
                let text = answer.read(cx).value().trim().to_owned();
                answered(text, window, cx)
            })
    });
}

pub fn field(label: &'static str, input: &Entity<InputState>) -> impl IntoElement {
    h_flex()
        .gap_3()
        .child(div().w_40().flex_none().text_sm().child(label))
        .child(Input::new(input).aria_label(label))
}

pub fn count(count: usize, what: &str) -> String {
    count_as(count, what, &format!("{what}s"))
}

pub fn count_as(count: usize, one: &str, many: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        _ => format!("{count} {many}"),
    }
}

/// Small button with an icon, for rows and toolbars.
pub fn tool(id: impl Into<gpui_kit::ElementId>, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(icon)
        .tooltip(label)
        .accessibility_label(label)
}

pub fn header(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    h_flex()
        .w_full()
        .h_7()
        .gap_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().min_w_0().truncate().child(text.into()))
}

pub fn note(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub fn row_icon(icon: IconName, color: gpui_kit::Hsla) -> Icon {
    Icon::new(icon).small().text_color(color)
}

/// Opens a web page of the platforms in the browser.
pub fn link(
    id: impl Into<gpui_kit::ElementId>,
    label: &'static str,
    page: Option<String>,
) -> impl IntoElement {
    div().id(id).when_some(page, |this, page| {
        this.child(
            Button::new("open-page")
                .small()
                .outline()
                .icon(IconName::ExternalLink)
                .label(label)
                .on_click(move |_, _, cx| cx.open_url(&page)),
        )
    })
}
