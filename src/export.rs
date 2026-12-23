//! Export of a scan to CSV, HTML or JSON.
//!
//! All three formats are streamed: one entry is formatted and written at a
//! time, so memory use does not grow with the size of the scan (only with
//! the number of entries in the folders currently open). Children are
//! written largest first.
//!
//! Exporting the virtual root (`tree::ROOT`) exports every scan root; the
//! scan roots are then the top level (depth 0).

use crate::analysis;
use crate::filetypes;
use crate::snapshot::{Change, Diff};
use crate::tree::{flags, Node, NodeId, Tree, ROOT};
use crate::util::{self, fmt_count, fmt_datetime, fmt_size, html_escape};
use std::io::{self, BufWriter, Write};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Html,
    Json,
}

impl Format {
    /// From a file name's extension (`.csv`, `.html` / `.htm`, `.json`).
    pub fn from_path(path: &Path) -> Option<Format> {
        match path
            .extension()?
            .to_string_lossy()
            .to_ascii_lowercase()
            .as_str()
        {
            "csv" => Some(Format::Csv),
            "html" | "htm" => Some(Format::Html),
            "json" => Some(Format::Json),
            _ => None,
        }
    }

    /// From a name as typed on the command line (`csv`, `html`, `json`).
    pub fn from_name(name: &str) -> Option<Format> {
        match name.trim().to_ascii_lowercase().as_str() {
            "csv" => Some(Format::Csv),
            "html" | "htm" => Some(Format::Html),
            "json" => Some(Format::Json),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Html => "html",
            Format::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Html => "HTML",
            Format::Json => "JSON",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub format: Format,
    /// How many levels below the export root to write; `None` = everything.
    pub max_depth: Option<u32>,
    /// Write files too, not just folders.
    pub include_files: bool,
    /// Leave out entries smaller than this many bytes.
    pub min_size: u64,
    /// Local UTC offset in seconds, for the dates.
    pub utc_offset: i64,
    /// The "created" date shown in HTML and JSON, Unix seconds. 0 = now.
    pub created: i64,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            format: Format::Csv,
            max_depth: None,
            include_files: true,
            min_size: 0,
            utc_offset: 0,
            created: 0,
        }
    }
}

/// The folder table of an HTML report stops after this many rows (a note in
/// the report says so). Browsers cope badly with larger tables; CSV and
/// JSON have no limit.
pub const HTML_MAX_ROWS: u64 = 50_000;
/// Rows in the "file types" table of an HTML report.
pub const HTML_TOP_TYPES: usize = 25;
/// Rows in the "largest files" table of an HTML report.
pub const HTML_TOP_FILES: usize = 100;

/// The first line of a CSV export (without the byte order mark).
pub const CSV_HEADER: &str = "Path,Name,Type,Size (bytes),Size on disk (bytes),Percent of parent,Files,Folders,Modified,Extension,Owner,Attributes";
/// The first line of a CSV export of a comparison.
pub const DIFF_CSV_HEADER: &str =
    "Path,Type,Change,Old size,New size,Difference,Old files,New files";

const BOM: &[u8] = b"\xEF\xBB\xBF";

// ---------------------------------------------------------------- traversal

/// One step of the walk over the entries to export.
enum Event<'a> {
    /// An entry. Its children (if any) follow, then the matching `Leave`.
    Enter {
        id: NodeId,
        depth: u32,
        path: &'a str,
        /// Size of the folder it is in (its own size for the export root).
        parent_size: u64,
    },
    Leave,
}

struct Frame {
    kids: Vec<NodeId>,
    pos: usize,
    /// Length of the owning folder's path inside the shared path buffer.
    path_len: usize,
    size: u64,
}

/// What is written at the top level: the scan roots for the virtual root,
/// otherwise the node itself.
fn top_entries(tree: &Tree, root: NodeId) -> Vec<NodeId> {
    if root == ROOT {
        let mut v = tree.roots();
        sort_largest_first(tree, &mut v);
        v
    } else if tree.is_live(root) {
        vec![root]
    } else {
        Vec::new()
    }
}

fn sort_largest_first(tree: &Tree, ids: &mut [NodeId]) {
    ids.sort_unstable_by(|&a, &b| {
        let (x, y) = (tree.node(a), tree.node(b));
        y.size
            .cmp(&x.size)
            .then_with(|| analysis::cmp_ignore_case(tree.name(a), tree.name(b)))
            .then(a.cmp(&b))
    });
}

/// Walks the entries selected by `opts` depth first, largest first, and
/// stops after `limit` entries. Returns how many were visited and whether
/// the limit cut the walk short.
fn traverse(
    tree: &Tree,
    root: NodeId,
    opts: &ExportOptions,
    limit: u64,
    f: &mut dyn FnMut(Event) -> io::Result<()>,
) -> io::Result<(u64, bool)> {
    let tops = top_entries(tree, root);
    let top_size = if root == ROOT {
        tree.node(ROOT).size
    } else {
        tops.first().map_or(0, |&t| tree.node(t).size)
    };
    let mut stack = vec![Frame {
        kids: tops,
        pos: 0,
        path_len: 0,
        size: top_size,
    }];
    let mut path = String::new();
    let mut count = 0u64;
    loop {
        let open = stack.len();
        let Some(frame) = stack.last_mut() else {
            break;
        };
        let Some(&id) = frame.kids.get(frame.pos) else {
            stack.pop();
            if !stack.is_empty() {
                f(Event::Leave)?;
            }
            continue;
        };
        if count >= limit {
            // Close what is open so the output stays well formed.
            for _ in 1..open {
                f(Event::Leave)?;
            }
            return Ok((count, true));
        }
        frame.pos += 1;
        let (parent_size, path_len) = (frame.size, frame.path_len);
        let depth = (open - 1) as u32;
        if depth == 0 {
            path = tree.path(id);
        } else {
            path.truncate(path_len);
            if !path.is_empty() && !path.ends_with('\\') {
                path.push('\\');
            }
            path.push_str(tree.name(id));
        }
        let n = tree.node(id);
        f(Event::Enter {
            id,
            depth,
            path: &path,
            parent_size,
        })?;
        count += 1;
        let descend = n.is_dir()
            && opts.max_depth.is_none_or(|max| depth < max)
            && (opts.include_files || n.dirs > 0);
        if descend {
            let mut kids: Vec<NodeId> = tree
                .children(id)
                .filter(|&c| {
                    let k = tree.node(c);
                    (opts.include_files || k.is_dir()) && k.size >= opts.min_size
                })
                .collect();
            sort_largest_first(tree, &mut kids);
            stack.push(Frame {
                kids,
                pos: 0,
                path_len: path.len(),
                size: n.size,
            });
        } else {
            f(Event::Leave)?;
        }
    }
    Ok((count, false))
}

// ------------------------------------------------------------------ helpers

/// Short words for the attributes of an entry.
pub fn attribute_words(n: &Node) -> Vec<&'static str> {
    const WORDS: [(u16, &str); 8] = [
        (flags::REPARSE, "link"),
        (flags::HARDLINK, "hard link"),
        (flags::COMPRESSED, "compressed"),
        (flags::SPARSE, "sparse"),
        (flags::HIDDEN, "hidden"),
        (flags::SYSTEM, "system"),
        (flags::OFFLINE, "offline"),
        (flags::DENIED, "access denied"),
    ];
    WORDS
        .iter()
        .filter(|(flag, _)| n.has(*flag))
        .map(|&(_, word)| word)
        .collect()
}

