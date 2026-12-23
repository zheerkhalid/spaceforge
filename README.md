<div align="center">

<img src="docs/assets/spaceforge-icon.png" alt="SpaceForge logo" width="128" height="128" />

# SpaceForge

### See what is filling your drive.

A fast disk space analyzer for Windows, written in **Rust**.
Scan a drive or folder and explore it as a sortable tree, a treemap, by file type, by size and by age, see what grew since last time, and clean up junk without losing sign-ins, history or passwords.

<p>
  <img alt="Platform" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows11&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-B7410E?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-8B5CF6?style=for-the-badge" />
  <img alt="Views" src="https://img.shields.io/badge/views-9-2F7BF6?style=for-the-badge" />
</p>

<p>
  <img alt="Fast scan" src="https://img.shields.io/badge/NTFS-fast%20scan%20from%20the%20file%20table-8B5CF6?style=flat-square" />
  <img alt="Treemap" src="https://img.shields.io/badge/treemap-zoomable-2F7BF6?style=flat-square" />
  <img alt="Setup and portable" src="https://img.shields.io/badge/setup%20%2B%20portable-no%20runtimes-10C98F?style=flat-square" />
  <img alt="No telemetry" src="https://img.shields.io/badge/telemetry-none-10C98F?style=flat-square" />
  <img alt="Right-to-left names" src="https://img.shields.io/badge/Kurdish%20%C2%B7%20Arabic%20names-drawn%20correctly-2F7BF6?style=flat-square" />
  <img alt="Tests" src="https://img.shields.io/badge/tests-188%20passing-10C98F?style=flat-square" />
  <img alt="Made by Zheer Khalid" src="https://img.shields.io/badge/made%20by-Zheer%20Khalid-FF5A4E?style=flat-square" />
</p>

