#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod inventory;
mod leftovers;
mod model;
mod registry;
mod views;
mod windows;
mod work;

use model::{App, Inventory, Method, State};
use pulse_ui::{Shell, body, eframe, egui::*, header, primary};
use std::{path::PathBuf, sync::Arc};
use work::{Done, Export, Task, Work};

const NAV: &[(&str, &str)] = &[
    ("\u{e71d}", "Installed apps"),
    ("\u{e81c}", "History"),
    ("\u{e8b7}", "Leftovers"),
    ("\u{e946}", "Sources"),
];

fn main() {
    pulse_ui::run("Uninstall", |cc, shell| {
        let dir = shell.dir.clone();
        let mut app = Uninstall {
            shell,
            page: 0,
            state: State::default(),
            inventory: None,
            review: None,
            task: None,
            view: views::View::default(),
            blocked: None,
            message: None,
            loading: true,
        };
        app.start(&cc.egui_ctx, "Reading local history…", false, move |_| {
            Ok(Done::History(State::load(&dir)?))
        });
        app
    });
}

struct Uninstall {
    shell: Shell,
    state: State,
    inventory: Option<Arc<Inventory>>,
    review: Option<Arc<leftovers::Review>>,
    task: Option<Task>,
    page: usize,
    view: views::View,
    blocked: Option<String>,
    message: Option<String>,
    loading: bool,
}

impl Uninstall {
    fn start(
        &mut self,
        ctx: &Context,
        label: &str,
        cancelable: bool,
        run: impl FnOnce(&Work) -> anyhow::Result<Done> + Send + 'static,
    ) {
        if self.task.is_some() {
            return;
        }
        match Task::start(ctx, label, cancelable, run) {
            Ok(task) => self.task = Some(task),
            Err(e) => self.failure(format!("Could not start task: {e:#}")),
        }
    }

    fn failure(&mut self, error: String) {
        if self.loading {
            self.blocked = Some(format!(
                "Cannot load history: {error}. Tracking and uninstall are disabled. Check {} and restart.",
                self.shell.dir.join("history.json").display()
            ));
            self.loading = false;
        } else {
            self.message = Some(error);
        }
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(result) = self.task.as_mut().and_then(|t| t.poll(ctx)) else {
            return;
        };
        self.task = None;
        match result {
            Ok(Done::History(state)) => {
                self.state = state;
                self.loading = false;
            }
            Ok(Done::Data(data)) => {
                self.state = data.state;
                self.inventory = data.inventory;
                self.review = None;
                self.view.reset_selection();
                self.message = Some(data.message);
                if data.blocked.is_some() {
                    self.blocked = data.blocked;
                }
            }
            Ok(Done::Review(review)) => {
                self.review = Some(review);
                self.page = 2;
                self.view.reset_selection();
                self.message = None;
            }
            Ok(Done::Message(message)) => self.shell.notice(message),
            Err(e) => self.failure(format!("{e:#}")),
        }
    }

    fn scan(&mut self, ctx: &Context) {
        let state = self.state.clone();
        let dir = self.shell.dir.clone();
        let track = self.blocked.is_none();
        self.start(ctx, "Reading installed applications…", true, move |w| {
            work::scan(w, state, dir, track)
        });
    }

    fn remove(&mut self, ctx: &Context, app: App, method: Method) {
        if self.blocked.is_some()
            || !self.inventory.as_ref().is_some_and(|i| {
                i.apps.contains(&app) && (method == Method::Settings || i.complete(app.source))
            })
        {
            self.shell.notice("Scan again to verify this registration.");
            return;
        }
        let state = self.state.clone();
        let dir = self.shell.dir.clone();
        self.start(ctx, "Checking the confirmed request…", false, move |w| {
            work::remove(w, state, dir, app, method)
        });
    }

    fn review(&mut self, ctx: &Context, target: App) {
        let Some(inventory) = self.inventory.clone() else {
            return;
        };
        self.start(
            ctx,
            "Checking candidate folder metadata…",
            true,
            move |w| {
                Ok(Done::Review(Arc::new(leftovers::review(
                    target, &inventory, w,
                )?)))
            },
        );
    }

    fn open(&mut self, ctx: &Context, root: PathBuf, path: PathBuf) {
        self.start(ctx, "Checking the selected folder…", true, move |w| {
            w.check()?;
            leftovers::open(&root, &path)?;
            Ok(Done::Message("Folder sent to File Explorer.".into()))
        });
    }

    fn export(&mut self, ctx: &Context) {
        let data = match self.page {
            0 => self.inventory.clone().map(Export::Inventory),
            1 => Some(Export::History(self.state.history.clone())),
            2 => self.review.clone().map(Export::Review),
            _ => None,
        };
        if let Some(data) = data {
            self.start(ctx, "Preparing JSON export…", true, move |w| data.run(w));
        }
    }
}

impl eframe::App for Uninstall {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        if self.task.is_none()
            && self.view.detail.is_none()
            && ctx.input(|i| i.key_pressed(Key::F5))
        {
            self.scan(ctx);
        }
        self.shell
            .nav(ctx, &mut self.page, NAV, "F5   Scan apps\nCtrl+F   Search");
        let t = self.shell.t;
        body(t).show(ctx, |ui| {
            header(ui, NAV[self.page].1, |ui| {
                ui.add_enabled_ui(self.task.is_none(), |ui| {
                    if primary(ui, t, "Scan apps").clicked() {
                        self.scan(ctx);
                    }
                    let export = match self.page {
                        0 if self.inventory.is_some() => Some("Export inventory…"),
                        1 if !self.state.history.is_empty() => Some("Export history…"),
                        2 if self.review.is_some() => Some("Export review…"),
                        _ => None,
                    };
                    if let Some(label) = export
                        && ui.button(label).on_hover_text("Save the full list, including private paths and identifiers, to a new JSON file. Filters do not limit exports.").clicked() {
                        self.export(ctx);
                    }
                });
            });
            if let Some(task) = &self.task {
                task.show(ui, t);
            }
            ScrollArea::vertical().auto_shrink([false, false]).id_salt(("page", self.page)).show(ui, |ui| {
                if let Some(blocked) = &self.blocked {
                    ui.colored_label(t.warning, blocked);
                }
                if let Some(message) = &self.message
                    && ui.horizontal_wrapped(|ui| {
                        let dismiss = ui.small_button("Dismiss").clicked();
                        ui.add(Label::new(message).wrap());
                        dismiss
                    }).inner {
                    self.message = None;
                }
                match self.page {
                    0 => self.installed(ui, t),
                    1 => self.history(ui, t, false),
                    2 => self.leftovers(ui, t),
                    _ => self.sources(ui, t),
                }
            });
        });
        self.details(ctx, t);
        self.shell.finish(ctx);
    }
}
