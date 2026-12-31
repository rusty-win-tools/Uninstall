<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Uninstall: Review apps, uninstall history and leftover files"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Uninstall</h1>

Review apps, uninstall history and leftover files.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Uninstall/releases/latest/download/Uninstall-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Uninstall/releases/latest/download/Uninstall-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Uninstall/releases/latest/download/Uninstall-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Uninstall/releases/latest/download/Uninstall-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Uninstall** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the ZIP to a folder and run `Uninstall.exe`. No setup is required.

Find standalone executables and checksums on the [release page](https://github.com/rusty-win-tools/Uninstall/releases).
To verify an MSI, ZIP or EXE, open PowerShell in your download folder and run
`Get-FileHash .\Uninstall-windows-x64.msi -Algorithm SHA256`, replacing the filename with yours.
Compare the hash with the entry for that filename in `SHA256SUMS.txt` from the same release.

## Using Uninstall

1. Choose **Scan apps** (F5). There is no inventory scan or external command on launch. The first scan establishes a comparison baseline. **Sources** identifies complete, partial and unavailable results.
2. Search (Ctrl+F) by app, publisher, version, ID or path. Filter by source and removal method, or sort by name, reported size or numeric install date. Select a row for details, copy options and removal choices.
3. Back up important files, close the app and review the exact registration before confirming. **Uninstall** is available for eligible Windows Installer products and current-account packages. Rusty Uninstall rechecks the live registration, verifies the MSI product name before calling Windows Installer, or asks Windows PowerShell to remove the exact matching package for this user. Windows may request permission, remove app data or require a restart. There is no rollback here.
4. For other desktop apps, use **Installed apps settings**. Confirm opening Windows Settings, find the app by name and complete removal there. Protected entries have no direct removal option. Registry uninstall commands are never collected or executed. The tool does not elevate itself or bypass Windows policy.
5. Direct requests are followed by a new scan. After using Settings or another uninstaller, **Scan apps** again. **History** distinguishes requests and results from registrations **No longer listed**. An absent entry is an observation, not proof of removal or its exact time. Updates and replacement registrations can also change the inventory. Incomplete sources do not replace their last complete baseline.
6. In **Leftovers**, choose a missing app and **Review folders**. A complete current inventory of the relevant app type must still show it absent. The review considers exact display-name and publisher/app folders under LocalAppData, Roaming AppData and ProgramData, matching recorded installations under Program Files or LocalAppData\Programs, or the exact package-family folder. Generic, shared, offline and redirected candidates are skipped. Only metadata on fixed drives is inspected, up to 2,000 directory entries and four levels below candidate folders. Results are suggestions, not ownership proof.
7. **Open folder** and **Show folder** open directories in Explorer, never the listed files. Click a file row to copy its path. No leftover cleanup runs automatically and there is no file deletion action. Export the full inventory, history or current review as a new JSON file from its page. Search filters do not limit exports.

**Coverage and privacy.** Desktop inventory uses machine 64/32-bit and current-user uninstall keys, excluding hidden system components. Packaged inventory uses a fixed no-profile `Get-AppxPackage` query for main packages. Portable apps, other accounts and unregistered programs can be absent. Reported sizes and dates are optional estimates. The inventory limit is 15,000 registrations; package queries stop after 60 seconds or 12 MiB.

Appearance, Worksets and `history.json` are local to `%LOCALAPPDATA%\Rusty\Uninstall`. History contains the latest complete per-source baseline and up to 1,000 UTC observations and actions (24 MiB total). Candidate file lists stay in memory unless exported. Copies and exports may include private names, paths, IDs and timestamps. The tool does not upload these records.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

## WinUI 3 preview

The optional WinUI 3 interface uses a local Rust engine. It stores its own settings
and Worksets under `%LOCALAPPDATA%\Rusty\Uninstall.WinUI`. The release downloads
still use the original interface; some features and shortcuts differ.

From the repository root, with the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyUninstall.csproj -c Release -r win-x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `RustyUninstall.exe` in the build output. Keep `rusty-uninstall-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

## Build

Use stable Rust with the MSVC toolchain, Visual Studio C++ build tools and the Windows SDK. Run `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`.

For the native static-CRT build, run `.\release.ps1 -Architecture x64` or `.\release.ps1 -Architecture arm64` with the corresponding Rust target and MSVC libraries installed. Run tests on the target architecture when cross-compiling.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 8 SDK or newer:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks the packaged executable against the ZIP before writing
the MSI to `dist`.
