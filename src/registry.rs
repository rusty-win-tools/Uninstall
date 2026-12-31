use crate::{
    inventory::Batch,
    model::{App, MAX_APPS, Method, Source, product_code},
    work::Work,
};
use anyhow::{Result, bail, ensure};
use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
    System::{ApplicationInstallationAndServicing::MsiGetProductInfoW, Registry::*},
};

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const USER32: &str = r"SOFTWARE\Wow6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn open(root: HKEY, path: &str, view: REG_SAM_FLAGS) -> io::Result<Option<Self>> {
        let mut key = null_mut();
        let code =
            unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, KEY_READ | view, &mut key) };
        match code {
            ERROR_SUCCESS => Ok(Some(Self(key))),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn child(&self, index: u32) -> io::Result<Option<String>> {
        let mut buffer = [0u16; 512];
        let mut size = buffer.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                self.0,
                index,
                buffer.as_mut_ptr(),
                &mut size,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        match status {
            ERROR_SUCCESS => String::from_utf16(&buffer[..size as usize])
                .map(Some)
                .map_err(io::Error::other),
            ERROR_NO_MORE_ITEMS => Ok(None),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn value(
        &self,
        name: &str,
        flags: REG_ROUTINE_FLAGS,
        output: &mut [u8],
    ) -> io::Result<Option<usize>> {
        let mut size = output.len() as u32;
        let code = unsafe {
            RegGetValueW(
                self.0,
                null(),
                wide(name).as_ptr(),
                flags,
                null_mut(),
                output.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match code {
            ERROR_SUCCESS => Ok(Some(size as usize)),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn text(&self, name: &str) -> io::Result<String> {
        let mut data = [0u8; 8192];
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let Some(n) = self.value(name, flags, &mut data)? else {
            return Ok(String::new());
        };
        let words: Vec<_> = data[..n]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|w| *w != 0)
            .collect();
        Ok(String::from_utf16(&words)
            .map_err(io::Error::other)?
            .trim()
            .replace(char::is_control, " "))
    }

    fn number(&self, name: &str) -> io::Result<Option<u32>> {
        let mut data = [0u8; 4];
        Ok(self
            .value(name, RRF_RT_REG_DWORD, &mut data)?
            .map(|_| u32::from_le_bytes(data)))
    }

    fn flag(&self, name: &str) -> io::Result<bool> {
        match self.number(name) {
            Ok(value) => Ok(value.is_some_and(|n| n != 0)),
            Err(e) => match self.text(name)?.as_str() {
                "1" => Ok(true),
                "0" => Ok(false),
                _ => Err(e),
            },
        }
    }
}

fn view(source: Source) -> REG_SAM_FLAGS {
    if source == Source::Machine32 {
        KEY_WOW64_32KEY
    } else {
        KEY_WOW64_64KEY
    }
}

fn parent(source: Source) -> Result<Option<Key>> {
    let (root, path) = match source {
        Source::Machine64 | Source::Machine32 => (HKEY_LOCAL_MACHINE, UNINSTALL),
        Source::User => (HKEY_CURRENT_USER, UNINSTALL),
        Source::User32 => (HKEY_CURRENT_USER, USER32),
        Source::Packaged => bail!("Not a Win32 registry source"),
    };
    Ok(Key::open(root, path, view(source))?)
}

fn method(id: &str, msi: bool, protected: bool) -> Method {
    if protected {
        Method::Protected
    } else if msi && product_code(id) {
        Method::Msi
    } else {
        Method::Settings
    }
}

fn registration(parent: &Key, source: Source, id: &str) -> Result<Option<App>> {
    ensure!(
        !id.is_empty() && !id.contains(['\\', '\0']),
        "Invalid registration key"
    );
    let Some(key) = Key::open(parent.0, id, view(source))? else {
        bail!("Registration changed during scan")
    };
    let name = key.text("DisplayName")?;
    if name.is_empty() || key.flag("SystemComponent")? {
        return Ok(None);
    }
    let protected = key.flag("NoRemove").unwrap_or(true);
    let msi = key.number("WindowsInstaller").ok().flatten() == Some(1);
    // Only descriptive values are read. Registry-provided commands are never collected.
    Ok(Some(App {
        source,
        id: id.into(),
        name,
        publisher: key.text("Publisher").unwrap_or_default(),
        version: key.text("DisplayVersion").unwrap_or_default(),
        installed: key.text("InstallDate").unwrap_or_default(),
        location: key.text("InstallLocation").unwrap_or_default(),
        size: key
            .number("EstimatedSize")
            .ok()
            .flatten()
            .map(|n| u64::from(n) * 1024),
        package: String::new(),
        method: method(id, msi, protected),
    }))
}

pub fn collect(source: Source, work: &Work) -> Result<Batch> {
    let mut batch = Batch::default();
    let Some(parent) = parent(source)? else {
        ensure!(
            source != Source::Machine64,
            "Native machine uninstall key missing"
        );
        return Ok(batch);
    };
    for index in 0.. {
        if index % 32 == 0 {
            work.check()?;
        }
        let Some(id) = parent.child(index)? else {
            break;
        };
        ensure!(
            (index as usize) < MAX_APPS,
            "Too many registry registrations"
        );
        match registration(&parent, source, &id) {
            Ok(Some(app)) => batch.push(app),
            Ok(None) => {}
            Err(_) => batch.skipped += 1,
        }
    }
    Ok(batch)
}

pub fn verify(app: &App) -> Result<bool> {
    ensure!(
        app.method == Method::Msi && app.valid(),
        "Not an MSI product registration"
    );
    let Some(root) = parent(app.source)? else {
        return Ok(false);
    };
    if registration(&root, app.source, &app.id)?.as_ref() != Some(app) {
        return Ok(false);
    }
    let mut buffer = [0u16; 2048];
    let mut length = buffer.len() as u32;
    let status = unsafe {
        MsiGetProductInfoW(
            wide(&app.id).as_ptr(),
            wide("InstalledProductName").as_ptr(),
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    Ok(status == ERROR_SUCCESS
        && String::from_utf16_lossy(&buffer[..length as usize])
            .trim()
            .eq_ignore_ascii_case(&app.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_declared_unprotected_msi_product_codes_offer_direct_win32_removal() {
        let id = "{01234567-89AB-CDEF-0123-456789ABCDEF}";
        assert_eq!(method(id, true, false), Method::Msi);
        assert_eq!(method(id, false, false), Method::Settings);
        assert_eq!(method(id, true, true), Method::Protected);
        for invalid in [
            "",
            "tool.exe /uninstall",
            "{00000000-0000-0000-0000-000000000000}",
            &format!("{id} /quiet"),
        ] {
            assert_eq!(method(invalid, true, false), Method::Settings);
        }
    }
}
