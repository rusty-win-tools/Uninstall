use crate::{
    model::{App, Inventory, Source, Time, package_matches},
    windows,
    work::Work,
};
use anyhow::{Result, ensure};
use chrono::Utc;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW,
};

const MAX_ENTRIES: usize = 2000;
const MAX_DEPTH: usize = 4;
const FIXED_DRIVE: u32 = 3;

#[derive(Clone)]
struct Roots {
    local: Option<PathBuf>,
    roaming: Option<PathBuf>,
    program_data: Option<PathBuf>,
    programs: Vec<PathBuf>,
}

impl Roots {
    fn windows() -> Self {
        let value = |key: &str| std::env::var_os(key).map(PathBuf::from);
        let local = value("LOCALAPPDATA");
        let programs = [
            value("ProgramFiles"),
            value("ProgramFiles(x86)"),
            local.as_ref().map(|p| p.join("Programs")),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            local,
            programs,
            roaming: value("APPDATA"),
            program_data: value("ProgramData"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: Option<Time>,
}

#[derive(Debug, Serialize)]
pub struct Folder {
    pub path: PathBuf,
    pub basis: &'static str,
    pub files: Vec<Candidate>,
}

#[derive(Debug, Serialize)]
pub struct Review {
    pub app: App,
    pub checked: Time,
    pub inventory_time: Time,
    pub folders: Vec<Folder>,
    pub skipped: usize,
    pub limited: bool,
}

fn valid_component(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with([' ', '.'])
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !matches!(
            stem.as_str(),
            "AUX" | "NUL" | "PRN" | "CON" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()))
}

fn specific(name: &str) -> bool {
    let lower = name.to_lowercase();
    valid_component(name)
        && name.len() <= 160
        && name.trim() == name
        && name.chars().filter(|c| c.is_alphanumeric()).count() >= 3
        && !name.contains(['%', '~'])
        && !matches!(
            lower.as_str(),
            "data"
                | "local"
                | "roaming"
                | "cache"
                | "temp"
                | "tmp"
                | "logs"
                | "packages"
                | "appdata"
                | "programdata"
                | "common files"
                | "common"
                | "programs"
                | "program files"
                | "program files (x86)"
                | "windows"
                | "system"
                | "system32"
                | "microsoft"
                | "microsoft corporation"
                | "installer"
                | "package cache"
                | "users"
                | "default"
                | "documents"
                | "desktop"
                | "downloads"
                | "public"
                | "start menu"
                | "applications"
                | "internet explorer"
                | "windowsapps"
                | "local settings"
                | "rusty"
                | "application data"
        )
}

fn disk(path: &Path) -> Option<u8> {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    if !matches!(components.next(), Some(Component::RootDir))
        || path.to_string_lossy().contains('/')
    {
        return None;
    }
    components
        .all(|c| matches!(c, Component::Normal(s) if s.to_str().is_some_and(valid_component)))
        .then_some(letter)
}

fn folded(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

fn plan(app: &App, inventory: &Inventory, roots: &Roots) -> Vec<Folder> {
    if !app.valid() || !inventory.can_review(app) {
        return vec![];
    }
    let mut seen = BTreeSet::new();
    let mut folders = Vec::new();
    let mut add = |path: PathBuf, basis| {
        let key = folded(&path);
        if disk(&path).is_none() || !seen.insert(key.clone()) {
            return;
        }
        if inventory.apps.iter().any(|other| {
            if other.location.is_empty() {
                return false;
            }
            let location = folded(Path::new(&other.location));
            key.starts_with(&location) || location.starts_with(&key)
        }) {
            return;
        }
        folders.push(Folder {
            path,
            basis,
            files: vec![],
        });
    };
    if app.source == Source::Packaged {
        if package_matches(app)
            && let Some(local) = &roots.local
        {
            add(
                local.join("Packages").join(&app.id),
                "Exact removed package family",
            );
        }
    } else if specific(&app.name) && !app.publisher.eq_ignore_ascii_case(&app.name) {
        for root in [&roots.local, &roots.roaming, &roots.program_data]
            .into_iter()
            .flatten()
        {
            add(
                root.join(&app.name),
                "Exact display name in an app-data location",
            );
            if specific(&app.publisher) {
                add(
                    root.join(&app.publisher).join(&app.name),
                    "Exact publisher and display name",
                );
            }
        }
        let recorded = Path::new(&app.location);
        if disk(recorded).is_some() {
            for root in &roots.programs {
                let direct = root.join(&app.name);
                let nested = root.join(&app.publisher).join(&app.name);
                if folded(recorded) == folded(&direct)
                    || (specific(&app.publisher) && folded(recorded) == folded(&nested))
                {
                    add(
                        recorded.into(),
                        "Recorded installation folder and exact app name",
                    );
                }
            }
        }
    }
    folders
}

fn ordinary(info: &fs::Metadata) -> bool {
    info.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) == 0
}

fn directory(path: &Path) -> io::Result<bool> {
    let Some(letter) = disk(path) else {
        return Ok(false);
    };
    let drive = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != FIXED_DRIVE {
        return Ok(false);
    }
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part.as_os_str());
        if matches!(part, Component::Normal(_)) {
            let info = fs::symlink_metadata(&prefix)?;
            if !info.is_dir() || !ordinary(&info) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn open(root: &Path, folder: &Path) -> Result<()> {
    ensure!(
        folder.starts_with(root) && directory(folder)?,
        "Folder unavailable, redirected or outside the reviewed location"
    );
    windows::open_folder(folder)
}

pub fn review(app: App, inventory: &Inventory, work: &Work) -> Result<Review> {
    ensure!(
        inventory.can_review(&app),
        "An app with this identity or name is still present, or required sources are incomplete. Scan again."
    );
    let pending = plan(&app, inventory, &Roots::windows());
    ensure!(
        !pending.is_empty(),
        "No sufficiently specific, unshared folders can be proposed for this app."
    );
    let mut review = Review {
        app,
        inventory_time: inventory.scanned,
        checked: Utc::now(),
        folders: vec![],
        skipped: 0,
        limited: false,
    };
    let mut visited = 0;
    for mut folder in pending {
        work.check()?;
        match directory(&folder.path) {
            Ok(true) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => {
                review.skipped += 1;
                continue;
            }
        }
        let mut stack = vec![(folder.path.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            work.check()?;
            if visited >= MAX_ENTRIES {
                review.limited = true;
                break;
            }
            if !directory(&dir).unwrap_or(false) {
                review.skipped += 1;
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                review.skipped += 1;
                continue;
            };
            for entry in entries {
                work.check()?;
                if visited >= MAX_ENTRIES {
                    review.limited = true;
                    break;
                }
                visited += 1;
                let Ok(entry) = entry else {
                    review.skipped += 1;
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    review.skipped += 1;
                    continue;
                };
                if !ordinary(&meta) || disk(&entry.path()).is_none() {
                    review.skipped += 1;
                } else if meta.is_dir() {
                    if depth < MAX_DEPTH {
                        stack.push((entry.path(), depth + 1));
                    } else {
                        review.limited = true;
                    }
                } else if meta.is_file() {
                    folder.files.push(Candidate {
                        path: entry.path(),
                        bytes: meta.len(),
                        modified: meta.modified().ok().map(Time::from),
                    });
                }
            }
        }
        folder.files.sort_by_key(|f| std::cmp::Reverse(f.bytes));
        review.folders.push(folder);
    }
    Ok(review)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        inventory::packaged,
        model::{app, snapshot},
    };

    fn roots() -> Roots {
        Roots {
            local: Some(r"C:\Profile\Local".into()),
            roaming: Some(r"C:\Profile\Roaming".into()),
            program_data: Some(r"C:\ProgramData".into()),
            programs: vec![r"C:\Program Files".into()],
        }
    }

    #[test]
    fn only_exact_product_folders_are_proposed_and_live_locations_are_excluded() {
        let target = app();
        let mut live = app();
        live.name = "Another editor".into();
        live.id = "{99999999-8888-7777-6666-555555555555}".into();
        live.location = r"C:\PROGRAM FILES\studio pro\Tools".into();
        let ideas = plan(&target, &snapshot(vec![live]), &roots());
        assert!(!ideas.is_empty());
        assert!(ideas.iter().all(|f| f.path.ends_with("Studio Pro")));
        assert!(
            ideas
                .iter()
                .all(|f| !f.path.starts_with(r"C:\Program Files"))
        );
        let ideas = plan(&packaged(), &snapshot(vec![]), &roots());
        assert_eq!(ideas.len(), 1);
        assert_eq!(
            ideas[0].path,
            PathBuf::from(r"C:\Profile\Local\Packages\North.Desk_123456789abcd")
        );
    }

    #[test]
    fn no_wildcard_parent_drive_share_device_or_generic_folder_suggestions() {
        let mut target = app();
        for name in [
            "Temp",
            "Common Files",
            "Microsoft",
            "NUL.txt",
            r"..\Documents",
            r"C:\Windows",
            "Vendor*",
            "App:stream",
            "dir.",
        ] {
            target.name = name.into();
            assert!(
                plan(&target, &snapshot(vec![]), &roots()).is_empty(),
                "{name}"
            );
        }
        for path in [
            r"\\server\share\Studio Pro",
            r"\\?\C:\base\Studio Pro",
            r"C:\..\Windows",
            r"C:\a:b",
            r"D:relative",
        ] {
            assert!(disk(Path::new(path)).is_none(), "{path}");
        }
        let mut product = app();
        product.location = r"C:\Windows\System32".into();
        assert!(
            plan(&product, &snapshot(vec![]), &roots())
                .iter()
                .all(|p| !p.path.starts_with(r"C:\Windows"))
        );
    }
}