/// Share of `part` in `whole` with one decimal, as CSV and HTML show it.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 100.0 / whole as f64).min(100.0)
    }
}

fn type_word(n: &Node) -> &'static str {
    if n.is_dir() {
        "Folder"
    } else {
        "File"
    }
}

/// Appends one text field in RFC 4180 form. A field that a spreadsheet would
/// take for a formula (it starts with `=`, `+`, `-`, `@`, a tab or a carriage
/// return) gets a leading apostrophe.
pub(crate) fn csv_text(line: &mut String, s: &str) {
    let risky = matches!(
        s.as_bytes().first(),
        Some(b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r')
    );
    let quote = s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ');
    if quote {
        line.push('"');
    }
    if risky {
        line.push('\'');
    }
    if quote {
        for c in s.chars() {
            if c == '"' {
                line.push('"');
            }
            line.push(c);
        }
        line.push('"');
    } else {
        line.push_str(s);
    }
}

// ---------------------------------------------------------------------- CSV

fn write_csv(
    tree: &Tree,
    root: NodeId,
    out: &mut dyn Write,
    opts: &ExportOptions,
) -> io::Result<u64> {
    use std::fmt::Write as _;
    out.write_all(BOM)?;
    out.write_all(CSV_HEADER.as_bytes())?;
    out.write_all(b"\r\n")?;
    let mut line = String::with_capacity(512);
    let (count, _) = traverse(tree, root, opts, u64::MAX, &mut |event| {
        let Event::Enter {
            id,
            path,
            parent_size,
            ..
        } = event
        else {
            return Ok(());
        };
        let n = tree.node(id);
        line.clear();
        csv_text(&mut line, path);
        line.push(',');
        csv_text(&mut line, tree.name(id));
        let _ = write!(
            line,
            ",{},{},{},{:.1},{},{},{},",
            type_word(n),
            n.size,
            n.alloc,
            share(n.size, parent_size),
            n.files,
            n.dirs,
            fmt_datetime(n.mtime, opts.utc_offset),
        );
        csv_text(&mut line, tree.ext_name(n.ext));
        line.push(',');
        csv_text(&mut line, tree.owner_name(n.owner));
        line.push(',');
        csv_text(&mut line, &attribute_words(n).join("; "));
        line.push_str("\r\n");
        out.write_all(line.as_bytes())
    })?;
    Ok(count)
}

/// The first line of a CSV export of a list (without the byte order mark).
pub const LIST_CSV_HEADER: &str =
    "Path,Name,Type,Size (bytes),Size on disk (bytes),Files,Modified,Extension,Owner,Attributes";

/// Writes the given files and folders in the given order (a search result,
/// say) as CSV. Returns the number of rows.
pub fn write_list_csv(
    tree: &Tree,
    ids: &[NodeId],
    utc_offset: i64,
    out: &mut dyn Write,
) -> io::Result<u64> {
    use std::fmt::Write as _;
    let mut out = BufWriter::with_capacity(1 << 16, out);
    out.write_all(BOM)?;
    out.write_all(LIST_CSV_HEADER.as_bytes())?;
    out.write_all(b"\r\n")?;
    let mut rows = 0;
    let mut line = String::with_capacity(512);
    for &id in ids.iter().filter(|&&id| tree.is_live(id)) {
        let n = tree.node(id);
        line.clear();
        csv_text(&mut line, &tree.path(id));
        line.push(',');
        csv_text(&mut line, tree.name(id));
        let _ = write!(
            line,
            ",{},{},{},{},{},",
            type_word(n),
            n.size,
            n.alloc,
            if n.is_dir() { n.files } else { 1 },
            fmt_datetime(n.mtime, utc_offset),
        );
        csv_text(&mut line, tree.ext_name(n.ext));
        line.push(',');
        csv_text(&mut line, tree.owner_name(n.owner));
        line.push(',');
        csv_text(&mut line, &attribute_words(n).join("; "));
        line.push_str("\r\n");
        out.write_all(line.as_bytes())?;
        rows += 1;
    }
    out.flush()?;
    Ok(rows)
}

/// Writes a list of files and folders to a CSV file (created or replaced).
pub fn export_list_csv(
    tree: &Tree,
    ids: &[NodeId],
    utc_offset: i64,
    path: &Path,
) -> Result<u64, String> {
    util::write_file(path, |file| write_list_csv(tree, ids, utc_offset, file))
        .map_err(|e| format!("Could not write \"{}\": {e}", path.display()))
}

/// Writes every change of a comparison as CSV (same dialect as the scan
/// export). Entries are listed folder by folder, largest change first;
/// folders that merely contain changes but kept their totals are left out.
/// Returns the number of rows.
pub fn write_diff_csv(diff: &Diff, out: &mut dyn Write) -> io::Result<u64> {
    use std::fmt::Write as _;
    let mut out = BufWriter::with_capacity(1 << 16, out);
    out.write_all(BOM)?;
    out.write_all(DIFF_CSV_HEADER.as_bytes())?;
    out.write_all(b"\r\n")?;
    let mut rows = 0u64;
    let mut line = String::with_capacity(512);
    let mut path = String::new();
    // (children, next position, length of the folder's path in `path`)
    let mut stack: Vec<(&[u32], usize, usize)> = Vec::new();
    if let Some(root) = diff.nodes.first() {
        stack.push((&root.children, 0, 0));
    }
    while let Some((kids, pos, path_len)) = stack.last_mut() {
        let Some(&index) = kids.get(*pos) else {
            stack.pop();
            continue;
        };
        *pos += 1;
        let Some(d) = diff.nodes.get(index as usize) else {
            continue;
        };
        path.truncate(*path_len);
        if !path.is_empty() && !path.ends_with('\\') {
            path.push('\\');
        }
        path.push_str(&d.name);
        if d.change != Change::Same {
            line.clear();
            csv_text(&mut line, &path);
            let _ = write!(
                line,
                ",{},{},{},{},{},{},{}\r\n",
                if d.is_dir { "Folder" } else { "File" },
                d.change.label(),
                d.old_size,
                d.new_size,
                d.delta(),
                d.old_files,
                d.new_files,
            );
            out.write_all(line.as_bytes())?;
            rows += 1;
        }
        if !d.children.is_empty() {
            stack.push((&d.children, 0, path.len()));
        }
    }
    out.flush()?;
    Ok(rows)
}

/// Writes the changes of a comparison to a CSV file (created or replaced).
pub fn export_diff_csv(diff: &Diff, path: &Path) -> Result<u64, String> {
    let fail = |e: io::Error| format!("Could not write \"{}\": {e}", path.display());
    util::write_file(path, |file| write_diff_csv(diff, file)).map_err(fail)
}

// --------------------------------------------------------------------- JSON

fn json_str(out: &mut dyn Write, s: &str) -> io::Result<()> {
    serde_json::to_writer(out, s).map_err(io::Error::from)
}

fn json_fields(
    tree: &Tree,
    id: NodeId,
    path: &str,
    out: &mut dyn Write,
    opts: &ExportOptions,
) -> io::Result<()> {
    let n = tree.node(id);
    out.write_all(b"{\"name\":")?;
    json_str(out, tree.name(id))?;
    out.write_all(b",\"path\":")?;
    json_str(out, path)?;
    write!(
        out,
        ",\"type\":\"{}\",\"size\":{},\"size_on_disk\":{},\"files\":{},\"folders\":{},\"modified\":",
        if n.is_dir() { "folder" } else { "file" },
        n.size,
        n.alloc,
        n.files,
        n.dirs
    )?;
    if n.mtime > 0 {
        json_str(out, &fmt_datetime(n.mtime, opts.utc_offset))?;
    } else {
        out.write_all(b"null")?;
    }
    if n.ext != 0 {
        out.write_all(b",\"extension\":")?;
        json_str(out, tree.ext_name(n.ext))?;
    }
    if n.owner != 0 {
        out.write_all(b",\"owner\":")?;
        json_str(out, tree.owner_name(n.owner))?;
    }
    let words = attribute_words(n);
    if !words.is_empty() {
        out.write_all(b",\"attributes\":[")?;
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            json_str(out, w)?;
        }
        out.write_all(b"]")?;
    }
    Ok(())
}

