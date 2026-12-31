use anyhow::{Context, Result, bail, ensure};
use rusty_uninstall_engine::{
    TextFilter, leftovers,
    model::{App, Event, Inventory, Method, Source, State},
    work::{self, Job, Outcome},
};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    fs::{File, OpenOptions},
    io::Write,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW},
    System::WindowsProgramming::DRIVE_REMOTE,
};

const PAGE: usize = 40;

struct Prepared {
    ticket: u64,
    expires: Instant,
    app: App,
    method: Method,
}

#[derive(Default)]
pub struct Engine {
    lock: Option<File>,
    blocked: Option<String>,
    state: State,
    inventory: Option<Arc<Inventory>>,
    review: Option<leftovers::Review>,
    job: Option<Job>,
    prepared: Option<Prepared>,
    generation: u64,
    serial: u64,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel();
            let _ = job.handle.join();
        }
    }
}

fn index(r: &Value, field: &str) -> Result<usize> {
    r[field]
        .as_u64()
        .map(|i| i as usize)
        .context("Select a row")
}

fn page(r: &Value, count: usize) -> usize {
    (r["page"].as_u64().unwrap_or_default() as usize).min(count.saturating_sub(1) / PAGE)
}

fn requested_identity(r: &Value, source: Option<Source>) -> Result<Option<String>> {
    let identity: Option<String> = serde_json::from_value(r["identity"].clone())?;
    ensure!(
        identity.is_none() || source.is_some(),
        "Select a registration and its source"
    );
    Ok(identity.map(|id| id.to_lowercase()))
}

fn review_blocker(inventory: Option<&Inventory>, app: &App) -> Option<&'static str> {
    let Some(data) = inventory else {
        return Some("Scan apps in this session before reviewing folders.");
    };
    if data.can_review(app) {
        return None;
    }
    if Source::ALL
        .into_iter()
        .any(|s| (s == Source::Packaged) == (app.source == Source::Packaged) && !data.complete(s))
    {
        return Some("A required source is incomplete. Check Sources and scan again.");
    }
    Some(
        "A matching registration or app name is still listed. Its folders cannot be reviewed as leftovers.",
    )
}

fn app_info(app: &App) -> Value {
    json!({
        "app":app, "method":app.method.label(), "help":app.method.help(),
        "source":app.source.label(), "summary":app.summary()
    })
}

fn report_path(profile: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        crate::store::local(dir) && !dir.components().any(|part| part == Component::ParentDir),
        "Choose a local folder"
    );
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "AUX" | "NUL" | "PRN")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.chars().count() == 1 && suffix.starts_with(char::is_numeric)
            })
        });
    ensure!(
        !stem.is_empty()
            && !device
            && name.trim() == name
            && name.encode_utf16().count() <= 180
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "-_ ().".contains(c))
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")),
        "Choose a .json file name using letters, numbers, spaces, periods, hyphens, underscores or parentheses"
    );
    let root = [u16::from(dir.as_os_str().as_encoded_bytes()[0]), 58, 92, 0];
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOTE,
        "Choose a local folder"
    );
    for part in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = part.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Choose a folder without links or junctions"
        );
    }
    let destination = dir.canonicalize()?;
    for protected in [profile.to_owned(), profile.with_file_name("Uninstall")] {
        if let Ok(protected) = protected.canonicalize() {
            ensure!(
                !destination
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&protected.to_string_lossy()),
                "Choose a destination outside the Uninstall data folders"
            );
        }
    }
    Ok(dir.join(name))
}

