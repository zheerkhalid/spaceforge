#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use spaceforge::ui::{self, Options};
use std::path::PathBuf;

const USAGE_HEAD: &str = "SpaceForge

  SpaceForge.exe [<drive or folder>...]
                                   open the window (and scan what is named)
  SpaceForge.exe --demo            show an invented scan; nothing on this PC is read or changed
  SpaceForge.exe --screenshot <png>
        [--view drives|tree|treemap|types|largest|largest-folders|age|search|compare|
                cleanup|cleanup-confirm|junk|junk-result|junk-admin|junk-files|
                junk-confirm|junk-done|junk-settings|names|settings|about|delete] [--light]
                                   render the window to a PNG and exit (use with --demo)
  SpaceForge.exe --selftest [--recycle]
                                   generate a temp folder tree, scan it, check sizes, hard
                                   links, delete, snapshot, compare and export; report speed
                                   (--recycle also sends one generated file to the Recycle Bin)";

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The copy that runs with administrator rights does this and nothing else.
    if args.iter().any(|a| a == spaceforge::junk::elevated::FLAG) {
        std::process::exit(spaceforge::junk::elevated::child(&args));
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let console = has("--help")
        || has("-h")
        || has("/?")
        || has("--selftest")
        || has("--scan")
        || has("--compare")
        || has("--clean")
        || has("--clean-scan");
    if console {
        spaceforge::sys::attach_parent_console();
    }

    if has("--help") || has("-h") || has("/?") {
        println!(
            "{USAGE_HEAD}\n{}\n{}",
            spaceforge::cli::USAGE,
            spaceforge::junk::cli::USAGE
        );
        return Ok(());
    }
    if has("--selftest") {
        match spaceforge::selftest::run_with(has("--recycle")) {
            Ok(log) => {
                for line in log {
                    println!("{line}");
                }
                println!("SELFTEST PASSED");
                std::process::exit(0);
            }
            Err(e) => {
                println!("{e}");
                println!("SELFTEST FAILED");
                std::process::exit(1);
            }
        }
    }
    if let Some(code) = spaceforge::junk::cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = spaceforge::cli::run(&args) {
        std::process::exit(code);
    }

    // Everything that is not an option is a drive or folder to scan. A
    // mistyped option must not open the window as if nothing was wrong.
    const KNOWN: [&str; 4] = ["--demo", "--light", "--screenshot", "--view"];
    if let Some(bad) = args
        .iter()
        .find(|a| a.starts_with("--") && !KNOWN.contains(&a.as_str()))
    {
        spaceforge::sys::attach_parent_console();
        eprintln!("Error: Unknown option \"{bad}\". See SpaceForge.exe --help.");
        std::process::exit(spaceforge::cli::EXIT_USAGE);
    }
    let mut paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--screenshot" || a == "--view" {
            i += 1;
        } else if !a.starts_with("--") {
            paths.push(a.clone());
        }
        i += 1;
    }
    let options = Options {
        demo: has("--demo"),
        screenshot: value("--screenshot").map(PathBuf::from),
        view: value("--view").or_else(|| std::env::var("SPACEFORGE_VIEW").ok()),
        light: has("--light"),
        paths,
    };
    ui::run(options, window_icon())
}

fn window_icon() -> egui::IconData {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/icon-256.png"));
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            let (width, height) = rgba.dimensions();
            egui::IconData {
                rgba: rgba.into_raw(),
                width,
                height,
            }
        }
        Err(_) => egui::IconData::default(),
    }
}
