//! The cleaner on invented PCs in a temp folder. Every folder the rules can
//! reach is inside the sandbox; the real ones cannot even be asked for.

use super::log::{self, Source};

use super::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const DAY: i64 = 86_400;

fn long(p: &Path) -> PathBuf {
    PathBuf::from(crate::util::long_path(&p.to_string_lossy()))
}

struct Pc {
    dir: PathBuf,
    places: Places,
    /// Everything was written now; the scan happens a month later.
    opts: Options,
    system: Fake,
}

#[derive(Default)]
struct Fake {
    running: RefCell<HashSet<String>>,
    unknown: Cell<bool>,
    restart: Cell<bool>,
    bin: Cell<(u64, u64)>,
    delivery: RefCell<Option<PathBuf>>,
    calls: RefCell<Vec<&'static str>>,
}

impl System for Fake {
    fn running(&self) -> Option<HashSet<String>> {
        (!self.unknown.get()).then(|| self.running.borrow().clone())
    }
    fn restart_pending(&self) -> bool {
        self.restart.get()
    }
    fn recycle_bin(&self) -> Option<(u64, u64)> {
        Some(self.bin.get())
    }
    fn empty_recycle_bin(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("bin");
        self.bin.set((0, 0));
        Ok(())
    }
    fn clear_delivery_cache(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("delivery");
        match &*self.delivery.borrow() {
            Some(dir) => fs::remove_dir_all(dir).map_err(|e| e.to_string()),
            None => Err("Windows could not do it.".into()),
        }
    }
}

