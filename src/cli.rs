//! Command line: `--scan <path> --export <file>` and `--compare <old> <new>`
//! without opening the window.

use crate::analysis;
use crate::cleanup;
use crate::export::{self, ExportOptions, Format};
use crate::scan::{self, Method, Progress, ScanOptions};
use crate::snapshot::{self, Diff};
use crate::tree::{Tree, ROOT};
use crate::util::{fmt_count, fmt_datetime, fmt_delta, fmt_duration_ms, fmt_size};
use std::io::Write;
use std::path::Path;

/// The command-line help for the scan/export options (printed as part of `--help`).
pub const USAGE: &str =
    "  SpaceForge.exe --scan <path> [--scan <path>...] --export <file.csv|.html|.json>
        [--format csv|html|json] [--depth <n>] [--folders-only] [--min-size <n>[K|M|G|T]]
        [--no-mft] [--owners] [--threads <n>] [--snapshot <file.sfsnap>] [--top <n>]
        [--cleanup <file.csv>] [--quiet]
                                   scan without opening the window and write a report
                                   (--export, --snapshot, --top and --cleanup can be
                                   combined; at least one is needed. HTML reports go 3
                                   levels deep unless --depth is given. --cleanup lists
                                   what could be cleaned up; it never deletes anything.)
  SpaceForge.exe --compare <old.sfsnap> <new.sfsnap> [--export <changes.csv>] [--top <n>] [--quiet]
                                   show what grew and shrank between two snapshots";

/// Exit code for a command line that cannot be understood.
pub const EXIT_USAGE: i32 = 2;
/// Exit code for a scan, export or comparison that failed.
pub const EXIT_FAILED: i32 = 1;

/// Levels an HTML report shows when `--depth` is not given.
pub const HTML_DEFAULT_DEPTH: u32 = 3;
/// Entries per list of `--compare` when `--top` is not given.
pub const COMPARE_DEFAULT_TOP: usize = 10;

/// Handles the scan/export command line. Returns `None` when the arguments
/// do not ask for it (the window should open), otherwise the process exit
/// code (0 = success). Messages go to stdout / stderr.
pub fn run(args: &[String]) -> Option<i32> {
    let (stdout, stderr) = (std::io::stdout(), std::io::stderr());
    let code = run_to(args, &mut stdout.lock(), &mut stderr.lock());
    let _ = std::io::stdout().flush();
    code
}

#[derive(Default)]
struct Options {
    scans: Vec<String>,
    compare: Option<(String, String)>,
    export: Option<String>,
    format: Option<Format>,
    depth: Option<u32>,
    folders_only: bool,
    min_size: u64,
    no_mft: bool,
    owners: bool,
    threads: usize,
    snapshot: Option<String>,
    top: Option<usize>,
    cleanup: Option<String>,
    quiet: bool,
}

/// A problem with the command line (exit code 2) or with the work (exit code 1).
enum Failure {
    Usage(String),
    Failed(String),
}

fn usage<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Usage(message.into()))
}

/// Parses a size such as `500`, `64K`, `1.5G` or `2 MB` (binary units).
pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim().to_ascii_uppercase();
    let t = t.strip_suffix("IB").or(t.strip_suffix('B')).unwrap_or(&t);
    let (number, factor) = match t.chars().last()? {
        'K' => (&t[..t.len() - 1], 1u64 << 10),
        'M' => (&t[..t.len() - 1], 1 << 20),
        'G' => (&t[..t.len() - 1], 1 << 30),
        'T' => (&t[..t.len() - 1], 1 << 40),
        _ => (t, 1),
    };
    let number = number.trim();
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    if let Ok(n) = number.parse::<u64>() {
        return n.checked_mul(factor);
    }
    let value = number.parse::<f64>().ok()? * factor as f64;
    (value.is_finite() && value < u64::MAX as f64).then_some(value as u64)
}

