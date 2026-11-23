//! Invented data for `--demo` and the screenshots: nothing here is read from
//! this PC, and every name is made up.

use crate::drives::{Drive, DriveKind};
use crate::tree::{flags, NodeId, Tree};

const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;
const KB: u64 = 1 << 10;
const DAY: i64 = 86_400;

/// Small deterministic generator (xorshift), so every run draws the same picture.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
    /// A generator that depends only on `text`, so a folder gets the same
    /// contents no matter what was generated before it.
    fn seeded(text: &str, salt: u64) -> Rng {
        let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64 ^ salt, |a, b| {
            (a ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        });
        // Scramble well: neighbouring seeds must not give neighbouring sequences.
        let mut z = h.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Rng((z ^ (z >> 31)) | 1)
    }
}

const WORDS: [&str; 48] = [
    "harbor", "meadow", "copper", "lantern", "atlas", "river", "ember", "quartz", "maple",
    "signal", "orbit", "canvas", "pebble", "summit", "willow", "anchor", "breeze", "cobalt",
    "delta", "falcon", "garnet", "horizon", "indigo", "juniper", "kestrel", "linen", "mosaic",
    "nectar", "onyx", "prairie", "quill", "raven", "saffron", "tundra", "umber", "velvet",
    "walnut", "zephyr", "alpine", "birch", "cedar", "dune", "echo", "fjord", "glacier", "heron",
    "iris", "jade",
];

pub fn drives() -> Vec<Drive> {
    vec![
        Drive {
            root: "C:\\".into(),
            label: "System".into(),
            fs: "NTFS".into(),
            kind: DriveKind::Fixed,
            total: 476 * GB,
            free: 71 * GB + 300 * MB,
            cluster_size: 4096,
        },
        Drive {
            root: "D:\\".into(),
            label: "Media".into(),
            fs: "NTFS".into(),
            kind: DriveKind::Fixed,
            total: 1863 * GB,
            free: 1012 * GB,
            cluster_size: 4096,
        },
        Drive {
            root: "E:\\".into(),
            label: "Travel stick".into(),
            fs: "exFAT".into(),
            kind: DriveKind::Removable,
            total: 58 * GB + 600 * MB,
            free: 21 * GB + 200 * MB,
            cluster_size: 131_072,
        },
    ]
}

struct Gen<'a> {
    tree: &'a mut Tree,
    rng: Rng,
    now: i64,
    owner: u16,
}

impl Gen<'_> {
    fn dir(&mut self, parent: NodeId, name: &str) -> NodeId {
        let id = self.tree.add(parent, name, flags::DIR, 0, 0, 0);
        self.tree.set_owner(id, self.owner);
        id
    }

    fn file(&mut self, parent: NodeId, name: &str, size: u64, age_days: i64) -> NodeId {
        let alloc = size.div_ceil(4096) * 4096;
        let mtime = self.now - age_days * DAY - self.rng.below(DAY as u64) as i64;
        let id = self.tree.add(parent, name, 0, size, alloc, mtime);
        self.tree.set_owner(id, self.owner);
        id
    }

    /// `count` files with invented names whose sizes add up to about `total`.
    fn fill(&mut self, parent: NodeId, count: usize, total: u64, exts: &[&str], age: (i64, i64)) {
        let folder = self.tree.name(parent).to_string();
        self.rng = Rng::seeded(&folder, count as u64 ^ total);
        // Uneven shares: a few big files and many small ones.
        let shares: Vec<f64> = (0..count)
            .map(|_| {
                let u = self.rng.unit();
                (u * u * u) + 0.02
            })
            .collect();
        let sum: f64 = shares.iter().sum();
        for (i, share) in shares.iter().enumerate() {
            let ext = self.rng.pick(exts);
            let (a, b) = (self.rng.pick(&WORDS), self.rng.pick(&WORDS));
            let name = match self.rng.below(3) {
                0 => format!("{a}-{b}.{ext}"),
                1 => format!("{a}_{:03}.{ext}", i + 1),
                _ => format!("{a} {b} {}.{ext}", 2 + self.rng.below(7)),
            };
            let size = (total as f64 * share / sum) as u64 + 1;
            let days = age.0 + self.rng.below((age.1 - age.0).max(1) as u64) as i64;
            self.file(parent, &name, size, days);
        }
    }

    /// A folder with `subs` invented subfolders, each filled.
    #[allow(clippy::too_many_arguments)]
    fn bulk(
        &mut self,
        parent: NodeId,
        name: &str,
        subs: usize,
        files_each: usize,
        total: u64,
        exts: &[&str],
        age: (i64, i64),
    ) -> NodeId {
        let d = self.dir(parent, name);
        self.rng = Rng::seeded(name, total);
        let mut weights: Vec<f64> = (0..subs).map(|_| self.rng.unit() + 0.15).collect();
        let sum: f64 = weights.iter().sum();
        weights.iter_mut().for_each(|w| *w /= sum);
        for (i, w) in weights.iter().enumerate() {
            let (a, b) = (self.rng.pick(&WORDS), self.rng.pick(&WORDS));
            let sub_name = format!("{a}-{b}-{}", i + 1);
            let sub = self.dir(d, &sub_name);
            let n = files_each / 2 + self.rng.below(files_each as u64) as usize;
            let after = self.rng.next();
            self.fill(sub, n.max(1), (total as f64 * w) as u64, exts, age);
            self.rng = Rng(after | 1);
        }
        d
    }
}

