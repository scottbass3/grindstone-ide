//! The window: the welcome screen, then a project.

use std::path::PathBuf;

use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, div,
};
use grindstone_engine::{paths::Settings, project::Project};

use crate::{ide::Ide, ui, welcome::Welcome};

pub enum View {
    Welcome(Entity<Welcome>),
    Ide(Entity<Ide>),
}

pub struct Shell {
    view: View,
    _subscription: Subscription,
}

/// Asks the window to show this project.
pub struct OpenProject(pub PathBuf);
/// Asks the window to go back to the welcome screen.
pub struct CloseProject;

impl Shell {
    pub fn new(project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| match &this.view {
                View::Ide(ide) => ide.update(cx, |ide, cx| ide.may_close(window, cx)),
                View::Welcome(_) => true,
            })
            .unwrap_or(true)
        });
        let (view, subscription) = Self::welcome(window, cx);
        if let Some(project) = project {
            // Dialogs and notifications only exist once the window is complete.
            cx.defer_in(window, |this, window, cx| this.open(project, window, cx));
        }
        Self {
            view,
            _subscription: subscription,
        }
    }

    fn welcome(window: &mut Window, cx: &mut Context<Self>) -> (View, Subscription) {
        window.set_window_title("Grindstone IDE");
        let welcome = cx.new(|cx| Welcome::new(window, cx));
        let subscription = cx.subscribe_in(
            &welcome,
            window,
            |this, _, OpenProject(path): &OpenProject, window, cx| {
                this.open(path.clone(), window, cx);
            },
        );
        (View::Welcome(welcome), subscription)
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let project = match Project::open(&path) {
            Ok(project) => project,
            Err(error) => return ui::fail(&format!("{error:#}"), window, cx),
        };
        // Copies made to try a branch do not last, and a variant belongs to its pack.
        if project.local.trial.is_none() && project.local.variant.is_none() {
            let _ = Settings::remember(&project.root);
        }
        window.close_all_dialogs(cx);
        let ide = cx.new(|cx| Ide::new(project, window, cx));
        self._subscription =
            cx.subscribe_in(&ide, window, |this, _, _: &CloseProject, window, cx| {
                (this.view, this._subscription) = Self::welcome(window, cx);
                cx.notify();
            });
        self.view = View::Ide(ide);
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground);
        match &self.view {
            View::Welcome(view) => shell.child(view.clone()),
            View::Ide(view) => shell.child(view.clone()),
        }
    }
}
