# Changelog

All notable changes to SpaceForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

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

[1.1.0]: https://github.com/zheerkhalid/spaceforge/releases/tag/v1.1.0
[1.0.0]: https://github.com/zheerkhalid/spaceforge/releases/tag/v1.0.0