/// The invented scan: a system drive and a media drive. `now` is Unix
/// seconds; `older` produces the slightly different scan "from last month"
/// that the comparison view is shown with.
pub fn tree(now: i64, older: bool) -> Tree {
    let mut tree = Tree::with_capacity(40_000);
    let alex = tree.intern_owner("DESKTOP-DEMO\\Alex");
    let system = tree.intern_owner("NT AUTHORITY\\SYSTEM");
    let admins = tree.intern_owner("BUILTIN\\Administrators");
    let sam = tree.intern_owner("DESKTOP-DEMO\\Sam");
    let mut g = Gen {
        tree: &mut tree,
        rng: Rng(0x5eed_f04c_e5ba_d9e1),
        now,
        owner: system,
    };

    // ------------------------------------------------------------------ C:
    let c = g.tree.add_root("C:\\", 0);
    g.owner = system;
    g.file(c, "pagefile.sys", 12 * GB, 1);
    g.file(c, "hiberfil.sys", 6 * GB + 400 * MB, 2);
    g.file(c, "swapfile.sys", 256 * MB, 1);
    let svi = g.dir(c, "System Volume Information");
    g.tree
        .set_flag(svi, flags::DENIED | flags::HIDDEN | flags::SYSTEM);
    let link = g.tree.add(
        c,
        "Documents and Settings",
        flags::DIR | flags::REPARSE | flags::HIDDEN,
        0,
        0,
        now - 400 * DAY,
    );
    g.tree.set_owner(link, system);

    let win = g.dir(c, "Windows");
    g.bulk(
        win,
        "System32",
        14,
        160,
        7 * GB,
        &["dll", "exe", "sys", "mui", "dat"],
        (20, 900),
    );
    g.bulk(
        win,
        "WinSxS",
        18,
        120,
        9 * GB,
        &["dll", "manifest", "cat", "mum", "exe"],
        (30, 1200),
    );
    g.bulk(
        win,
        "Installer",
        4,
        30,
        3 * GB + 500 * MB,
        &["msi", "msp"],
        (60, 1500),
    );
    g.bulk(
        win,
        "SoftwareDistribution",
        3,
        40,
        2 * GB,
        &["cab", "esd", "log"],
        (1, 45),
    );
    let fonts = g.dir(win, "Fonts");
    g.fill(fonts, 180, 420 * MB, &["ttf", "otf", "ttc"], (200, 2000));
    let logs = g.dir(win, "Logs");
    g.fill(logs, 90, 900 * MB, &["log", "etl", "evtx"], (0, 120));
    // A hard link: the second name of a file that is already counted.
    let sx = g.dir(win, "Boot");
    g.file(sx, "bootmgr.efi", 2 * MB, 300);
    let hl = g.tree.add(
        sx,
        "bootmgr-backup.efi",
        flags::HARDLINK,
        0,
        0,
        now - 300 * DAY,
    );
    g.tree.set_owner(hl, system);

    g.owner = admins;
    let pf = g.dir(c, "Program Files");
    g.bulk(
        pf,
        "Photo Studio",
        6,
        60,
        4 * GB + 300 * MB,
        &["dll", "exe", "dat", "pak"],
        (40, 700),
    );
    g.bulk(
        pf,
        "Code Editor",
        8,
        140,
        GB + 600 * MB,
        &["js", "json", "node", "dll", "exe"],
        (5, 200),
    );
    g.bulk(
        pf,
        "3D Modeler",
        5,
        50,
        6 * GB,
        &["dll", "exe", "pak", "bin"],
        (90, 800),
    );
    g.bulk(
        pf,
        "Office Suite",
        7,
        80,
        3 * GB + 200 * MB,
        &["dll", "exe", "msi", "ttf"],
        (30, 600),
    );
    g.bulk(
        pf,
        "Media Player",
        3,
        40,
        380 * MB,
        &["dll", "exe"],
        (100, 900),
    );
    let games = g.dir(c, "Games");
    g.bulk(
        games,
        "Starfall Odyssey",
        6,
        40,
        52 * GB,
        &["pak", "bundle", "bin"],
        (20, 300),
    );
    g.bulk(
        games,
        "Turbo Circuit",
        5,
        30,
        27 * GB,
        &["pak", "assets", "wad"],
        (150, 500),
    );
    if !older {
        g.bulk(
            games,
            "Castle Builder",
            4,
            30,
            14 * GB,
            &["pak", "bundle"],
            (2, 25),
        );
    }

    let pd = g.dir(c, "ProgramData");
    g.bulk(
        pd,
        "Package Cache",
        6,
        20,
        5 * GB,
        &["msi", "exe", "cab"],
        (40, 1000),
    );
    g.bulk(pd, "Docker", 2, 6, 18 * GB, &["vhdx"], (1, 30));

    g.owner = alex;
    let users = g.dir(c, "Users");
    let u = g.dir(users, "Alex");
    let docs = g.dir(u, "Documents");
    g.bulk(
        docs,
        "Work",
        9,
        60,
        3 * GB,
        &["docx", "xlsx", "pdf", "pptx"],
        (3, 1400),
    );
    g.bulk(
        docs,
        "Taxes",
        6,
        25,
        600 * MB,
        &["pdf", "xlsx"],
        (100, 2500),
    );
    g.fill(docs, 40, 300 * MB, &["pdf", "docx", "txt"], (1, 900));
    // Names in Kurdish and Arabic: drawn joined up and right to left.
    let ku = g.dir(docs, "بەڵگەنامەکان");
    g.file(ku, "ڕاپۆرتی ساڵانە 2025.pdf", 2 * GB + 300 * MB, 40);
    g.file(ku, "وێنەکانی نەورۆز.zip", GB + 700 * MB, 250);
    g.file(ku, "گۆرانی کوردی.mp3", 480 * MB, 600);
    g.file(ku, "تقرير المشروع النهائي.docx", 260 * MB, 12);
    let pics = g.dir(u, "Pictures");
    g.bulk(
        pics,
        "Camera Roll",
        12,
        220,
        38 * GB,
        &["jpg", "jpg", "heic", "png", "dng"],
        (5, 2200),
    );
    g.bulk(
        pics,
        "Edits",
        5,
        30,
        12 * GB,
        &["psd", "tif", "png"],
        (30, 700),
    );
    let vids = g.dir(u, "Videos");
    g.bulk(vids, "Family", 6, 14, 24 * GB, &["mp4", "mov"], (20, 1800));
    g.bulk(
        vids,
        "Screen recordings",
        3,
        20,
        17 * GB,
        &["mkv", "mp4"],
        (1, 200),
    );
    let music = g.dir(u, "Music");
    g.bulk(
        music,
        "Albums",
        24,
        14,
        21 * GB,
        &["flac", "mp3", "m4a"],
        (200, 3000),
    );
    let dl = g.dir(u, "Downloads");
    g.fill(
        dl,
        70,
        24 * GB,
        &["zip", "exe", "iso", "msi", "pdf", "7z", "mp4"],
        (0, 500),
    );
    g.file(dl, "linux-desktop-live.iso", 5 * GB + 800 * MB, 210);
    g.file(dl, "old-phone-backup.zip", 9 * GB + 300 * MB, 760);
    if !older {
        g.file(dl, "conference-recordings.zip", 7 * GB + 100 * MB, 6);
    }
    let app = g.dir(u, "AppData");
    g.tree.set_flag(app, flags::HIDDEN);
    let local = g.dir(app, "Local");
    let browser = g.bulk(
        local,
        "Browser",
        6,
        150,
        5 * GB + 300 * MB,
        &["dat", "db", "ldb", "log", "bin"],
        (0, 60),
    );
    // What the Cleanup page finds: caches and crash dumps.
    g.bulk(
        browser,
        "Cache",
        2,
        60,
        2 * GB + 400 * MB,
        &["bin", "dat"],
        (0, 30),
    );
    g.bulk(browser, "Code Cache", 2, 40, 620 * MB, &["bin"], (0, 45));
    let dumps = g.dir(local, "CrashDumps");
    g.file(dumps, "photo-studio.exe.8812.dmp", 940 * MB, 18);
    g.file(dumps, "render-engine.exe.3120.dmp", 410 * MB, 71);
    g.bulk(
        local,
        "Temp",
        8,
        90,
        if older { 2 * GB } else { 11 * GB },
        &["tmp", "log", "dmp", "etl"],
        (0, 90),
    );
    g.bulk(
        local,
        "Packages",
        10,
        60,
        6 * GB,
        &["dat", "db", "json", "png"],
        (1, 400),
    );
    let roam = g.dir(app, "Roaming");
    g.bulk(
        roam,
        "Chat",
        4,
        120,
        3 * GB + 400 * MB,
        &["db", "jpg", "mp4", "ldb"],
        (0, 300),
    );
    let src = g.dir(u, "source");
    g.bulk(
        src,
        "webshop",
        14,
        260,
        2 * GB + 700 * MB,
        &["js", "ts", "json", "map", "css", "html"],
        (0, 400),
    );
    g.bulk(
        src,
        "render-engine",
        10,
        160,
        9 * GB,
        &["rs", "rlib", "rmeta", "o", "pdb", "exe"],
        (0, 150),
    );
    // A compressed folder: on disk it takes less than its logical size.
    let arch = g.dir(u, "Archive (compressed)");
    g.tree.set_flag(arch, flags::COMPRESSED);
    for i in 0..40 {
        let size = (40 + g.rng.below(200)) * MB;
        let id = g.tree.add(
            arch,
            &format!("ledger-{:04}.csv", 1990 + i),
            flags::COMPRESSED,
            size,
            (size / 5).div_ceil(4096) * 4096,
            now - (900 + i * 30) * DAY,
        );
        g.tree.set_owner(id, alex);
    }
    // Cloud placeholders: big logical size, almost nothing on this disk.
    let cloud = g.dir(u, "Cloud Drive");
    for i in 0..25 {
        let size = (200 + g.rng.below(900)) * MB;
        let id = g.tree.add(
            cloud,
            &format!("shared-footage-{:02}.mov", i + 1),
            flags::OFFLINE | flags::SPARSE,
            size,
            0,
            now - (10 + i * 9) * DAY,
        );
        g.tree.set_owner(id, alex);
    }

    g.owner = sam;
    let s = g.dir(users, "Sam");
    g.bulk(
        s,
        "Documents",
        5,
        40,
        GB + 200 * MB,
        &["docx", "pdf", "odt"],
        (10, 1200),
    );
    g.bulk(s, "Pictures", 6, 120, 14 * GB, &["jpg", "png"], (30, 1600));
    if older {
        g.bulk(
            s,
            "Old game captures",
            3,
            12,
            5 * GB,
            &["mp4", "avi"],
            (400, 900),
        );
    }

    // ------------------------------------------------------------------ D:
    g.owner = alex;
    let d = g.tree.add_root("D:\\", 0);
    g.bulk(
        d,
        "Movies",
        9,
        9,
        398 * GB,
        &["mkv", "mp4", "mkv"],
        (30, 2400),
    );
    g.bulk(d, "Series", 14, 22, 236 * GB, &["mkv", "mp4"], (10, 1500));
    g.bulk(
        d,
        "Backups",
        5,
        6,
        118 * GB,
        &["tib", "zip", "7z", "vhdx"],
        (5, 700),
    );
    g.bulk(
        d,
        "Virtual Machines",
        4,
        5,
        64 * GB,
        &["vhdx", "vmdk", "iso"],
        (15, 400),
    );
    g.bulk(
        d,
        "Photo Library",
        20,
        240,
        17 * GB,
        &["jpg", "dng", "cr3"],
        (100, 3200),
    );
    let prj = g.dir(d, "Projects");
    g.bulk(
        prj,
        "documentary-cut",
        5,
        18,
        3 * GB + 600 * MB,
        &["mov", "wav", "prproj", "png"],
        (2, 240),
    );
    g.fill(d, 6, 200 * MB, &["txt", "pdf", "zip"], (40, 800));
    let _ = KB;

    tree.aggregate();
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::ROOT;

    #[test]
    fn demo_tree_is_deterministic_and_plausible() {
        let now = 1_800_000_000;
        let a = tree(now, false);
        let b = tree(now, false);
        assert_eq!(a.len(), b.len());
        assert_eq!(a.node(ROOT).size, b.node(ROOT).size);
        let roots = a.roots();
        assert_eq!(roots.len(), 2);
        assert_eq!(a.path(roots[0]), "C:\\");
        assert_eq!(a.path(roots[1]), "D:\\");
        let ds = drives();
        // The scan never claims more than the drive holds.
        assert!(a.node(roots[0]).alloc < ds[0].used());
        assert!(a.node(roots[1]).alloc < ds[1].used());
        assert!(a.node(ROOT).files > 10_000);
        // No name from the build machine can leak: everything is below invented roots.
        a.walk(ROOT, |id, n| {
            if n.parent == ROOT {
                assert!(a.name(id) == "C:\\" || a.name(id) == "D:\\");
            }
        });
        // The older scan differs.
        let old = tree(now, true);
        assert!(old.node(ROOT).size < a.node(ROOT).size);
    }
}
