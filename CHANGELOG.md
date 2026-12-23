# Changelog

All notable changes to SpaceForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [1.3.0] - 2026-12-23

### Added

- **Junk cleaner.** The Cleanup page now scans for junk, shows it by kind with sizes, and cleans what is ticked after you confirm. You find it on the Drives page too. The earlier suggestions from your scan are still there, one click away.
- **What it looks for:** your temporary files, crash dumps and error reports, caches of browsers (Chrome, Edge, Firefox, Brave, Opera, Vivaldi, Chromium, LibreWolf, Waterfox) and apps (Discord, Slack, Teams, Steam, Epic Games Launcher, Visual Studio Code). These are ticked by default. Off by default: the Recycle Bin, thumbnails, graphics caches, Adobe media cache, developer package caches, and Windows items that need administrator rights.
- **Your browser stays yours.** Sign-ins, history, address bar suggestions, passwords, bookmarks, open tabs, form data, extensions and settings are never cleaned, and there is no option to do so. A browser that is running is skipped.
- **Show files** lists what each kind contains before you decide. Right-click an entry to exclude it.
- Afterwards you see how much space was really freed, what was left and why, and a history of earlier cleanings.
- **Settings:** folders, files and patterns that are never cleaned, the minimum age of temporary files (7 days by default), and an optional reminder (off by default).
- **Command line:** `--clean-scan` reports only, `--clean --yes` cleans the recommended kinds.

### Notes

- Junk is deleted for good. Moving it to the Recycle Bin would free no space.
- A previous Windows installation is shown with a button to the Windows page that removes it; SpaceForge does not delete it itself.

## [1.2.0] - 2026-12-23

### Added

- **Select several items in a list.** In Largest, Age and size, and Search, tick entries (or use Ctrl+click and Shift+click) and move them to the Recycle Bin together, after one confirmation.
- **Export list** on the same three pages saves exactly what is shown, a search result for example, as a CSV table.

### Fixed

- **Deleting checks the disk first.** A scan can be old by the time you delete something from it. If another drive has the drive letter now, or a folder on the way was replaced by a link to somewhere else, SpaceForge refuses and asks you to scan again.
- **Drives without a Recycle Bin** (USB sticks, network drives): "Move to Recycle Bin" deleted the item for good and still reported it as recycled. SpaceForge now says that the drive has no bin. If an item is too large for the bin, Windows asks before deleting it for good.
- Names that end in a dot or a space could send the neighbouring item to the Recycle Bin instead. Such items can now only be deleted permanently, which hits the right one.
- Junctions and folder links could not be deleted permanently. Now the link goes and what it points to stays.
- More of Windows is protected: the core Windows folders with everything in them, boot files, other users' profiles, the folders above a protected one, and the same places reached through a network path, a junction or a different spelling.
- When a folder could only be deleted in part, the view went on showing all of it. The message now says so and the folder is read again.
- Refreshing a folder that no longer exists takes it out of the view, and F5 works when a file is selected.
- The Cleanup page suggested files that are only in the cloud, where deleting them would have removed the online copy.
- "What grew since last time" compared scans with and without administrator rights, which see different folders.
- A failed export or automatic snapshot no longer destroys the older file, and a damaged settings file loses only the damaged entries; a copy is kept.
- A mistyped command line option is reported instead of opening the window.

## [1.1.1] - 2026-12-19

### Changed
- Updated dependencies: security fixes (serde_json, url) and replacements for yanked crates (serde, serde_derive, serde_core, pin-project-lite, owned_ttf_parser). No change in how the app works.

## [1.1.0] - 2026-11-24

### Added

- **Cleanup page.** A new page lists what is usually safe to remove: what is left in the temporary folders, program caches, crash dumps and old logs, downloads you have not touched for three months, and large files unchanged for a year. It only makes suggestions: nothing is ticked for you, and what you tick goes to the Recycle Bin after you confirm. The list can be exported as a CSV table.
- **What grew since last time.** SpaceForge now remembers each scan by itself. Scan a drive again later and the Drives page says how much it grew or shrank since the scan before, with one click to see exactly which folders changed. The last two scans of each drive or folder are kept; this can be turned off in Settings.
- **Recycle Bin at a glance.** The Cleanup page shows how much the Recycle Bin holds and opens it, since emptying it is what actually frees the space.
- **Drag and drop.** Drop a folder or a drive on the window to scan it, or a snapshot file to compare with it.
- **Command line:** `--cleanup <file.csv>` writes the cleanup suggestions of a scan to a file. It never deletes anything.
- **Ctrl+9** opens the Cleanup page.

### Changed

- Comparing a snapshot with the scan in the window now looks only at the drives and folders both contain. If they have nothing in common, SpaceForge says so instead of showing an empty or misleading result.
- When an item cannot go to the Recycle Bin because its path is longer than 260 characters, the message now says so and points to permanent delete.
- The packaging script builds into the folder named by `CARGO_TARGET_DIR` when that is set.

### Fixed

- **Kurdish, Arabic, Persian and Hebrew names** were shown with separated letters in the wrong order. They are now drawn joined up and right to left, in the folder tree, the lists, the treemap, the search results, the comparison and the dialogs.
- Comparing a snapshot of one drive with a scan of several drives listed the other drives as "new", and their whole size as growth.
- The two snapshots picked for a comparison could silently change to different ones when the snapshot list was reloaded, for example after saving a new snapshot.

## [1.0.0] - 2026-11-17

First release.

### Added

- Fast scan of NTFS drives by reading the file table when run as administrator, with a parallel folder walk for everything else.
- Folder tree, zoomable treemap, file types, largest files and folders, age and size, and search.
- Open, show in Explorer, copy path, properties, and delete to the Recycle Bin or permanently, with totals that update without a rescan.
- Snapshots, comparing two snapshots, and export to CSV, HTML and JSON.
- Command line scanning and export, an optional Explorer menu entry, dark and light themes, a setup program and a portable build.

[1.2.0]: https://github.com/zheerkhalid/spaceforge/releases/tag/v1.2.0
[1.1.0]: https://github.com/zheerkhalid/spaceforge/releases/tag/v1.1.0
[1.0.0]: https://github.com/zheerkhalid/spaceforge/releases/tag/v1.0.0
