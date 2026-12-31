use crate::{
    inventory, leftovers,
    model::{App, Event, Inventory, Method, Record, State},
    windows,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use pulse_ui::{Palette, egui::*, small};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Work {
    stop: AtomicBool,
    label: Mutex<String>,
}

impl Work {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), "Cancelled");
        Ok(())
    }

    pub fn step(&self, text: &str) -> Result<()> {
        self.check()?;
        *self.label.lock().unwrap() = text.into();
        Ok(())
    }
}

pub struct Update {
    pub state: State,
    pub inventory: Option<Arc<Inventory>>,
    pub message: String,
    pub blocked: Option<String>,
}

pub enum Done {
    History(State),
    Data(Update),
    Review(Arc<leftovers::Review>),
    Message(String),
}

pub enum Export {
    Inventory(Arc<Inventory>),
    History(Vec<Record>),
    Review(Arc<leftovers::Review>),
}

impl Export {
    pub fn run(self, work: &Work) -> Result<Done> {
        let (name, data) = match self {
            Self::Inventory(data) => (
                "Installed-apps.json",
                serde_json::to_vec_pretty(data.as_ref())?,
            ),
            Self::History(log) => ("Uninstall-history.json", serde_json::to_vec_pretty(&log)?),
            Self::Review(review) => (
                "Leftover-review.json",
                serde_json::to_vec_pretty(review.as_ref())?,
            ),
        };
        work.check()?;
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(name)
            .add_filter("JSON data", &["json"])
            .save_file()
        else {
            return Ok(Done::Message("Export cancelled.".into()));
        };
        ensure!(
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json")),
            "Choose a .json file"
        );
        work.step("Saving a new file…")?;
        let mut file =
            File::create_new(&path).context("Choose a new filename in a writable folder")?;
        file.write_all(&data)?;
        file.sync_all()?;
        Ok(Done::Message(format!("Saved {}", path.display())))
    }
}

fn save(state: &State, dir: &Path) -> Option<String> {
    state.save(dir).err().map(|e| format!("History could not be saved: {e:#}. Tracking and uninstall actions are disabled until restart. Check {}.", dir.display()))
}

fn finish_scan(
    mut state: State,
    inventory: Inventory,
    dir: &Path,
    track: bool,
    mut message: String,
) -> Done {
    let blocked = if track {
        let missing = state.observe(&inventory);
        message.push_str(&format!("{} apps listed. {missing} registrations no longer listed since the previous complete checks.", inventory.apps.len()));
        save(&state, dir)
    } else {
        message.push_str("Read-only scan; no history recorded.");
        None
    };
    Done::Data(Update {
        inventory: Some(Arc::new(inventory)),
        state,
        message,
        blocked,
    })
}

pub fn scan(work: &Work, state: State, dir: PathBuf, track: bool) -> Result<Done> {
    let inventory = inventory::collect(work)?;
    work.step("Comparing registrations…")?;
    Ok(finish_scan(state, inventory, &dir, track, String::new()))
}

pub fn remove(
    work: &Work,
    mut state: State,
    dir: PathBuf,
    app: App,
    method: Method,
) -> Result<Done> {
    if method != Method::Settings {
        state.record(&app, Event::Requested, None);
        state
            .save(&dir)
            .context("Uninstall not started; could not record the request")?;
    }
    work.step("Waiting for Windows. Finish any prompts in Windows Installer or Settings.")?;
    let (event, exit, error) = match windows::remove(work, &app, method) {
        Ok((event, exit)) => (event, exit, String::new()),
        Err(e) => (Event::Failed, None, format!(" {e:#}")),
    };
    let mut message = format!(
        "{}: {}.{error} {} ",
        app.name,
        event.label(),
        event.detail()
    );
    state.record(&app, event, exit);
    let blocked = save(&state, &dir);
    if method != Method::Settings && blocked.is_none() {
        work.step("Rechecking installed apps…")?;
        match inventory::collect(work) {
            Ok(inventory) => return Ok(finish_scan(state, inventory, &dir, true, message)),
            Err(e) => message.push_str(&format!(
                "Could not recheck automatically: {e:#}. Scan again."
            )),
        }
    }
    Ok(Done::Data(Update {
        state,
        inventory: None,
        message,
        blocked,
    }))
}

pub struct Task {
    work: Arc<Work>,
    since: Instant,
    cancelable: bool,
    closing: bool,
    rx: Receiver<Result<Done>>,
}

impl Task {
    pub fn start(
        ctx: &Context,
        label: &str,
        cancelable: bool,
        run: impl FnOnce(&Work) -> Result<Done> + Send + 'static,
    ) -> Result<Self> {
        let ctx = ctx.clone();
        let work = Arc::new(Work {
            stop: AtomicBool::new(false),
            label: Mutex::new(label.into()),
        });
        let worker = work.clone();
        let (tx, rx) = sync_channel(1);
        thread::Builder::new()
            .name("Uninstall worker".into())
            .spawn(move || {
                let _ = tx.send(run(&worker));
                ctx.request_repaint();
            })?;
        Ok(Self {
            work,
            since: Instant::now(),
            cancelable,
            closing: false,
            rx,
        })
    }

    pub fn poll(&mut self, ctx: &Context) -> Option<Result<Done>> {
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = true;
            if self.cancelable {
                self.work.stop.store(true, Ordering::Relaxed);
            }
        }
        let result = match self.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(anyhow!(
                "Task stopped unexpectedly. Verify installed apps before trying again."
            )),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return None;
            }
        };
        if self.closing {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        Some(result)
    }

    pub fn show(&self, ui: &mut Ui, t: Palette) {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(small(
                t,
                format!(
                    "{}   ·   {} s",
                    self.work.label.lock().unwrap(),
                    self.since.elapsed().as_secs()
                ),
            ));
            if self.cancelable {
                if self.work.stop.load(Ordering::Relaxed) {
                    ui.label("Stopping. Close any file picker.");
                } else if ui.button("Cancel").clicked() {
                    self.work.stop.store(true, Ordering::Relaxed);
                }
            } else if self.closing {
                ui.label("Waiting for Windows before closing.");
            }
        });
    }
}