impl Engine {
    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        match request["op"].as_str() {
            Some("poll") => return self.poll(),
            Some("stop") => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
                return Ok(json!(true));
            }
            _ => {}
        }
        let dir = crate::data_dir()?;
        if self.lock.is_none() {
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join("session.lock"))?;
            lock.try_lock()
                .context("Another Uninstall preview has this profile open")?;
            match State::load(&dir) {
                Ok(saved) => self.state = saved,
                Err(e) => {
                    self.blocked = Some(format!(
                        "Cannot load history: {e:#}. Tracking and removal are disabled. Repair {} and restart.",
                        dir.join("history.json").display()
                    ))
                }
            }
            self.lock = Some(lock);
        }
        self.run(&dir, request)
    }

    fn inventory(&self) -> Result<&Arc<Inventory>> {
        self.inventory.as_ref().context("Scan apps first")
    }

    fn status(&self) -> Value {
        let sources: Vec<_> = Source::ALL
            .iter()
            .map(|&s| {
                let coverage = self
                    .inventory
                    .as_ref()
                    .and_then(|data| data.coverage.iter().find(|c| c.source == s));
                let mut records = 0;
                let mut missing = 0;
                let mut updates = 0;
                for record in self
                    .state
                    .history
                    .iter()
                    .filter(|record| record.app.source == s)
                {
                    records += 1;
                    if self
                        .inventory
                        .as_ref()
                        .is_some_and(|data| data.scanned == record.at)
                    {
                        match record.event {
                            Event::Missing => missing += 1,
                            Event::VersionChanged | Event::Replaced => updates += 1,
                            _ => {}
                        }
                    }
                }
                json!({
                    "id":s,"label":s.label(),"description":s.description(), "coverage":coverage,
                    "complete":coverage.is_some_and(|c| c.complete()), "records":records,
                    "missing":missing,"updates":updates
                })
            })
            .collect();
        let methods: Vec<_> = [
            Method::Msi,
            Method::Appx,
            Method::Settings,
            Method::Protected,
        ]
        .iter()
        .map(|m| json!({"id":m,"label":m.label()}))
        .collect();
        json!({
            "sources":sources, "methods":methods, "blocked":self.blocked, "generation":self.generation,
            "scanned":self.inventory.as_ref().map(|i| i.scanned),
            "count":self.inventory.as_ref().map_or(0, |i| i.apps.len()),
            "packaged":self.inventory.as_ref().map_or(0, |i| i.apps.iter().filter(|a| a.source == Source::Packaged).count()),
            "records":self.state.history.len(), "reviewing":self.review.is_some()
        })
    }

    fn list_apps(&self, r: &Value) -> Result<Value> {
        let data = self.inventory()?;
        let source: Option<Source> = serde_json::from_value(r["source"].clone())?;
        let identity = requested_identity(r, source)?;
        let method: Option<Method> = serde_json::from_value(r["method"].clone())?;
        let mut search = TextFilter::new(r["query"].as_str().unwrap_or_default());
        let mut rows: Vec<_> = data
            .apps
            .iter()
            .enumerate()
            .filter(|(_, app)| {
                source.is_none_or(|s| app.source == s)
                    && identity
                        .as_ref()
                        .is_none_or(|id| app.id.to_lowercase() == *id)
                    && method.is_none_or(|m| app.method == m)
                    && app.matches(&mut search)
            })
            .collect();
        match r["sort"].as_u64() {
            Some(1) => rows.sort_by_key(|(_, a)| Reverse(a.size)),
            Some(2) => rows.sort_by_key(|(_, a)| Reverse(a.installed.parse::<u32>().ok())),
            _ => {}
        }
        let n = page(r, rows.len());
        let items: Vec<_> = rows.iter().skip(n * PAGE).take(PAGE).map(|(index, app)| json!({
            "index":index, "info":app_info(app), "complete":data.complete(app.source),
            "direct":self.blocked.is_none() && data.complete(app.source) && app.valid() && matches!(app.method, Method::Msi | Method::Appx)
        })).collect();
        Ok(
            json!({"generation":self.generation,"page":n,"count":rows.len(),"pages":rows.len().div_ceil(PAGE),"items":items}),
        )
    }

    fn list_history(&self, r: &Value) -> Result<Value> {
        let mut search = TextFilter::new(r["query"].as_str().unwrap_or_default());
        let category = r["category"].as_u64().unwrap_or_default();
        let source: Option<Source> = serde_json::from_value(r["source"].clone())?;
        let identity = requested_identity(r, source)?;
        let latest = r["latest"] == true;
        let scanned = self.inventory.as_ref().map(|data| data.scanned);
        let rows: Vec<_> = self
            .state
            .history
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                let group = match record.event {
                    Event::Missing => 1,
                    Event::VersionChanged | Event::Replaced => 3,
                    _ => 2,
                };
                (category == 0 || group == category)
                    && (!latest || (group != 2 && Some(record.at) == scanned))
                    && source.is_none_or(|s| s == record.app.source)
                    && identity
                        .as_ref()
                        .is_none_or(|id| record.app.id.to_lowercase() == *id)
                    && (record.app.matches(&mut search) || search.matches(record.event.label()))
            })
            .collect();
        let n = page(r, rows.len());
        let items: Vec<_> = rows
            .iter()
            .skip(n * PAGE)
            .take(PAGE)
            .map(|(index, record)| {
                let identity = record.app.identity();
                let current = self.inventory.as_ref().and_then(|data| {
                    data.apps
                        .iter()
                        .find(|app| app.source == identity.0 && app.id.to_lowercase() == identity.1)
                });
                let missing = record.event == Event::Missing;
                let blocker = if missing {
                    review_blocker(self.inventory.as_deref(), &record.app)
                } else {
                    None
                };
                json!({
                    "index":index, "info":app_info(&record.app), "at":record.at, "exit":record.exit,
                    "event":record.event.label(), "detail":record.event.detail(), "missing":missing,
                    "current":current.map(|app|json!({"name":app.name,"version":app.version})),
                    "ready":missing && blocker.is_none(), "blocker":blocker
                })
            })
            .collect();
        Ok(
            json!({"generation":self.generation,"page":n,"count":rows.len(),"pages":rows.len().div_ceil(PAGE),"items":items}),
        )
    }

    fn review_summary(&self) -> Result<Value> {
        let review = self.review.as_ref().context("Choose a missing app first")?;
        let mut file_count = 0;
        let mut total_bytes = 0u64;
        let folders = review.folders.iter().map(|folder| {
            let bytes = folder.files.iter().fold(0u64,|sum, f|sum.saturating_add(f.bytes));
            file_count += folder.files.len();
            total_bytes = total_bytes.saturating_add(bytes);
            json!({"path":folder.path, "basis":folder.basis, "count":folder.files.len(), "bytes":bytes})
        }).collect::<Vec<_>>();
        Ok(json!({"generation":self.generation,"data":{
            "app":review.app,"checked":review.checked,"inventory_time":review.inventory_time,
            "skipped":review.skipped,"limited":review.limited,"folders":folders,
            "count":file_count,"bytes":total_bytes
        }}))
    }

    fn review_files(&self, r: &Value) -> Result<Value> {
        self.fresh(r)?;
        let review = self.review.as_ref().context("Choose a missing app first")?;
        let selected: Option<usize> = serde_json::from_value(r["folder"].clone())?;
        ensure!(
            selected.is_none_or(|i| i < review.folders.len()),
            "Select a reviewed folder"
        );
        let mut search = TextFilter::new(r["query"].as_str().unwrap_or_default());
        let mut files = review
            .folders
            .iter()
            .enumerate()
            .filter(|(i, _)| selected.is_none_or(|index| index == *i))
            .flat_map(|(folder, group)| {
                group
                    .files
                    .iter()
                    .enumerate()
                    .map(move |(file, data)| (folder, file, data))
            })
            .filter(|(_, _, data)| search.matches(&data.path.to_string_lossy()))
            .collect::<Vec<_>>();
        match r["sort"].as_u64() {
            Some(1) => files.sort_by_key(|(_, _, data)| Reverse(data.modified)),
            Some(2) => {
                files.sort_by_cached_key(|(_, _, data)| data.path.to_string_lossy().to_lowercase())
            }
            _ => files.sort_by_key(|(_, _, data)| Reverse(data.bytes)),
        }
        let bytes = files
            .iter()
            .fold(0u64, |sum, (_, _, data)| sum.saturating_add(data.bytes));
        let n = page(r, files.len());
        let items = files.iter().skip(n*PAGE).take(PAGE).map(|(folder,file,data)|
            json!({"folder":folder,"file":file,"path":data.path,"bytes":data.bytes,"modified":data.modified})
        ).collect::<Vec<_>>();
        Ok(
            json!({"items":items,"count":files.len(),"bytes":bytes,"page":n,"pages":files.len().div_ceil(PAGE)}),
        )
    }

    fn fresh(&self, r: &Value) -> Result<()> {
        ensure!(
            r["generation"].as_u64() == Some(self.generation),
            "This scan has changed. Select the entry again."
        );
        Ok(())
    }

    fn prepare(&mut self, r: &Value) -> Result<Value> {
        self.prepared = None;
        self.fresh(r)?;
        ensure!(
            self.blocked.is_none(),
            "Fix the history file before requesting removal"
        );
        let data = self.inventory()?;
        let app = data
            .apps
            .get(index(r, "index")?)
            .context("Select a scanned app")?
            .clone();
        let method = if r["settings"] == true {
            Method::Settings
        } else {
            ensure!(
                matches!(app.method, Method::Msi | Method::Appx)
                    && app.valid()
                    && data.complete(app.source),
                "Only eligible registrations from complete sources can be removed directly"
            );
            app.method
        };
        self.serial += 1;
        let result = json!({"ticket":self.serial, "info":app_info(&app), "help":method.help()});
        self.prepared = Some(Prepared {
            ticket: self.serial,
            expires: Instant::now() + Duration::from_secs(300),
            app,
            method,
        });
        Ok(result)
    }

    fn poll(&mut self) -> Result<Value> {
        let job = self.job.as_ref().context("No active task")?;
        if !job.handle.is_finished() {
            return Ok(json!({"done":false, "message":job.progress()}));
        }
        let job = self.job.take().context("Task already completed")?;
        let outcome = job.handle.join().map_err(|_| {
            anyhow::anyhow!("Worker stopped. Verify Windows status before retrying.")
        })??;
        self.generation += 1;
        self.prepared = None;
        let (message, event) = match outcome {
            Outcome::Data(update) => {
                self.state = update.state;
                self.inventory = update.inventory.map(Arc::new);
                self.review = None;
                if update.blocked.is_some() {
                    self.blocked = update.blocked;
                }
                (update.message, update.event)
            }
            Outcome::Folders(review) => {
                self.review = Some(review);
                (
                    "Folder review finished. These are suggestions, not proof of ownership.".into(),
                    None,
                )
            }
        };
        Ok(json!({"done":true, "message":message, "event":event, "status":self.status()}))
    }

    fn export(&self, profile: &Path, r: &Value) -> Result<Value> {
        self.fresh(r)?;
        ensure!(r["approved"] == true, "Review the export first");
        let dir = Path::new(r["path"].as_str().context("Choose a folder")?);
        let dest = report_path(
            profile,
            dir,
            r["name"].as_str().context("Name the JSON report")?,
        )?;
        let data = match r["kind"].as_str() {
            Some("inventory") => serde_json::to_vec_pretty(self.inventory()?.as_ref())?,
            Some("history") => {
                ensure!(!self.state.history.is_empty(), "No activity to export");
                serde_json::to_vec_pretty(&self.state.history)?
            }
            Some("review") => {
                serde_json::to_vec_pretty(self.review.as_ref().context("Review a folder first")?)?
            }
            _ => bail!("Choose inventory, history or folder review"),
        };
        let mut file =
            File::create_new(&dest).context("Choose a new report name in a writable folder")?;
        file.write_all(&data)?;
        file.sync_all()?;
        Ok(json!(dest))
    }

    fn run(&mut self, dir: &Path, r: &Value) -> Result<Value> {
        let op = r["op"].as_str().unwrap_or_default();
        ensure!(self.job.is_none(), "Wait for the current task");
        match op {
            "status" => Ok(self.status()),
            "apps" => self.list_apps(r),
            "history" => self.list_history(r),
            "prepare" => self.prepare(r),
            "discard" => {
                if self
                    .prepared
                    .as_ref()
                    .is_some_and(|p| Some(p.ticket) == r["ticket"].as_u64())
                {
                    self.prepared = None;
                }
                Ok(json!(true))
            }
            "scan" => {
                self.prepared = None;
                let (state, dir, track) =
                    (self.state.clone(), dir.to_owned(), self.blocked.is_none());
                self.job = Some(Job::start(true, move |w| {
                    work::scan(w, state, &dir, track)
                })?);
                Ok(json!(true))
            }
            "remove" => {
                let prepared = self
                    .prepared
                    .take()
                    .context("Review an installed app first")?;
                ensure!(
                    self.blocked.is_none() && Instant::now() < prepared.expires,
                    "This review has expired. Review the current registration again."
                );
                ensure!(
                    r["approved"] == true && r["ticket"].as_u64() == Some(prepared.ticket),
                    "Confirm the exact reviewed registration"
                );
                ensure!(
                    prepared.method == Method::Settings || r["acknowledged"] == true,
                    "Acknowledge the risk of data loss before uninstalling"
                );
                let (state, dir) = (self.state.clone(), dir.to_owned());
                self.job = Some(Job::start(false, move |w| {
                    work::remove(w, state, &dir, prepared.app, prepared.method)
                })?);
                Ok(json!(true))
            }
            "review" => {
                self.fresh(r)?;
                ensure!(r["approved"] == true, "Review the folder check first");
                let record = self
                    .state
                    .history
                    .get(index(r, "index")?)
                    .context("Choose a history record")?;
                let data = self.inventory()?.clone();
                ensure!(
                    record.event == Event::Missing && data.can_review(&record.app),
                    "Review requires complete sources and no matching registered app"
                );
                let app = record.app.clone();
                self.prepared = None;
                self.job = Some(Job::start(true, move |w| {
                    w.step("Checking exact product folder metadata…")?;
                    Ok(Outcome::Folders(leftovers::review(app, &data, w)?))
                })?);
                Ok(json!(true))
            }
            "folders" => self.review_summary(),
            "files" => self.review_files(r),
            "clear" => {
                self.fresh(r)?;
                self.review = None;
                self.prepared = None;
                self.generation += 1;
                Ok(self.status())
            }
            "open" => {
                self.fresh(r)?;
                let review = self.review.as_ref().context("Review a folder first")?;
                let folder = review
                    .folders
                    .get(index(r, "folder")?)
                    .context("Select a reviewed folder")?;
                let target = if r["file"].is_null() {
                    folder.path.as_path()
                } else {
                    folder
                        .files
                        .get(index(r, "file")?)
                        .and_then(|f| f.path.parent())
                        .context("Select a reviewed file")?
                };
                leftovers::open(&folder.path, target)?;
                Ok(json!(true))
            }
            "export" => self.export(dir, r),
            _ => bail!("Unknown Uninstall command"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_uninstall_engine::model::Coverage;

    fn app(method: Method) -> App {
        App {
            source: Source::Machine64,
            id: "{12345678-1234-1234-1234-123456789ABC}".into(),
            name: "Fixture Editor".into(),
            publisher: "Example".into(),
            version: "1.0".into(),
            installed: "20251231".into(),
            location: String::new(),
            size: Some(1024),
            package: String::new(),
            method,
        }
    }

    fn inventory(apps: Vec<App>, skipped: usize) -> Arc<Inventory> {
        Arc::new(Inventory {
            scanned: "2026-01-01T00:00:00Z".parse().unwrap(),
            coverage: Source::ALL
                .iter()
                .map(|&source| Coverage {
                    source,
                    count: apps.iter().filter(|a| a.source == source).count(),
                    skipped,
                    error: None,
                })
                .collect(),
            apps,
        })
    }

    #[test]
    fn removal_uses_scanned_targets_and_requires_two_explicit_decisions() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let mut engine = Engine::default();
        engine.inventory = Some(inventory(vec![app(Method::Msi)], 0));
        let prepare = json!({"op":"prepare","index":0,"generation":0,"id":"untrusted"});
        let target = engine.run(dir.path(), &prepare)?;
        assert_eq!(target["info"]["app"]["id"], app(Method::Msi).id);
        let request = json!({"op":"remove","ticket":target["ticket"],"approved":true});
        assert!(engine.run(dir.path(), &request).is_err());
        let mut replay = request;
        replay["acknowledged"] = true.into();
        assert!(engine.run(dir.path(), &replay).is_err());
        assert!(engine.job.is_none());
        Ok(())
    }

    #[test]
    fn protected_incomplete_and_stale_scans_block_direct_actions() -> Result<()> {
        let mut engine = Engine::default();
        for (method, skipped, generation) in [
            (Method::Protected, 0, 0),
            (Method::Msi, 1, 0),
            (Method::Appx, 0, 0),
            (Method::Msi, 0, 2),
        ] {
            engine.inventory = Some(inventory(vec![app(method)], skipped));
            assert!(
                engine
                    .prepare(&json!({"index":0,"generation":generation}))
                    .is_err()
            );
        }
        engine.state.record(&app(Method::Msi), Event::Missing, None);
        assert_eq!(
            engine.list_history(&json!({"category":1}))?["items"][0]["ready"],
            false
        );
        engine.inventory = Some(inventory(vec![], 0));
        assert_eq!(
            engine.list_history(&json!({"category":1}))?["items"][0]["ready"],
            true
        );
        Ok(())
    }

    #[test]
    fn filtered_candidates_keep_original_indices_and_expire_at_end_of_review() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let dir = root.path();
        let folder = |name: &str, bytes: u64| {
            let path = dir.join(name);
            leftovers::Folder {
                files: vec![
                    leftovers::Candidate {
                        path: path.join("readme.txt"),
                        bytes: 1,
                        modified: None,
                    },
                    leftovers::Candidate {
                        path: path.join("saved.dat"),
                        bytes,
                        modified: None,
                    },
                ],
                path,
                basis: "Display name",
            }
        };
        let mut engine = Engine::default();
        let now = chrono::Utc::now();
        engine.review = Some(leftovers::Review {
            app: app(Method::Msi),
            checked: now,
            inventory_time: now,
            skipped: 0,
            limited: false,
            folders: vec![folder("first", 123), folder("second", 456)],
        });
        let summary = engine.run(dir, &json!({"op":"folders"}))?;
        assert_eq!(summary["data"]["count"], 4);
        assert_eq!(summary["data"]["bytes"], 581);
        let files = json!({"op":"files","query":"SAVED","generation":0});
        let rows = engine.run(dir, &files)?;
        assert_eq!(rows["bytes"], 579);
        assert_eq!(rows["items"][0]["folder"], 1);
        assert_eq!(rows["items"][0]["file"], 1);
        assert!(
            engine
                .run(dir, &json!({"op":"files","generation":0,"folder":2}))
                .is_err()
        );
        let reports = dir.join("reports");
        std::fs::create_dir(&reports)?;
        let export = json!({"op":"export","kind":"review","path":reports,
            "name":"All folders.json","approved":true,"generation":0});
        let saved = engine.run(dir, &export)?;
        let data: Value = serde_json::from_slice(&std::fs::read(saved.as_str().unwrap())?)?;
        assert_eq!(data["folders"][0]["files"].as_array().unwrap().len(), 2);
        assert_eq!(data["folders"].as_array().unwrap().len(), 2);
        assert!(engine.run(dir, &export).is_err());
        engine.run(dir, &json!({"op":"clear","generation":0}))?;
        assert!(engine.run(dir, &files).is_err() && engine.run(dir, &export).is_err());
        Ok(())
    }

    #[test]
    fn related_history_requires_source_and_cancelling_a_review_discards_its_ticket() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let dir = root.path();
        let mut engine = Engine::default();
        let mut current = app(Method::Msi);
        engine.state.record(&current, Event::VersionChanged, None);
        engine.state.record(
            &App {
                source: Source::Machine32,
                ..current.clone()
            },
            Event::Missing,
            None,
        );
        current.version = "2.0".to_owned();
        engine.inventory = Some(inventory(vec![current.clone()], 0));
        assert!(
            engine
                .list_history(&json!({"identity":current.id}))
                .is_err()
        );
        let rows = engine
            .list_history(&json!({"identity":current.id.to_lowercase(),"source":current.source}))?;
        assert_eq!(rows["count"], 1);
        assert_eq!(rows["items"][0]["current"]["version"], "2.0");
        let ticket = engine.prepare(&json!({"generation":0,"index":0}))?["ticket"].clone();
        engine.run(dir, &json!({"op":"discard","ticket":ticket}))?;
        assert!(engine.prepared.is_none());
        Ok(())
    }

    #[test]
    fn latest_source_changes_link_only_the_exact_current_registration() -> Result<()> {
        let mut engine = Engine::default();
        let previous = app(Method::Msi);
        let other = App {
            source: Source::Machine32,
            ..previous.clone()
        };
        let missing = App {
            id: "old".into(),
            name: "Old Tool".into(),
            ..app(Method::Settings)
        };
        engine.state.observe(&inventory(
            vec![previous.clone(), other.clone(), missing],
            0,
        ));
        engine.state.record(&previous, Event::Cancelled, Some(1602));
        let updated = App {
            version: "2.0".into(),
            ..previous
        };
        let now = inventory(vec![other, updated.clone()], 0);
        assert_eq!(engine.state.observe(&now), 1);
        engine.inventory = Some(now);

        let coverage = engine.status();
        assert_eq!(coverage["sources"][0]["missing"], 1);
        assert_eq!(coverage["sources"][0]["updates"], 1);
        assert_eq!(coverage["sources"][0]["records"], 3);
        let changes = engine.list_history(&json!({"latest":true,"source":"Machine64"}))?;
        assert_eq!(changes["count"], 2);
        assert_eq!(engine.list_history(&json!({"category":2}))?["count"], 1);

        assert!(engine.list_apps(&json!({"identity":updated.id})).is_err());
        let exact = engine
            .list_apps(&json!({"source":updated.source,"identity":updated.id.to_lowercase()}))?;
        assert_eq!(exact["count"], 1);
        assert_eq!(exact["items"][0]["index"], 1);
        assert_eq!(exact["items"][0]["info"]["app"]["version"], "2.0");
        Ok(())
    }

    #[test]
    fn a_missing_registration_requires_a_complete_absence_check() -> Result<()> {
        let mut engine = Engine::default();
        let app = app(Method::Msi);
        engine.state.record(&app, Event::Missing, None);
        let row = |e: &Engine| -> Result<Value> {
            Ok(e.list_history(&json!({"category":1}))?["items"][0].clone())
        };
        assert!(
            row(&engine)?["blocker"]
                .as_str()
                .unwrap()
                .contains("Scan apps")
        );
        engine.inventory = Some(inventory(vec![], 1));
        assert!(
            row(&engine)?["blocker"]
                .as_str()
                .unwrap()
                .contains("incomplete")
        );
        engine.inventory = Some(inventory(
            vec![App {
                source: Source::User,
                ..app
            }],
            0,
        ));
        assert!(
            row(&engine)?["blocker"]
                .as_str()
                .unwrap()
                .contains("still listed")
        );
        engine.inventory = Some(inventory(vec![], 0));
        assert_eq!(row(&engine)?["ready"], true);
        assert!(row(&engine)?["blocker"].is_null());
        Ok(())
    }

    #[test]
    fn expired_confirmation_cannot_start_a_removal_worker() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let mut engine = Engine::default();
        engine.inventory = Some(inventory(vec![app(Method::Msi)], 0));
        let target = engine.prepare(&json!({"index":0,"generation":0}))?;
        engine.prepared.as_mut().unwrap().expires = Instant::now();
        let result = engine.run(
            root.path(),
            &json!({"op":"remove","ticket":target["ticket"],"approved":true}),
        );
        assert!(result.unwrap_err().to_string().contains("expired"));
        assert!(engine.prepared.is_none() && engine.job.is_none());
        Ok(())
    }

    #[test]
    fn history_exports_require_a_new_local_file_outside_the_profile() -> Result<()> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let dir = root.path().join("profile");
        std::fs::create_dir(&dir)?;
        let mut engine = Engine::default();
        engine
            .state
            .record(&app(Method::Msi), Event::Cancelled, Some(1602));
        let mut export = json!({"op":"export","kind":"history","path":root.path(),"name":"History.json","generation":0});
        assert!(engine.run(&dir, &export).is_err());
        export["approved"] = true.into();
        for invalid in [
            r"..\history.json",
            "data.txt",
            "NUL.json",
            "COM2.json",
            "report:old.json",
        ] {
            export["name"] = invalid.into();
            assert!(engine.run(&dir, &export).is_err());
        }
        export["name"] = "History.json".into();
        export["path"] = json!(dir);
        assert!(engine.run(&dir, &export).is_err());
        export["path"] = json!(root.path());
        let file = root.path().join("History.json");
        assert_eq!(engine.run(&dir, &export)?, json!(file));
        let rows: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
        assert_eq!(rows[0]["exit"], 1602);
        assert!(engine.run(&dir, &export).is_err());
        Ok(())
    }

    #[test]
    fn cancelling_a_scan_preserves_the_last_finished_inventory() -> Result<()> {
        let mut engine = Engine::default();
        let original = inventory(vec![app(Method::Msi)], 0);
        engine.inventory = Some(original.clone());
        engine.generation = 7;
        let (resume, wait) = std::sync::mpsc::channel();
        engine.job = Some(Job::start(true, move |work| {
            wait.recv()?;
            work.step("Comparing registrations")?;
            bail!("Expected the stop request before comparing")
        })?);
        engine.handle(&json!({"op":"stop"}))?;
        resume.send(())?;
        while !engine.job.as_ref().unwrap().handle.is_finished() {
            std::thread::yield_now();
        }
        let cancelled = engine.handle(&json!({"op":"poll"}));
        assert_eq!(cancelled.unwrap_err().to_string(), "Scan cancelled");
        assert!(Arc::ptr_eq(engine.inventory()?, &original));
        assert_eq!(engine.generation, 7);
        assert!(engine.job.is_none());
        Ok(())
    }
}
