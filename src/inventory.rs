use crate::{
    model::{App, Coverage, Inventory, MAX_APPS, Method, Source, package_matches},
    registry, windows,
    work::Work,
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde::Deserialize;
use std::collections::BTreeSet;

const PACKAGES: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$items = @(Get-AppxPackage -PackageTypeFilter Main -ErrorAction Stop |
    Where-Object { !$_.IsFramework -and !$_.IsResourcePackage } |
    ForEach-Object {
        [pscustomobject]@{
            name = [string]$_.Name
            family = [string]$_.PackageFamilyName
            full = [string]$_.PackageFullName
            version = [string]$_.Version
            publisher = [string]$_.Publisher
            protected = [bool]($_.NonRemovable -or [string]$_.SignatureKind -eq 'System')
        }
    })
[Console]::Out.Write((ConvertTo-Json -InputObject $items -Depth 3 -Compress))
"#;

#[derive(Default)]
pub struct Batch {
    pub apps: Vec<App>,
    pub skipped: usize,
}

impl Batch {
    pub fn push(&mut self, app: App) {
        if app.valid() {
            self.apps.push(app);
        } else {
            self.skipped += 1;
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    family: String,
    full: String,
    version: String,
    publisher: String,
    protected: bool,
}

fn parse(bytes: &[u8]) -> Result<Batch> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let rows: Vec<Package> =
        serde_json::from_slice(bytes).context("Unsupported package inventory response")?;
    ensure!(
        !rows.is_empty(),
        "Windows returned no main packages; coverage cannot be confirmed"
    );
    ensure!(rows.len() <= MAX_APPS, "Too many packages");
    let mut batch = Batch::default();
    for p in rows {
        let mut app = App {
            source: Source::Packaged,
            id: p.family,
            name: p.name,
            publisher: p.publisher,
            version: p.version,
            installed: String::new(),
            location: String::new(),
            size: None,
            package: p.full,
            method: Method::Protected,
        };
        if !p.protected && package_matches(&app) {
            app.method = Method::Appx;
        }
        batch.push(app);
    }
    Ok(batch)
}

pub fn packages(work: &Work) -> Result<Batch> {
    parse(&windows::read_packages(PACKAGES, work)?)
}

pub fn collect(work: &Work) -> Result<Inventory> {
    let mut list = Inventory {
        scanned: Utc::now(),
        apps: vec![],
        coverage: vec![],
    };
    for (i, source) in Source::ALL.into_iter().enumerate() {
        work.step(&format!("{} of 5   ·   {}", i + 1, source.label()))?;
        let result = if source == Source::Packaged {
            packages(work)
        } else {
            registry::collect(source, work)
        };
        work.check()?;
        let mut status = Coverage {
            source,
            count: 0,
            skipped: 0,
            error: None,
        };
        match result {
            Ok(mut batch) => {
                let mut seen = BTreeSet::new();
                let before = batch.apps.len();
                batch.apps.retain(|a| seen.insert(a.identity()));
                status.count = batch.apps.len();
                status.skipped = batch.skipped + before - status.count;
                list.apps.extend(batch.apps);
            }
            Err(e) => status.error = Some(format!("{e:#}").chars().take(512).collect()),
        }
        list.coverage.push(status);
    }
    ensure!(
        list.apps.len() <= MAX_APPS,
        "Inventory exceeds 15,000 apps; history was not changed"
    );
    list.apps.sort_by_cached_key(|a| a.name.to_lowercase());
    list.scanned = Utc::now();
    Ok(list)
}

#[cfg(test)]
pub(crate) fn packaged() -> App {
    parse(br#"[{"name":"North.Desk","family":"North.Desk_123456789abcd","version":"1.2.3.4","full":"North.Desk_1.2.3.4_x64__123456789abcd","publisher":"CN=North","protected":false}]"#).unwrap().apps.remove(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Event, State, snapshot};

    #[test]
    fn family_identity_survives_package_updates_and_malformed_targets_are_not_removable() {
        let mut app = packaged();
        assert_eq!(app.method, Method::Appx);
        let mut state = State::default();
        state.observe(&snapshot(vec![app.clone()]));
        app.version = "2.0.0.1".into();
        app.package = "North.Desk_2.0.0.1_x64__123456789abcd".into();
        assert_eq!(state.observe(&snapshot(vec![app.clone()])), 0);
        assert_eq!(state.history[0].event, Event::VersionChanged);
        app.package.push('*');
        assert!(!app.valid());
        assert!(parse(b"[]").is_err());
    }

    #[test]
    fn nonremovable_and_mismatched_packages_stay_visible_but_protected() {
        let test = r#"[{"name":"North.Desk","family":"North.Desk_123456789abcd","version":"1.2.3.4","full":"North.Desk_1.2.3.4_x64__123456789abcd","publisher":"CN=North","protected":true}]"#;
        let mismatch = test
            .replace("true", "false")
            .replace("North.Desk_1.2", "Wrong.Name_1.2");
        for data in [test, &mismatch] {
            assert_eq!(
                parse(data.as_bytes()).unwrap().apps[0].method,
                Method::Protected
            );
        }
    }
}