fn parse(args: &[String]) -> Result<Options, Failure> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if !arg.starts_with("--") {
            // The program name, when the caller passes the raw arguments.
            if i == 1 {
                continue;
            }
            return usage(format!("Unexpected argument \"{arg}\"."));
        }
        // Both "--depth 3" and "--depth=3".
        let (name, mut inline) = match arg.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (arg, None),
        };
        let mut value = |what: &str| -> Result<String, Failure> {
            if let Some(v) = inline.take() {
                return Ok(v);
            }
            match args.get(i) {
                Some(v) if !v.starts_with("--") => {
                    i += 1;
                    Ok(v.clone())
                }
                _ => usage(format!("{name} needs {what}.")),
            }
        };
        match name {
            "--scan" => {
                let path = value("a drive or folder")?;
                if path.trim().is_empty() {
                    return usage("--scan needs a drive or folder.");
                }
                o.scans.push(path);
            }
            "--compare" => {
                let old = value("two snapshot files")?;
                let new = value("two snapshot files")?;
                if o.compare.is_some() {
                    return usage("--compare can only be given once.");
                }
                o.compare = Some((old, new));
            }
            "--export" => o.export = Some(value("a file name")?),
            "--snapshot" => o.snapshot = Some(value("a file name")?),
            "--cleanup" => o.cleanup = Some(value("a file name")?),
            "--format" => {
                let v = value("csv, html or json")?;
                o.format = Some(Format::from_name(&v).ok_or_else(|| {
                    Failure::Usage(format!("Unknown format \"{v}\": use csv, html or json."))
                })?);
            }
            "--depth" => {
                let v = value("a number")?;
                o.depth = Some(v.trim().parse().map_err(|_| {
                    Failure::Usage(format!("--depth needs a number, not \"{v}\"."))
                })?);
            }
            "--threads" => {
                let v = value("a number")?;
                o.threads = v.trim().parse().map_err(|_| {
                    Failure::Usage(format!("--threads needs a number, not \"{v}\"."))
                })?;
            }
            "--top" => {
                let v = value("a number")?;
                o.top =
                    Some(v.trim().parse().map_err(|_| {
                        Failure::Usage(format!("--top needs a number, not \"{v}\"."))
                    })?);
            }
            "--min-size" => {
                let v = value("a size")?;
                o.min_size = parse_size(&v).ok_or_else(|| {
                    Failure::Usage(format!(
                        "--min-size needs a size such as 500000, 64K, 10M or 1G, not \"{v}\"."
                    ))
                })?;
            }
            "--folders-only" | "--no-mft" | "--owners" | "--quiet" => {
                if inline.is_some() {
                    return usage(format!("{name} does not take a value."));
                }
                match name {
                    "--folders-only" => o.folders_only = true,
                    "--no-mft" => o.no_mft = true,
                    "--owners" => o.owners = true,
                    _ => o.quiet = true,
                }
            }
            _ => return usage(format!("Unknown option \"{name}\".")),
        }
    }
    Ok(o)
}

