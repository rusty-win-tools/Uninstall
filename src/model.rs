use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
};

pub type Time = DateTime<Utc>;
pub const MAX_APPS: usize = 15_000;
const MAX_LOG: usize = 1000;
const STATE_LIMIT: usize = 24 * 1024 * 1024;
const DATA: &str = "history.json";
const FORMAT: &str = "rusty.uninstall/1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub enum Source {
    Machine64,
    Machine32,
    User,
    User32,
    Packaged,
}

impl Source {
    pub const ALL: [Self; 5] = [
        Self::Machine64,
        Self::Machine32,
        Self::User,
        Self::User32,
        Self::Packaged,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Machine64 => "Machine · 64-bit view",
            Self::Machine32 => "Machine · 32-bit view",
            Self::User => "Current user",
            Self::User32 => "User · 32-bit view",
            Self::Packaged => "Packaged · current user",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Machine64 => "HKLM uninstall registrations in the native 64-bit registry view.",
            Self::Machine32 => {
                "HKLM uninstall registrations in the redirected 32-bit registry view."
            }
            Self::User => {
                "Current user’s uninstall registry key. The view is shared on most Windows versions."
            }
            Self::User32 => {
                "Explicit Wow6432Node registrations under the current user’s Software key."
            }
            Self::Packaged => {
                "Main packages registered to this account. Does not enumerate other users, frameworks, dependencies or resource packs."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Method {
    Msi,
    Appx,
    Settings,
    Protected,
}

impl Method {
    pub fn label(self) -> &'static str {
        match self {
            Self::Msi => "Windows Installer",
            Self::Appx => "Remove package",
            Self::Settings => "Installed apps",
            Self::Protected => "Protected",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Self::Msi => {
                "Verifies this registration and the installed MSI product name, then starts Windows Installer for this exact product code. Windows may prompt for permission."
            }
            Self::Appx => {
                "Removes the exact package registration for the current account only. Windows may also remove local app data."
            }
            Self::Settings => {
                "Opens Windows Settings > Apps. Find the app by name and choose Uninstall there, then return and scan again. No registry command is executed."
            }
            Self::Protected => {
                "This registration is protected or not eligible for direct removal. No direct uninstall is available."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub source: Source,
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub installed: String,
    pub location: String,
    pub size: Option<u64>,
    pub package: String,
    pub method: Method,
}

impl App {
    pub fn identity(&self) -> (Source, String) {
        (self.source, self.id.to_lowercase())
    }

    pub fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && !self.id.trim().is_empty()
            && self.location.len() <= 4096
            && [
                &self.id,
                &self.name,
                &self.publisher,
                &self.version,
                &self.installed,
                &self.package,
            ]
            .iter()
            .all(|s| s.len() <= 1024 && !s.chars().any(char::is_control))
            && !self.id.contains('\\')
            && match self.method {
                Method::Msi => self.source != Source::Packaged && product_code(&self.id),
                Method::Appx => self.source == Source::Packaged && package_matches(self),
                Method::Settings | Method::Protected => true,
            }
    }

    pub fn matches(&self, text: &mut pulse_ui::TextFilter) -> bool {
        [
            &self.name,
            &self.publisher,
            &self.version,
            &self.id,
            &self.package,
            &self.location,
            &self.installed,
            self.source.label(),
            self.method.label(),
        ]
        .iter()
        .any(|s| text.matches(s))
    }

    pub fn summary(&self) -> String {
        format!(
            "{}\n{}\nVersion: {}\nPublisher: {}\nID: {}\nPackage: {}\nInstall date: {}\nLocation: {}",
            self.name,
            self.source.label(),
            self.version,
            self.publisher,
            self.id,
            self.package,
            self.installed,
            self.location
        )
    }
}

pub fn product_code(id: &str) -> bool {
    id.len() == 38
        && id.bytes().enumerate().all(|(i, b)| match i {
            0 => b == b'{',
            37 => b == b'}',
            9 | 14 | 19 | 24 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        && id != "{00000000-0000-0000-0000-000000000000}"
}

pub fn package_matches(app: &App) -> bool {
    let parts: Vec<_> = app.package.split('_').collect();
    let [name, version, arch, resource, publisher] = parts.as_slice() else {
        return false;
    };
    let token = |value: &str| {
        value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    };
    (3..=50).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && token(name)
        && *name == app.name
        && *version == app.version
        && version.split('.').count() == 4
        && version
            .split('.')
            .all(|n| n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u16>().is_ok())
        && matches!(
            *arch,
            "x86" | "x64" | "arm" | "arm64" | "neutral" | "x86a64"
        )
        && token(resource)
        && publisher.len() == 13
        && publisher.bytes().all(|b| b.is_ascii_alphanumeric())
        && format!("{name}_{publisher}") == app.id
}

#[derive(Debug, Serialize)]
pub struct Coverage {
    pub source: Source,
    pub count: usize,
    pub skipped: usize,
    pub error: Option<String>,
}

impl Coverage {
    pub fn complete(&self) -> bool {
        self.skipped == 0 && self.error.is_none()
    }
}

#[derive(Debug, Serialize)]
pub struct Inventory {
    pub scanned: Time,
    pub apps: Vec<App>,
    pub coverage: Vec<Coverage>,
}

impl Inventory {
    pub fn complete(&self, source: Source) -> bool {
        self.coverage
            .iter()
            .any(|c| c.source == source && c.complete())
    }

    pub fn can_review(&self, app: &App) -> bool {
        fn same(a: &str, b: &str) -> bool {
            a.eq_ignore_ascii_case(b)
                || ((!a.is_ascii() || !b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
        }
        let packaged = app.source == Source::Packaged;
        Source::ALL
            .iter()
            .filter(|&&s| (s == Source::Packaged) == packaged)
            .all(|s| self.complete(*s))
            && !self.apps.iter().any(|other| {
                (other.source == Source::Packaged) == packaged
                    && ((app.source == other.source && same(&app.id, &other.id))
                        || same(&app.name, &other.name))
            })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Event {
    Missing,
    Replaced,
    VersionChanged,
    Requested,
    SettingsOpened,
    Completed,
    Restart,
    Cancelled,
    Failed,
    Changed,
}

impl Event {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "No longer listed",
            Self::Replaced => "Registration replaced",
            Self::VersionChanged => "Version changed",
            Self::Requested => "Uninstall requested",
            Self::SettingsOpened => "Settings opened",
            Self::Completed => "Installer completed",
            Self::Restart => "Restart needed",
            Self::Cancelled => "Cancelled",
            Self::Failed => "Request failed",
            Self::Changed => "Target changed",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Missing => {
                "Absent on a later complete scan of this source. This is a detection time, not proof of when or why the registration disappeared."
            }
            Self::Replaced => {
                "Another registration with the same name and publisher is present. This may be an upgrade, not a removal."
            }
            Self::VersionChanged => {
                "The version on this registration changed. The earlier version is shown."
            }
            Self::Requested => {
                "A confirmed request was recorded before launch. A request alone does not mean removal succeeded."
            }
            Self::SettingsOpened => {
                "Windows Settings opened. Complete the uninstall there, then scan again to check for removal."
            }
            Self::Completed => {
                "The Windows operation returned success. Verify the registration is absent on the next complete scan."
            }
            Self::Restart => {
                "Windows Installer reported that a restart is required. Save work, restart when ready and scan again."
            }
            Self::Cancelled => "Windows Installer cancelled the request.",
            Self::Failed => {
                "Windows did not complete the operation. Check permissions, policy and whether the app is in use. You can use Windows Settings instead."
            }
            Self::Changed => {
                "The live target no longer matched the reviewed app. No uninstall was started. Scan again or use Installed apps in Settings."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub at: Time,
    pub app: App,
    pub event: Event,
    pub exit: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    format: String,
    baseline: Vec<App>,
    pub history: Vec<Record>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            format: FORMAT.into(),
            baseline: Vec::new(),
            history: Vec::new(),
        }
    }
}

impl State {
    fn validate(&self) -> Result<()> {
        let unique: BTreeSet<_> = self.baseline.iter().map(App::identity).collect();
        ensure!(
            self.format == FORMAT
                && self.baseline.len() <= MAX_APPS
                && unique.len() == self.baseline.len()
                && self.history.len() <= MAX_LOG
                && self
                    .baseline
                    .iter()
                    .chain(self.history.iter().map(|r| &r.app))
                    .all(App::valid),
            "Invalid or unsupported history data"
        );
        Ok(())
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let file = match File::open(dir.join(DATA)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        let mut bytes = Vec::new();
        file.take(STATE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= STATE_LIMIT, "History exceeds 24 MiB");
        let state: Self = serde_json::from_slice(&bytes)?;
        state.validate()?;
        Ok(state)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        self.validate()?;
        let data = serde_json::to_vec(self)?;
        ensure!(data.len() <= STATE_LIMIT, "History exceeds 24 MiB");
        pulse_ui::save(&dir.join(DATA), data).context("Could not save history.json")
    }

    pub fn record(&mut self, app: &App, event: Event, exit: Option<u32>) {
        self.history.insert(
            0,
            Record {
                at: Utc::now(),
                app: app.clone(),
                event,
                exit,
            },
        );
        self.history.truncate(MAX_LOG);
    }

    pub fn observe(&mut self, current: &Inventory) -> usize {
        let live: BTreeMap<_, _> = current.apps.iter().map(|a| (a.identity(), a)).collect();
        let names: BTreeSet<_> = current
            .apps
            .iter()
            .map(|a| (a.name.to_lowercase(), a.publisher.to_lowercase()))
            .collect();
        let mut changes = vec![];
        let mut missing = 0;
        for old in &self.baseline {
            if !current.complete(old.source) {
                continue;
            }
            let event = match live.get(&old.identity()) {
                Some(app)
                    if !old.version.is_empty()
                        && !app.version.is_empty()
                        && app.version != old.version =>
                {
                    Event::VersionChanged
                }
                Some(_) => continue,
                None if names
                    .contains(&(old.name.to_lowercase(), old.publisher.to_lowercase())) =>
                {
                    Event::Replaced
                }
                None => {
                    missing += 1;
                    Event::Missing
                }
            };
            changes.push(Record {
                at: current.scanned,
                app: old.clone(),
                event,
                exit: None,
            });
        }
        self.baseline.retain(|a| !current.complete(a.source));
        self.baseline.extend(
            current
                .apps
                .iter()
                .filter(|a| current.complete(a.source))
                .cloned(),
        );
        changes.append(&mut self.history);
        changes.truncate(MAX_LOG);
        self.history = changes;
        missing
    }
}

#[cfg(test)]
pub(crate) fn app() -> App {
    App {
        id: "{01234567-89AB-CDEF-0123-456789ABCDEF}".into(),
        source: Source::Machine64,
        name: "Studio Pro".into(),
        publisher: "North Labs".into(),
        version: "2.0".into(),
        installed: "20260205".into(),
        location: r"C:\Program Files\Studio Pro".into(),
        size: Some(1024),
        package: String::new(),
        method: Method::Msi,
    }
}

#[cfg(test)]
pub(crate) fn snapshot(apps: Vec<App>) -> Inventory {
    let coverage = Source::ALL
        .into_iter()
        .map(|source| Coverage {
            source,
            count: apps.iter().filter(|p| p.source == source).count(),
            skipped: 0,
            error: None,
        })
        .collect();
    Inventory {
        scanned: "2026-11-01T12:00:00Z".parse().unwrap(),
        apps,
        coverage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_and_partial_scans_preserve_the_last_trustworthy_baseline() {
        let mut state = State::default();
        assert_eq!(state.observe(&snapshot(vec![app()])), 0);
        let mut next = snapshot(vec![]);
        next.coverage[0].skipped = 1;
        assert_eq!(state.observe(&next), 0);
        assert!(!next.can_review(&app()));
        next.coverage[0].skipped = 0;
        next.coverage[0].error = Some("Read failed".into());
        assert_eq!(state.observe(&next), 0);
        let saved = serde_json::to_vec(&state).unwrap();
        let mut loaded: State = serde_json::from_slice(&saved).unwrap();
        loaded.validate().unwrap();
        assert_eq!(loaded.observe(&snapshot(vec![])), 1);
        assert_eq!(loaded.history[0].event, Event::Missing);
        assert_eq!(loaded.observe(&snapshot(vec![])), 0);
    }

    #[test]
    fn replacements_and_version_changes_are_not_counted_as_removals() {
        let mut state = State::default();
        let original = app();
        state.observe(&snapshot(vec![original.clone()]));
        let mut upgraded = original.clone();
        upgraded.version = "3.1".into();
        assert_eq!(state.observe(&snapshot(vec![upgraded.clone()])), 0);
        assert_eq!(state.history[0].event, Event::VersionChanged);
        upgraded.id = "{FEDCBA98-7654-3210-FEDC-BA9876543210}".into();
        let replaced = snapshot(vec![upgraded]);
        assert_eq!(state.observe(&replaced), 0);
        assert_eq!(state.history[0].event, Event::Replaced);
        assert!(!replaced.can_review(&original));
    }
}
