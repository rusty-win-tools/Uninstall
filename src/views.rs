use crate::{
    Uninstall,
    model::{App, Event, Method, Source},
};
use pulse_ui::{
    Palette, TextFilter, badge, bytes, egui::*, empty, item, panel, primary, property, row,
    section, small,
};
use std::cmp::Reverse;

#[derive(Default)]
pub struct View {
    pub detail: Option<usize>,
    confirm: Option<Method>,
    acknowledge: bool,
    search: String,
    source: Option<Source>,
    method: Option<Method>,
    sort: usize,
    offset: usize,
    history: String,
    category: usize,
    record: Option<usize>,
    history_offset: usize,
    file_query: String,
    file_offset: usize,
}

impl View {
    pub fn reset_selection(&mut self) {
        self.detail = None;
        self.confirm = None;
        self.record = None;
        self.offset = 0;
        self.history_offset = 0;
        self.file_offset = 0;
        self.file_query.clear();
    }
}

fn pages(ui: &mut Ui, t: Palette, offset: &mut usize, total: usize) -> std::ops::Range<usize> {
    let last = total.saturating_sub(1) / 40;
    *offset = (*offset).min(last);
    if last > 0 {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(*offset > 0, Button::new("Previous"))
                .clicked()
            {
                *offset -= 1;
            }
            ui.label(small(
                t,
                format!("Page {} of {}   ·   {total} matches", *offset + 1, last + 1),
            ));
            if ui
                .add_enabled(*offset < last, Button::new("Next"))
                .clicked()
            {
                *offset += 1;
            }
        });
    }
    *offset * 40..total.min((*offset + 1) * 40)
}

fn show_app(ui: &mut Ui, t: Palette, app: &App) {
    ui.add(Label::new(section(&app.name)).wrap());
    ui.label(app.source.label());
    for (key, value) in [
        ("Version", &app.version),
        ("Publisher", &app.publisher),
        ("Installation date", &app.installed),
        ("Registration ID", &app.id),
        ("Package full name", &app.package),
        ("Recorded location", &app.location),
    ] {
        if !value.is_empty() {
            property(ui, t, key, value);
        }
    }
    if let Some(size) = app.size {
        property(ui, t, "Estimated size", &bytes(size));
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Copy name").clicked() {
            ui.ctx().copy_text(app.name.clone());
        }
        if ui.button("Copy details").clicked() {
            ui.ctx().copy_text(app.summary());
        }
    });
}