impl Pc {
    fn new(test: &str) -> Pc {
        let dir =
            std::env::temp_dir().join(format!("spaceforge-junk-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(long(&dir));
        let user = dir.join("Users\\Alex");
        let places = Places {
            local: user.join("AppData\\Local"),
            roaming: user.join("AppData\\Roaming"),
            local_low: user.join("AppData\\LocalLow"),
            program_data: dir.join("ProgramData"),
            windows: dir.join("Windows"),
            system_drive: dir.clone(),
            personal: ["Documents", "Desktop", "Pictures", "Downloads", "OneDrive"]
                .iter()
                .map(|n| user.join(n))
                .collect(),
            profile: user,
        };
        for b in [
            Base::Local,
            Base::Roaming,
            Base::LocalLow,
            Base::ProgramData,
            Base::Windows,
        ] {
            fs::create_dir_all(places.base(b)).unwrap();
        }
        let now = crate::util::now_unix() + 40 * DAY;
        Pc {
            dir,
            places,
            opts: Options::new(now),
            system: Fake::default(),
        }
    }

    /// Writes a file below the sandbox and returns its path.
    fn file(&self, path: &str, len: usize) -> PathBuf {
        let p = self.dir.join(path);
        fs::create_dir_all(long(p.parent().unwrap())).unwrap();
        let text: Vec<u8> = path.bytes().cycle().take(len).collect();
        fs::write(long(&p), text).unwrap();
        p
    }

    fn local(&self, path: &str, len: usize) -> PathBuf {
        self.file(&format!("Users\\Alex\\AppData\\Local\\{path}"), len)
    }

    fn roaming(&self, path: &str, len: usize) -> PathBuf {
        self.file(&format!("Users\\Alex\\AppData\\Roaming\\{path}"), len)
    }

    fn scan(&self) -> Report {
        scan(
            &self.places,
            &self.system,
            &self.opts,
            None,
            &Progress::default(),
        )
    }

    fn clean(&self, report: &Report, ids: &[&str]) -> Outcome {
        clean(
            &self.places,
            &self.system,
            report,
            ids,
            &self.opts,
            &Progress::default(),
        )
        .unwrap()
    }

    fn scan_and_clean(&self, ids: &[&str]) -> Outcome {
        self.clean(&self.scan(), ids)
    }

    /// Every file with its contents, by path below the sandbox.
    fn contents(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(at: &Path, name: &str, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(at).unwrap().flatten() {
                let full = format!("{name}\\{}", e.file_name().to_string_lossy());
                let kind = e.file_type().unwrap();
                if kind.is_symlink() {
                    out.insert(full, b"link".to_vec());
                } else if kind.is_dir() {
                    walk(&e.path(), &full, out);
                } else {
                    out.insert(full, fs::read(e.path()).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&long(&self.dir), "", &mut out);
        out
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        // Removes links themselves, never what they point to.
        let _ = fs::remove_dir_all(long(&self.dir));
    }
}

fn defaults() -> Vec<&'static str> {
    RULES
        .iter()
        .filter(|r| r.default_on())
        .map(|r| r.id)
        .collect()
}

fn everything() -> Vec<&'static str> {
    RULES.iter().map(|r| r.id).collect()
}

fn junction(at: &Path, to: &Path) {
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at)
        .arg(to)
        .output()
        .unwrap();
    assert!(ok.status.success());
}

fn count(o: &Outcome, reason: Reason) -> u64 {
    o.skipped()
        .iter()
        .find(|s| s.reason == reason)
        .map_or(0, |s| s.count)
}

/// What a Chromium profile folder holds that must never change.
const CHROMIUM_KEEP: &[&str] = &[
    "History",
    "History-journal",
    "Cookies",
    "Network\\Cookies",
    "Network\\Cookies-journal",
    "Network\\Network Persistent State",
    "Network\\TransportSecurity",
    "Network\\Trust Tokens",
    "Login Data",
    "Login Data For Account",
    "Web Data",
    "Account Web Data",
    "Shortcuts",
    "Top Sites",
    "Favicons",
    "Visited Links",
    "Network Action Predictor",
    "Bookmarks",
    "Bookmarks.bak",
    "Preferences",
    "Secure Preferences",
    "Sessions\\Session_13370000000000000",
    "Sessions\\Tabs_13370000000000000",
    "Local Storage\\leveldb\\000003.log",
    "Session Storage\\000004.ldb",
    "IndexedDB\\https_mail.example_0.indexeddb.leveldb\\CURRENT",
    "Service Worker\\CacheStorage\\ab12\\cd34\\ef_0",
    "Service Worker\\ScriptCache\\index",
    "Service Worker\\Database\\MANIFEST-000001",
    "File System\\000\\t\\00\\00000000",
    "Extensions\\abcdefgh\\1.0_0\\manifest.json",
    "Extensions\\abcdefgh\\1.0_0\\Cache\\icon.png",
    "Local Extension Settings\\abcdefgh\\000003.log",
    "Extension State\\000003.log",
    "Sync Data\\LevelDB\\000003.log",
    "Storage\\ext\\abcdefgh\\def\\Cache\\data_0",
    "blob_storage\\x\\0",
    "databases\\Databases.db",
    "Web Applications\\_crx_a\\app.ico",
    "Custom Dictionary.txt",
    "Something Nobody Knows Yet",
];

const CHROMIUM_CACHE_FILES: &[&str] = &[
    "Cache\\Cache_Data\\data_0",
    "Cache\\Cache_Data\\f_000001",
    "Cache\\Cache_Data\\index",
    "Code Cache\\js\\index-dir\\the-real-index",
    "Code Cache\\wasm\\0a1b_0",
    "GPUCache\\data_1",
    "DawnWebGPUCache\\data_1",
    "DawnGraphiteCache\\data_1",
];

fn chromium_data(pc: &Pc, at: &str) {
    for profile in ["Default", "Profile 1", "Guest Profile", "Work"] {
        for f in CHROMIUM_KEEP.iter().chain(CHROMIUM_CACHE_FILES) {
            pc.file(&format!("{at}\\{profile}\\{f}"), 5000);
        }
    }
    for f in [
        "Local State",
        "First Run",
        "Last Version",
        "Crashpad\\settings.dat",
        "Safe Browsing\\UrlSoceng.store",
        "extensions_crx_cache\\a.crx",
        "ShaderCache\\data_1",
        "GrShaderCache\\data_1",
        "GraphiteDawnCache\\data_1",
    ] {
        pc.file(&format!("{at}\\{f}"), 5000);
    }
}

fn in_chromium_cache(path: &str) -> bool {
    let path = path.to_lowercase();
    let one_of = |list: &[&str]| {
        list.iter()
            .any(|f| path.ends_with(&format!("\\{}", f.to_lowercase())))
    };
    one_of(CHROMIUM_CACHE_FILES) && !path.contains("extensions\\") && !path.contains("storage\\")
        || one_of(&[
            "User Data\\ShaderCache\\data_1",
            "User Data\\GrShaderCache\\data_1",
            "User Data\\GraphiteDawnCache\\data_1",
        ])
}

/// Cleans and checks that exactly the files `junk` names are gone and that
/// all others are the same, byte for byte.
fn only_junk_goes(pc: &Pc, ids: &[&str], junk: impl Fn(&str) -> bool) -> Outcome {
    let before = pc.contents();
    let outcome = pc.scan_and_clean(ids);
    let after = pc.contents();
    let expected: BTreeMap<_, _> = before
        .iter()
        .filter(|(p, _)| !junk(p))
        .map(|(p, c)| (p.clone(), c.clone()))
        .collect();
    assert!(expected.len() < before.len(), "there was junk");
    let gone: Vec<_> = expected
        .keys()
        .filter(|p| !after.contains_key(*p))
        .collect();
    let left: Vec<_> = after
        .keys()
        .filter(|p| !expected.contains_key(*p))
        .collect();
    assert!(gone.is_empty(), "deleted: {gone:?}");
    assert!(left.is_empty(), "left behind: {left:?}");
    assert!(expected == after, "a file changed");
    assert_eq!(outcome.files() as usize, before.len() - after.len());
    outcome
}

#[test]
fn a_chromium_browser_keeps_everything_but_its_caches() {
    for (name, ids) in [("chrome-default", defaults()), ("chrome-all", everything())] {
        let pc = Pc::new(name);
        chromium_data(
            &pc,
            "Users\\Alex\\AppData\\Local\\Google\\Chrome\\User Data",
        );
        chromium_data(
            &pc,
            "Users\\Alex\\AppData\\Local\\Microsoft\\Edge\\User Data",
        );
        let o = only_junk_goes(&pc, &ids, in_chromium_cache);
        assert!(o.skipped().is_empty(), "{:?}", o.skipped());
        assert!(o.freed() > 0);
    }
}

#[test]
fn a_firefox_browser_keeps_everything_but_its_caches() {
    let keep = [
        "places.sqlite",
        "places.sqlite-wal",
        "favicons.sqlite",
        "cookies.sqlite",
        "cookies.sqlite-shm",
        "formhistory.sqlite",
        "logins.json",
        "key4.db",
        "cert9.db",
        "prefs.js",
        "user.js",
        "permissions.sqlite",
        "content-prefs.sqlite",
        "search.json.mozlz4",
        "sessionstore.jsonlz4",
        "sessionstore-backups\\recovery.jsonlz4",
        "sessionCheckpoints.json",
        "storage.sqlite",
        "storage\\default\\https+++mail.example\\idb\\1.sqlite",
        "storage\\default\\https+++mail.example\\cache\\caches.sqlite",
        "extensions\\addon@example.xpi",
        "extensions.json",
        "bookmarkbackups\\bookmarks-2026-01-01.jsonlz4",
        "signedInUser.json",
        "containers.json",
        "handlers.json",
        "xulstore.json",
        "safebrowsing\\goog-phish.vlpset",
        "thumbnails\\a.png",
    ];
    let cache = [
        "cache2\\index",
        "cache2\\entries\\00AA11",
        "startupCache\\startupCache.8.little",
        "shader-cache\\startup_shaders",
    ];
    for (name, ids) in [
        ("firefox-default", defaults()),
        ("firefox-all", everything()),
    ] {
        let pc = Pc::new(name);
        for side in ["Local", "Roaming"] {
            for profile in ["k3x9.default-release", "old.default"] {
                for f in keep.iter().chain(&cache) {
                    pc.file(
                        &format!(
                            "Users\\Alex\\AppData\\{side}\\Mozilla\\Firefox\\Profiles\\{profile}\\{f}"
                        ),
                        5000,
                    );
                }
            }
        }
        pc.roaming("Mozilla\\Firefox\\profiles.ini", 100);
        pc.roaming("Mozilla\\Firefox\\installs.ini", 100);
        let o = only_junk_goes(&pc, &ids, |p| cache.iter().any(|c| p.ends_with(c)));
        assert!(o.skipped().is_empty());
    }
}

#[test]
fn chat_and_other_apps_stay_signed_in() {
    let pc = Pc::new("apps");
    let apps = [
        "Roaming\\discord",
        "Roaming\\Slack",
        "Roaming\\Code",
        "Roaming\\Microsoft\\Teams",
        "Local\\Steam\\htmlcache",
        "Local\\Steam\\htmlcache\\Default",
        "Local\\EpicGamesLauncher\\Saved\\webcache_4430",
        "Local\\Packages\\MSTeams_8wekyb3d8bbwe\\LocalCache\\Microsoft\\MSTeams\\EBWebView\\Default",
    ];
    for app in apps {
        for f in CHROMIUM_KEEP.iter().chain(CHROMIUM_CACHE_FILES) {
            pc.file(&format!("Users\\Alex\\AppData\\{app}\\{f}"), 3000);
        }
        for f in ["settings.json", "config.json", "Local State"] {
            pc.file(&format!("Users\\Alex\\AppData\\{app}\\{f}"), 300);
        }
    }
    pc.roaming("Code\\User\\settings.json", 300);
    pc.roaming("Code\\Backups\\1\\untitled", 300);
    pc.roaming("Code\\CachedData\\9f3c\\a.code", 300);
    pc.local("EpicGamesLauncher\\Saved\\Config\\Windows\\Game.ini", 300);
    only_junk_goes(&pc, &everything(), |p| {
        in_chromium_cache(p) || p.contains("\\CachedData\\")
    });
}

#[test]
fn a_running_browser_is_left_alone() {
    let pc = Pc::new("running");
    let data = "Users\\Alex\\AppData\\Local\\Google\\Chrome\\User Data";
    chromium_data(&pc, data);
    let before = pc.contents();
    pc.system.running.borrow_mut().insert("chrome.exe".into());
    let report = pc.scan();
    let chrome = report.get("chrome").unwrap();
    assert_eq!(chrome.block, Some(Block::Running("Google Chrome".into())));
    assert!(!chrome.ready() && chrome.bytes > 0);
    let o = pc.clean(&report, &defaults());
    assert_eq!((o.files(), o.freed()), (0, 0));
    assert!(count(&o, Reason::Running) > 0);
    // Started after the scan.
    pc.system.running.borrow_mut().clear();
    let report = pc.scan();
    assert!(report.get("chrome").unwrap().ready());
    pc.system.running.borrow_mut().insert("chrome.exe".into());
    assert_eq!(pc.clean(&report, &defaults()).files(), 0);
    // Under another name, but it holds the profile.
    pc.system.running.borrow_mut().clear();
    let lock = pc.file(&format!("{data}\\lockfile"), 0);
    let held = hold(&lock);
    assert!(!pc.scan().get("chrome").unwrap().ready());
    assert_eq!(pc.clean(&report, &defaults()).files(), 0);
    drop(held);
    fs::remove_file(lock).unwrap();
    // Windows does not say what is running.
    pc.system.unknown.set(true);
    assert_eq!(pc.scan_and_clean(&defaults()).files(), 0);
    assert_eq!(pc.contents(), before);
}

/// Opens a file the way a program that is using it does.
fn hold(p: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(p)
        .unwrap()
}

#[test]
fn links_are_never_followed() {
    let pc = Pc::new("links");
    let precious = pc.file("Precious\\sub\\photo.jpg", 9000);
    let outside = pc.dir.join("Precious");
    // A whole cache folder, a folder in a cache, one in an old temp folder,
    // and one right in the temp folder.
    let chrome = pc.places.local.join("Google\\Chrome\\User Data\\Default");
    pc.local("Google\\Chrome\\User Data\\Default\\Preferences", 10);
    junction(&chrome.join("Cache"), &outside);
    pc.local(
        "Google\\Chrome\\User Data\\Default\\Code Cache\\js\\a",
        5000,
    );
    junction(&chrome.join("Code Cache\\jump"), &outside);
    pc.local("Temp\\old\\a.tmp", 5000);
    junction(&pc.places.local.join("Temp\\old\\jump"), &outside);
    junction(&pc.places.local.join("Temp\\direct"), &outside);
    pc.local("Temp\\plain\\b.tmp", 5000);
    // Symbolic links need a right not everybody has.
    let sym = pc.places.local.join("Temp\\sym.txt");
    let symlinks = std::os::windows::fs::symlink_file(&precious, &sym).is_ok();
    let link_to_dir = pc.places.local.join("Temp\\symdir");
    let _ = std::os::windows::fs::symlink_dir(&outside, &link_to_dir);
    if !symlinks {
        eprintln!("symbolic links could not be made here; junctions were tested");
    }
    let report = pc.scan();
    assert!(count_skips(&report, Reason::Link) >= 3);
    let o = pc.clean(&report, &everything());
    assert_eq!(
        o.files(),
        2,
        "the script cache file and the plain temp file"
    );
    assert_eq!(fs::read(&precious).unwrap().len(), 9000);
    assert!(pc.places.local.join("Temp\\old\\a.tmp").exists());
    assert!(!pc.places.local.join("Temp\\plain").exists());
    assert_eq!(symlinks, sym.symlink_metadata().is_ok());
    for l in [chrome.join("Cache"), chrome.join("Code Cache\\jump")] {
        assert!(l.symlink_metadata().is_ok(), "links stay");
    }
}

fn count_skips(r: &Report, reason: Reason) -> u64 {
    r.found
        .iter()
        .flat_map(|f| &f.skipped)
        .filter(|s| s.reason == reason)
        .map(|s| s.count)
        .sum()
}

#[test]
fn a_swap_between_scan_and_delete_leads_nowhere() {
    let pc = Pc::new("swap");
    let base = "Google\\Chrome\\User Data\\Default";
    pc.local(&format!("{base}\\Preferences"), 10);
    let f = pc.local(&format!("{base}\\Cache\\Cache_Data\\f_1"), 5000);
    pc.local(&format!("{base}\\Code Cache\\js\\f_1"), 5000);
    let g = pc.local(&format!("{base}\\GPUCache\\data_1"), 5000);
    let t = pc.local("Temp\\unit\\a.tmp", 5000);
    pc.local("Temp\\unit\\b.tmp", 5000);
    // The same names, so that only the identity tells them apart.
    let one = pc.file("Precious\\f_1", 5000);
    let two = pc.file("Precious\\js\\f_1", 5000);
    let report = pc.scan();
    // A folder inside the cache becomes a junction.
    let data = f.parent().unwrap();
    fs::remove_dir_all(data).unwrap();
    junction(data, &pc.dir.join("Precious"));
    // The cache folder itself becomes one.
    let code = pc.places.local.join(base).join("Code Cache");
    fs::remove_dir_all(&code).unwrap();
    junction(&code, &pc.dir.join("Precious"));
    // A file is replaced by another one of the same size.
    fs::remove_file(&g).unwrap();
    fs::write(&g, vec![7u8; 5000]).unwrap();
    // Something is added to a temp folder that would go as a whole.
    let new = t.with_file_name("new.txt");
    fs::write(&new, b"just written").unwrap();
    let o = pc.clean(&report, &everything());
    assert_eq!(o.files(), 0, "{o:?}");
    assert!(one.exists() && two.exists() && new.exists() && t.exists());
    assert_eq!(fs::read(&g).unwrap(), vec![7u8; 5000]);
    assert!(count(&o, Reason::Changed) >= 2);
    assert!(count(&o, Reason::Refused) >= 1, "{:?}", o.skipped());
}

#[test]
fn a_swapped_profile_is_refused_too() {
    let pc = Pc::new("swap-above");
    let f = pc.local("Google\\Chrome\\User Data\\Default\\Cache\\f_1", 5000);
    let report = pc.scan();
    assert_eq!(report.get("chrome").unwrap().files, 1);
    let profile = f.parent().unwrap().parent().unwrap();
    let moved = pc.dir.join("moved");
    fs::rename(profile, &moved).unwrap();
    junction(profile, &moved);
    assert_eq!(pc.clean(&report, &defaults()).files(), 0);
    assert!(moved.join("Cache\\f_1").exists());
    assert!(pc.scan().get("chrome").is_none(), "nor is it scanned");
}

#[test]
fn files_in_use_stay_and_temp_folders_are_not_taken_apart() {
    let pc = Pc::new("in-use");
    let a = pc.local("Temp\\app\\used.dll", 8192);
    let b = pc.local("Temp\\app\\sub\\data.bin", 8192);
    let c = pc.local("Temp\\free.tmp", 8192);
    let d = pc.local("Google\\Chrome\\User Data\\Default\\Cache\\d", 8192);
    let e = pc.local("Google\\Chrome\\User Data\\Default\\Cache\\e", 8192);
    // Even one that lets others read and delete is in use.
    use std::os::windows::fs::OpenOptionsExt;
    let used = fs::OpenOptions::new()
        .read(true)
        .share_mode(7)
        .open(&a)
        .unwrap();
    let busy = hold(&d);
    let o = pc.scan_and_clean(&defaults());
    assert!(a.exists() && b.exists() && d.exists());
    assert!(!c.exists() && !e.exists());
    assert_eq!((o.files(), o.freed()), (2, 16_384));
    // The temp folder counts once, with all it holds.
    assert_eq!(
        o.skipped(),
        [Skip {
            reason: Reason::InUse,
            count: 2,
            bytes: 3 * 8192
        }]
    );
    let sample = &o
        .rules
        .iter()
        .find(|r| r.id == "user-temp")
        .unwrap()
        .samples;
    assert!(sample[0].1.ends_with("\\Temp\\app"), "{sample:?}");
    drop((used, busy));
    assert_eq!(pc.scan_and_clean(&defaults()).files(), 3);
    assert!(!pc.places.local.join("Temp\\app").exists());
    assert!(
        pc.places.local.join("Temp").exists(),
        "the folder itself stays"
    );
}

#[test]
fn read_only_long_and_unusual_names_go_like_all_others() {
    let pc = Pc::new("names");
    let ro = pc.local("Temp\\git\\pack.idx", 5000);
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    pc.local("Temp\\وێنەکان\\فایل.tmp", 5000);
    pc.local("Temp\\日本語 🎉\\ä ö.tmp", 5000);
    let deep = format!("Temp\\{}\\end.tmp", vec!["x".repeat(60); 8].join("\\"));
    assert!(deep.len() > 400);
    pc.local(&deep, 5000);
    // The neighbour "a" must not go for "a.".
    pc.local("Temp\\dots\\a.", 5000);
    let o = pc.scan_and_clean(&["user-temp"]);
    assert_eq!(o.files(), 5);
    assert!(o.skipped().is_empty());
    assert_eq!(
        fs::read_dir(pc.places.local.join("Temp")).unwrap().count(),
        0
    );
}

#[test]
fn exclusions_hold_in_the_scan_and_again_when_cleaning() {
    let mut pc = Pc::new("exclude");
    let keep = pc.local("Temp\\keep\\a.tmp", 5000);
    let other = pc.local("Temp\\mixed\\x\\b.KEEP", 5000);
    let gone = pc.local("Temp\\gone\\c.tmp", 5000);
    let cache = pc.local("Google\\Chrome\\User Data\\Default\\Cache\\f_1", 5000);
    let all = pc.scan();
    assert_eq!(all.get("user-temp").unwrap().files, 3);
    pc.opts.exclusions = Exclusions::new(&[
        keep.parent().unwrap().to_string_lossy().into_owned(),
        "*.keep".to_string(),
        "*\\Chrome\\*".to_string(),
    ]);
    let report = pc.scan();
    assert_eq!(report.get("user-temp").unwrap().files, 1);
    assert!(report.get("chrome").is_none());
    // Also when the list was made before the exclusion was.
    let o = pc.clean(&all, &everything());
    assert_eq!((o.files(), count(&o, Reason::Excluded)), (1, 3));
    assert!(keep.exists() && other.exists() && cache.exists() && !gone.exists());
}

#[test]
fn young_items_stay_whatever_their_date_says() {
    let mut pc = Pc::new("age");
    let now = crate::util::now_unix();
    let old = pc.local("Temp\\old.tmp", 5000);
    let set = |p: &Path, days: i64| {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs((now + days * DAY) as u64);
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(at).unwrap();
    };
    // Seen from now + 40 days: written 5 days and 10 days ago.
    let fresh = pc.local("Temp\\unit\\fresh.tmp", 5000);
    let beside = pc.local("Temp\\unit\\beside.tmp", 5000);
    let ten = pc.local("Temp\\ten.tmp", 5000);
    set(&fresh, 35);
    set(&ten, 30);
    pc.opts.min_age_days = 20;
    let report = pc.scan();
    let temp = report.get("user-temp").unwrap();
    assert_eq!(temp.files, 1);
    assert_eq!(count_skips(&report, Reason::Young), 2);
    pc.opts.min_age_days = 7;
    let o = pc.scan_and_clean(&["user-temp"]);
    assert_eq!(o.files(), 2);
    assert!(
        fresh.exists() && beside.exists(),
        "a folder goes whole or not at all"
    );
    assert!(!old.exists() && !ten.exists());
    // An old date does not make a new file old: it was created just now.
    pc.opts.now = now;
    let unpacked = pc.local("Temp\\unpacked.dll", 5000);
    set(&unpacked, -900);
    assert!(pc.scan().get("user-temp").is_none());
    // Not even with a senseless setting.
    pc.opts.min_age_days = 0;
    assert_eq!(pc.scan_and_clean(&everything()).files(), 0);
    assert!(unpacked.exists());
    // Written to between scan and cleaning.
    pc.opts.now = now + 40 * DAY;
    let report = pc.scan();
    fs::write(&unpacked, vec![1u8; 5000]).unwrap();
    pc.clean(&report, &everything());
    assert!(unpacked.exists());
}

#[test]
fn freed_space_counts_only_what_is_really_free() {
    let pc = Pc::new("freed");
    pc.local("Temp\\a.bin", 100_000);
    let linked = pc.local("Temp\\linked.bin", 100_000);
    let other = pc.dir.join("other-name.bin");
    fs::hard_link(&linked, &other).unwrap();
    let report = pc.scan();
    let o = pc.clean(&report, &["user-temp"]);
    assert_eq!(o.files(), 2);
    assert_eq!(o.freed(), 102_400, "one file on 4 KB clusters");
    assert_eq!(fs::read(&other).unwrap().len(), 100_000);
    // Cleaning the same list again finds nothing and claims nothing.
    let again = pc.clean(&report, &["user-temp"]);
    assert_eq!((again.files(), again.freed()), (0, 0));
    assert!(again.skipped().is_empty());
    // The history holds the same numbers and no names.
    let dir = pc.dir.join("app");
    log::append(&dir, log::Entry::of(&o, 1000, Source::Window)).unwrap();
    log::append(&dir, log::Entry::of(&again, 2000, Source::CommandLine)).unwrap();
    let list = log::load(&dir);
    assert_eq!((list[0].at, list[1].freed), (2000, 102_400));
    assert_eq!(list[1].rules, [("user-temp".to_string(), 102_400)]);
    let text = fs::read_to_string(dir.join("cleanings.json")).unwrap();
    assert!(!text.contains("a.bin") && !text.contains("Alex"));
    // A damaged history is kept aside.
    fs::write(dir.join("cleanings.json"), "{{{").unwrap();
    assert!(log::load(&dir).is_empty());
    log::append(&dir, log::Entry::default()).unwrap();
    assert_eq!(log::load(&dir).len(), 1);
    assert_eq!(
        fs::read_to_string(dir.join("cleanings.damaged.json")).unwrap(),
        "{{{"
    );
}

#[test]
fn a_browser_profile_in_the_temp_folder_is_not_junk() {
    let pc = Pc::new("temp-profile");
    let a = pc.local("Temp\\portable\\Data\\Default\\History", 5000);
    let b = pc.local("Temp\\ff\\places.sqlite", 5000);
    let c = pc.local("Temp\\logins.json", 5000);
    pc.local("Temp\\x.tmp", 5000);
    let report = pc.scan();
    assert_eq!(count_skips(&report, Reason::Protected), 3);
    assert_eq!(pc.clean(&report, &everything()).files(), 1);
    assert!(a.exists() && b.exists() && c.exists());
}

#[test]
fn personal_folders_are_refused_even_if_a_rule_leads_there() {
    let mut pc = Pc::new("personal");
    let f = pc.local("Temp\\a.tmp", 5000);
    // Somebody keeps their Documents in the temp folder, or above it.
    for personal in [
        pc.places.local.join("Temp"),
        pc.places.local.join("Temp\\My Documents"),
        pc.places.local.clone(),
    ] {
        fs::create_dir_all(&personal).unwrap();
        pc.places.personal = vec![personal];
        assert!(pc.scan().get("user-temp").is_none());
    }
    // Also through a link: Documents was moved.
    let link = pc.dir.join("DocumentsLink");
    junction(&link, &pc.places.local.join("Temp"));
    pc.places.personal = Vec::new();
    let report = pc.scan();
    pc.places.personal = vec![link];
    assert_eq!(pc.clean(&report, &everything()).files(), 0);
    assert!(f.exists());
}

#[test]
fn administrator_rules_take_only_what_they_name() {
    let pc = Pc::new("admin");
    let junk = [
        "Windows\\Temp\\setup\\a.tmp",
        "Windows\\MEMORY.DMP",
        "Windows\\Minidump\\120126-1.dmp",
        "Windows\\LiveKernelReports\\WATCHDOG\\w.dmp",
        "ProgramData\\Microsoft\\Windows\\WER\\ReportArchive\\R1\\Report.wer",
        "Windows\\SoftwareDistribution\\Download\\ab12\\update.cab",
        "Windows\\Logs\\CBS\\CbsPersist_20260101.cab",
        "Windows\\Logs\\WindowsUpdate\\WindowsUpdate.1.etl",
        "NVIDIA\\DisplayDriver\\560.1\\setup.exe",
        "AMD\\Driver-1\\setup.exe",
    ];
    for f in junk {
        pc.file(f, 5000);
    }
    for f in [
        "Windows\\explorer.exe",
        "Windows\\System32\\kernel32.dll",
        "Windows\\Minidump\\notes.txt",
        "Windows\\LiveKernelReports\\WATCHDOG\\keep.txt",
        "Windows\\Logs\\CBS\\CBS.log",
        "Windows\\SoftwareDistribution\\DataStore\\DataStore.edb",
        "Windows.old\\Users\\Alex\\Documents\\letter.txt",
        "ProgramData\\App\\data.db",
        "Users\\Alex\\Documents\\a.txt",
    ] {
        pc.file(f, 5000);
    }
    let rules: Vec<&'static Rule> = RULES.iter().filter(|r| r.admin).collect();
    let before = pc.contents();
    // The default leaves all of this alone.
    assert_eq!(pc.scan_and_clean(&defaults()).files(), 0);
    let shown = pc.scan();
    assert!(shown.get("windows-old").is_some_and(|f| !f.ready()));
    // While an update waits for a restart, its files stay.
    pc.system.restart.set(true);
    assert_eq!(
        pc.scan().get("update-downloads").unwrap().block,
        Some(Block::RestartPending)
    );
    pc.system.restart.set(false);
    let o = elevated::run_rules(&rules, &pc.places, &pc.system, &pc.opts).unwrap();
    assert_eq!(o.files() as usize, junk.len(), "{o:?}");
    let after = pc.contents();
    for (path, data) in &before {
        let gone = junk.contains(&path.trim_start_matches('\\'));
        assert_eq!(after.get(path), (!gone).then_some(data), "{path}");
    }
}

#[test]
fn windows_does_the_recycle_bin_and_the_delivery_cache() {
    let pc = Pc::new("windows-does");
    pc.system.bin.set((5000, 3));
    let cache = "Windows\\ServiceProfiles\\NetworkService\\AppData\\Local\\Microsoft\\Windows\\\
                 DeliveryOptimization\\Cache\\ab\\content.bin";
    let file = pc.file(cache, 8192);
    let report = pc.scan();
    assert_eq!(report.get("recycle-bin").unwrap().bytes, 5000);
    // Neither is part of the default.
    pc.clean(&report, &defaults());
    assert!(pc.system.calls.borrow().is_empty());
    // A command that fails frees nothing and says so.
    let o = pc.clean(&report, &["delivery-optimization"]);
    assert_eq!((o.freed(), o.files()), (0, 0));
    assert!(o.rules[0].note.is_some() && file.exists());
    let folder = file.parent().unwrap().to_path_buf();
    *pc.system.delivery.borrow_mut() = Some(folder);
    let o = pc.clean(&report, &["delivery-optimization", "recycle-bin"]);
    assert_eq!(o.freed(), 5000 + 8192);
    assert_eq!(*pc.system.calls.borrow(), ["delivery", "bin", "delivery"]);
}

#[test]
fn empty_folders_go_and_the_stop_button_stops() {
    let pc = Pc::new("empty");
    fs::create_dir_all(pc.places.local.join("Temp\\e\\f\\g")).unwrap();
    let report = pc.scan();
    let temp = report.get("user-temp").unwrap();
    assert_eq!((temp.files, temp.folders, temp.bytes), (0, 3, 0));
    let stop = Progress::default();
    stop.cancel.store(true, Ordering::SeqCst);
    let ids = ["user-temp"];
    let o = clean(&pc.places, &pc.system, &report, &ids, &pc.opts, &stop).unwrap();
    assert!(o.stopped && pc.places.local.join("Temp\\e").exists());
    assert!(scan(&pc.places, &pc.system, &pc.opts, None, &stop).stopped);
    pc.clean(&report, &ids);
    assert!(!pc.places.local.join("Temp\\e").exists());
}

#[test]
fn other_optional_rules_take_only_what_they_name() {
    let pc = Pc::new("optional");
    let junk = [
        "Users\\Alex\\AppData\\Local\\Microsoft\\Windows\\Explorer\\thumbcache_96.db",
        "Users\\Alex\\AppData\\Local\\D3DSCache\\ab\\c.val",
        "Users\\Alex\\AppData\\LocalLow\\NVIDIA\\PerDriverVersion\\DXCache\\a.nvph",
        "Users\\Alex\\AppData\\Local\\npm-cache\\_cacache\\content-v2\\x",
        "Users\\Alex\\AppData\\Local\\pip\\cache\\http-v2\\x",
        "Users\\Alex\\AppData\\Local\\NuGet\\v3-cache\\a\\list.dat",
        "Users\\Alex\\.cargo\\registry\\cache\\index-1\\serde-1.0.crate",
        "Users\\Alex\\AppData\\Local\\go-build\\00\\a-d",
        "Users\\Alex\\AppData\\Roaming\\Adobe\\Common\\Media Cache Files\\clip.cfa",
        "Users\\Alex\\AppData\\Local\\CrashDumps\\app.exe.12.dmp",
    ];
    for f in junk {
        pc.file(f, 5000);
    }
    for f in [
        "Users\\Alex\\AppData\\Local\\Microsoft\\Windows\\Explorer\\other.dat",
        "Users\\Alex\\.cargo\\bin\\cargo.exe",
        "Users\\Alex\\.cargo\\credentials.toml",
        "Users\\Alex\\.cargo\\registry\\src\\index-1\\serde\\lib.rs",
        "Users\\Alex\\.nuget\\packages\\a\\a.nupkg",
        "Users\\Alex\\AppData\\Local\\CrashDumps\\notes.txt",
        "Users\\Alex\\AppData\\Local\\Package Cache\\x\\setup.msi",
    ] {
        pc.file(f, 5000);
    }
    only_junk_goes(&pc, &everything(), |p| {
        junk.contains(&p.trim_start_matches('\\'))
    });
}

#[test]
fn the_command_line_reports_and_cleans_only_with_a_yes() {
    let pc = Pc::new("cli");
    let app = pc.dir.join("app");
    let run = |list: &[&str]| {
        let args: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = cli::run_to(&args, Ok(&pc.places), &pc.system, &app, &mut out, &mut err);
        let text = |v| String::from_utf8(v).unwrap();
        (code, text(out), text(err))
    };
    // The command line takes the real time, so only caches are old enough.
    pc.local(
        "Google\\Chrome\\User Data\\Default\\Cache\\secret-name",
        8192,
    );
    pc.local("Microsoft\\Edge\\User Data\\Default\\Cache\\e", 8192);
    pc.local("D3DSCache\\s", 8192);
    let new = pc.local("Temp\\new.tmp", 8192);
    let before = pc.contents();
    let (code, out, _) = run(&["--clean-scan"]);
    assert_eq!(code, 0);
    assert!(out.contains("Google Chrome") && out.contains("Nothing was deleted"));
    assert!(out.contains("16.0 KB in recommended"), "{out}");
    assert!(
        !out.contains("secret-name") && !out.contains("Alex"),
        "{out}"
    );
    let (code, _, err) = run(&["--clean"]);
    assert_eq!(code, 2);
    assert!(err.contains("--yes"));
    for bad in [
        &["--clean", "--yes", "C:\\"][..],
        &["--clean-scan", "--yes"],
        &["--clean", "--yes", "--rule=recycle-bin"],
    ] {
        assert_eq!(run(bad).0, 2, "{bad:?}");
    }
    // Damaged settings: the exclusion list may be lost, so nothing goes.
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("settings.json"), "{{{").unwrap();
    assert_eq!(run(&["--clean", "--yes"]).0, 1);
    fs::write(app.join("settings.json"), r#"{"clean_off":["edge"]}"#).unwrap();
    let after = pc.contents();
    assert!(before.iter().all(|(p, c)| after.get(p) == Some(c)));

    let (code, out, _) = run(&["--clean", "--yes"]);
    assert_eq!(code, 0);
    assert!(out.contains("8.0 KB freed, 1 files deleted"), "{out}");
    assert!(new.exists());
    let left = pc.contents();
    assert!(left.keys().any(|p| p.contains("Edge")), "switched off");
    assert!(
        left.keys().any(|p| p.contains("D3DSCache")),
        "only recommended"
    );
    let log = log::load(&app);
    assert_eq!((log.len(), log[0].freed), (1, 8192));
    assert_eq!(log[0].source, Source::CommandLine);
    assert_eq!(run(&["--clean", "--yes", "--quiet"]).1, "");
}

#[test]
fn the_demo_is_complete() {
    let r = demo::report();
    let ids: Vec<&str> = r
        .found
        .iter()
        .filter(|f| f.ready() && f.rule.default_on())
        .map(|f| f.rule.id)
        .collect();
    assert!(ids.contains(&"chrome") && !ids.contains(&"edge"));
    let o = demo::outcome(&r, &ids);
    assert_eq!(count(&o, Reason::InUse), 1);
    let expected: u64 = ids.iter().map(|i| r.get(i).unwrap().bytes).sum();
    assert_eq!(o.freed() + o.skipped()[0].bytes, expected);
    let temp = r.get("user-temp").unwrap();
    let (root, node) = temp.largest(1)[0];
    assert!(temp.roots[root].node_path(node).ends_with("package.cab"));
}

/// The second lock on its own: a faulty catalogue and a faulty scan name a
/// whole profile, and the delete layer still refuses what is in it.
#[test]
fn the_delete_layer_does_not_trust_the_list_it_gets() {
    let pc = Pc::new("second-lock");
    let at = "Google\\Chrome\\User Data\\Default";
    let names = [
        "History",
        "Cookies",
        "Login Data",
        "Preferences",
        "Sessions",
        "places.sqlite",
        "key4.db",
    ];
    for n in names {
        let inside = if n == "Sessions" { "\\Tabs_1" } else { "" };
        pc.local(&format!("{at}\\{n}{inside}"), 5000);
    }
    let precious = pc.file("Users\\Alex\\Documents\\letter.txt", 5000);
    let before = pc.contents();
    let attack = |base: Base, path: &str, only| {
        let names: Vec<String> = path.split('\\').map(String::from).collect();
        let dir = pc.places.base(base).join(path);
        let mut nodes = Vec::new();
        for e in win::Item::base(&dir.to_string_lossy())
            .unwrap()
            .list()
            .unwrap()
        {
            nodes.push(scan::Node {
                parent: scan::NO_PARENT,
                end: nodes.len() as u32 + 1,
                dir: e.is_dir(),
                keep: false,
                size: e.size,
                alloc: e.alloc,
                written: e.written,
                id: e.id,
                name: e.name,
            });
        }
        assert!(!nodes.is_empty());
        let report = Report {
            found: vec![Found {
                rule: rule("chrome").unwrap(),
                roots: vec![scan::Root {
                    base,
                    path: dir.to_string_lossy().into_owned(),
                    names,
                    take: rules::Take::Contents,
                    only,
                    nodes,
                }],
                locks: Vec::new(),
                files: 1,
                folders: 0,
                bytes: 1,
                block: None,
                skipped: Vec::new(),
                unseen: false,
            }],
            stopped: false,
        };
        let o = pc.clean(&report, &["chrome"]);
        assert_eq!(o.files(), 0, "{path}: {o:?}");
        o
    };
    let caches: Option<&'static [&'static str]> = Some(&rules::CHROMIUM_CACHES);
    let o = attack(Base::Local, at, caches);
    assert_eq!(count(&o, Reason::Refused), 6);
    let o = attack(Base::Local, at, None);
    assert_eq!(count(&o, Reason::Protected), names.len() as u64);
    let sessions = format!("{at}\\Sessions");
    assert_eq!(
        count(&attack(Base::Local, &sessions, None), Reason::Refused),
        1
    );
    let o = attack(Base::Profile, "Documents", None);
    assert_eq!(count(&o, Reason::Refused), 1);
    assert!(precious.exists());
    assert_eq!(pc.contents(), before);
}
