//! The second lock. The rules already name exact cache folders; this module
//! knows nothing about the rules and refuses anything that holds profiles,
//! sign-ins, history or personal files, whatever a rule says.

use super::places::Places;
use super::rules::Take;
use crate::sys;
use crate::util::{normalize_root, wildcard_match};
use std::path::Path;

/// Files and folders in which browsers, and apps built like them, keep what
/// belongs to the user. Lower case. Refused everywhere, also in temp folders.
const PROTECTED: &[&str] = &[
    // Chromium: files
    "history",
    "archived history",
    "visited links",
    "cookies",
    "extension cookies",
    "safe browsing cookies",
    "login data",
    "login data for account",
    "web data",
    "account web data",
    "shortcuts",
    "top sites",
    "favicons",
    "bookmarks",
    "bookmarks.bak",
    "accountbookmarks",
    "preferences",
    "secure preferences",
    "local state",
    "network action predictor",
    "network persistent state",
    "transportsecurity",
    "trust tokens",
    "quotamanager",
    "media history",
    "dips",
    "affiliation database",
    "current session",
    "current tabs",
    "last session",
    "last tabs",
    // Chromium: folders
    "network",
    "sessions",
    "session storage",
    "local storage",
    "indexeddb",
    "service worker",
    "file system",
    "databases",
    "webstorage",
    "shared proto db",
    "shared_proto_db",
    "blob_storage",
    "sync data",
    "accounts",
    "extensions",
    "extension state",
    "extension rules",
    "extension scripts",
    "local extension settings",
    "sync extension settings",
    "managed extension settings",
    "web applications",
    // Firefox and its relatives
    "storage",
    "places.sqlite",
    "favicons.sqlite",
    "cookies.sqlite",
    "formhistory.sqlite",
    "permissions.sqlite",
    "content-prefs.sqlite",
    "storage.sqlite",
    "webappsstore.sqlite",
    "logins.json",
    "logins-backup.json",
    "logins.db",
    "key3.db",
    "key4.db",
    "cert9.db",
    "prefs.js",
    "user.js",
    "handlers.json",
    "extensions.json",
    "extension-preferences.json",
    "extension-settings.json",
    "containers.json",
    "search.json.mozlz4",
    "signedinuser.json",
    "autofill-profiles.json",
    "sessioncheckpoints.json",
    "bookmarkbackups",
    "profiles.ini",
    "installs.ini",
    "browser-extension-data",
    "storage-sync-v2.sqlite",
];

/// Is this the name of something that belongs to the user?
pub fn is_protected_name(name: &str) -> bool {
    let mut n = name.trim_end_matches(['.', ' ']).to_lowercase();
    for end in ["-journal", "-wal", "-shm"] {
        if let Some(rest) = n.strip_suffix(end) {
            n = rest.to_string();
        }
    }
    n.starts_with("sessionstore") || PROTECTED.contains(&n.as_str())
}

/// Lower case, `C:\...`, without a separator at the end.
fn plain(path: &Path) -> String {
    normalize_root(&path.to_string_lossy()).to_lowercase()
}

fn within(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('\\');
    path.strip_prefix(folder)
        .is_some_and(|r| r.is_empty() || r.starts_with('\\'))
}

/// May the folder at `real` be cleaned? `real` is where the opened folder
/// really is, `expected` where the rule says it has to be: the real place of
/// the well-known folder plus the names in the rule.
pub fn check_root(
    places: &Places,
    expected: &str,
    names: &[String],
    real: &str,
    take: Take,
    only: Option<&[&str]>,
) -> Result<(), String> {
    let path = normalize_root(real).to_lowercase();
    if path != normalize_root(expected).to_lowercase() {
        return Err("it leads to another place".into());
    }
    if let Some(n) = names.iter().find(|n| is_protected_name(n)) {
        return Err(format!("\"{n}\" holds personal data"));
    }
    if let Some(caches) = only {
        let last = names.last().map(String::as_str).unwrap_or("");
        if !caches.iter().any(|c| c.eq_ignore_ascii_case(last)) {
            return Err(format!("\"{last}\" is not a known cache folder"));
        }
    }
    for folder in &places.personal {
        // As written, and where it really is when it was moved.
        let real = std::fs::canonicalize(folder).ok();
        for p in std::iter::once(plain(folder)).chain(real.as_deref().map(plain)) {
            if p.len() > 3 && (within(&path, &p) || within(&p, &path)) {
                return Err("it belongs to your personal folders".into());
            }
        }
    }
    // A folder Windows needs is fine only for files named one by one.
    let named = matches!(take, Take::Files(f) if f.iter().all(|n| !n.contains(['*', '?'])));
    if (names.is_empty() || sys::is_protected_path(real)) && !named {
        return Err("Windows needs it".into());
    }
    Ok(())
}

/// What the user never wants cleaned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    /// Full paths: the item itself and everything below it.
    paths: Vec<String>,
    /// Patterns with a folder in them, against the whole path.
    path_patterns: Vec<String>,
    /// Names and name patterns, against every part of the path.
    names: Vec<String>,
}

