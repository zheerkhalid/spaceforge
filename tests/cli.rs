//! The command line from the outside: scan a small generated folder, write
//! every kind of report, save snapshots and compare them.

use spaceforge::cli;
use std::path::{Path, PathBuf};

/// A generated folder under the temp directory; removed again when dropped.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(test: &str) -> Sandbox {
        let dir =
            std::env::temp_dir().join(format!("spaceforge-cli-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        std::fs::create_dir_all(data.join("Photos").join("2024")).unwrap();
        std::fs::create_dir_all(data.join("Empty")).unwrap();
        std::fs::write(data.join("readme.txt"), vec![b'r'; 1200]).unwrap();
        std::fs::write(data.join("notes, final.md"), vec![b'n'; 300]).unwrap();
        std::fs::write(data.join("Photos").join("beach.jpg"), vec![b'j'; 9000]).unwrap();
        std::fs::write(
            data.join("Photos").join("2024").join("winter.png"),
            vec![b'p'; 20_000],
        )
        .unwrap();
        Sandbox { dir }
    }

    fn data(&self) -> String {
        self.dir.join("data").to_string_lossy().to_string()
    }

    fn file(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Runs the command line and returns (exit code, stdout, stderr).
fn run(list: &[&str]) -> (Option<i32>, String, String) {
    let args: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cli::run_to(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

const TOTAL: u64 = 1200 + 300 + 9000 + 20_000;

#[test]
fn csv_report() {
    let s = Sandbox::new("csv");
    let report = s.file("report.csv");
    let (code, out, err) = run(&["--scan", &s.data(), "--export", &report, "--no-mft"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.is_empty(), "{err}");
    assert!(out.contains("Scanning "), "{out}");
    assert!(out.contains("Method:"), "{out}");
    assert!(out.contains("Files:         4"), "{out}");
    assert!(out.contains("Folders:       3"), "{out}");
    assert!(out.contains(&format!("({} bytes)", "30,500")), "{out}");
    assert!(out.contains("files per second"), "{out}");
    assert!(
        out.contains("Report written: ") && out.contains("CSV, 8 entries"),
        "{out}"
    );

    let bytes = std::fs::read(&report).unwrap();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(lines.len(), 10, "{text}");
    assert!(lines[0].starts_with("Path,Name,Type,Size (bytes),"));
    let root = s.data();
    assert!(
        lines[1].starts_with(&format!("{root},{root},Folder,{TOTAL},")),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains(",100.0,4,3,"), "{}", lines[1]);
    // Largest first: Photos, then the files in it.
    assert!(lines[2].starts_with(&format!("{root}\\Photos,Photos,Folder,29000,")));
    assert!(lines[3].starts_with(&format!("{root}\\Photos\\2024,2024,Folder,20000,")));
    assert!(lines[4].contains("winter.png,File,20000,"));
    assert!(lines[4].contains(",png,"));
    assert!(lines[5].contains("beach.jpg,File,9000,"));
    assert!(lines[6].contains("readme.txt,File,1200,"));
    assert!(lines[7].starts_with(&format!(
        "\"{root}\\notes, final.md\",\"notes, final.md\",File,300,"
    )));
    assert!(lines[8].starts_with(&format!("{root}\\Empty,Empty,Folder,0,")));
    assert_eq!(lines[9], "");
}

#[test]
fn csv_report_with_limits() {
    let s = Sandbox::new("limits");
    let report = s.file("folders.txt");
    let (code, out, err) = run(&[
        "--scan",
        &s.data(),
        "--export",
        &report,
        "--format",
        "csv",
        "--folders-only",
        "--depth",
        "1",
        "--min-size",
        "1K",
        "--no-mft",
        "--quiet",
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.is_empty() && err.is_empty(), "{out}{err}");
    let text = std::fs::read_to_string(&report).unwrap();
    let lines: Vec<&str> = text.trim_end().split("\r\n").collect();
    // Header, the scan root and "Photos"; "Empty" is below the minimum size.
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[2].contains("\\Photos,Photos,Folder,29000,"));
}

#[test]
fn json_report() {
    let s = Sandbox::new("json");
    let report = s.file("report.json");
    let (code, _, err) = run(&["--scan", &s.data(), "--export", &report, "--no-mft"]);
    assert_eq!(code, Some(0), "{err}");
    let file = std::fs::File::open(&report).unwrap();
    let v: serde_json::Value = serde_json::from_reader(std::io::BufReader::new(file)).unwrap();
    assert_eq!(v["generator"], "SpaceForge");
    let root = &v["root"];
    assert_eq!(root["path"], s.data());
    assert_eq!(root["type"], "folder");
    assert_eq!(root["size"], TOTAL);
    assert_eq!(root["files"], 4);
    assert_eq!(root["folders"], 3);
    let kids = root["children"].as_array().unwrap();
    let names: Vec<&str> = kids.iter().map(|k| k["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Photos", "readme.txt", "notes, final.md", "Empty"]);
    assert_eq!(kids[0]["children"][0]["children"][0]["name"], "winter.png");
    assert_eq!(kids[0]["children"][0]["children"][0]["extension"], "png");
    assert!(kids[1]["modified"].is_string());
}

#[test]
fn html_report_and_top_lists() {
    let s = Sandbox::new("html");
    let report = s.file("report.html");
    let (code, out, err) = run(&[
        "--scan",
        &s.data(),
        "--export",
        &report,
        "--top",
        "2",
        "--no-mft",
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("HTML, "), "{out}");
    let top: Vec<&str> = out
        .lines()
        .skip_while(|l| *l != "Largest folders")
        .collect();
    assert_eq!(top.len(), 6, "{out}");
    assert!(
        top[1].ends_with("\\Photos") && top[1].contains("28.3 KB"),
        "{}",
        top[1]
    );
    assert!(top[2].ends_with("\\Photos\\2024"));
    assert_eq!(top[3], "Largest files");
    assert!(top[4].ends_with("winter.png") && top[4].contains("19.5 KB"));
    assert!(top[5].ends_with("beach.jpg"));

    let html = std::fs::read_to_string(&report).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(!html.to_lowercase().contains("<script"));
    assert!(html.contains("winter.png"));
    assert!(html.contains("notes, final.md"));
    assert!(html.contains("Created with SpaceForge"));
    assert!(html.contains("3 levels deep"));
    assert!(html.contains("<b>29.8 KB</b>"));
}

#[test]
fn several_scan_roots_end_up_in_one_report() {
    let s = Sandbox::new("roots");
    let report = s.file("both.json");
    let photos = Path::new(&s.data()).join("Photos");
    let photos = photos.to_string_lossy().to_string();
    let empty = Path::new(&s.data()).join("Empty");
    let empty = empty.to_string_lossy().to_string();
    let (code, out, err) = run(&[
        "--scan", &photos, "--scan", &empty, "--scan", &photos, "--export", &report, "--no-mft",
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.matches("Scanning ").count(), 2, "{out}");
    let text = std::fs::read_to_string(&report).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["root"]["type"], "root");
    assert_eq!(v["root"]["size"], 29_000);
    let roots = v["root"]["children"].as_array().unwrap();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[0]["path"], photos);
    assert_eq!(roots[1]["path"], empty);
}

#[test]
fn snapshots_and_compare() {
    let s = Sandbox::new("compare");
    let (before, after) = (s.file("before.sfsnap"), s.file("after.sfsnap"));
    let (code, out, err) = run(&["--scan", &s.data(), "--snapshot", &before, "--no-mft"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("Snapshot saved: "), "{out}");
    let meta = spaceforge::snapshot::read_meta(Path::new(&before)).unwrap();
    assert_eq!((meta.files, meta.size), (4, TOTAL));
    assert_eq!(meta.roots, vec![s.data()]);

    // One new file, one file grows, one goes away.
    let data = PathBuf::from(s.data());
    std::fs::write(
        data.join("Photos").join("new video.mp4"),
        vec![b'v'; 50_000],
    )
    .unwrap();
    std::fs::write(data.join("readme.txt"), vec![b'r'; 5200]).unwrap();
    std::fs::remove_file(data.join("Photos").join("beach.jpg")).unwrap();
    let (code, _, err) = run(&[
        "--scan",
        &s.data(),
        "--snapshot",
        &after,
        "--quiet",
        "--no-mft",
    ]);
    assert_eq!(code, Some(0), "{err}");

    let changes = s.file("changes.csv");
    let (code, out, err) = run(&["--compare", &before, &after, "--export", &changes]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains("Change: +43.9 KB (29.8 KB -> 73.7 KB), +0 files"),
        "{out}"
    );
    let section = |title: &str| -> Vec<String> {
        out.lines()
            .skip_while(|l| *l != title)
            .skip(1)
            .take_while(|l| l.starts_with(' '))
            .map(str::to_string)
            .collect()
    };
    let grew = section("Files that grew the most");
    assert_eq!(grew.len(), 2, "{out}");
    assert!(grew[0].contains("+48.8 KB") && grew[0].ends_with("new video.mp4 (new)"));
    assert!(grew[1].contains("+3.9 KB") && grew[1].ends_with("readme.txt"));
    let shrank = section("Files that shrank the most");
    assert_eq!(shrank.len(), 1, "{out}");
    assert!(shrank[0].contains("-8.8 KB") && shrank[0].ends_with("beach.jpg (removed)"));
    let folders = section("Folders that grew the most");
    assert_eq!(folders.len(), 1, "{out}");
    assert!(folders[0].ends_with("\\Photos"));
    assert!(out.contains("Changes written: "), "{out}");

    let text = std::fs::read_to_string(&changes).unwrap();
    let lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .trim_end()
        .split("\r\n")
        .collect();
    assert_eq!(
        lines[0],
        "Path,Type,Change,Old size,New size,Difference,Old files,New files"
    );
    let root = s.data();
    assert_eq!(
        &lines[1..],
        [
            format!("{root},Folder,Grew,30500,75500,45000,4,4"),
            format!("{root}\\Photos,Folder,Grew,29000,70000,41000,2,2"),
            format!("{root}\\Photos\\new video.mp4,File,Added,0,50000,50000,0,1"),
            format!("{root}\\Photos\\beach.jpg,File,Removed,9000,0,-9000,1,0"),
            format!("{root}\\readme.txt,File,Grew,1200,5200,4000,1,1"),
        ]
    );

    // --top limits the lists; --quiet prints nothing.
    let (code, out, _) = run(&["--compare", &before, &after, "--top", "1"]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains("new video.mp4") && !out.contains("readme.txt"),
        "{out}"
    );
    let (code, out, _) = run(&["--compare", &before, &after, "--quiet"]);
    assert_eq!((code, out.as_str()), (Some(0), ""));
    // A snapshot against itself.
    let (code, out, _) = run(&["--compare", &after, &after]);
    assert_eq!(code, Some(0));
    assert!(out.contains("No differences found."), "{out}");
}

#[test]
fn cleanup_suggestions_are_listed_and_nothing_is_deleted() {
    let s = Sandbox::new("cleanup");
    let data = PathBuf::from(s.data());
    std::fs::write(data.join("app.exe.4242.dmp"), vec![b'd'; 5000]).unwrap();
    let list = s.file("cleanup.csv");
    let (code, out, err) = run(&["--scan", &s.data(), "--cleanup", &list, "--no-mft"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("Cleanup suggestions written: "), "{out}");
    assert!(out.contains("nothing was deleted"), "{out}");
    assert!(out.contains("Crash dumps and logs (1 entry)"), "{out}");

    let bytes = std::fs::read(&list).unwrap();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(lines[0], spaceforge::cleanup::CSV_HEADER);
    let row = lines
        .iter()
        .find(|l| l.contains("app.exe.4242.dmp"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(row.starts_with("Crash dumps and logs,"), "{row}");
    assert!(row.contains(",File,5000,"), "{row}");
    // Listing is all it does: every file is still there.
    assert!(data.join("app.exe.4242.dmp").exists());
    assert!(data.join("readme.txt").exists());

    // --cleanup alone is something to do; without a file name it is a usage error.
    let (code, _, err) = run(&["--scan", &s.data(), "--cleanup"]);
    assert_eq!(code, Some(cli::EXIT_USAGE));
    assert!(err.contains("--cleanup needs a file name"), "{err}");
}

#[test]
fn bad_usage_and_failures() {
    let s = Sandbox::new("usage");
    let data = s.data();
    // Not a scan or compare command line at all: the window should open.
    assert_eq!(run(&[]).0, None);
    assert_eq!(run(&["--demo"]).0, None);
    // Usage errors: exit code 2, the usage text on stderr, nothing written.
    let report = s.file("never.csv");
    let cases: [&[&str]; 7] = [
        &["--scan"],
        &["--scan", &data],
        &["--scan", &data, "--export"],
        &["--scan", &data, "--export", &s.file("report.pdf")],
        &["--scan", &data, "--export", &report, "--format", "xml"],
        &["--scan", &data, "--export", &report, "--depth"],
        &["--compare", &s.file("only-one.sfsnap")],
    ];
    for list in cases {
        let (code, out, err) = run(list);
        assert_eq!(code, Some(2), "{list:?}");
        assert!(
            err.starts_with("Error: ") && err.contains(cli::USAGE),
            "{err}"
        );
        assert!(out.is_empty());
    }
    assert!(!Path::new(&report).exists());
    // Failures: exit code 1.
    let (code, _, err) = run(&[
        "--scan",
        &s.file("no such folder"),
        "--export",
        &report,
        "--no-mft",
    ]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.starts_with("Error: "));
    let (code, _, err) = run(&[
        "--scan",
        &data,
        "--export",
        &s.dir.join("missing").join("r.csv").to_string_lossy(),
        "--no-mft",
        "--quiet",
    ]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("Could not write"), "{err}");
    // Something that is not a snapshot.
    let fake = s.file("fake.sfsnap");
    std::fs::write(&fake, b"not a snapshot").unwrap();
    let (code, _, err) = run(&["--compare", &fake, &fake]);
    assert_eq!(code, Some(1));
    assert!(err.contains("not a SpaceForge snapshot"), "{err}");
}
