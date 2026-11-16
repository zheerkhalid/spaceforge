<div align="center">

<img src="docs/assets/spaceforge-icon.png" alt="SpaceForge logo" width="128" height="128" />

# SpaceForge

### See what is filling your drive.

A fast disk space analyzer for Windows, written in **Rust**.
Scan a drive or folder and explore it as a sortable tree, a treemap, by file type, by size and by age, then clean up without rescanning.

<p>
  <img alt="Platform" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows11&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-B7410E?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-8B5CF6?style=for-the-badge" />
  <img alt="Views" src="https://img.shields.io/badge/views-8-2F7BF6?style=for-the-badge" />
</p>

<p>
  <img alt="Fast scan" src="https://img.shields.io/badge/NTFS-fast%20scan%20from%20the%20file%20table-8B5CF6?style=flat-square" />
  <img alt="Treemap" src="https://img.shields.io/badge/treemap-zoomable-2F7BF6?style=flat-square" />
  <img alt="Setup and portable" src="https://img.shields.io/badge/setup%20%2B%20portable-no%20runtimes-10C98F?style=flat-square" />
  <img alt="No telemetry" src="https://img.shields.io/badge/telemetry-none-10C98F?style=flat-square" />
  <img alt="Tests" src="https://img.shields.io/badge/tests-116%20passing-10C98F?style=flat-square" />
  <img alt="Made by Zheer Khalid" src="https://img.shields.io/badge/made%20by-Zheer%20Khalid-FF5A4E?style=flat-square" />
</p>

[**Features**](#-features) ·
[**Screenshots**](#%EF%B8%8F-screenshots) ·
[**Download**](#-download) ·
[**Build**](#%EF%B8%8F-build-from-source) ·
[**Developer**](#-developer)

<img src="docs/screenshots/treemap.png" alt="SpaceForge treemap" width="900" />

</div>

---

> [!NOTE]
> **First release.** The fast NTFS scan (reading the file table as administrator) has been tested against synthetic NTFS images only, not yet on a real drive. If its result looks implausible, SpaceForge falls back to the normal folder walk automatically. The folder walk has been run on real drives with millions of files.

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

### 🧹 Act on what you find
- Open, show in Explorer, copy path, properties
- Delete to the Recycle Bin or permanently, with a confirmation
- Totals update straight away, without a rescan
- Refresh a single folder

</td>
</tr>
<tr>
<td valign="top">

### 🔁 Snapshots
- Save a scan as a snapshot
- **Compare two snapshots** to see what grew and what shrank
- Export to CSV, HTML or JSON

</td>
<td valign="top">

### ⌨️ Extras
- Command line: `SpaceForge.exe --scan <path> --export out.csv`
- Optional **Analyze with SpaceForge** entry in the Explorer folder menu
- Drive overview cards
- Dark and light themes

</td>
</tr>
</table>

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
<td width="50%" align="center"><b>Search</b><br><img src="docs/screenshots/search.png" alt="Search" /></td>
<td width="50%" align="center"><b>Light theme</b><br><img src="docs/screenshots/light-treemap.png" alt="Light theme" /></td>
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

Deleting from SpaceForge asks first and uses the Recycle Bin by default. Folders it could not read are listed, so you know what the totals leave out.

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
| `SpaceForge.exe --selftest` | Scan a generated temp tree and check the totals |

```
src/
  scan/        the file-table reader and the folder walker
  tree.rs      the compact scan tree
  treemap.rs   treemap layout
  analysis.rs  file types, largest, age and size
  snapshot.rs  save and compare scans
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