/// Like [`run`], with the messages going to the given writers.
pub fn run_to(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> Option<i32> {
    let asks = |name: &str| {
        args.iter()
            .any(|a| a == name || a.strip_prefix(name).is_some_and(|r| r.starts_with('=')))
    };
    if !asks("--scan") && !asks("--compare") {
        return None;
    }
    let result = parse(args).and_then(|o| {
        if o.compare.is_some() && !o.scans.is_empty() {
            return usage("Use either --scan or --compare, not both.");
        }
        if o.compare.is_some() {
            run_compare(&o, out)
        } else {
            run_scan(&o, out)
        }
    });
    let _ = out.flush();
    Some(match result {
        Ok(()) => 0,
        Err(Failure::Usage(message)) => {
            let _ = writeln!(err, "Error: {message}\n\nUsage:\n{USAGE}");
            EXIT_USAGE
        }
        Err(Failure::Failed(message)) => {
            let _ = writeln!(err, "Error: {message}");
            EXIT_FAILED
        }
    })
}

/// Output problems (a closed pipe, say) end the run as a failure.
fn io_failed(e: std::io::Error) -> Failure {
    Failure::Failed(format!("Could not write the output: {e}"))
}

fn file_size(path: &str) -> String {
    std::fs::metadata(path)
        .map(|m| fmt_size(m.len()))
        .unwrap_or_default()
}

fn run_scan(o: &Options, out: &mut dyn Write) -> Result<(), Failure> {
    if o.export.is_none() && o.snapshot.is_none() && o.top.is_none() && o.cleanup.is_none() {
        return usage("Nothing to do with the scan: add --export, --snapshot, --top or --cleanup.");
    }
    let format = match (&o.export, o.format) {
        (None, Some(_)) => return usage("--format needs --export."),
        (None, None) => None,
        (Some(_), Some(f)) => Some(f),
        (Some(file), None) => match Format::from_path(Path::new(file)) {
            Some(f) => Some(f),
            None => {
                return usage(format!(
                "Cannot tell the format from \"{file}\": name it .csv, .html or .json, or add --format."
            ))
            }
        },
    };

    // The same place twice would be counted twice.
    let mut roots: Vec<String> = Vec::new();
    for path in &o.scans {
        let root = crate::util::normalize_root(path);
        if !roots.iter().any(|r| r.eq_ignore_ascii_case(&root)) {
            roots.push(root);
        }
    }

    let scan_opts = ScanOptions {
        use_mft: !o.no_mft,
        threads: o.threads,
        owners: o.owners,
    };
    let mut tree: Option<Tree> = None;
    let (mut elapsed_ms, mut denied) = (0u64, 0u64);
    for root in &roots {
        if !o.quiet {
            writeln!(out, "Scanning {root} ...").map_err(io_failed)?;
            let _ = out.flush();
        }
        let progress = Progress::default();
        let result = scan::scan(root, &scan_opts, &progress).map_err(Failure::Failed)?;
        elapsed_ms += result.elapsed_ms;
        denied += result.denied as u64;
        if !o.quiet {
            let method = match result.method {
                Method::Mft => "master file table (direct read)",
                Method::Walk => "folder walk",
            };
            writeln!(out, "  Method:        {method}").map_err(io_failed)?;
            if !result.note.is_empty() {
                writeln!(out, "  Note:          {}", result.note).map_err(io_failed)?;
            }
        }
        match tree.as_mut() {
            None if roots.len() == 1 => tree = Some(result.tree),
            None => {
                let mut all = Tree::new();
                all.graft(ROOT, &result.tree);
                tree = Some(all);
            }
            Some(all) => {
                all.graft(ROOT, &result.tree);
            }
        }
    }
    let tree = tree.unwrap_or_default();
    let total = *tree.node(ROOT);

    if !o.quiet {
        let per_second = (total.files as u64).saturating_mul(1000) / elapsed_ms.max(1);
        // The scan roots are folders of the result but not folders that were found.
        let folders = (total.dirs as u64).saturating_sub(tree.roots().len() as u64);
        (|| -> std::io::Result<()> {
            writeln!(out, "  Files:         {}", fmt_count(total.files as u64))?;
            writeln!(out, "  Folders:       {}", fmt_count(folders))?;
            writeln!(
                out,
                "  Size:          {} ({} bytes)",
                fmt_size(total.size),
                fmt_count(total.size)
            )?;
            writeln!(
                out,
                "  Size on disk:  {} ({} bytes)",
                fmt_size(total.alloc),
                fmt_count(total.alloc)
            )?;
            if denied > 0 {
                writeln!(
                    out,
                    "  Not readable:  {} folders (access denied)",
                    fmt_count(denied)
                )?;
            }
            writeln!(
                out,
                "  Time:          {} ({} files per second)",
                fmt_duration_ms(elapsed_ms),
                fmt_count(per_second)
            )
        })()
        .map_err(io_failed)?;
    }

    if let Some(file) = &o.snapshot {
        let meta = snapshot::save(&tree, Path::new(file), "", crate::util::now_unix())
            .map_err(Failure::Failed)?;
        if !o.quiet {
            writeln!(
                out,
                "Snapshot saved: {file} ({}, {} files)",
                file_size(file),
                fmt_count(meta.files)
            )
            .map_err(io_failed)?;
        }
    }

    if let (Some(file), Some(format)) = (&o.export, format) {
        let max_depth = match (o.depth, format) {
            (None, Format::Html) => Some(HTML_DEFAULT_DEPTH),
            (depth, _) => depth,
        };
        let opts = ExportOptions {
            format,
            max_depth,
            include_files: !o.folders_only,
            min_size: o.min_size,
            utc_offset: crate::sys::utc_offset_secs(),
            ..Default::default()
        };
        let entries =
            export::export(&tree, ROOT, Path::new(file), &opts).map_err(Failure::Failed)?;
        if !o.quiet {
            writeln!(
                out,
                "Report written: {file} ({}, {} entries, {})",
                format.label(),
                fmt_count(entries),
                file_size(file)
            )
            .map_err(io_failed)?;
        }
    }

    if let Some(n) = o.top {
        print_top(&tree, n, out).map_err(io_failed)?;
    }

    if let Some(file) = &o.cleanup {
        let rules = cleanup::Rules::new(crate::util::now_unix());
        let found = cleanup::suggest(&tree, ROOT, &rules);
        let rows = cleanup::export_csv(
            &tree,
            &found,
            crate::sys::utc_offset_secs(),
            Path::new(file),
        )
        .map_err(Failure::Failed)?;
        if !o.quiet {
            (|| -> std::io::Result<()> {
                writeln!(
                    out,
                    "Cleanup suggestions written: {file} ({} entries, {} in all; nothing was deleted)",
                    fmt_count(rows),
                    fmt_size(found.total(false))
                )?;
                for g in found.groups.iter().filter(|g| g.count > 0) {
                    writeln!(
                        out,
                        "{:>12}  {} ({} {})",
                        fmt_size(g.size),
                        g.kind.label(),
                        fmt_count(g.count),
                        if g.count == 1 { "entry" } else { "entries" }
                    )?;
                }
                Ok(())
            })()
            .map_err(io_failed)?;
        }
    }
    Ok(())
}

fn print_top(tree: &Tree, n: usize, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(out, "Largest folders")?;
    let dirs = analysis::largest_dirs(tree, ROOT, n, false);
    for &id in &dirs {
        writeln!(
            out,
            "{:>12}  {}",
            fmt_size(tree.node(id).size),
            tree.path(id)
        )?;
    }
    if dirs.is_empty() {
        writeln!(out, "  (none)")?;
    }
    writeln!(out, "Largest files")?;
    let files = analysis::largest_files(tree, ROOT, n, false);
    for &id in &files {
        writeln!(
            out,
            "{:>12}  {}",
            fmt_size(tree.node(id).size),
            tree.path(id)
        )?;
    }
    if files.is_empty() {
        writeln!(out, "  (none)")?;
    }
    Ok(())
}

fn run_compare(o: &Options, out: &mut dyn Write) -> Result<(), Failure> {
    let Some((old_file, new_file)) = &o.compare else {
        return Ok(());
    };
    if o.snapshot.is_some() {
        return usage("--snapshot belongs to --scan, not to --compare.");
    }
    if let Some(file) = &o.export {
        let format = o.format.or_else(|| Format::from_path(Path::new(file)));
        if format != Some(Format::Csv) {
            return usage(format!(
                "Changes can only be exported as CSV: name the file .csv (not \"{file}\")."
            ));
        }
    } else if o.format.is_some() {
        return usage("--format needs --export.");
    }
    let (old_meta, old) = snapshot::load(Path::new(old_file))
        .map_err(|e| Failure::Failed(format!("{old_file}: {e}")))?;
    let (new_meta, new) = snapshot::load(Path::new(new_file))
        .map_err(|e| Failure::Failed(format!("{new_file}: {e}")))?;
    let diff = snapshot::compare(&old, &new);
    drop((old, new));

    if !o.quiet {
        print_compare(
            &diff,
            (old_file, &old_meta),
            (new_file, &new_meta),
            o.top.unwrap_or(COMPARE_DEFAULT_TOP),
            out,
        )
        .map_err(io_failed)?;
    }
    if let Some(file) = &o.export {
        let rows = export::export_diff_csv(&diff, Path::new(file)).map_err(Failure::Failed)?;
        if !o.quiet {
            writeln!(out, "Changes written: {file} ({} rows)", fmt_count(rows))
                .map_err(io_failed)?;
        }
    }
    Ok(())
}

fn print_compare(
    diff: &Diff,
    old: (&String, &snapshot::SnapshotMeta),
    new: (&String, &snapshot::SnapshotMeta),
    top: usize,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    let offset = crate::sys::utc_offset_secs();
    for (title, (file, meta)) in [("Old:", old), ("New:", new)] {
        writeln!(
            out,
            "{title} {file}  ({}, {} in {} files{})",
            fmt_datetime(meta.created, offset),
            fmt_size(meta.size),
            fmt_count(meta.files),
            if meta.label.is_empty() {
                String::new()
            } else {
                format!(", \"{}\"", meta.label)
            }
        )?;
    }
    let Some(total) = diff.nodes.first() else {
        return Ok(());
    };
    writeln!(
        out,
        "Change: {} ({} -> {}), {:+} files",
        fmt_delta(total.delta()),
        fmt_size(total.old_size),
        fmt_size(total.new_size),
        total.delta_files()
    )?;
    if diff.is_unchanged() {
        return writeln!(out, "No differences found.");
    }
    let lists = [
        ("Folders that grew the most", true, true),
        ("Files that grew the most", true, false),
        ("Folders that shrank the most", false, true),
        ("Files that shrank the most", false, false),
    ];
    for (title, grew, folders) in lists {
        let ids = diff.top(top, grew, folders);
        if ids.is_empty() {
            continue;
        }
        writeln!(out, "{title}")?;
        for id in ids {
            let d = &diff.nodes[id as usize];
            let mark = match d.change {
                snapshot::Change::Added => " (new)",
                snapshot::Change::Removed => " (removed)",
                _ => "",
            };
            writeln!(out, "{:>12}  {}{mark}", fmt_delta(d.delta()), diff.path(id))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Runs the command line and returns (exit code, stdout, stderr).
    fn run_captured(list: &[&str]) -> (Option<i32>, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_to(&args(list), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn sizes_are_parsed() {
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("500000"), Some(500_000));
        assert_eq!(parse_size("64K"), Some(65_536));
        assert_eq!(parse_size("64k"), Some(65_536));
        assert_eq!(parse_size("10M"), Some(10 << 20));
        assert_eq!(parse_size("10 MB"), Some(10 << 20));
        assert_eq!(parse_size("1GiB"), Some(1 << 30));
        assert_eq!(parse_size("2T"), Some(2 << 40));
        assert_eq!(parse_size("1.5G"), Some(3 << 29));
        assert_eq!(parse_size("0.5k"), Some(512));
        assert_eq!(parse_size("12B"), Some(12));
        for bad in [
            "",
            "K",
            "abc",
            "-5",
            "1X",
            "1e9",
            "99999999999999999999",
            "18446744073709551615K",
            "..",
            "M5",
        ] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }

    #[test]
    fn other_command_lines_are_left_alone() {
        assert_eq!(run_captured(&[]).0, None);
        assert_eq!(run_captured(&["SpaceForge.exe"]).0, None);
        assert_eq!(run_captured(&["--demo"]).0, None);
        assert_eq!(run_captured(&["--export", "x.csv"]).0, None);
        assert_eq!(run_captured(&["X:\\Some folder"]).0, None);
        assert_eq!(run_captured(&["--scanner"]).0, None);
    }

    #[test]
    fn bad_usage_is_explained() {
        let cases: [(&[&str], &str); 22] = [
            (&["--scan"], "--scan needs a drive or folder"),
            (&["--scan", "--export", "x.csv"], "--scan needs"),
            (&["--scan="], "--scan needs"),
            (&["--scan", "X:\\Nowhere"], "Nothing to do"),
            (&["--scan", "X:\\Nowhere", "--quiet"], "Nothing to do"),
            (
                &["--scan", "X:\\Nowhere", "--export"],
                "--export needs a file name",
            ),
            (
                &["--scan", "X:\\Nowhere", "--export", "x.txt"],
                "Cannot tell the format",
            ),
            (
                &["--scan", "X:\\Nowhere", "--export", "x"],
                "Cannot tell the format",
            ),
            (
                &[
                    "--scan",
                    "X:\\Nowhere",
                    "--export",
                    "x.csv",
                    "--format",
                    "xml",
                ],
                "Unknown format \"xml\"",
            ),
            (
                &["--scan", "X:\\Nowhere", "--export", "x.csv", "--format"],
                "--format needs",
            ),
            (
                &["--scan", "X:\\Nowhere", "--top", "5", "--format", "csv"],
                "--format needs --export",
            ),
            (
                &[
                    "--scan",
                    "X:\\Nowhere",
                    "--export",
                    "x.csv",
                    "--depth",
                    "deep",
                ],
                "--depth needs a number",
            ),
            (
                &[
                    "--scan",
                    "X:\\Nowhere",
                    "--export",
                    "x.csv",
                    "--depth",
                    "-1",
                ],
                "--depth needs a number",
            ),
            (
                &[
                    "--scan",
                    "X:\\Nowhere",
                    "--export",
                    "x.csv",
                    "--min-size",
                    "big",
                ],
                "--min-size needs a size",
            ),
            (
                &[
                    "--scan",
                    "X:\\Nowhere",
                    "--export",
                    "x.csv",
                    "--threads",
                    "many",
                ],
                "--threads needs a number",
            ),
            (&["--scan", "X:\\Nowhere", "--top"], "--top needs a number"),
            (
                &["--scan", "X:\\Nowhere", "--export", "x.csv", "--frobnicate"],
                "Unknown option \"--frobnicate\"",
            ),
            (
                &["--scan", "X:\\Nowhere", "--export", "x.csv", "stray"],
                "Unexpected argument \"stray\"",
            ),
            (
                &["--scan", "X:\\Nowhere", "--export", "x.csv", "--quiet=yes"],
                "--quiet does not take a value",
            ),
            (
                &["--compare", "a.sfsnap"],
                "--compare needs two snapshot files",
            ),
            (
                &["--compare", "a.sfsnap", "b.sfsnap", "--export", "x.html"],
                "only be exported as CSV",
            ),
            (
                &[
                    "--compare",
                    "a.sfsnap",
                    "b.sfsnap",
                    "--scan",
                    "X:\\Nowhere",
                    "--top",
                    "3",
                ],
                "either --scan or --compare",
            ),
        ];
        for (list, expected) in cases {
            let (code, out, err) = run_captured(list);
            assert_eq!(code, Some(EXIT_USAGE), "{list:?}: {err}");
            assert!(err.contains(expected), "{list:?}: {err}");
            assert!(err.starts_with("Error: "));
            assert!(err.contains("Usage:") && err.contains(USAGE));
            assert!(out.is_empty(), "{list:?}: {out}");
        }
    }

    #[test]
    fn failures_have_exit_code_one() {
        let missing = std::env::temp_dir().join(format!(
            "spaceforge-cli-unit-{}-does-not-exist",
            std::process::id()
        ));
        let missing = missing.to_string_lossy().to_string();
        // A folder that does not exist.
        let (code, _, err) = run_captured(&["--scan", &missing, "--top", "3", "--no-mft"]);
        assert_eq!(code, Some(EXIT_FAILED), "{err}");
        assert!(err.starts_with("Error: ") && !err.contains("Usage:"));
        // Snapshots that do not exist.
        let a = format!("{missing}-a.sfsnap");
        let (code, out, err) = run_captured(&["--compare", &a, &a]);
        assert_eq!(code, Some(EXIT_FAILED));
        assert!(err.contains("Could not open"), "{err}");
        assert!(out.is_empty());
    }

    #[test]
    fn options_are_understood_in_both_spellings() {
        let o = parse(&args(&[
            "C:\\Program\\SpaceForge.exe",
            "--scan",
            "X:\\One",
            "--scan=X:\\Two",
            "--export=out.htm",
            "--format",
            "JSON",
            "--depth=4",
            "--folders-only",
            "--min-size",
            "2M",
            "--no-mft",
            "--owners",
            "--threads",
            "3",
            "--snapshot",
            "s.sfsnap",
            "--top=7",
            "--quiet",
        ]));
        let Ok(o) = o else {
            panic!("the command line should be accepted");
        };
        assert_eq!(o.scans, ["X:\\One", "X:\\Two"]);
        assert_eq!(o.export.as_deref(), Some("out.htm"));
        assert_eq!(o.format, Some(Format::Json));
        assert_eq!(o.depth, Some(4));
        assert!(o.folders_only && o.no_mft && o.owners && o.quiet);
        assert_eq!(o.min_size, 2 << 20);
        assert_eq!(o.threads, 3);
        assert_eq!(o.snapshot.as_deref(), Some("s.sfsnap"));
        assert_eq!(o.top, Some(7));
        assert!(o.compare.is_none());
        let Ok(o) = parse(&args(&["--compare", "a.sfsnap", "b.sfsnap"])) else {
            panic!("the command line should be accepted");
        };
        assert_eq!(o.compare, Some(("a.sfsnap".into(), "b.sfsnap".into())));
    }

    #[test]
    fn usage_names_every_option() {
        for option in [
            "--scan",
            "--export",
            "--format",
            "--depth",
            "--folders-only",
            "--min-size",
            "--no-mft",
            "--owners",
            "--threads",
            "--snapshot",
            "--top",
            "--quiet",
            "--compare",
        ] {
            assert!(USAGE.contains(option), "{option}");
        }
        assert!(USAGE.lines().all(|l| l.starts_with("  ")));
    }
}
