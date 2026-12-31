use crate::{
    inventory, leftovers,
    model::{App, Event, Inventory, Method, State},
    windows,
};
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Default)]
pub struct Work {
    stop: AtomicBool,
    progress: Mutex<String>,
}

impl Work {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), "Scan cancelled");
        Ok(())
    }

    pub fn step(&self, label: &str) -> Result<()> {
        self.check()?;
        label.clone_into(&mut self.progress.lock().unwrap());
        Ok(())
    }
}

pub struct Update {
    pub state: State,
    pub inventory: Option<Inventory>,
    pub message: String,
    pub event: Option<Event>,
    pub blocked: Option<String>,
}

pub enum Outcome {
    Data(Update),
    Folders(leftovers::Review),
}

pub struct Job {
    work: Arc<Work>,
    cancelable: bool,
    pub handle: JoinHandle<Result<Outcome>>,
}

impl Job {
    pub fn start(
        cancelable: bool,
        action: impl FnOnce(&Work) -> Result<Outcome> + Send + 'static,
    ) -> Result<Self> {
        let work = Arc::new(Work::default());
        let active = work.clone();
        let handle = thread::Builder::new()
            .name("Uninstall".into())
            .spawn(move || action(&active))?;
        Ok(Self {
            work,
            cancelable,
            handle,
        })
    }

    pub fn cancel(&self) {
        if self.cancelable {
            self.work.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn progress(&self) -> String {
        self.work.progress.lock().unwrap().clone()
    }
}

fn persist(state: &State, dir: &Path) -> Option<String> {
    state.save(dir).err().map(|e| {
        format!(
            "History could not be saved: {e:#}. Tracking and removals are disabled until restart."
        )
    })
}

fn observed(
    mut state: State,
    inventory: Inventory,
    dir: &Path,
    track: bool,
    mut message: String,
    event: Option<Event>,
) -> Outcome {
    let blocked = if track {
        let missing = state.observe(&inventory);
        message.push_str(&format!(
            "{} listed. {missing} registrations missing since previous complete scans.",
            inventory.apps.len()
        ));
        persist(&state, dir)
    } else {
        message.push_str("Read-only scan. No history recorded.");
        None
    };
    Outcome::Data(Update {
        state,
        inventory: Some(inventory),
        message,
        event,
        blocked,
    })
}

pub fn scan(work: &Work, state: State, dir: &Path, track: bool) -> Result<Outcome> {
    let data = inventory::collect(work)?;
    work.step("Comparing registrations…")?;
    Ok(observed(state, data, dir, track, String::new(), None))
}

pub fn remove(
    work: &Work,
    mut state: State,
    dir: &Path,
    app: App,
    method: Method,
) -> Result<Outcome> {
    if method != Method::Settings {
        state.record(&app, Event::Requested, None);
        state
            .save(dir)
            .context("Could not record the request. Removal was not started.")?;
    }
    work.step("Waiting for Windows. Complete any installer prompts.")?;
    let (event, exit, error) = match windows::remove(work, &app, method) {
        Ok((event, code)) => (event, code, String::new()),
        Err(error) => (Event::Failed, None, format!("{error:#} ")),
    };
    state.record(&app, event, exit);
    let mut message = format!(
        "{}: {}. {error}{} ",
        app.name,
        event.label(),
        event.detail()
    );
    if let Some(code) = exit {
        message.push_str(&format!("Exit {code} (0x{code:08X}). "));
    }
    let blocked = persist(&state, dir);
    if method != Method::Settings && blocked.is_none() {
        work.step("Rechecking installed apps…")?;
        match inventory::collect(work) {
            Ok(data) => return Ok(observed(state, data, dir, true, message, Some(event))),
            Err(e) => message.push_str(&format!("Could not recheck: {e:#}. Scan again.")),
        }
    }
    Ok(Outcome::Data(Update {
        state,
        inventory: None,
        message,
        event: Some(event),
        blocked,
    }))
}
