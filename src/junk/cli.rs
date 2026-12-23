//! `--clean-scan` and `--clean`: the junk cleaner without the window.

use super::log::{self, Entry, Source};

use super::{Block, Options, Outcome, Places, Progress, RealSystem, Report, System};
use crate::settings::Settings;
use crate::util::{fmt_count, fmt_size, now_unix};
use std::io::Write;
use std::path::Path;

pub const USAGE: &str = "  SpaceForge.exe --clean-scan
                                   show how much junk there is, by kind; deletes nothing
  SpaceForge.exe --clean --yes [--quiet]
                                   delete the recommended kinds of junk for good. Kinds you
                                   switched off in the window, your exclusion list and the
                                   minimum age apply. Never asks for administrator rights.";

const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Handles the junk command line; `None` when it is not asked for.
pub fn run(args: &[String]) -> Option<i32> {
    asks(args)?;
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());
    let places = Places::real();
    let places = places.as_ref().map_err(String::clone);
    let dir = crate::sys::app_dir();
    Some(run_to(args, places, &RealSystem, &dir, &mut out, &mut err))
}

fn asks(args: &[String]) -> Option<()> {
    args.iter()
        .any(|a| a == "--clean" || a == "--clean-scan")
        .then_some(())
}

/// Like [`run`], on the given folders and with the given Windows.
pub fn run_to(
    args: &[String],
    places: Result<&Places, String>,
    system: &dyn System,
    app_dir: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let has = |name: &str| args.iter().any(|a| a == name);
    let clean = has("--clean");
    let known: &[&str] = if clean {
        &["--clean", "--yes", "--quiet"]
    } else {
        &["--clean-scan"]
    };
    let mut wrong = args
        .iter()
        .find(|a| !known.contains(&a.as_str()))
        .map(|a| format!("\"{a}\" does not go with this."));
    if wrong.is_none() && clean && !has("--yes") {
        wrong = Some(
            "--clean deletes files for good. Add --yes to confirm, or use --clean-scan to look first."
                .into(),
        );
    }
    if let Some(text) = wrong {
        let _ = writeln!(err, "Error: {text}\n\nUsage:\n{USAGE}");
        return EXIT_USAGE;
    }
    let result = places.and_then(|places| {
        let (settings, damaged) = Settings::load_reporting(app_dir);
        if clean {
            if damaged.is_some() {
                return Err(
                    "The settings file is damaged, so your exclusion list is not certain. Open \
                     SpaceForge once and check it."
                        .into(),
                );
            }
            run_clean(&settings, places, system, app_dir, has("--quiet"), out)
        } else {
            run_scan(&settings, places, system, out)
        }
    });
    let _ = out.flush();
    match result {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "Error: {e}");
            EXIT_FAILED
        }
    }
}

fn broken(e: std::io::Error) -> String {
    format!("Could not write the output: {e}")
}

fn look(opts: &Options, places: &Places, system: &dyn System, ids: Option<&[&str]>) -> Report {
    super::scan(places, system, opts, ids, &Progress::default())
}

fn run_scan(
    settings: &Settings,
    places: &Places,
    system: &dyn System,
    out: &mut dyn Write,
) -> Result<(), String> {
    let report = look(&settings.clean_options(now_unix()), places, system, None);
    let mut ready = 0;
    for f in &report.found {
        let note = match (&f.block, f.unseen, f.rule.admin) {
            (Some(Block::Running(name)), _, _) => format!(" - {name} is running"),
            (Some(Block::RestartPending), _, _) => " - waits for a restart".into(),
            (None, true, true) => {
                " - not all of it can be seen without administrator rights".into()
            }
            _ => String::new(),
        };
        if f.ready() && f.rule.default_on() {
            ready += f.bytes;
        }
        writeln!(
            out,
            "{:>10}  {:<40} {:<12} {} files{note}",
            fmt_size(f.bytes),
            f.rule.name,
            f.rule.level.label(),
            fmt_count(f.files)
        )
        .map_err(broken)?;
    }
    writeln!(
        out,
        "{} in recommended items can be cleaned now. Nothing was deleted.",
        fmt_size(ready)
    )
    .map_err(broken)
}

fn run_clean(
    settings: &Settings,
    places: &Places,
    system: &dyn System,
    app_dir: &Path,
    quiet: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    let ids: Vec<&str> = super::RULES
        .iter()
        .filter(|r| r.default_on() && settings.clean_ticked(r))
        .map(|r| r.id)
        .collect();
    let opts = settings.clean_options(now_unix());
    let report = look(&opts, places, system, Some(&ids));
    let outcome = super::clean(places, system, &report, &ids, &opts, &Progress::default())?;
    let saved = log::append(
        app_dir,
        Entry::of(&outcome, now_unix(), Source::CommandLine),
    );
    if !quiet {
        print_outcome(&outcome, out).map_err(broken)?;
    }
    saved
}

fn print_outcome(outcome: &Outcome, out: &mut dyn Write) -> std::io::Result<()> {
    for r in outcome.rules.iter().filter(|r| r.files > 0) {
        let name = super::rule(&r.id).map_or(r.id.as_str(), |r| r.name);
        writeln!(
            out,
            "{:>10}  {name} ({} files)",
            fmt_size(r.freed),
            fmt_count(r.files)
        )?;
    }
    writeln!(
        out,
        "{} freed, {} files deleted.",
        fmt_size(outcome.freed()),
        fmt_count(outcome.files())
    )?;
    for s in outcome.skipped() {
        writeln!(out, "Skipped: {} ({})", fmt_count(s.count), s.reason.text())?;
    }
    Ok(())
}
