//! An invented scan for `--demo` and the screenshots.

use super::places::Base;
use super::rules::{rule, Take};
use super::scan::{Block, Found, Node, Report, Root, NO_PARENT};
use super::{Outcome, Reason, RuleOutcome, Skip};

const KB: u64 = 1 << 10;
const MB: u64 = 1 << 20;

/// Rule, folder, the largest files by name and MB, further files, their size in KB.
type Line = (
    &'static str,
    &'static str,
    &'static [(&'static str, u64)],
    u32,
    u64,
);

const LINES: &[Line] = &[
    (
        "user-temp",
        "C:\\Users\\Alex\\AppData\\Local\\Temp",
        &[
            ("studio-setup\\package.cab", 412),
            ("studio-setup\\setup.exe", 96),
            ("render-7f21.tmp", 188),
            ("update-cache.zip", 74),
        ],
        1840,
        310,
    ),
    (
        "user-crash-reports",
        "C:\\Users\\Alex\\AppData\\Local\\CrashDumps",
        &[("photoviewer.exe.8812.dmp", 143), ("game.exe.4120.dmp", 97)],
        0,
        0,
    ),
    ("recycle-bin", "", &[], 37, 68_000),
    (
        "chrome",
        "C:\\Users\\Alex\\AppData\\Local\\Google\\Chrome\\User Data\\Default\\Cache",
        &[("Cache_Data\\data_3", 64), ("Cache_Data\\f_0012a4", 21)],
        9120,
        92,
    ),
    (
        "edge",
        "C:\\Users\\Alex\\AppData\\Local\\Microsoft\\Edge\\User Data\\Default\\Cache",
        &[("Cache_Data\\data_3", 32)],
        2210,
        104,
    ),
    (
        "firefox",
        "C:\\Users\\Alex\\AppData\\Local\\Mozilla\\Firefox\\Profiles\\k3x9.default\\cache2",
        &[("entries\\5D41402ABC4B2A76B9719D91", 18)],
        3105,
        120,
    ),
    (
        "discord",
        "C:\\Users\\Alex\\AppData\\Roaming\\discord\\Cache",
        &[("Cache_Data\\data_2", 48)],
        1290,
        180,
    ),
    (
        "steam",
        "C:\\Users\\Alex\\AppData\\Local\\Steam\\htmlcache\\Cache",
        &[("Cache_Data\\data_3", 36)],
        610,
        150,
    ),
    (
        "vscode",
        "C:\\Users\\Alex\\AppData\\Roaming\\Code\\CachedData",
        &[("9f3c\\workbench.code", 11)],
        420,
        260,
    ),
    (
        "thumbnails",
        "C:\\Users\\Alex\\AppData\\Local\\Microsoft\\Windows\\Explorer",
        &[("thumbcache_256.db", 86), ("thumbcache_1280.db", 41)],
        9,
        1024,
    ),
    (
        "shader-cache",
        "C:\\Users\\Alex\\AppData\\Local\\D3DSCache",
        &[("e8a1\\4b7c.val", 128), ("77d0\\91fe.val", 64)],
        214,
        3900,
    ),
    (
        "npm",
        "C:\\Users\\Alex\\AppData\\Local\\npm-cache\\_cacache",
        &[("content-v2\\sha512\\aa\\19\\c0de", 44)],
        8800,
        96,
    ),
    ("windows-temp", "C:\\Windows\\Temp", &[], 0, 0),
    (
        "update-downloads",
        "C:\\Windows\\SoftwareDistribution\\Download",
        &[("3ab81c\\update.cab", 734)],
        62,
        5200,
    ),
    ("windows-old", "C:\\Windows.old", &[], 0, 0),
];

pub fn report() -> Report {
    let mut report = Report::default();
    for (id, path, big, more, each) in LINES {
        let Some(rule) = rule(id) else { continue };
        let mut nodes = Vec::new();
        let mut push = |name: String, size: u64| {
            let i = nodes.len() as u32;
            nodes.push(Node {
                name: name.encode_utf16().collect(),
                parent: NO_PARENT,
                end: i + 1,
                dir: false,
                keep: false,
                size,
                alloc: size,
                written: 0,
                id: i as u64,
            });
        };
        for (name, mb) in *big {
            push(name.to_string(), mb * MB);
        }
        for i in 0..*more {
            // Uneven, but the same in every run.
            let wobble = 40 + (i as u64 * 7919) % 121;
            push(
                format!("f_{:06x}", i as u64 * 4099 % 0xff_ffff),
                each * KB * wobble / 100,
            );
        }
        let bytes = nodes.iter().map(|n| n.alloc).sum();
        report.found.push(Found {
            rule,
            files: nodes.len() as u64,
            folders: 0,
            bytes,
            roots: if path.is_empty() || nodes.is_empty() {
                Vec::new()
            } else {
                vec![Root {
                    base: Base::Local,
                    names: Vec::new(),
                    path: path.to_string(),
                    take: Take::Contents,
                    only: None,
                    nodes,
                }]
            },
            locks: Vec::new(),
            block: (*id == "edge").then(|| Block::Running("Microsoft Edge".into())),
            skipped: if *id == "user-temp" {
                vec![Skip {
                    reason: Reason::Young,
                    count: 63,
                    bytes: 0,
                }]
            } else {
                Vec::new()
            },
            unseen: rule.admin && *id != "update-downloads",
        });
    }
    report
}

/// As if these rules had been cleaned.
pub fn outcome(report: &Report, ids: &[&str]) -> Outcome {
    let rules = report
        .found
        .iter()
        .filter(|f| ids.contains(&f.rule.id))
        .map(|f| {
            let mut r = RuleOutcome {
                id: f.rule.id.to_string(),
                freed: f.bytes,
                files: f.files,
                ..Default::default()
            };
            if f.rule.id == "user-temp" {
                let size = 188 * MB;
                r.freed -= size;
                r.files -= 1;
                r.skipped.push(Skip {
                    reason: Reason::InUse,
                    count: 1,
                    bytes: size,
                });
                r.samples.push((
                    Reason::InUse,
                    "C:\\Users\\Alex\\AppData\\Local\\Temp\\render-7f21.tmp".into(),
                ));
            }
            r
        })
        .collect();
    Outcome {
        rules,
        stopped: false,
    }
}
