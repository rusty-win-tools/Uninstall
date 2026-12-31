use crate::{
    inventory,
    model::{App, Event, Method},
    registry,
    work::Work,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io::Read,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::{SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW},
    UI::Shell::ShellExecuteW,
};

const REMOVE_PACKAGE: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$targets = @(Get-AppxPackage -PackageTypeFilter Main -ErrorAction Stop | Where-Object {
    $_.PackageFullName -ceq $env:RUSTY_UNINSTALL_FULL -and
    $_.PackageFamilyName -ceq $env:RUSTY_UNINSTALL_FAMILY -and
    !$_.NonRemovable -and !$_.IsFramework -and !$_.IsResourcePackage -and
    [string]$_.SignatureKind -ne 'System'
})
if ($targets.Count -ne 1) { exit 42 }
Remove-AppxPackage -Package $targets[0].PackageFullName -ErrorAction Stop
"#;

fn system() -> Result<PathBuf> {
    let mut buffer = [0u16; 32768];
    let n = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    ensure!(
        (1..buffer.len()).contains(&n),
        "Windows system folder unavailable"
    );
    Ok(PathBuf::from(OsString::from_wide(&buffer[..n])))
}

fn powershell(source: &'static str) -> Result<Command> {
    let system = system()?;
    let mut ps = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    ps.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        source,
    ])
    .current_dir(&system)
    .env(
        "PSModulePath",
        system.join(r"WindowsPowerShell\v1.0\Modules"),
    )
    .creation_flags(CREATE_NO_WINDOW)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    Ok(ps)
}

pub fn read_packages(source: &'static str, work: &Work) -> Result<Vec<u8>> {
    let mut child = powershell(source)?
        .stdout(Stdio::piped())
        .spawn()
        .context("Cannot start Windows PowerShell")?;
    let stream = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut data = vec![];
        stream
            .take(12 * 1024 * 1024 + 1)
            .read_to_end(&mut data)
            .map(|_| data)
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(exit)) => {
                ensure!(
                    exit.success(),
                    "Get-AppxPackage failed ({exit}). Check Windows PowerShell, AppX services and policy."
                );
                break;
            }
            Ok(None) if work.check().is_ok() && start.elapsed().as_secs() < 60 => {
                thread::sleep(Duration::from_millis(70))
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                other?;
                work.check()?;
                bail!("Packaged app inventory timed out after 60 seconds");
            }
        }
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Cannot read package list"))??;
    ensure!(
        bytes.len() <= 12 * 1024 * 1024,
        "Package listing exceeds 12 MiB"
    );
    Ok(bytes)
}

pub fn open_folder(path: &Path) -> Result<()> {
    let system = system()?;
    let explorer = system
        .parent()
        .context("Windows folder not available")?
        .join("explorer.exe");
    Command::new(explorer)
        .arg(path)
        .current_dir(system)
        .spawn()
        .context("Cannot start File Explorer")?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Request<'a> {
    Settings,
    Msi(&'a str),
    Appx { full: &'a str, family: &'a str },
}

fn request(app: &App, method: Method) -> Result<Request<'_>> {
    ensure!(app.valid(), "Invalid target");
    ensure!(
        method == app.method || method == Method::Settings,
        "Unsupported removal method"
    );
    Ok(match method {
        Method::Msi => Request::Msi(&app.id),
        Method::Appx => Request::Appx {
            full: &app.package,
            family: &app.id,
        },
        Method::Settings => Request::Settings,
        Method::Protected => bail!("This registration is protected"),
    })
}

trait Runner {
    fn matches(&self, reviewed: &App) -> Result<bool>;
    fn run(&self, target: Request<'_>) -> Result<u32>;
}

struct Native<'a>(&'a Work);