fn write_json(
    tree: &Tree,
    root: NodeId,
    out: &mut dyn Write,
    opts: &ExportOptions,
) -> io::Result<u64> {
    out.write_all(b"{\"generator\":\"SpaceForge\",\"version\":")?;
    json_str(out, env!("CARGO_PKG_VERSION"))?;
    out.write_all(b",\"created\":")?;
    json_str(out, &fmt_datetime(created(opts), opts.utc_offset))?;
    out.write_all(b",\"root\":")?;
    let tops = top_entries(tree, root);
    if tops.is_empty() {
        out.write_all(b"null}\n")?;
        return Ok(0);
    }
    // One flag per open object: has its "children" array been started?
    let mut open: Vec<bool> = Vec::new();
    let wrapped = tops.len() > 1;
    if wrapped {
        // Several scan roots: an unnamed entry of type "root" holds them.
        let n = tree.node(ROOT);
        write!(
            out,
            "{{\"name\":\"\",\"path\":\"\",\"type\":\"root\",\"size\":{},\"size_on_disk\":{},\"files\":{},\"folders\":{},\"modified\":null",
            n.size, n.alloc, n.files, n.dirs
        )?;
        open.push(false);
    }
    let (count, _) = traverse(tree, root, opts, u64::MAX, &mut |event| match event {
        Event::Enter { id, path, .. } => {
            if let Some(started) = open.last_mut() {
                if *started {
                    out.write_all(b",\n")?;
                } else {
                    out.write_all(b",\"children\":[\n")?;
                    *started = true;
                }
            }
            open.push(false);
            json_fields(tree, id, path, out, opts)
        }
        Event::Leave => {
            if open.pop() == Some(true) {
                out.write_all(b"]")?;
            }
            out.write_all(b"}")
        }
    })?;
    if wrapped {
        if open.pop() == Some(true) {
            out.write_all(b"]")?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"}\n")?;
    Ok(count)
}

fn created(opts: &ExportOptions) -> i64 {
    if opts.created > 0 {
        opts.created
    } else {
        util::now_unix()
    }
}

// --------------------------------------------------------------------- HTML

const HTML_STYLE: &str = r#"
:root{--bg:#f5f5fb;--surface:#fff;--text:#1c1a2e;--muted:#6a6782;--line:#e5e3f0;--stripe:#faf9fe;
--a1:#7b5cf0;--a2:#3b8df2;--track:#eceaf6;--tag:#efecfb;--tagtext:#5a45c4}
@media (prefers-color-scheme:dark){:root{--bg:#13121b;--surface:#1c1b28;--text:#eceaf6;--muted:#9a97b2;
--line:#2b2a3c;--stripe:#201f2d;--a1:#9a82ff;--a2:#5aa6ff;--track:#2a2939;--tag:#2c2a44;--tagtext:#b9acff}}
*{box-sizing:border-box}
html{-webkit-text-size-adjust:100%}
body{margin:0;background:var(--bg);color:var(--text);font:14px/1.5 "Segoe UI Variable Text","Segoe UI",system-ui,-apple-system,sans-serif}
.wrap{max-width:1180px;margin:0 auto;padding:0 24px}
.hero{background:linear-gradient(120deg,var(--a1),var(--a2));color:#fff;padding:36px 0 78px}
.eyebrow{margin:0;font-size:12px;letter-spacing:.14em;text-transform:uppercase;opacity:.85}
h1{margin:6px 0 4px;font-size:28px;line-height:1.25;font-weight:650;overflow-wrap:anywhere}
.date{margin:0;opacity:.9}
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(190px,1fr));gap:14px;margin-top:-48px}
.card{background:var(--surface);border:1px solid var(--line);border-radius:14px;padding:16px 18px;box-shadow:0 6px 22px rgba(40,30,90,.08)}
.card span{display:block;color:var(--muted);font-size:12px;letter-spacing:.06em;text-transform:uppercase}
.card b{display:block;font-size:24px;font-weight:650;margin-top:2px}
.card small{color:var(--muted)}
section{margin:34px 0}
h2{font-size:18px;font-weight:650;margin:0 0 4px}
h2::before{content:"";display:inline-block;width:10px;height:10px;border-radius:3px;margin-right:9px;background:linear-gradient(135deg,var(--a1),var(--a2))}
.hint{margin:0 0 12px;color:var(--muted)}
.panel{background:var(--surface);border:1px solid var(--line);border-radius:14px;overflow-x:auto}
table{border-collapse:collapse;width:100%}
th,td{padding:7px 14px;text-align:right;white-space:nowrap;border-bottom:1px solid var(--line)}
th{font-size:12px;font-weight:600;letter-spacing:.05em;text-transform:uppercase;color:var(--muted);background:var(--stripe)}
tr:last-child td{border-bottom:0}
tbody tr:hover td{background:var(--stripe)}
th.l,td.l{text-align:left}
td.n{text-align:left;white-space:normal;overflow-wrap:anywhere;min-width:260px}
td.n::before{content:"";display:inline-block;width:11px;height:9px;margin-right:8px;border-radius:2px;background:linear-gradient(135deg,var(--a1),var(--a2))}
tr.f td.n::before{width:8px;height:10px;margin-left:1px;margin-right:10px;background:none;border:1.5px solid var(--muted);border-radius:2px}
tr.top td{font-weight:600}
td.p{white-space:normal;overflow-wrap:anywhere;text-align:left;min-width:320px}
td.num{font-variant-numeric:tabular-nums}
.bar{display:inline-block;vertical-align:middle;width:110px;height:8px;border-radius:4px;background:var(--track);overflow:hidden;margin-right:8px}
.bar i{display:block;height:100%;border-radius:4px;background:linear-gradient(90deg,var(--a1),var(--a2))}
.pct{display:inline-block;min-width:52px;font-variant-numeric:tabular-nums;color:var(--muted)}
.tag{display:inline-block;margin-left:8px;padding:0 7px;border-radius:9px;background:var(--tag);color:var(--tagtext);font-size:11px;font-weight:600;white-space:nowrap}
.sw{display:inline-block;width:11px;height:11px;border-radius:3px;margin-right:8px;vertical-align:-1px}
.note{padding:10px 14px;color:var(--muted);text-align:left}
footer{margin:40px 0 30px;text-align:center;color:var(--muted);font-size:13px}
@media print{.hero{-webkit-print-color-adjust:exact;print-color-adjust:exact}.panel{overflow:visible}}
"#;

fn html_bar(out: &mut dyn Write, pct: f64) -> io::Result<()> {
    write!(
        out,
        "<span class=\"bar\"><i style=\"width:{pct:.1}%\"></i></span><span class=\"pct\">{pct:.1} %</span>"
    )
}

fn html_card(out: &mut dyn Write, title: &str, value: &str, detail: &str) -> io::Result<()> {
    write!(
        out,
        "<div class=\"card\"><span>{title}</span><b>{value}</b><small>{detail}</small></div>"
    )
}

fn write_html(
    tree: &Tree,
    root: NodeId,
    out: &mut dyn Write,
    opts: &ExportOptions,
) -> io::Result<u64> {
    let tops = top_entries(tree, root);
    // Totals and statistics describe the single entry, or all scan roots.
    let scope = if tops.len() == 1 { tops[0] } else { root };
    let total = if tree.is_live(scope) {
        *tree.node(scope)
    } else {
        *tree.node(ROOT)
    };
    let (title, total) = if tops.is_empty() {
        let mut empty = total;
        (empty.size, empty.alloc, empty.files, empty.dirs) = (0, 0, 0, 0);
        ("Nothing scanned".to_string(), empty)
    } else {
        let paths: Vec<String> = tops.iter().map(|&t| tree.path(t)).collect();
        (paths.join(", "), total)
    };
    let title = html_escape(&title);
    let date = fmt_datetime(created(opts), opts.utc_offset);

    write!(
        out,
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"generator\" content=\"SpaceForge {}\">\n\
         <title>Disk space report: {title}</title>\n<style>{HTML_STYLE}</style>\n</head>\n<body>\n",
        env!("CARGO_PKG_VERSION")
    )?;
    write!(
        out,
        "<header class=\"hero\"><div class=\"wrap\"><p class=\"eyebrow\">Disk space report</p>\
         <h1>{title}</h1><p class=\"date\">Created {date}</p></div></header>\n<main class=\"wrap\">\n<div class=\"cards\">"
    )?;
    html_card(
        out,
        "Size",
        &fmt_size(total.size),
        &format!("{} bytes", fmt_count(total.size)),
    )?;
    html_card(
        out,
        "Size on disk",
        &fmt_size(total.alloc),
        &format!("{} bytes", fmt_count(total.alloc)),
    )?;
    html_card(out, "Files", &fmt_count(total.files as u64), "&nbsp;")?;
    html_card(out, "Folders", &fmt_count(total.dirs as u64), "&nbsp;")?;
    out.write_all(b"</div>\n")?;

    // ---- the folder tree
    let what = if opts.include_files {
        "Folders and files"
    } else {
        "Folders"
    };
    let mut hint = match opts.max_depth {
        Some(0) => "the top level only".to_string(),
        Some(1) => "1 level deep".to_string(),
        Some(d) => format!("{d} levels deep"),
        None => "all levels".to_string(),
    };
    if opts.min_size > 0 {
        hint.push_str(&format!(
            ", entries of at least {}",
            fmt_size(opts.min_size)
        ));
    }
    write!(
        out,
        "<section><h2>{what}</h2><p class=\"hint\">Largest first, {hint}. The bar shows the share of the folder above.</p>\n\
         <div class=\"panel\"><table><thead><tr><th class=\"l\">Name</th><th class=\"l\">Share</th><th>Size</th>\
         <th>Size on disk</th><th>Files</th><th>Folders</th><th>Modified</th></tr></thead>\n<tbody>\n"
    )?;
    let (rows, cut) = traverse(tree, root, opts, HTML_MAX_ROWS, &mut |event| {
        let Event::Enter {
            id,
            depth,
            path,
            parent_size,
        } = event
        else {
            return Ok(());
        };
        let n = tree.node(id);
        let class = match (n.is_dir(), depth == 0) {
            (true, true) => "d top",
            (true, false) => "d",
            (false, _) => "f",
        };
        let shown = if depth == 0 { path } else { tree.name(id) };
        write!(
            out,
            "<tr class=\"{class}\"><td class=\"n\" style=\"padding-left:{}px\">{}",
            14 + depth.min(40) * 20,
            html_escape(shown)
        )?;
        for word in attribute_words(n) {
            write!(out, "<span class=\"tag\">{word}</span>")?;
        }
        out.write_all(b"</td><td class=\"l\">")?;
        html_bar(out, share(n.size, parent_size))?;
        if n.is_dir() {
            write!(
                out,
                "</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td>",
                fmt_size(n.size),
                fmt_size(n.alloc),
                fmt_count(n.files as u64),
                fmt_count(n.dirs as u64)
            )?;
        } else {
            write!(
                out,
                "</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td></td><td></td>",
                fmt_size(n.size),
                fmt_size(n.alloc)
            )?;
        }
        writeln!(
            out,
            "<td class=\"num\">{}</td></tr>",
            fmt_datetime(n.mtime, opts.utc_offset)
        )
    })?;
    out.write_all(b"</tbody></table>")?;
    if cut {
        write!(
            out,
            "<p class=\"note\">The list stops here after {} rows. Export fewer levels, folders only or a minimum size to see the rest.</p>",
            fmt_count(rows)
        )?;
    } else if rows == 0 {
        out.write_all(b"<p class=\"note\">There is nothing to list.</p>")?;
    }
    out.write_all(b"</div></section>\n")?;

    // ---- file types
    let types = if tops.is_empty() {
        Vec::new()
    } else {
        analysis::by_extension(tree, scope, false)
    };
    write!(
        out,
        "<section><h2>File types</h2><p class=\"hint\">The {} file types that take the most space ({} in total).</p>\n\
         <div class=\"panel\"><table><thead><tr><th class=\"l\">Type</th><th class=\"l\">Kind</th><th class=\"l\">Share</th>\
         <th>Size</th><th>Size on disk</th><th>Files</th></tr></thead>\n<tbody>\n",
        HTML_TOP_TYPES.min(types.len()),
        fmt_count(types.len() as u64)
    )?;
    for t in types.iter().take(HTML_TOP_TYPES) {
        let ext = tree.ext_name(t.ext);
        let category = tree.ext_category(t.ext);
        let [r, g, b] = filetypes::ext_rgb(ext, category);
        let name = if ext.is_empty() {
            "(no extension)".to_string()
        } else {
            format!(".{}", html_escape(ext))
        };
        write!(
            out,
            "<tr><td class=\"l\"><span class=\"sw\" style=\"background:#{r:02x}{g:02x}{b:02x}\"></span>{name}</td>\
             <td class=\"l\">{}</td><td class=\"l\">",
            category.label()
        )?;
        html_bar(out, share(t.size, total.size))?;
        writeln!(
            out,
            "</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            fmt_size(t.size),
            fmt_size(t.alloc),
            fmt_count(t.files)
        )?;
    }
    out.write_all(b"</tbody></table>")?;
    if types.is_empty() {
        out.write_all(b"<p class=\"note\">No files.</p>")?;
    }
    out.write_all(b"</div></section>\n")?;

    // ---- largest files
    let files = if tops.is_empty() {
        Vec::new()
    } else {
        analysis::largest_files(tree, scope, HTML_TOP_FILES, false)
    };
    write!(
        out,
        "<section><h2>Largest files</h2><p class=\"hint\">The {} largest files.</p>\n\
         <div class=\"panel\"><table><thead><tr><th>#</th><th class=\"l\">File</th><th>Size</th>\
         <th>Size on disk</th><th>Modified</th></tr></thead>\n<tbody>\n",
        files.len()
    )?;
    for (i, &id) in files.iter().enumerate() {
        let n = tree.node(id);
        writeln!(
            out,
            "<tr><td class=\"num\">{}</td><td class=\"p\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            i + 1,
            html_escape(&tree.path(id)),
            fmt_size(n.size),
            fmt_size(n.alloc),
            fmt_datetime(n.mtime, opts.utc_offset)
        )?;
    }
    out.write_all(b"</tbody></table>")?;
    if files.is_empty() {
        out.write_all(b"<p class=\"note\">No files.</p>")?;
    }
    out.write_all(
        b"</div></section>\n</main>\n<footer>Created with SpaceForge</footer>\n</body>\n</html>\n",
    )?;
    Ok(rows)
}

// ------------------------------------------------------------------- public

/// Writes `root` and what is below it to `out`. Returns the number of entries written.
pub fn write(
    tree: &Tree,
    root: NodeId,
    out: &mut dyn std::io::Write,
    opts: &ExportOptions,
) -> std::io::Result<u64> {
    let mut out = BufWriter::with_capacity(1 << 16, out);
    let count = match opts.format {
        Format::Csv => write_csv(tree, root, &mut out, opts)?,
        Format::Json => write_json(tree, root, &mut out, opts)?,
        Format::Html => write_html(tree, root, &mut out, opts)?,
    };
    out.flush()?;
    Ok(count)
}

/// Writes the export to a file (created or replaced).
pub fn export(tree: &Tree, root: NodeId, path: &Path, opts: &ExportOptions) -> Result<u64, String> {
    let fail = |e: io::Error| format!("Could not write \"{}\": {e}", path.display());
    util::write_file(path, |file| write(tree, root, file, opts)).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot;

    const T0: i64 = 951_782_400; // 2000-02-29 00:00 UTC

    /// A small scan with every awkward kind of name.
    fn sample() -> Tree {
        let mut t = Tree::new();
        let r = t.add_root("C:\\Data", 0);
        let big = t.add(r, "big.bin", 0, 400, 4096, T0 + 60);
        let sub = t.add(r, "Sub, dir", flags::DIR | flags::HIDDEN, 0, 0, 0);
        t.add(sub, "he said \"hi\".txt", 0, 300, 4096, T0 + 3600);
        t.add(r, "=cmd.txt", flags::COMPRESSED, 200, 4096, T0 + 7200);
        t.add(r, "line\nbreak.log", flags::SPARSE, 100, 0, 0);
        let alex = t.intern_owner("PC\\alex");
        t.set_owner(big, alex);
        t.aggregate();
        t
    }

    fn render(tree: &Tree, root: NodeId, opts: &ExportOptions) -> (String, u64) {
        let mut buf = Vec::new();
        let n = write(tree, root, &mut buf, opts).unwrap();
        (String::from_utf8(buf).unwrap(), n)
    }

    fn csv(tree: &Tree, root: NodeId, opts: &ExportOptions) -> (Vec<String>, u64) {
        let (text, n) = render(tree, root, opts);
        let body = text.strip_prefix('\u{feff}').expect("byte order mark");
        assert!(body.ends_with("\r\n"));
        let mut lines: Vec<String> = body.split("\r\n").map(str::to_string).collect();
        lines.pop();
        assert_eq!(lines.remove(0), CSV_HEADER);
        (lines, n)
    }

    #[test]
    fn csv_is_exact() {
        let t = sample();
        let opts = ExportOptions {
            utc_offset: 3600,
            ..Default::default()
        };
        let (text, n) = render(&t, ROOT, &opts);
        assert_eq!(n, 6);
        let expected = [
            "\u{feff}Path,Name,Type,Size (bytes),Size on disk (bytes),Percent of parent,Files,Folders,Modified,Extension,Owner,Attributes",
            "C:\\Data,C:\\Data,Folder,1000,12288,100.0,4,1,2000-02-29 03:00,,,",
            "C:\\Data\\big.bin,big.bin,File,400,4096,40.0,1,0,2000-02-29 01:01,bin,PC\\alex,",
            "\"C:\\Data\\Sub, dir\",\"Sub, dir\",Folder,300,4096,30.0,1,0,2000-02-29 02:00,,,hidden",
            "\"C:\\Data\\Sub, dir\\he said \"\"hi\"\".txt\",\"he said \"\"hi\"\".txt\",File,300,4096,100.0,1,0,2000-02-29 02:00,txt,,",
            "C:\\Data\\=cmd.txt,'=cmd.txt,File,200,4096,20.0,1,0,2000-02-29 03:00,txt,,compressed",
            "\"C:\\Data\\line\nbreak.log\",\"line\nbreak.log\",File,100,0,10.0,1,0,,log,,sparse",
            "",
        ]
        .join("\r\n");
        assert_eq!(text, expected);
        // The same through a file.
        let dir = std::env::temp_dir().join(format!("spaceforge-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("report.csv");
        let result = export(&t, ROOT, &file, &opts);
        let written = std::fs::read(&file);
        let missing = export(&t, ROOT, &dir.join("no such folder").join("x.csv"), &opts);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(result, Ok(6));
        assert_eq!(written.unwrap(), expected.as_bytes());
        assert!(missing.unwrap_err().contains("Could not write"));
    }

    #[test]
    fn csv_fields_are_quoted_and_defused() {
        let field = |s: &str| {
            let mut line = String::new();
            csv_text(&mut line, s);
            line
        };
        assert_eq!(field("plain.txt"), "plain.txt");
        assert_eq!(field(""), "");
        assert_eq!(field("a,b"), "\"a,b\"");
        assert_eq!(field("say \"x\""), "\"say \"\"x\"\"\"");
        assert_eq!(field("two\r\nlines"), "\"two\r\nlines\"");
        assert_eq!(field(" padded "), "\" padded \"");
        assert_eq!(field("=1+1"), "'=1+1");
        assert_eq!(field("+1"), "'+1");
        assert_eq!(field("-1"), "'-1");
        assert_eq!(field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(field("\tx"), "'\tx");
        assert_eq!(
            field("=HYPERLINK(\"u\",\"t\")"),
            "\"'=HYPERLINK(\"\"u\"\",\"\"t\"\")\""
        );
        assert_eq!(field("a=b"), "a=b");
        assert_eq!(field("ünï-code"), "ünï-code");
    }

    #[test]
    fn depth_size_and_folder_limits() {
        let mut t = Tree::new();
        let r = t.add_root("D:\\", 0);
        let a = t.add(r, "A", flags::DIR, 0, 0, 0);
        let b = t.add(a, "B", flags::DIR, 0, 0, 0);
        let c = t.add(b, "C", flags::DIR, 0, 0, 0);
        t.add(c, "deep.bin", 0, 5000, 8192, 1);
        t.add(b, "mid.bin", 0, 300, 4096, 1);
        t.add(a, "tiny.txt", 0, 20, 4096, 1);
        t.add(r, "top.txt", 0, 100, 4096, 1);
        t.add(r, "Empty", flags::DIR, 0, 0, 0);
        t.aggregate();
        let paths = |opts: ExportOptions, root: NodeId| -> Vec<String> {
            let (lines, n) = csv(&t, root, &opts);
            assert_eq!(n as usize, lines.len());
            lines
                .iter()
                .map(|l| l.split(',').next().unwrap().to_string())
                .collect()
        };
        let all = [
            "D:\\",
            "D:\\A",
            "D:\\A\\B",
            "D:\\A\\B\\C",
            "D:\\A\\B\\C\\deep.bin",
            "D:\\A\\B\\mid.bin",
            "D:\\A\\tiny.txt",
            "D:\\top.txt",
            "D:\\Empty",
        ];
        assert_eq!(paths(ExportOptions::default(), ROOT), all);
        // The scan root itself gives the same as the virtual root.
        assert_eq!(paths(ExportOptions::default(), t.roots()[0]), all);
        let depth = |d| ExportOptions {
            max_depth: Some(d),
            ..Default::default()
        };
        assert_eq!(paths(depth(0), ROOT), ["D:\\"]);
        assert_eq!(
            paths(depth(1), ROOT),
            ["D:\\", "D:\\A", "D:\\top.txt", "D:\\Empty"]
        );
        assert_eq!(
            paths(depth(2), ROOT),
            [
                "D:\\",
                "D:\\A",
                "D:\\A\\B",
                "D:\\A\\tiny.txt",
                "D:\\top.txt",
                "D:\\Empty"
            ]
        );
        assert_eq!(paths(depth(99), ROOT), all);
        // Depth counts from the export root, wherever that is.
        assert_eq!(
            paths(depth(1), b),
            ["D:\\A\\B", "D:\\A\\B\\C", "D:\\A\\B\\mid.bin"]
        );
        // A file as export root.
        assert_eq!(
            paths(ExportOptions::default(), t.children(c).next().unwrap()),
            ["D:\\A\\B\\C\\deep.bin"]
        );
        // Folders only.
        let folders = ExportOptions {
            include_files: false,
            ..Default::default()
        };
        assert_eq!(
            paths(folders.clone(), ROOT),
            ["D:\\", "D:\\A", "D:\\A\\B", "D:\\A\\B\\C", "D:\\Empty"]
        );
        assert_eq!(
            paths(
                ExportOptions {
                    max_depth: Some(1),
                    ..folders
                },
                ROOT
            ),
            ["D:\\", "D:\\A", "D:\\Empty"]
        );
        // Minimum size: small entries go, the root always stays.
        let min = |m| ExportOptions {
            min_size: m,
            ..Default::default()
        };
        assert_eq!(
            paths(min(100), ROOT),
            [
                "D:\\",
                "D:\\A",
                "D:\\A\\B",
                "D:\\A\\B\\C",
                "D:\\A\\B\\C\\deep.bin",
                "D:\\A\\B\\mid.bin",
                "D:\\top.txt"
            ]
        );
        assert_eq!(
            paths(min(301), ROOT),
            [
                "D:\\",
                "D:\\A",
                "D:\\A\\B",
                "D:\\A\\B\\C",
                "D:\\A\\B\\C\\deep.bin"
            ]
        );
        assert_eq!(paths(min(u64::MAX), ROOT), ["D:\\"]);
        assert_eq!(paths(min(u64::MAX), a), ["D:\\A"]);
        // Percent of parent, and the folder counts.
        let (lines, _) = csv(&t, ROOT, &ExportOptions::default());
        assert_eq!(
            lines[1],
            "D:\\A,A,Folder,5320,16384,98.2,3,2,1970-01-01 00:00,,,"
        );
        assert_eq!(lines[8], "D:\\Empty,Empty,Folder,0,0,0.0,0,0,,,,");
    }

    #[test]
    fn several_roots_removed_nodes_and_empty_trees() {
        let mut t = Tree::new();
        let small = t.add_root("E:\\Small", 0);
        t.add(small, "s.txt", 0, 10, 4096, 1);
        let large = t.add_root("\\\\nas\\share", 0);
        t.add(large, "l.bin", flags::OFFLINE | flags::SYSTEM, 990, 0, 1);
        let gone = t.add(large, "gone.bin", 0, 5000, 8192, 1);
        t.add(large, "twin.bin", flags::HARDLINK, 990, 0, 1);
        t.add(large, "Link", flags::DIR | flags::REPARSE, 0, 0, 0);
        t.add(large, "Locked", flags::DIR | flags::DENIED, 0, 0, 0);
        t.aggregate();
        t.remove(gone);
        let (lines, n) = csv(&t, ROOT, &ExportOptions::default());
        assert_eq!(n, 7);
        assert_eq!(
            lines,
            [
                "\\\\nas\\share,\\\\nas\\share,Folder,990,0,99.0,1,2,1970-01-01 00:00,,,",
                "\\\\nas\\share\\l.bin,l.bin,File,990,0,100.0,1,0,1970-01-01 00:00,bin,,system; offline",
                "\\\\nas\\share\\Link,Link,Folder,0,0,0.0,0,0,,,,link",
                "\\\\nas\\share\\Locked,Locked,Folder,0,0,0.0,0,0,,,,access denied",
                "\\\\nas\\share\\twin.bin,twin.bin,File,0,0,0.0,0,0,1970-01-01 00:00,bin,,hard link",
                "E:\\Small,E:\\Small,Folder,10,4096,1.0,1,0,1970-01-01 00:00,,,",
                "E:\\Small\\s.txt,s.txt,File,10,4096,100.0,1,0,1970-01-01 00:00,txt,,",
            ]
        );
        // With a depth of 0 the scan roots are the whole export.
        let (lines, _) = csv(
            &t,
            ROOT,
            &ExportOptions {
                max_depth: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(lines.len(), 2);
        // A removed node and an empty tree export nothing but the header.
        assert_eq!(csv(&t, gone, &ExportOptions::default()).1, 0);
        assert_eq!(csv(&Tree::new(), ROOT, &ExportOptions::default()).1, 0);
        for format in [Format::Json, Format::Html] {
            let opts = ExportOptions {
                format,
                ..Default::default()
            };
            assert_eq!(render(&Tree::new(), ROOT, &opts).1, 0);
            assert_eq!(render(&t, gone, &opts).1, 0);
        }
        let (text, _) = render(
            &Tree::new(),
            ROOT,
            &ExportOptions {
                format: Format::Json,
                ..Default::default()
            },
        );
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(v["root"].is_null());
    }

    /// Checks a parsed JSON entry against the tree, recursively. Returns the
    /// number of entries.
    fn check_json(t: &Tree, id: NodeId, v: &serde_json::Value, opts: &ExportOptions) -> u64 {
        let n = t.node(id);
        assert_eq!(v["name"], t.name(id));
        assert_eq!(v["path"], t.path(id));
        assert_eq!(v["type"], if n.is_dir() { "folder" } else { "file" });
        assert_eq!(v["size"], n.size);
        assert_eq!(v["size_on_disk"], n.alloc);
        assert_eq!(v["files"], n.files);
        assert_eq!(v["folders"], n.dirs);
        if n.mtime > 0 {
            assert_eq!(v["modified"], fmt_datetime(n.mtime, opts.utc_offset));
        } else {
            assert!(v["modified"].is_null());
        }
        if n.ext != 0 {
            assert_eq!(v["extension"], t.ext_name(n.ext));
        } else {
            assert!(v.get("extension").is_none());
        }
        if n.owner != 0 {
            assert_eq!(v["owner"], t.owner_name(n.owner));
        }
        let words: Vec<&str> = v
            .get("attributes")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().map(|w| w.as_str().unwrap()).collect())
            .unwrap_or_default();
        assert_eq!(words, attribute_words(n));
        let mut count = 1;
        let mut kids: Vec<NodeId> = t.children(id).collect();
        sort_largest_first(t, &mut kids);
        let listed = v
            .get("children")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        assert_eq!(listed.len(), kids.len(), "children of {}", t.path(id));
        for (kid, value) in kids.iter().zip(&listed) {
            count += check_json(t, *kid, value, opts);
        }
        count
    }

    #[test]
    fn json_round_trip() {
        let mut t = sample();
        let r = t.roots()[0];
        // Names that need escaping in JSON.
        t.add(r, "tab\there \\ \u{1} \u{7f} ünï 🚀.dat", 0, 1, 1, 5);
        t.add(r, "Empty folder", flags::DIR, 0, 0, 0);
        t.aggregate();
        let opts = ExportOptions {
            format: Format::Json,
            utc_offset: -5 * 3600,
            created: T0,
            ..Default::default()
        };
        let mut buf = Vec::new();
        let n = write(&t, ROOT, &mut buf, &opts).unwrap();
        let v: serde_json::Value = serde_json::from_reader(&buf[..]).unwrap();
        assert_eq!(v["generator"], "SpaceForge");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["created"], "2000-02-28 19:00");
        assert_eq!(v["root"]["path"], "C:\\Data");
        assert_eq!(check_json(&t, r, &v["root"], &opts), n);
        assert_eq!(n, 8);
        // Limits apply to JSON too.
        let limited = ExportOptions {
            max_depth: Some(1),
            include_files: false,
            ..opts.clone()
        };
        let (text, n) = render(&t, ROOT, &limited);
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(n, 3);
        let kids = v["root"]["children"].as_array().unwrap();
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0]["name"], "Sub, dir");
        assert!(kids[0].get("children").is_none());
        assert_eq!(kids[1]["name"], "Empty folder");

        // Several scan roots are wrapped in one unnamed entry.
        let mut other = Tree::new();
        let d = other.add_root("D:\\", 0);
        other.add(d, "x.iso", 0, 9000, 12_288, 77);
        other.aggregate();
        t.graft(ROOT, &other);
        let (text, n) = render(&t, ROOT, &opts);
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["root"]["type"], "root");
        assert_eq!(v["root"]["name"], "");
        assert_eq!(v["root"]["size"], t.node(ROOT).size);
        assert_eq!(v["root"]["files"], t.node(ROOT).files);
        let roots = v["root"]["children"].as_array().unwrap();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0]["path"], "D:\\");
        assert_eq!(roots[1]["path"], "C:\\Data");
        let mut total = 0;
        for (value, id) in roots.iter().zip([t.roots()[1], t.roots()[0]]) {
            total += check_json(&t, id, value, &opts);
        }
        assert_eq!(total, n);
        assert_eq!(n, 10);
    }

    #[test]
    fn html_is_self_contained_and_escaped() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\Web <root> & \"more\"", 0);
        let nasty = t.add(r, "<script>alert('x')</script>.JS", 0, 700, 4096, T0);
        t.add(r, "a&b <b>bold</b>.txt", flags::HIDDEN, 200, 4096, T0);
        let sub = t.add(r, "Sub<i>dir", flags::DIR, 0, 0, 0);
        t.add(sub, "photo.<img src=x onerror=1>", 0, 100, 4096, T0);
        let owner = t.intern_owner("<owner>");
        t.set_owner(nasty, owner);
        t.aggregate();
        let opts = ExportOptions {
            format: Format::Html,
            created: T0 + 86_400,
            ..Default::default()
        };
        let (html, n) = render(&t, ROOT, &opts);
        assert_eq!(n, 5);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.trim_end().ends_with("</html>"));
        let lower = html.to_lowercase();
        // Nothing from the scan gets through as markup.
        assert!(!lower.contains("<script"));
        assert!(!lower.contains("<img"));
        assert!(!lower.contains("<b>bold"));
        assert!(!lower.contains("<i>dir"));
        assert!(!lower.contains("<root>"));
        assert!(html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;.JS"));
        assert!(html.contains("a&amp;b &lt;b&gt;bold&lt;/b&gt;.txt"));
        assert!(html.contains("Sub&lt;i&gt;dir"));
        assert!(html.contains("photo.&lt;img src=x onerror=1&gt;"));
        assert!(html.contains("<h1>C:\\Web &lt;root&gt; &amp; &quot;more&quot;</h1>"));
        assert!(html.contains(
            "<title>Disk space report: C:\\Web &lt;root&gt; &amp; &quot;more&quot;</title>"
        ));
        // No external resources and no scripts.
        for needle in [
            "http://",
            "https://",
            "src=\"",
            "<link",
            "@import",
            "url(",
            "javascript:",
        ] {
            assert!(!lower.contains(needle), "{needle}");
        }
        // The promised parts.
        assert!(html.contains("prefers-color-scheme:dark"));
        assert!(html.contains("Created 2000-03-01 00:00"));
        assert!(html.contains("<b>1000 B</b>"));
        assert!(html.contains("<small>12,288 bytes</small>"));
        assert!(html.contains("<h2>Folders and files</h2>"));
        assert!(html.contains("<h2>File types</h2>"));
        assert!(html.contains("<h2>Largest files</h2>"));
        assert!(html.contains("<span class=\"tag\">hidden</span>"));
        assert!(html.contains("width:70.0%"));
        assert!(html.contains(">.js</td>"));
        assert!(html.contains("(no extension)") || html.contains(".txt"));
        assert!(html.contains("<footer>Created with SpaceForge</footer>"));
        // Tags are balanced.
        for tag in [
            "table", "tbody", "thead", "section", "tr", "td", "div", "span",
        ] {
            let opened = html.matches(&format!("<{tag}>")).count()
                + html.matches(&format!("<{tag} ")).count();
            let closed = html.matches(&format!("</{tag}>")).count();
            assert_eq!(opened, closed, "<{tag}>");
        }
        // Rows follow the options.
        let folders = ExportOptions {
            include_files: false,
            max_depth: Some(1),
            ..opts.clone()
        };
        let (html, n) = render(&t, ROOT, &folders);
        assert_eq!(n, 2);
        assert!(html.contains("<h2>Folders</h2>"));
        assert!(html.contains("1 level deep"));
        // The largest files list is still complete.
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn html_lists_stop_at_their_limits() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        for i in 0..(HTML_MAX_ROWS + 500) {
            let ext = i % 40;
            t.add(r, &format!("f{i}.x{ext}"), 0, 1000 + i, 4096, 1);
        }
        t.aggregate();
        let opts = ExportOptions {
            format: Format::Html,
            ..Default::default()
        };
        let (html, n) = render(&t, ROOT, &opts);
        assert_eq!(n, HTML_MAX_ROWS);
        assert!(html.contains("The list stops here after 50,000 rows."));
        assert_eq!(html.matches("<span class=\"sw\"").count(), HTML_TOP_TYPES);
        assert!(html.contains("The 25 file types that take the most space (40 in total)."));
        assert_eq!(html.matches("<td class=\"p\">").count(), HTML_TOP_FILES);
        // CSV has no limit.
        let (lines, n) = csv(&t, ROOT, &ExportOptions::default());
        assert_eq!(n, HTML_MAX_ROWS + 501);
        assert_eq!(lines.len() as u64, n);
        // Largest first.
        assert!(lines[1].starts_with(&format!("C:\\f{}.", HTML_MAX_ROWS + 499)));
    }

    #[test]
    fn formats_by_name() {
        assert_eq!(Format::from_path(Path::new("a.CSV")), Some(Format::Csv));
        assert_eq!(Format::from_path(Path::new("x\\a.htm")), Some(Format::Html));
        assert_eq!(Format::from_path(Path::new("a.json")), Some(Format::Json));
        assert_eq!(Format::from_path(Path::new("a.txt")), None);
        assert_eq!(Format::from_path(Path::new("csv")), None);
        assert_eq!(Format::from_name(" HTML "), Some(Format::Html));
        assert_eq!(Format::from_name("xml"), None);
        for f in [Format::Csv, Format::Html, Format::Json] {
            assert_eq!(Format::from_name(f.extension()), Some(f));
            assert!(!f.label().is_empty());
        }
    }

    #[test]
    fn changes_are_written_as_csv() {
        let mut old = Tree::new();
        let r = old.add_root("C:\\", 0);
        let a = old.add(r, "Apps, etc", flags::DIR, 0, 0, 0);
        old.add(a, "one.bin", 0, 100, 4096, 1);
        old.add(a, "two.bin", 0, 500, 4096, 1);
        old.add(a, "swap-a.bin", 0, 50, 4096, 1);
        old.add(r, "=gone.txt", 0, 30, 4096, 1);
        old.aggregate();
        let mut new = Tree::new();
        let r = new.add_root("C:\\", 0);
        let a = new.add(r, "Apps, etc", flags::DIR, 0, 0, 0);
        new.add(a, "one.bin", 0, 900, 4096, 1);
        new.add(a, "two.bin", 0, 400, 4096, 1);
        new.add(a, "swap-b.bin", 0, 50, 4096, 1);
        let fresh = new.add(r, "Fresh", flags::DIR, 0, 0, 0);
        new.add(fresh, "f.dat", 0, 60, 4096, 1);
        new.aggregate();
        let diff = snapshot::compare(&old, &new);
        let mut buf = Vec::new();
        let rows = write_diff_csv(&diff, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        let expected = [
            "\u{feff}Path,Type,Change,Old size,New size,Difference,Old files,New files",
            "C:\\,Folder,Grew,680,1410,730,4,4",
            "\"C:\\Apps, etc\",Folder,Grew,650,1350,700,3,3",
            "\"C:\\Apps, etc\\one.bin\",File,Grew,100,900,800,1,1",
            "\"C:\\Apps, etc\\two.bin\",File,Shrank,500,400,-100,1,1",
            "\"C:\\Apps, etc\\swap-a.bin\",File,Removed,50,0,-50,1,0",
            "\"C:\\Apps, etc\\swap-b.bin\",File,Added,0,50,50,0,1",
            "C:\\Fresh,Folder,Added,0,60,60,0,1",
            "C:\\=gone.txt,File,Removed,30,0,-30,1,0",
            "",
        ]
        .join("\r\n");
        assert_eq!(text, expected);
        assert_eq!(rows, 8);
        // Nothing changed: just the header.
        let same = snapshot::compare(&old, &old);
        let mut buf = Vec::new();
        assert_eq!(write_diff_csv(&same, &mut buf).unwrap(), 0);
        assert_eq!(buf.len(), 3 + DIFF_CSV_HEADER.len() + 2);
        assert_eq!(
            write_diff_csv(&Diff::default(), &mut Vec::new()).unwrap(),
            0
        );
    }

    #[test]
    fn a_million_files_export_quickly() {
        let t = crate::analysis::tests::big_tree();
        for format in [Format::Csv, Format::Json, Format::Html] {
            let opts = ExportOptions {
                format,
                ..Default::default()
            };
            let start = std::time::Instant::now();
            let mut sink = Counter(0);
            let n = write(&t, ROOT, &mut sink, &opts).unwrap();
            let took = start.elapsed();
            println!(
                "export 1M: {} {n} entries, {} bytes in {took:?}",
                format.label(),
                sink.0
            );
            if format == Format::Html {
                assert_eq!(n, HTML_MAX_ROWS);
            } else {
                assert_eq!(n as usize, t.len() - 1);
            }
            assert!(took < std::time::Duration::from_secs(30));
        }
    }

    /// Counts the bytes instead of keeping them.
    struct Counter(u64);

    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 += buf.len() as u64;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_list_is_written_in_its_order_without_what_is_gone() {
        let mut t = Tree::new();
        let r = t.add_root("D:\\", 0);
        let a = t.add(r, "=evil, name.txt", 0, 10, 4096, T0);
        let b = t.add(r, "sub", flags::DIR, 0, 0, T0);
        let gone = t.add(r, "gone.txt", 0, 1, 1, T0);
        t.add(b, "x.bin", 0, 7, 8, T0);
        t.aggregate();
        t.remove(gone);
        let mut out = Vec::new();
        assert_eq!(write_list_csv(&t, &[b, gone, a], 0, &mut out).unwrap(), 2);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
        assert_eq!(lines[0], LIST_CSV_HEADER);
        assert!(lines[1].starts_with("D:\\sub,sub,"), "{}", lines[1]);
        assert!(lines[1].contains(",7,8,1,"), "{}", lines[1]);
        assert!(lines[2].contains("name.txt") && lines[2].contains(",10,4096,1,"));
        assert!(!lines[2].contains(",=evil"), "{}", lines[2]);
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn a_failed_export_leaves_the_old_file_alone() {
        let dir = std::env::temp_dir().join(format!("spaceforge-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.csv");
        std::fs::write(&path, "old").unwrap();
        let full = util::write_file(&path, |f| {
            f.write_all(b"half")?;
            Err::<(), _>(io::Error::other("disk full"))
        });
        assert!(full.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