[**Features**](#-features) ·
[**Screenshots**](#%EF%B8%8F-screenshots) ·
[**Download**](#-download) ·
[**Build**](#%EF%B8%8F-build-from-source) ·
[**Changelog**](CHANGELOG.md) ·
[**Developer**](#-developer)

<img src="docs/screenshots/treemap.png" alt="SpaceForge treemap" width="900" />

</div>

---

> [!NOTE]
> **New in 1.3.0:** a junk cleaner for temporary files, crash reports and caches. It never touches sign-ins, history, address bar suggestions or passwords. See the [changelog](CHANGELOG.md).
>
> The fast NTFS scan (reading the file table as administrator) has been tested against synthetic NTFS images only, not yet on a real drive. If its result looks implausible, SpaceForge falls back to the normal folder walk automatically. The folder walk has been run on real drives with millions of files.

## ✨ Features

<table>
<tr>
<td width="50%" valign="top">

### ⚡ Fast scanning
- On NTFS drives, reads the file table directly when run as administrator
- Falls back to a parallel folder walk for other drives, single folders and standard rights
- Scan several drives or folders at once
- Hard links counted once; compressed and sparse files show size and size on disk
- Junctions and symbolic links are shown, not followed

</td>
<td width="50%" valign="top">

### 🗺️ Treemap
- Every file is a block; its area is its size and its colour its type
- Click to select, double-click to zoom in, Backspace to go up
- Hover for details, right-click for actions
- Optional free-space block
- Also shown under the folder tree

</td>
</tr>
<tr>
<td valign="top">

### 📊 More views
- **Folders:** sortable tree with share-of-parent bars, files, folders and dates
- **File types:** what kinds of file take the space
- **Largest:** biggest files and biggest folders
- **Age and size:** how old and how large your files are
- **Search:** by name, wildcard, extension and filters

</td>
<td valign="top">

### 🧹 Clean up
- **Junk cleaner:** scan, look, clean. Temporary files, crash reports, browser and app caches ([details](#-the-junk-cleaner))
- **Suggestions from your scan:** old downloads, large and old files and more; nothing is ticked for you, and what you tick goes to the Recycle Bin after you confirm
- Open, show in Explorer, copy path, properties, delete with a confirmation
- Totals update straight away, without a rescan
- Select several entries in the lists and move them to the Recycle Bin together
- Right before deleting, the disk is compared with the scan: a swapped drive or folder is refused
- Refresh a single folder

</td>
</tr>
<tr>
<td valign="top">

### 🔁 What grew
- Every scan is remembered: scan again later and see **what grew since last time**
- Save a scan as a snapshot of your own
- **Compare two snapshots** to see what grew and what shrank
- Export to CSV, HTML or JSON, or save any list as CSV

</td>
<td valign="top">

### ⌨️ Extras
- Command line: `SpaceForge.exe --scan <path> --export out.csv`
- Drop a folder on the window to scan it
- Optional **Analyze with SpaceForge** entry in the Explorer folder menu
- Kurdish, Arabic, Persian and Hebrew names drawn joined up and right to left
- Drive overview cards, dark and light themes

</td>
</tr>
</table>

## 🧹 The junk cleaner

Press **Find junk** on the Drives page. The scan only looks. You then see what was found, by kind and with sizes, and one **Clean** button deletes what is ticked after you confirm.

| | |
|---|---|
| **Ticked by default** | Your temporary files older than 7 days, crash dumps and error reports, caches of Chrome, Edge, Firefox, Brave, Opera, Vivaldi, Chromium, LibreWolf and Waterfox (all profiles), caches of Discord, Slack, Teams, Steam's built-in browser, Epic Games Launcher and Visual Studio Code |
| **Off by default** | Recycle Bin, thumbnail and icon cache, graphics shader caches, Adobe media cache, package caches of npm, pip, NuGet, Cargo and Go |
| **Off, needs administrator rights** | The Windows temporary folder, system crash reports, update downloads, delivery optimization files, old Windows logs, unpacked graphics driver installers. Windows asks once, and only if you tick one |
| **Shown only** | A previous Windows installation, with a button to the Windows page that removes it |

**What is always kept:** browser profiles, sign-ins and cookies, history, address bar suggestions, passwords, bookmarks, open tabs, form data, extensions, site data and settings. There is no option to clean them. This is enforced twice: the rules name exact cache folders, and the part that deletes refuses protected names and places on its own.

**How it deletes**
- Junk is deleted for good, because moving it to the Recycle Bin frees no space.
- Each file is checked again right before it goes. Files that are in use, changed since the scan, too new or on your exclusion list stay, and the result says how many and why.
- Links and junctions are never followed. Documents, Desktop, Pictures, Downloads and cloud folders are off limits.
- A browser or app that is running is skipped. SpaceForge never closes a program for you.
- The freed space is what the deleted files took on the disk, not an estimate.

**What it does not do, on purpose**
- **No registry cleaner.** Leftover registry entries take next to no space, and removing the wrong one can break Windows or a program.
- **No memory "booster".** Windows manages memory itself; forcing it out makes programs load it again.
- **No problem counts, warnings or promised speed gains.** Junk takes space, that is all. You get sizes, nothing else.

**Regular cleaning:** Settings has an optional reminder (off by default). For a clean on a schedule, let the Windows Task Scheduler run `SpaceForge.exe --clean --yes`. It uses only the recommended kinds, your exclusion list and minimum age, and never asks for administrator rights.

Good to know: only the standard temporary folder `%LOCALAPPDATA%\Temp` is cleaned. If you moved `%TEMP%` elsewhere, that folder is left alone.

## 🖼️ Screenshots

<table>
<tr>
<td width="50%" align="center"><b>Folders</b><br><img src="docs/screenshots/tree.png" alt="Folders" /></td>
<td width="50%" align="center"><b>Drives</b><br><img src="docs/screenshots/drives.png" alt="Drives" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>File types</b><br><img src="docs/screenshots/types.png" alt="File types" /></td>
<td width="50%" align="center"><b>Largest files</b><br><img src="docs/screenshots/largest.png" alt="Largest files" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Age and size</b><br><img src="docs/screenshots/age.png" alt="Age and size" /></td>
<td width="50%" align="center"><b>Compare snapshots</b><br><img src="docs/screenshots/compare.png" alt="Compare snapshots" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Junk found</b><br><img src="docs/screenshots/junk-result.png" alt="Junk by kind with sizes" /></td>
<td width="50%" align="center"><b>What was freed</b><br><img src="docs/screenshots/junk-done.png" alt="Result of a cleaning" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Look before you clean</b><br><img src="docs/screenshots/junk-files.png" alt="List of files of one kind" /></td>
<td width="50%" align="center"><b>Junk, light theme</b><br><img src="docs/screenshots/light-junk-result.png" alt="Junk in the light theme" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Suggestions from your scan</b><br><img src="docs/screenshots/cleanup.png" alt="Cleanup suggestions" /></td>
<td width="50%" align="center"><b>Nothing goes without a yes</b><br><img src="docs/screenshots/cleanup-confirm.png" alt="Cleanup confirmation" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Kurdish and Arabic names</b><br><img src="docs/screenshots/names.png" alt="Kurdish and Arabic file names" /></td>
<td width="50%" align="center"><b>Search</b><br><img src="docs/screenshots/search.png" alt="Search" /></td>
</tr>
<tr>
<td width="50%" align="center"><b>Light theme</b><br><img src="docs/screenshots/light-treemap.png" alt="Light theme" /></td>
<td width="50%" align="center"><b>Folders, light theme</b><br><img src="docs/screenshots/light-tree.png" alt="Folders in the light theme" /></td>
</tr>
</table>

<sub>Screenshots use the built-in demo mode (<code>SpaceForge.exe --demo</code>), with an invented drive.</sub>

## 📥 Download

Get it from the [**latest release**](https://github.com/zheerkhalid/spaceforge/releases/latest):

| File | What it is |
|---|---|
| `SpaceForge-Setup.exe` | Per-user installer with shortcuts and an uninstaller |
| `SpaceForge-x.y.z-portable-x64.zip` | Portable: unzip and run |
| `SpaceForge.exe` | The bare EXE |

SpaceForge runs without administrator rights. **Restart as administrator** switches on the fast scan for NTFS drives.

Good to know: a very large drive needs memory in proportion (about 680 MB for 8.9 million files and folders), and sending items to the Recycle Bin fails for paths over 260 characters, where permanent delete still works.

Deleting from SpaceForge asks first and uses the Recycle Bin by default (junk is the exception, see above). USB sticks and network drives have no Recycle Bin; there, only permanent delete is offered. Folders it could not read are listed, so you know what the totals leave out.

The suggestions from your scan only look in the places Windows and programs use for throwaway data (the temporary folders, cache folders below `AppData`, crash dump folders) and in your Downloads folder; a folder that merely happens to be called "Temp" or "Cache" among your documents is left alone. Files that a running program still holds open stay where they are.

To show what grew since last time, SpaceForge keeps the last two scans of each drive or folder as automatic snapshots in `%LOCALAPPDATA%\SpaceForge\snapshots`. Turn this off under Settings, **Remember each scan**.

Right-to-left names are drawn correctly everywhere they are shown; typing them into the search box works, but the box itself still shows the letters unjoined while you type.

## 🏗️ Build from source

Requires Rust (stable, MSVC toolchain) on Windows.

```powershell
git clone https://github.com/zheerkhalid/spaceforge
cd spaceforge
cargo build --release
# -> target\release\SpaceForge.exe
cargo test
```

| Command | What it does |
|---|---|
| `SpaceForge.exe --demo` | An invented drive |
| `SpaceForge.exe --scan <path> --export out.csv` | Scan and export without the window |
| `SpaceForge.exe --scan <path> --cleanup list.csv` | Write the cleanup suggestions to a file (deletes nothing) |
| `SpaceForge.exe --clean-scan` | Show how much junk there is, by kind (deletes nothing) |
| `SpaceForge.exe --clean --yes` | Delete the recommended kinds of junk for good |
| `SpaceForge.exe --selftest` | Scan a generated temp tree and check the totals |

```
src/
  scan/        the file-table reader and the folder walker
  tree.rs      the compact scan tree
  treemap.rs   treemap layout
  analysis.rs  file types, largest, age and size
  snapshot.rs  save and compare scans
  history.rs   automatic snapshots: what grew since last time
  cleanup.rs   cleanup suggestions (lists only, never deletes)
  junk/        the junk cleaner: rules, scan, protection, deleting
  export.rs    CSV, HTML, JSON
  ui/          the egui interface
```

The icon is drawn in code at build time. The C runtime is linked statically, so the EXE runs on a clean Windows install.

## 👨‍💻 Developer

<table>
<tr>
<td align="center" width="140">
  <a href="https://zheer.dev">
    <img src="docs/assets/zheer-logo.png" alt="Zheer Khalid logo" width="110" />
  </a>
</td>
<td>

**Designed and developed by [Zheer Khalid](https://zheer.dev)**

🌐 Website: **[zheer.dev](https://zheer.dev)**  
🐙 GitHub: **[@zheerkhalid](https://github.com/zheerkhalid)**  
🧩 Also by Zheer: **[SnapForge](https://github.com/zheerkhalid/snapforge)**, **[ReelForge](https://github.com/zheerkhalid/reelforge)**, **[UnForge](https://github.com/zheerkhalid/unforge)**, **[KeepForge](https://github.com/zheerkhalid/keepforge)**, **[ShredForge](https://github.com/zheerkhalid/shredforge)**, **[BootForge](https://github.com/zheerkhalid/bootforge)**, **[WireForge](https://github.com/zheerkhalid/wireforge)** and **[TwinForge](https://github.com/zheerkhalid/twinforge)**

If SpaceForge is useful to you, a ⭐ on the repo is appreciated.

</td>
</tr>
</table>

## 📄 License

MIT © 2026 [Zheer Khalid](https://zheer.dev). See [`LICENSE`](LICENSE).

<div align="center">
<sub>Built with 🦀 Rust and ❤️ by <a href="https://zheer.dev">zheer.dev</a></sub>
</div>