impl Uninstall {
    pub fn installed(&mut self, ui: &mut Ui, t: Palette) {
        let Some(inventory) = self.inventory.clone() else {
            panel(ui, t, |ui| {
                ui.label(section("What’s installed on this PC?"));
                ui.label("Read desktop registrations and packaged apps for this account. Select an entry to inspect versions, publisher, size and safe removal options.");
                ui.add_enabled_ui(self.task.is_none(), |ui| {
                    if primary(ui, t, "Read installed apps").clicked() {
                        self.scan(ui.ctx());
                    }
                });
                ui.label(small(t, "Scans save a local comparison baseline. They never start an uninstaller. No app inventory is collected on launch."));
            });
            panel(ui, t, |ui| {
                ui.label(section("After an uninstall"));
                ui.label("Scan again to detect missing registrations, including apps removed outside this tool. Review possible leftover folders separately. No data cleanup runs automatically.");
                if ui.button("View previous history").clicked() {
                    self.page = 1;
                }
            });
            return;
        };
        let packaged = inventory
            .apps
            .iter()
            .filter(|a| a.source == Source::Packaged)
            .count();
        ui.horizontal_wrapped(|ui| {
            badge(
                ui,
                t,
                &format!("{} desktop", inventory.apps.len() - packaged),
            );
            badge(ui, t, &format!("{packaged} packaged"));
            ui.label(small(
                t,
                format!(
                    "Scanned {} UTC",
                    inventory.scanned.format("%Y-%m-%d %H:%M:%S")
                ),
            ));
        });
        if inventory.coverage.iter().any(|s| !s.complete())
            && ui
                .link("Some sources are incomplete. Review source status")
                .clicked()
        {
            self.page = 3;
        }
        let v = &mut self.view;
        panel(ui, t, |ui| {
            let previous = (v.source, v.method, v.sort);
            if pulse_ui::search(
                ui,
                &mut v.search,
                "Search by name, version, publisher, location or ID",
                ui.available_width() - 22.,
            )
            .changed()
            {
                v.offset = 0;
            }
            ui.horizontal_wrapped(|ui| {
                ComboBox::from_id_salt("source")
                    .width(192.)
                    .selected_text(v.source.map_or("All sources", Source::label))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut v.source, None, "All sources");
                        for s in Source::ALL {
                            ui.selectable_value(&mut v.source, Some(s), s.label());
                        }
                    });
                ComboBox::from_id_salt("method")
                    .width(166.)
                    .selected_text(v.method.map_or("All methods", Method::label))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut v.method, None, "All methods");
                        for m in [
                            Method::Msi,
                            Method::Appx,
                            Method::Settings,
                            Method::Protected,
                        ] {
                            ui.selectable_value(&mut v.method, Some(m), m.label());
                        }
                    });
                let sort = ["Name", "Largest first", "Newest first"];
                ComboBox::from_id_salt("sort")
                    .width(126.)
                    .selected_text(sort[v.sort])
                    .show_ui(ui, |ui| {
                        for (i, label) in sort.iter().enumerate() {
                            ui.selectable_value(&mut v.sort, i, *label);
                        }
                    });
                if ui.button("Reset").clicked() {
                    v.search.clear();
                    v.source = None;
                    v.method = None;
                    v.sort = 0;
                    v.offset = 0;
                }
            });
            if previous != (v.source, v.method, v.sort) {
                v.offset = 0;
            }
        });
        let mut text = TextFilter::new(v.search.trim());
        let mut visible: Vec<_> = inventory
            .apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                v.source.is_none_or(|s| s == a.source)
                    && v.method.is_none_or(|m| m == a.method)
                    && a.matches(&mut text)
            })
            .collect();
        match v.sort {
            1 => visible.sort_by_key(|(_, a)| Reverse(a.size)),
            2 => visible.sort_by_key(|(_, a)| Reverse(a.installed.parse::<u32>().ok())),
            _ => {}
        }
        if visible.is_empty() {
            empty(
                ui,
                t,
                "\u{e721}",
                "No matching apps",
                "Reset filters or check source coverage.",
            );
            return;
        }
        panel(ui, t, |ui| {
            ui.label(small(t, format!("{} matches  ·  Select an app for details. Registry dates and sizes are optional estimates.", visible.len())));
            let range = pages(ui, t, &mut v.offset, visible.len());
            let draw =
                |ui: &mut Ui, heading, name: &str, version: &str, publisher: &str, last: &str| {
                    row(
                        ui,
                        t,
                        &[
                            (name, 0.38, Align::Min),
                            (version, 0.19, Align::Min),
                            (publisher, 0.27, Align::Min),
                            (last, 0.16, Align::Max),
                        ],
                        heading,
                        false,
                    )
                };
            draw(
                ui,
                true,
                "Application",
                "Version",
                "Publisher",
                if v.sort == 2 { "Date" } else { "Size" },
            );
            for &(i, app) in &visible[range] {
                let value = if v.sort == 2 {
                    app.installed.clone()
                } else {
                    app.size.map(bytes).unwrap_or_default()
                };
                if draw(ui, false, &app.name, &app.version, &app.publisher, &value)
                    .on_hover_text(format!(
                        "{}\n{}   ·   {}",
                        app.name,
                        app.source.label(),
                        app.method.label()
                    ))
                    .clicked()
                    && self.task.is_none()
                {
                    v.detail = Some(i);
                    v.confirm = None;
                    v.acknowledge = false;
                }
            }
        });
    }

    pub fn details(&mut self, ctx: &Context, t: Palette) {
        let Some(index) = self.view.detail else {
            return;
        };
        let Some(inventory) = self.inventory.clone() else {
            return;
        };
        let app = &inventory.apps[index];
        let v = &mut self.view;
        let mut request = None;
        let modal = Modal::new("app-detail".into()).frame(pulse_ui::card(t)).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 100.).min(660.));
            ScrollArea::vertical().max_height((ctx.content_rect().height() - 128.).max(260.)).show(ui, |ui| {
                if let Some(method) = v.confirm {
                    let settings = method == Method::Settings;
                    ui.label(section(if settings { "Open Installed apps?" } else { "Confirm uninstall" }));
                    ui.label(RichText::new(&app.name).strong().color(t.accent));
                    ui.label(format!("{}   ·   {}   ·   {}", app.version, app.publisher, app.source.label()));
                    ui.add(Label::new(if app.package.is_empty() { &app.id } else { &app.package }).wrap().selectable(true));
                    ui.label(method.help());
                    if !settings {
                        ui.colored_label(t.warning, "Save work, close the app and back up anything important. Windows or the installer can remove settings and app data. This cannot be undone here.");
                        ui.checkbox(&mut v.acknowledge, "I want to uninstall this application.");
                    } else if ui.button("Copy app name").clicked() {
                        ctx.copy_text(app.name.clone());
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Back").clicked() { v.confirm = None; v.acknowledge = false; }
                        ui.add_enabled_ui(settings || v.acknowledge, |ui| {
                            if primary(ui, t, if settings { "Open Settings" } else { "Uninstall now" }).clicked() {
                                request = Some(method);
                            }
                        });
                    });
                } else {
                    show_app(ui, t, app);
                    ui.separator();
                    ui.label(section(app.method.label()));
                    ui.label(app.method.help());
                    let direct = matches!(app.method, Method::Msi | Method::Appx);
                    if direct && !inventory.complete(app.source) {
                        ui.colored_label(t.warning, "This source is incomplete. Scan again before direct removal.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Close").clicked() { v.detail = None; }
                        ui.add_enabled_ui(self.blocked.is_none() && self.task.is_none(), |ui| {
                            if ui.button("Installed apps settings…").clicked() { v.confirm = Some(Method::Settings); }
                            if direct && inventory.complete(app.source) && primary(ui, t, "Uninstall…").clicked() {
                                v.confirm = Some(app.method);
                            }
                        });
                    });
                }
            });
        });
        if modal.should_close() || request.is_some() {
            v.detail = None;
            v.confirm = None;
        }
        if let Some(method) = request {
            self.remove(ctx, app.clone(), method);
        }
    }

    pub fn history(&mut self, ui: &mut Ui, t: Palette, removed_only: bool) {
        let v = &mut self.view;
        let mut target = None;
        panel(ui, t, |ui| {
            if removed_only {
                ui.label(section("Review a missing app"));
                ui.label("Checks exact product folders only after a complete inventory confirms absence. Does not open file contents or remove anything.");
                if self.inventory.is_none() {
                    ui.colored_label(
                        t.warning,
                        "Scan apps in this session before checking leftover folders.",
                    );
                }
            } else {
                ui.label(section("Registration history"));
                ui.label(small(t, "Latest 1,000 observations and actions. Times are UTC. No longer listed means detected absent, not a confirmed uninstall time."));
                ui.horizontal_wrapped(|ui| {
                    for (i, title) in ["All", "Missing", "Requests & results", "Updates"]
                        .into_iter()
                        .enumerate()
                    {
                        if ui.selectable_value(&mut v.category, i, title).changed() {
                            v.history_offset = 0;
                        }
                    }
                });
            }
            if pulse_ui::search(
                ui,
                &mut v.history,
                "Find app, ID or outcome",
                ui.available_width() - 22.,
            )
            .changed()
            {
                v.history_offset = 0;
            }
        });
        let category = if removed_only { 1 } else { v.category };
        let mut text = TextFilter::new(&v.history);
        let visible: Vec<_> = self
            .state
            .history
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let kind = match r.event {
                    Event::Missing => 1,
                    Event::Replaced | Event::VersionChanged => 3,
                    _ => 2,
                };
                (category == 0 || category == kind)
                    && (r.app.matches(&mut text) || text.matches(r.event.label()))
            })
            .collect();
        if visible.is_empty() {
            empty(
                ui,
                t,
                "\u{e81c}",
                "No matching history",
                "The first scan creates a baseline. Scan again after removal, or clear the search and history filters.",
            );
            return;
        }
        panel(ui, t, |ui| {
            let range = pages(ui, t, &mut v.history_offset, visible.len());
            for &(index, record) in &visible[range] {
                let app = &record.app;
                let line = format!(
                    "{}   ·   {}   ·   {}   ·   {}",
                    record.at.format("%Y-%m-%d %H:%M"),
                    record.event.label(),
                    app.source.label(),
                    app.version
                );
                let active = v.record == Some(index);
                if item(ui, t, &app.name, &line, active)
                    .on_hover_text(record.event.detail())
                    .clicked()
                {
                    v.record = (!active).then_some(index);
                }
                if active {
                    show_app(ui, t, app);
                    ui.label(record.event.detail());
                    if let Some(code) = record.exit {
                        ui.monospace(format!("Exit {code} (0x{code:08X})"));
                    }
                }
                if (active || removed_only) && record.event == Event::Missing {
                    let ready = self.inventory.as_ref().is_some_and(|i| i.can_review(app));
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                ready && self.task.is_none(),
                                Button::new("Review folders"),
                            )
                            .clicked()
                        {
                            target = Some(app.clone());
                        }
                        if !ready {
                            ui.label(small(
                                t,
                                "Needs complete sources and no matching installed app.",
                            ));
                        }
                    });
                }
            }
        });
        if let Some(app) = target {
            self.review(ui.ctx(), app);
        }
    }

    pub fn leftovers(&mut self, ui: &mut Ui, t: Palette) {
        let Some(review) = self.review.clone() else {
            self.history(ui, t, true);
            return;
        };
        panel(ui, t, |ui| {
            ui.label(section(&review.app.name));
            ui.label(small(
                t,
                format!(
                    "Inventory {}   ·   Reviewed {} UTC",
                    review.inventory_time.format("%Y-%m-%d %H:%M"),
                    review.checked.format("%Y-%m-%d %H:%M")
                ),
            ));
            ui.colored_label(t.warning, "Candidates only. Folders can be shared or contain personal data. Inspect before acting. This tool never deletes leftover files.");
            if review.skipped > 0 || review.limited {
                ui.label(format!(
                    "{} inaccessible, offline or redirected entries skipped. {}",
                    review.skipped,
                    if review.limited {
                        "Depth or entry limit reached."
                    } else {
                        ""
                    }
                ));
            }
            if ui.button("Choose another app").clicked() {
                self.review = None;
            }
        });
        if review.folders.is_empty() {
            empty(
                ui,
                t,
                "\u{e8b7}",
                "No matching folders found",
                "Only exact, unshared locations are checked. Other files may exist elsewhere.",
            );
            return;
        }
        let mut open = None;
        for folder in &review.folders {
            panel(ui, t, |ui| {
                ui.label(RichText::new(folder.path.display().to_string()).strong());
                let size = folder
                    .files
                    .iter()
                    .fold(0u64, |total, file| total.saturating_add(file.bytes));
                ui.label(small(
                    t,
                    format!(
                        "{}   ·   {} files   ·   {}",
                        folder.basis,
                        folder.files.len(),
                        bytes(size)
                    ),
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(self.task.is_none(), Button::new("Open folder"))
                        .clicked()
                    {
                        open = Some((folder.path.clone(), folder.path.clone()));
                    }
                    if ui.button("Copy path").clicked() {
                        ui.ctx().copy_text(folder.path.display().to_string());
                    }
                });
            });
        }
        panel(ui, t, |ui| {
            let v = &mut self.view;
            if pulse_ui::search(
                ui,
                &mut v.file_query,
                "Filter candidate paths",
                ui.available_width() - 22.,
            )
            .changed()
            {
                v.file_offset = 0;
            }
            let mut text = TextFilter::new(&v.file_query);
            let files: Vec<_> = review
                .folders
                .iter()
                .flat_map(|folder| folder.files.iter().map(move |file| (folder, file)))
                .filter(|(_, file)| text.matches(&file.path.to_string_lossy()))
                .collect();
            if files.is_empty() {
                ui.label("No matching files.");
            }
            let range = pages(ui, t, &mut v.file_offset, files.len());
            for &(folder, file) in &files[range] {
                let path = file.path.display().to_string();
                let when = file
                    .modified
                    .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_else(|| "Unknown date".into());
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.task.is_none(), Button::new("Show folder"))
                        .clicked()
                        && let Some(parent) = file.path.parent()
                    {
                        open = Some((folder.path.clone(), parent.into()));
                    }
                    let name = file.path.file_name().unwrap_or_default().to_string_lossy();
                    let detail = format!("{}   ·   {}   ·   {}", bytes(file.bytes), when, path);
                    if item(ui, t, &name, &detail, false)
                        .on_hover_text(format!("Copy path\n{path}"))
                        .clicked()
                    {
                        ui.ctx().copy_text(path);
                    }
                });
            }
        });
        if let Some((root, path)) = open {
            self.open(ui.ctx(), root, path);
        }
    }

    pub fn sources(&self, ui: &mut Ui, t: Palette) {
        ui.label("A partial or unavailable source never replaces its previous comparison baseline. Registry views describe where a registration was found, not the app’s actual architecture.");
        for source in Source::ALL {
            panel(ui, t, |ui| {
                ui.label(section(source.label()));
                ui.label(small(t, source.description()));
                if let Some(status) = self
                    .inventory
                    .as_ref()
                    .and_then(|i| i.coverage.iter().find(|c| c.source == source))
                {
                    if let Some(e) = &status.error {
                        ui.colored_label(t.warning, format!("Unavailable: {e}"));
                    } else {
                        ui.label(format!("{} registrations", status.count));
                        if status.skipped > 0 {
                            ui.colored_label(
                                t.warning,
                                format!(
                                    "{} unreadable, invalid or duplicate rows skipped.",
                                    status.skipped
                                ),
                            );
                        }
                    }
                } else {
                    ui.label("No current scan.");
                }
            });
        }
    }
}