impl Runner for Native<'_> {
    fn matches(&self, reviewed: &App) -> Result<bool> {
        match reviewed.method {
            Method::Msi => registry::verify(reviewed),
            Method::Appx => {
                let batch = inventory::packages(self.0)?;
                Ok(
                    batch.apps.iter().filter(|a| a.id == reviewed.id).count() == 1
                        && batch.apps.contains(reviewed),
                )
            }
            _ => Ok(false),
        }
    }

    fn run(&self, target: Request<'_>) -> Result<u32> {
        let exit = match target {
            Request::Settings => {
                let uri: Vec<_> = "ms-settings:appsfeatures"
                    .encode_utf16()
                    .chain([0])
                    .collect();
                let status =
                    unsafe { ShellExecuteW(null_mut(), null(), uri.as_ptr(), null(), null(), 1) };
                ensure!(status as isize > 32, "Could not open Windows Settings");
                return Ok(0);
            }
            Request::Msi(id) => {
                let dir = system()?;
                Command::new(dir.join("msiexec.exe"))
                    .args(["/x", id, "/norestart"])
                    .current_dir(dir)
                    .stdin(Stdio::null())
                    .status()
                    .context("Could not start Windows Installer")?
            }
            Request::Appx { full, family } => powershell(REMOVE_PACKAGE)?
                .env("RUSTY_UNINSTALL_FULL", full)
                .env("RUSTY_UNINSTALL_FAMILY", family)
                .status()
                .context("Could not start Windows PowerShell")?,
        };
        Ok(exit.code().unwrap_or(-1) as u32)
    }
}

fn execute(runner: &impl Runner, app: &App, method: Method) -> Result<(Event, Option<u32>)> {
    let target = request(app, method)?;
    if method != Method::Settings && !runner.matches(app)? {
        return Ok((Event::Changed, None));
    }
    let exit = runner.run(target)?;
    let event = match (method, exit) {
        (Method::Settings, 0) => Event::SettingsOpened,
        (Method::Msi, 1602) => Event::Cancelled,
        (Method::Msi, 1641 | 3010) => Event::Restart,
        (Method::Appx, 42) => Event::Changed,
        (_, 0) => Event::Completed,
        _ => Event::Failed,
    };
    Ok((event, (method != Method::Settings).then_some(exit)))
}

pub fn remove(work: &Work, app: &App, method: Method) -> Result<(Event, Option<u32>)> {
    execute(&Native(work), app, method)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{inventory::packaged, model::app};
    use std::cell::Cell;

    struct Mock {
        matches: bool,
        calls: Cell<usize>,
    }

    impl Runner for Mock {
        fn matches(&self, _: &App) -> Result<bool> {
            Ok(self.matches)
        }
        fn run(&self, target: Request<'_>) -> Result<u32> {
            self.calls.set(self.calls.get() + 1);
            Ok(match target {
                Request::Settings => 0,
                Request::Msi(code) => {
                    assert_eq!(code, app().id);
                    1602
                }
                Request::Appx { full, family } => {
                    assert_eq!(full, packaged().package);
                    assert_eq!(family, packaged().id);
                    0
                }
            })
        }
    }

    #[test]
    fn changed_protected_or_malformed_targets_cannot_run() {
        let runner = Mock {
            matches: false,
            calls: Cell::new(0),
        };
        assert_eq!(
            execute(&runner, &app(), Method::Msi).unwrap().0,
            Event::Changed
        );
        let mut crafted = app();
        crafted.id = r"C:\app\uninstaller.exe /s".into();
        assert!(execute(&runner, &crafted, Method::Msi).is_err());
        let mut protected = packaged();
        protected.method = Method::Protected;
        assert!(execute(&runner, &protected, Method::Appx).is_err());
        assert_eq!(runner.calls.get(), 0);
    }

    #[test]
    fn mock_dispatch_is_exact_and_settings_never_implies_removal() {
        let runner = Mock {
            matches: true,
            calls: Cell::new(0),
        };
        assert_eq!(
            execute(&runner, &app(), Method::Msi).unwrap(),
            (Event::Cancelled, Some(1602))
        );
        let mut package = packaged();
        assert_eq!(
            execute(&runner, &package, Method::Appx).unwrap().0,
            Event::Completed
        );
        package.package.push_str(" -AllUsers");
        assert!(execute(&runner, &package, Method::Appx).is_err());
        assert_eq!(
            execute(&runner, &app(), Method::Settings).unwrap(),
            (Event::SettingsOpened, None)
        );
        assert_eq!(runner.calls.get(), 3);
    }
}
