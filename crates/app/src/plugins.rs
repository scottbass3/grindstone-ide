//! Plugins: what they may do, what they add, and the forms they show.

use std::collections::BTreeMap;

use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div,
};
use grindstone_engine::{
    paths,
    plugin::{self, Extension, Field, FieldKind, Kind, Plugin},
};
use serde_json::Value;

use crate::{
    ide::{Content, Ide},
    ui,
    welcome::choose,
};

/// A file shown by a plugin.
pub struct Form {
    plugin: Plugin,
    view: String,
    fields: Vec<(Field, Control)>,
}

enum Control {
    Typed(Entity<InputState>),
    Chosen(Value),
}

impl Ide {
    pub fn show_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show("plugins", Content::Plugins, window, cx);
    }

    fn install_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose("Install", false, window, cx, |this, folder, window, cx| {
            match plugin::install(&folder) {
                Ok(plugin) if plugin.is_accepted() => {}
                Ok(plugin) => this.allow_plugin(plugin, window, cx),
                Err(error) => ui::fail(&format!("{error:#}"), window, cx),
            }
            this.refresh(false, window, cx);
        });
    }

    fn allow_plugin(&mut self, plugin: Plugin, window: &mut Window, cx: &mut Context<Self>) {
        let wishes: Vec<String> = plugin
            .permissions
            .iter()
            .map(|permission| permission.describe())
            .collect();
        let text = match wishes.is_empty() {
            true => "It asks for no permission.".to_owned(),
            false => format!("It asks for these permissions: {}.", wishes.join("; ")),
        };
        let this = cx.weak_entity();
        ui::confirm(
            format!("Allow the plugin {}?", plugin.name),
            format!("{text} You will be asked again if the plugin changes."),
            "Allow",
            window,
            cx,
            move |window, cx| {
                let plugin = plugin.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_plugin(plugin.accept(), window, cx);
                });
            },
        );
    }

    fn change_plugin(
        &mut self,
        result: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = result {
            ui::fail(&format!("{error:#}"), window, cx);
        }
        self.refresh(false, window, cx);
        cx.notify();
    }

    fn uninstall_plugin(&mut self, plugin: Plugin, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        ui::confirm(
            format!("Uninstall {}?", plugin.name),
            "Its secrets are deleted too.",
            "Uninstall",
            window,
            cx,
            move |window, cx| {
                let plugin = plugin.clone();
                let _ = this.update(cx, |this, cx| {
                    this.change_plugin(plugin.uninstall(), window, cx);
                });
            },
        );
    }

    fn ask_secret(
        &mut self,
        plugin: Plugin,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let this = cx.weak_entity();
        let label: SharedString = plugin.secrets[&name].clone().into();
        use gpui_kit::component::WindowExt as _;
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (plugin, name) = (plugin.clone(), name.clone());
            let (this, answer) = (this.clone(), input.clone());
            dialog
                .confirm()
                .title(label.clone())
                .description(
                    "Kept in the keychain of your computer, and only given to this plugin. Leave \
                     it empty to forget it.",
                )
                .ok_text("Keep")
                .child(Input::new(&input).aria_label(label.clone()))
                .on_ok(move |_, window, cx| {
                    let text = answer.read(cx).value().trim().to_owned();
                    let _ = this.update(cx, |this, cx| {
                        this.change_plugin(plugin.set_secret(&name, &text), window, cx);
                    });
                    true
                })
        });
    }

    /// Runs a command, or a deployment once the user agreed.
    fn start_extension(
        &mut self,
        plugin: Plugin,
        extension: Extension,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if extension.kind != Kind::Deployment {
            return self.run_extension(&plugin, &extension, window, cx);
        }
        let this = cx.weak_entity();
        ui::confirm(
            format!("{}?", extension.title),
            format!(
                "The plugin {} sends the pack, or a message about it, somewhere else.",
                plugin.name
            ),
            "Send",
            window,
            cx,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.run_extension(&plugin, &extension, window, cx);
                });
            },
        );
    }

    fn run_extension(
        &mut self,
        plugin: &Plugin,
        extension: &Extension,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (plugin, extension) = (plugin.clone(), extension.clone());
        self.change_mods(
            extension.title.clone(),
            window,
            cx,
            move |project, _, _| {
                let outcome = plugin.run(project, extension.kind, &extension.id)?;
                // It may have changed the list of mods.
                *project = grindstone_engine::project::Project::open(&project.root)?;
                Ok(outcome)
            },
            |_, outcome, window, cx| {
                let mut lines = outcome.log;
                lines.push(match outcome.changed.len() {
                    0 => "No file changed".into(),
                    count => format!("Changed: {}", ui::count(count, "file")),
                });
                ui::inform(lines.join("\n"), window, cx);
            },
        );
    }

    pub fn render_deployments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let buttons = self.extension_buttons(None, |kind| kind == Kind::Deployment, cx);
        (!buttons.is_empty()).then(|| {
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(buttons)
                .into_any_element()
        })
    }

    fn extension_buttons(
        &self,
        of: Option<&str>,
        is_shown: fn(Kind) -> bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut buttons = Vec::new();
        for (plugin, extensions) in self.now.plugins.iter() {
            if of.is_some_and(|id| id != plugin.id) {
                continue;
            }
            for extension in extensions.iter().filter(|known| is_shown(known.kind)) {
                let (plugin, started) = (plugin.clone(), extension.clone());
                let id = format!("run-{}-{}", plugin.id, extension.id);
                let more = if extension.kind == Kind::Deployment {
                    "…"
                } else {
                    ""
                };
                buttons.push(
                    Button::new(SharedString::from(id))
                        .small()
                        .label(format!("{}{more}", extension.title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_extension(plugin.clone(), started.clone(), window, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        buttons
    }

    pub fn render_plugins(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let installed = plugin::installed();
        let is_empty = installed.is_empty();
        let list: Vec<AnyElement> = installed
            .into_iter()
            .map(|(id, plugin)| match plugin {
                Ok(plugin) => self.render_plugin(plugin, cx),
                Err(error) => div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(format!("{id}: {error:#}"))
                    .into_any_element(),
            })
            .collect();
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(div().text_xl().font_semibold().child("Plugins"))
            .child(ui::note(
                "They add checks, commands, forms and ways to send the pack. A plugin only does \
                 what you allowed: it cannot see the rest of your computer. Only install those of \
                 people you trust.",
                cx,
            ))
            .child(
                h_flex().child(
                    Button::new("install-plugin")
                        .small()
                        .icon(IconName::Plus)
                        .label("Install from a folder…")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.install_plugin(window, cx)),
                        ),
                ),
            )
            .when(is_empty, |page| {
                page.child(ui::note("No plugin is installed.", cx))
            })
            .children(list)
            .overflow_y_scrollbar()
    }

    fn render_plugin(&self, plugin: Plugin, cx: &mut Context<Self>) -> AnyElement {
        let is_accepted = plugin.is_accepted();
        let button = |id: &'static str, label: &'static str| {
            Button::new(SharedString::from(format!("{id}-{}", plugin.id)))
                .small()
                .label(label)
                .accessibility_label(format!("{label} {}", plugin.name))
        };
        let (allowed, refused, removed) = (plugin.clone(), plugin.clone(), plugin.clone());
        let secrets = plugin.secrets.iter().map(|(name, label)| {
            let state = match plugin.secret(name) {
                Some(_) => "known",
                None => "missing",
            };
            let (plugin, name) = (plugin.clone(), name.clone());
            Button::new(SharedString::from(format!("secret-{}-{name}", plugin.id)))
                .small()
                .label(format!("{label}: {state}…"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_secret(plugin.clone(), name.clone(), window, cx);
                }))
                .into_any_element()
        });
        let secrets: Vec<AnyElement> = secrets.collect();
        let commands = self.extension_buttons(
            Some(&plugin.id),
            |kind| matches!(kind, Kind::Command | Kind::Deployment),
            cx,
        );
        let views = self
            .now
            .plugins
            .iter()
            .filter(|(known, _)| known.id == plugin.id);
        let views: Vec<AnyElement> = views
            .flat_map(|(_, extensions)| extensions)
            .filter(|known| known.kind == Kind::View)
            .filter_map(|view| Some((view.clone(), view.file.clone()?)))
            .map(|(view, file)| {
                let plugin = plugin.clone();
                Button::new(SharedString::from(format!(
                    "view-{}-{}",
                    plugin.id, view.id
                )))
                .small()
                .label(view.title.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_form(plugin.clone(), &view.id, &file, window, cx);
                }))
                .into_any_element()
            })
            .collect();
        let state = match (is_accepted, plugin.has_changed()) {
            (true, _) => "Allowed",
            (false, true) => "It changed since you allowed it",
            _ => "Not allowed yet: it does nothing",
        };
        v_flex()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .font_semibold()
                            .child(format!("{} {}", plugin.name, plugin.version)),
                    )
                    .child(ui::note(format!("{state} · {}", plugin.license), cx))
                    .child(div().flex_1())
                    .child(if is_accepted {
                        button("refuse", "Stop allowing").on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.change_plugin(refused.refuse(), window, cx);
                            },
                        ))
                    } else {
                        button("allow", "Allow…").primary().on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.allow_plugin(allowed.clone(), window, cx);
                            },
                        ))
                    })
                    .child(button("uninstall", "Uninstall…").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.uninstall_plugin(removed.clone(), window, cx);
                        },
                    ))),
            )
            .child(div().text_sm().child(plugin.description.clone()))
            .children(
                plugin
                    .permissions
                    .iter()
                    .map(|permission| ui::note(format!("• {}", permission.describe()), cx)),
            )
            .when(!secrets.is_empty(), |page| {
                page.child(h_flex().flex_wrap().gap_1().children(secrets))
            })
            .when(!commands.is_empty() || !views.is_empty(), |page| {
                let all = commands.into_iter().chain(views);
                page.child(h_flex().flex_wrap().gap_1().children(all))
            })
            .into_any_element()
    }

    /// Offers the forms that plugins have for a file.
    pub fn render_forms_for(&self, path: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut buttons = Vec::new();
        let path = path.strip_prefix("content/")?;
        for (plugin, extensions) in self.now.plugins.iter() {
            let views = extensions
                .iter()
                .filter(|known| known.kind == Kind::View && known.file.as_deref() == Some(path));
            for view in views {
                let (plugin, id, file) = (plugin.clone(), view.id.clone(), path.to_owned());
                buttons.push(
                    Button::new(SharedString::from(format!("form-{}-{id}", plugin.id)))
                        .xsmall()
                        .label(format!("Edit as a form: {}", view.title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_form(plugin.clone(), &id, &file, window, cx);
                        })),
                );
            }
        }
        (!buttons.is_empty()).then(|| {
            h_flex()
                .flex_none()
                .p_1()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(buttons)
                .into_any_element()
        })
    }

    fn open_form(
        &mut self,
        plugin: Plugin,
        view: &str,
        file: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_all(window, cx);
        let (project, view, file) = (self.project.clone(), view.to_owned(), file.to_owned());
        ui::run(
            self,
            "Opening the form",
            window,
            cx,
            move |_| {
                let text = std::fs::read_to_string(plugin.file(&project, &file)?)?;
                let fields = plugin.open(&project, &view, &text)?;
                Ok((plugin, view, file, fields))
            },
            |this, (plugin, view, file, fields), window, cx| {
                let fields = fields
                    .into_iter()
                    .map(|field| {
                        let control = match field.kind {
                            FieldKind::Text | FieldKind::Number => {
                                let text = match &field.value {
                                    Value::String(text) => text.clone(),
                                    Value::Null => String::new(),
                                    value => value.to_string(),
                                };
                                Control::Typed(
                                    cx.new(|cx| InputState::new(window, cx).default_value(text)),
                                )
                            }
                            _ => Control::Chosen(field.value.clone()),
                        };
                        (field, control)
                    })
                    .collect();
                let form = Form {
                    plugin,
                    view,
                    fields,
                };
                this.show(&file, Content::Form(Box::new(form)), window, cx);
            },
        );
    }

    fn set_field(&mut self, at: usize, value: Value, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && let Content::Form(form) = &mut tab.content
            && let Some((_, control)) = form.fields.get_mut(at)
        {
            *control = Control::Chosen(value);
            cx.notify();
        }
    }

    fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Content::Form(form) = &tab.content else {
            return;
        };
        let mut values = BTreeMap::new();
        for (field, control) in &form.fields {
            let value = match control {
                Control::Chosen(value) => value.clone(),
                Control::Typed(input) => {
                    let text = input.read(cx).value().to_string();
                    if field.kind == FieldKind::Number {
                        let Ok(number) = serde_json::from_str::<serde_json::Number>(text.trim())
                        else {
                            let message = format!("{} must be a number", field.label);
                            return ui::fail(&message, window, cx);
                        };
                        Value::Number(number)
                    } else {
                        Value::String(text)
                    }
                }
            };
            values.insert(field.key.clone(), value);
        }
        let (project, plugin) = (self.project.clone(), form.plugin.clone());
        let (view, file) = (form.view.clone(), tab.path.clone());
        ui::run(
            self,
            "Saving the form",
            window,
            cx,
            move |_| {
                let target = plugin.file(&project, &file)?;
                // The rest of the file may have changed since the form was opened.
                let text = std::fs::read_to_string(&target)?;
                let new = plugin.save(&project, &view, &text, &values)?;
                paths::write(&target, new)
            },
            |this, (), window, cx| {
                ui::inform("Saved", window, cx);
                this.refresh(true, window, cx);
            },
        );
    }

    pub fn render_form(&self, path: &str, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let file = format!("content/{path}");
        let rows: Vec<AnyElement> = form
            .fields
            .iter()
            .enumerate()
            .map(|(at, (field, control))| {
                let label: SharedString = field.label.clone().into();
                let control = match control {
                    Control::Typed(input) => Input::new(input)
                        .aria_label(label.clone())
                        .into_any_element(),
                    Control::Chosen(value) if field.kind == FieldKind::Boolean => {
                        Checkbox::new(("field", at))
                            .accessibility_label(label.clone())
                            .checked(value.as_bool() == Some(true))
                            .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                this.set_field(at, Value::Bool(*checked), cx);
                            }))
                            .into_any_element()
                    }
                    Control::Chosen(value) => {
                        let options = field.options.iter().map(|option| {
                            let chosen = Value::String(option.clone());
                            Button::new(SharedString::from(format!("option-{at}-{option}")))
                                .small()
                                .label(option.clone())
                                .selected(*value == chosen)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_field(at, chosen.clone(), cx);
                                }))
                        });
                        let options: Vec<_> = options.collect();
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(options)
                            .into_any_element()
                    }
                };
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().w_56().flex_none().text_sm().child(label))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(control)
                            .when(!field.help.is_empty(), |this| {
                                this.child(ui::note(field.help.clone(), cx))
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .size_full()
            .p_6()
            .gap_3()
            .child(div().text_xl().font_semibold().child(path.to_owned()))
            .child(ui::note(
                format!("Shown by the plugin {}.", form.plugin.name),
                cx,
            ))
            .children(rows)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-form")
                            .small()
                            .primary()
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_form(window, cx);
                            })),
                    )
                    .child(
                        Button::new("form-text")
                            .small()
                            .label("Edit as text")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open(&file, None, window, cx);
                            })),
                    ),
            )
            .overflow_y_scrollbar()
            .into_any_element()
    }
}