impl Exclusions {
    pub fn new<S: AsRef<str>>(list: &[S]) -> Exclusions {
        let mut e = Exclusions::default();
        for text in list {
            let t = text.as_ref().trim().trim_matches('"').trim();
            if t.is_empty() {
                continue;
            }
            let t = t.replace('/', "\\");
            let wild = t.contains(['*', '?']) && !t.starts_with("\\\\?\\");
            if !t.contains('\\') && !(t.len() == 2 && t.ends_with(':')) {
                e.names.push(t.to_lowercase());
            } else if wild {
                e.path_patterns.push(t.to_lowercase());
            } else {
                e.paths.push(normalize_root(&t).to_lowercase());
            }
        }
        e
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.path_patterns.is_empty() && self.names.is_empty()
    }

    /// Is the item at `path`, or anything it is in, excluded?
    pub fn covers(&self, path: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let path = normalize_root(path).to_lowercase();
        self.paths.iter().any(|p| within(&path, p))
            || self.path_patterns.iter().any(|p| wildcard_match(p, &path))
            || path.split('\\').any(|part| {
                self.names.iter().any(|n| {
                    if n.contains(['*', '?']) {
                        wildcard_match(n, part)
                    } else {
                        n == part
                    }
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_browser_data_is_known_in_every_spelling() {
        for n in [
            "History",
            "history-journal",
            "Cookies",
            "Login Data",
            "Web Data",
            "Shortcuts",
            "Top Sites",
            "Favicons",
            "Bookmarks",
            "Preferences",
            "Secure Preferences",
            "Local State",
            "Sessions",
            "Local Storage",
            "IndexedDB",
            "Service Worker",
            "Extensions",
            "Network",
            "places.sqlite",
            "places.sqlite-wal",
            "cookies.sqlite",
            "formhistory.sqlite",
            "logins.json",
            "key4.db",
            "sessionstore.jsonlz4",
            "sessionstore-backups",
            "prefs.js",
            "storage",
            "HISTORY.",
        ] {
            assert!(is_protected_name(n), "{n}");
        }
        for n in ["Cache", "f_00012a", "data_0", "index", "cache2", "a.dmp"] {
            assert!(!is_protected_name(n), "{n}");
        }
    }

    #[test]
    fn exclusions_take_folders_files_and_patterns() {
        let e = Exclusions::new(&[
            "C:\\T\\Keep",
            "\"D:/x/file.txt\"",
            "*.log",
            "C:\\*\\Big?\\*",
            "notes",
            "  ",
        ]);
        for p in [
            "c:\\t\\keep",
            "C:\\T\\KEEP\\a\\b",
            "D:\\X\\File.txt",
            "C:\\T\\a.LOG",
            "C:\\T\\a.log\\inside",
            "C:\\T\\big1\\x",
            "C:\\T\\Notes\\x",
        ] {
            assert!(e.covers(p), "{p}");
        }
        for p in ["C:\\T\\Keeper", "D:\\x\\file.txt2", "C:\\T\\mynotes"] {
            assert!(!e.covers(p), "{p}");
        }
        assert!(!Exclusions::default().covers("C:\\T"));
        // A whole drive.
        assert!(Exclusions::new(&["D:"]).covers("D:\\x"));
        assert!(Exclusions::new(&["D:\\"]).covers("D:\\x"));
    }

    #[test]
    fn a_folder_is_refused_unless_it_is_exactly_the_one_in_the_rule() {
        let places = Places {
            personal: vec!["C:\\Users\\Alex\\Documents".into()],
            ..Default::default()
        };
        let names = |s: &str| s.split('\\').map(String::from).collect::<Vec<_>>();
        let caches: &[&str] = &["Cache"];
        let ok = |exp: &str, n: &str, real: &str, only| {
            check_root(&places, exp, &names(n), real, Take::Contents, only)
        };
        let good = "C:\\Users\\Alex\\AppData\\Local\\X\\Cache";
        assert_eq!(ok(good, "X\\Cache", good, Some(caches)), Ok(()));
        assert!(ok(good, "X\\Cache", "D:\\Precious", None).is_err());
        let other = "C:\\Users\\Alex\\AppData\\Local\\X\\Data";
        assert!(ok(other, "X\\Data", other, Some(caches)).is_err());
        let net = "C:\\Users\\Alex\\AppData\\Local\\X\\Network\\Cache";
        assert!(ok(net, "X\\Network\\Cache", net, Some(caches)).is_err());
        for bad in [
            "C:\\Users\\Alex\\Documents\\Cache",
            "C:\\Users\\Alex",
            "C:\\",
        ] {
            assert!(ok(bad, "Cache", bad, None).is_err(), "{bad}");
        }
        // The Windows folder: one file by its full name, never a pattern.
        let win = std::env::var("SystemRoot").unwrap();
        let take = |t| check_root(&places, &win, &[], &win, t, None);
        assert_eq!(take(Take::Files(&["MEMORY.DMP"])), Ok(()));
        assert!(take(Take::Files(&["*.dmp"])).is_err());
        assert!(take(Take::Contents).is_err());
    }
}
