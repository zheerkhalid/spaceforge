//! The catalogue: everything the junk cleaner knows, as data.
//!
//! A rule names exact folders. There is no rule that looks for folders
//! called "cache" somewhere, and none that names a profile folder as a whole.

use super::places::Base;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// Ticked by default: rebuilt when needed, or of no use any more.
    Recommended,
    /// Safe as well, but with a price the user should know. Off.
    Optional,
    /// Takes something away for good. Off, and only through Windows itself.
    Careful,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Recommended => "Recommended",
            Level::Optional => "Optional",
            Level::Careful => "Careful",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Windows,
    Browsers,
    Apps,
    Graphics,
    Developer,
    System,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::Windows,
        Group::Browsers,
        Group::Apps,
        Group::Graphics,
        Group::Developer,
        Group::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Windows => "Your account",
            Group::Browsers => "Browser caches",
            Group::Apps => "App caches",
            Group::Graphics => "Pictures and graphics",
            Group::Developer => "Developer tools",
            Group::System => "Needs administrator rights",
        }
    }
}

/// Which files of a folder a rule takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// Everything inside, each file on its own.
    Contents,
    /// Everything inside, but each entry at the top whole or not at all: an
    /// unpacked installer is not taken apart while a part of it is in use.
    Whole,
    /// Only files with these names (`*` and `?` allowed).
    Files(&'static [&'static str]),
    /// The same, in the folders below as well.
    FilesBelow(&'static [&'static str]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// One folder; `*` may stand in a part of the path.
    Folder(Base, &'static str, Take),
    /// The data folder of a program built on Chromium. Only the folders in
    /// [`CHROMIUM_CACHES`] are taken, from the folder and every profile in it.
    Chromium(Base, &'static str),
    /// The `Profiles` folder of a program built on Firefox; only the folders
    /// in [`FIREFOX_CACHES`] are taken.
    Firefox(Base, &'static str),
}

/// The caches Chromium builds again by itself.
pub const CHROMIUM_CACHES: [&str; 9] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
];

/// The caches Firefox builds again by itself.
pub const FIREFOX_CACHES: [&str; 3] = ["cache2", "startupCache", "shader-cache"];

/// How old something must be, in days, judged by the latest of created,
/// changed and moved here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Age {
    /// Caches: any age.
    Any,
    /// As the user set it.
    Setting,
    /// At least this, or the user's setting when that is longer.
    AtLeast(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// SpaceForge deletes the files itself.
    Delete,
    /// Windows empties the Recycle Bin.
    EmptyRecycleBin,
    /// Windows clears its own delivery cache.
    ClearDeliveryCache,
    /// Only shown, with a button to the page in Windows that does it.
    OpenWindowsSettings,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    /// Never changes: settings, the history and the elevated part use it.
    pub id: &'static str,
    pub group: Group,
    pub name: &'static str,
    /// What it is.
    pub what: &'static str,
    /// What happens after cleaning.
    pub after: &'static str,
    pub level: Level,
    pub admin: bool,
    pub age: Age,
    pub act: Act,
    pub spots: &'static [Spot],
    /// Programs that must not be running, by file name in lower case.
    pub programs: &'static [&'static str],
}

impl Rule {
    pub fn default_on(&self) -> bool {
        self.level == Level::Recommended && !self.admin
    }

    /// Can it be ticked at all?
    pub fn cleanable(&self) -> bool {
        self.act != Act::OpenWindowsSettings
    }
}

pub fn rule(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

const BROWSER_WHAT: &str = "Copies of web pages, pictures, scripts and graphics from sites you \
     visited, in every profile.";
const BROWSER_AFTER: &str = "Sites load a little slower the first time. Sign-ins, history, \
     address bar suggestions, passwords, bookmarks and open tabs stay as they are.";
const APP_WHAT: &str = "Pictures, scripts and graphics the app keeps to start faster.";
const APP_AFTER: &str = "The app loads them again. You stay signed in, and messages and settings \
     stay as they are.";

const fn cache_rule(
    group: Group,
    id: &'static str,
    name: &'static str,
    spots: &'static [Spot],
    programs: &'static [&'static str],
) -> Rule {
    let browser = matches!(group, Group::Browsers);
    Rule {
        id,
        group,
        name,
        what: if browser { BROWSER_WHAT } else { APP_WHAT },
        after: if browser { BROWSER_AFTER } else { APP_AFTER },
        level: Level::Recommended,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots,
        programs,
    }
}

use Base::*;
use Spot::{Chromium, Firefox, Folder};

const OLD_REPORTS: &[Spot] = &[
    Folder(Local, "CrashDumps", Take::Files(&["*.dmp"])),
    Folder(Local, "Microsoft\\Windows\\WER\\ReportArchive", Take::Whole),
    Folder(Local, "Microsoft\\Windows\\WER\\ReportQueue", Take::Whole),
];

pub static RULES: &[Rule] = &[
    // ------------------------------------------------------------ the account
    Rule {
        id: "user-temp",
        group: Group::Windows,
        name: "Temporary files",
        what: "Left behind by programs and installers in your temporary folder, empty folders \
               included. Each item goes as a whole or not at all, and only when nothing in it \
               changed for days and no program has it open.",
        after: "Nothing to notice: programs create new temporary files when they need them.",
        level: Level::Recommended,
        admin: false,
        age: Age::Setting,
        act: Act::Delete,
        spots: &[Folder(Local, "Temp", Take::Whole)],
        programs: &[],
    },
    Rule {
        id: "user-crash-reports",
        group: Group::Windows,
        name: "Crash dumps and error reports",
        what: "Written when a program crashed: memory dumps and the reports Windows made of them.",
        after: "Past crashes can no longer be examined. Keep them if you are sending one to \
                somebody.",
        level: Level::Recommended,
        admin: false,
        age: Age::Setting,
        act: Act::Delete,
        spots: OLD_REPORTS,
        programs: &[],
    },
    Rule {
        id: "recycle-bin",
        group: Group::Windows,
        name: "Recycle Bin",
        what: "Everything you deleted and could still bring back, on all drives.",
        after: "The items are gone for good.",
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::EmptyRecycleBin,
        spots: &[],
        programs: &[],
    },
    // --------------------------------------------------------------- browsers
    cache_rule(
        Group::Browsers,
        "chrome",
        "Google Chrome",
        &[
            Chromium(Local, "Google\\Chrome\\User Data"),
            Chromium(Local, "Google\\Chrome Beta\\User Data"),
            Chromium(Local, "Google\\Chrome Dev\\User Data"),
            Chromium(Local, "Google\\Chrome SxS\\User Data"),
        ],
        &["chrome.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "edge",
        "Microsoft Edge",
        &[
            Chromium(Local, "Microsoft\\Edge\\User Data"),
            Chromium(Local, "Microsoft\\Edge Beta\\User Data"),
            Chromium(Local, "Microsoft\\Edge Dev\\User Data"),
            Chromium(Local, "Microsoft\\Edge SxS\\User Data"),
        ],
        &["msedge.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "firefox",
        "Mozilla Firefox",
        &[
            Firefox(Local, "Mozilla\\Firefox\\Profiles"),
            Firefox(Roaming, "Mozilla\\Firefox\\Profiles"),
        ],
        &["firefox.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "brave",
        "Brave",
        &[
            Chromium(Local, "BraveSoftware\\Brave-Browser\\User Data"),
            Chromium(Local, "BraveSoftware\\Brave-Browser-Beta\\User Data"),
            Chromium(Local, "BraveSoftware\\Brave-Browser-Nightly\\User Data"),
        ],
        &["brave.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "opera",
        "Opera",
        &[
            Chromium(Local, "Opera Software\\Opera Stable"),
            Chromium(Roaming, "Opera Software\\Opera Stable"),
            Chromium(Local, "Opera Software\\Opera GX Stable"),
            Chromium(Roaming, "Opera Software\\Opera GX Stable"),
        ],
        &["opera.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "vivaldi",
        "Vivaldi",
        &[Chromium(Local, "Vivaldi\\User Data")],
        &["vivaldi.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "chromium",
        "Chromium",
        &[Chromium(Local, "Chromium\\User Data")],
        &["chrome.exe", "chromium.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "librewolf",
        "LibreWolf",
        &[
            Firefox(Local, "librewolf\\Profiles"),
            Firefox(Roaming, "librewolf\\Profiles"),
        ],
        &["librewolf.exe"],
    ),
    cache_rule(
        Group::Browsers,
        "waterfox",
        "Waterfox",
        &[
            Firefox(Local, "Waterfox\\Profiles"),
            Firefox(Roaming, "Waterfox\\Profiles"),
        ],
        &["waterfox.exe"],
    ),
    // ------------------------------------------------------------------- apps
    cache_rule(
        Group::Apps,
        "discord",
        "Discord",
        &[
            Chromium(Roaming, "discord"),
            Chromium(Roaming, "discordptb"),
            Chromium(Roaming, "discordcanary"),
        ],
        &["discord.exe", "discordptb.exe", "discordcanary.exe"],
    ),
    cache_rule(
        Group::Apps,
        "slack",
        "Slack",
        &[Chromium(Roaming, "Slack")],
        &["slack.exe"],
    ),
    cache_rule(
        Group::Apps,
        "teams",
        "Microsoft Teams",
        &[
            Chromium(Roaming, "Microsoft\\Teams"),
            Chromium(
                Local,
                "Packages\\MSTeams_8wekyb3d8bbwe\\LocalCache\\Microsoft\\MSTeams\\EBWebView",
            ),
        ],
        &["teams.exe", "ms-teams.exe"],
    ),
    cache_rule(
        Group::Apps,
        "steam",
        "Steam (built-in browser)",
        &[Chromium(Local, "Steam\\htmlcache")],
        &["steam.exe", "steamwebhelper.exe"],
    ),
    cache_rule(
        Group::Apps,
        "epic",
        "Epic Games Launcher",
        &[Chromium(Local, "EpicGamesLauncher\\Saved\\webcache*")],
        &["epicgameslauncher.exe", "epicwebhelper.exe"],
    ),
    cache_rule(
        Group::Apps,
        "vscode",
        "Visual Studio Code",
        &[
            Chromium(Roaming, "Code"),
            Folder(Roaming, "Code\\CachedData", Take::Contents),
        ],
        &["code.exe"],
    ),
    Rule {
        id: "adobe-media",
        group: Group::Apps,
        name: "Adobe media cache",
        what: "Preview and sound files that Premiere Pro, After Effects and Media Encoder make \
               from the clips in your projects.",
        after: "They are made again when you open a project, which takes a while for a large one. \
                The projects and clips themselves are not touched.",
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(
            Roaming,
            "Adobe\\Common\\Media Cache Files",
            Take::Contents,
        )],
        programs: &[
            "adobe premiere pro.exe",
            "adobe premiere rush.exe",
            "afterfx.exe",
            "adobe media encoder.exe",
            "adobe audition.exe",
            "adobe prelude.exe",
        ],
    },
    // --------------------------------------------------------------- graphics
    Rule {
        id: "thumbnails",
        group: Group::Graphics,
        name: "Thumbnail and icon cache",
        what: "Small previews of pictures and icons that Explorer shows in folders. Explorer \
               itself has most of these files open, so often only a part can go.",
        after: "Folders with many pictures open slower once, while the previews are drawn again.",
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(
            Local,
            "Microsoft\\Windows\\Explorer",
            Take::Files(&["thumbcache_*.db", "iconcache_*.db"]),
        )],
        programs: &[],
    },
    Rule {
        id: "shader-cache",
        group: Group::Graphics,
        name: "Shader cache of games and apps",
        what: "Graphics programs the DirectX, NVIDIA and AMD drivers have already prepared for \
               your graphics card.",
        after: "Games prepare them again: expect longer loading and some stutter the first time \
                you play. Worth it after a driver change or when space is short.",
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[
            Folder(Local, "D3DSCache", Take::Contents),
            Folder(Local, "NVIDIA\\DXCache", Take::Contents),
            Folder(Local, "NVIDIA\\GLCache", Take::Contents),
            Folder(
                LocalLow,
                "NVIDIA\\PerDriverVersion\\DXCache",
                Take::Contents,
            ),
            Folder(
                LocalLow,
                "NVIDIA\\PerDriverVersion\\GLCache",
                Take::Contents,
            ),
            Folder(Local, "AMD\\DxCache", Take::Contents),
            Folder(Local, "AMD\\DxcCache", Take::Contents),
            Folder(Local, "AMD\\VkCache", Take::Contents),
        ],
        programs: &[],
    },
    // -------------------------------------------------------------- developer
    Rule {
        id: "npm",
        group: Group::Developer,
        name: "npm package cache",
        what: "Packages npm downloaded, kept for the next install.",
        after: DEV_AFTER,
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(Local, "npm-cache\\_cacache", Take::Contents)],
        programs: &["node.exe"],
    },
    Rule {
        id: "pip",
        group: Group::Developer,
        name: "pip package cache",
        what: "Python packages pip downloaded or built, kept for the next install.",
        after: DEV_AFTER,
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(Local, "pip\\cache", Take::Contents)],
        programs: &["pip.exe", "python.exe"],
    },
    Rule {
        id: "nuget",
        group: Group::Developer,
        name: "NuGet download cache",
        what: "Answers from NuGet servers. The packages folder your projects build from is not \
               touched.",
        after: DEV_AFTER,
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(Local, "NuGet\\v3-cache", Take::Contents)],
        programs: &["nuget.exe", "dotnet.exe", "devenv.exe", "msbuild.exe"],
    },
    Rule {
        id: "cargo",
        group: Group::Developer,
        name: "Cargo download cache",
        what: "Rust crates as they were downloaded.",
        after: DEV_AFTER,
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(
            Profile,
            ".cargo\\registry\\cache",
            Take::FilesBelow(&["*.crate"]),
        )],
        programs: &["cargo.exe"],
    },
    Rule {
        id: "go-build",
        group: Group::Developer,
        name: "Go build cache",
        what: "Compiled pieces of Go programs, kept to build faster.",
        after: "The next build of each project takes longer.",
        level: Level::Optional,
        admin: false,
        age: Age::Any,
        act: Act::Delete,
        spots: &[Folder(Local, "go-build", Take::Contents)],
        programs: &["go.exe"],
    },
    // ---------------------------------------------------------- administrator
    Rule {
        id: "windows-temp",
        group: Group::System,
        name: "Temporary files of Windows",
        what: "Left behind by Windows and by installers in the temporary folder of Windows. The \
               same care as with your own: old, whole items only, nothing in use.",
        after: "Nothing to notice.",
        level: Level::Optional,
        admin: true,
        age: Age::Setting,
        act: Act::Delete,
        spots: &[Folder(Windows, "Temp", Take::Whole)],
        programs: &[],
    },
    Rule {
        id: "system-crash-reports",
        group: Group::System,
        name: "Crash dumps of Windows",
        what: "Memory dumps from blue screens and driver failures, and system error reports, at \
               least 14 days old.",
        after: "Old crashes of Windows can no longer be examined. Keep them while you are looking \
                for the cause of blue screens.",
        level: Level::Optional,
        admin: true,
        age: Age::AtLeast(14),
        act: Act::Delete,
        spots: &[
            Folder(Windows, "", Take::Files(&["MEMORY.DMP"])),
            Folder(Windows, "Minidump", Take::Files(&["*.dmp"])),
            Folder(Windows, "LiveKernelReports", Take::FilesBelow(&["*.dmp"])),
            Folder(
                ProgramData,
                "Microsoft\\Windows\\WER\\ReportArchive",
                Take::Whole,
            ),
            Folder(
                ProgramData,
                "Microsoft\\Windows\\WER\\ReportQueue",
                Take::Whole,
            ),
        ],
        programs: &[],
    },
    Rule {
        id: "update-downloads",
        group: Group::System,
        name: "Windows Update downloads",
        what: "Update files Windows downloaded and has not touched for 30 days. Left alone while \
               an update waits for a restart.",
        after: "If an update is still needed, Windows downloads it again.",
        level: Level::Optional,
        admin: true,
        age: Age::AtLeast(30),
        act: Act::Delete,
        spots: &[Folder(
            Windows,
            "SoftwareDistribution\\Download",
            Take::Whole,
        )],
        programs: &[],
    },
    Rule {
        id: "delivery-optimization",
        group: Group::System,
        name: "Delivery Optimization files",
        what: "Updates kept to share them with other PCs. Cleared with the command Windows has \
               for it.",
        after: "Windows downloads updates from Microsoft instead of from this copy.",
        level: Level::Optional,
        admin: true,
        age: Age::Any,
        act: Act::ClearDeliveryCache,
        spots: &[Folder(
            Windows,
            "ServiceProfiles\\NetworkService\\AppData\\Local\\Microsoft\\Windows\\\
             DeliveryOptimization\\Cache",
            Take::Contents,
        )],
        programs: &[],
    },
    Rule {
        id: "windows-logs",
        group: Group::System,
        name: "Old Windows logs",
        what: "Archived logs of Windows servicing and Windows Update, at least 30 days old. The \
               current logs stay.",
        after: "Old update problems can no longer be looked up.",
        level: Level::Optional,
        admin: true,
        age: Age::AtLeast(30),
        act: Act::Delete,
        spots: &[
            Folder(
                Windows,
                "Logs\\CBS",
                Take::Files(&["CbsPersist_*.log", "CbsPersist_*.cab"]),
            ),
            Folder(Windows, "Logs\\WindowsUpdate", Take::Files(&["*.etl"])),
        ],
        programs: &[],
    },
    Rule {
        id: "driver-installers",
        group: Group::System,
        name: "Unpacked graphics driver installers",
        what: "Setup files that NVIDIA and AMD driver installers unpack to the top of the drive \
               and leave there, at least 30 days old. The installed driver is somewhere else.",
        after: "To install that driver version again, you download it again.",
        level: Level::Optional,
        admin: true,
        age: Age::AtLeast(30),
        act: Act::Delete,
        spots: &[
            Folder(SystemDrive, "NVIDIA\\DisplayDriver", Take::Whole),
            Folder(SystemDrive, "AMD", Take::Whole),
        ],
        programs: &[],
    },
    Rule {
        id: "windows-old",
        group: Group::System,
        name: "Previous Windows installation",
        what: "The Windows.old folder: your Windows from before the last big upgrade. SpaceForge \
               does not delete it; Windows itself does, under Storage in its settings.",
        after: "You can no longer go back to that version, and files left only in there are gone.",
        level: Level::Careful,
        admin: true,
        age: Age::Any,
        act: Act::OpenWindowsSettings,
        spots: &[Folder(SystemDrive, "Windows.old", Take::Contents)],
        programs: &[],
    },
];

const DEV_AFTER: &str = "The next install downloads the packages again. Without an internet \
     connection, a build may fail until they are back.";

#[cfg(test)]
mod tests {
    use super::super::guard;
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_rule_is_complete_and_names_are_unique() {
        let mut ids = HashSet::new();
        for r in RULES {
            assert!(ids.insert(r.id), "{} twice", r.id);
            assert!(r
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit()));
            assert!(r.what.len() > 20 && r.after.len() > 15, "{}", r.id);
            assert!(
                !r.what.contains("  ") && !r.after.contains("  "),
                "{}",
                r.id
            );
            assert_eq!(rule(r.id), Some(r));
            assert_eq!(r.admin, r.group == Group::System, "{}", r.id);
            assert!(r.programs.iter().all(|p| *p == p.to_lowercase()));
            assert_eq!(r.spots.is_empty(), r.act == Act::EmptyRecycleBin);
        }
        assert_eq!(rule("C:\\Windows"), None);
    }

    #[test]
    fn only_harmless_rules_are_on_by_default() {
        let on: Vec<&str> = RULES
            .iter()
            .filter(|r| r.default_on())
            .map(|r| r.id)
            .collect();
        assert_eq!(
            on,
            [
                "user-temp",
                "user-crash-reports",
                "chrome",
                "edge",
                "firefox",
                "brave",
                "opera",
                "vivaldi",
                "chromium",
                "librewolf",
                "waterfox",
                "discord",
                "slack",
                "teams",
                "steam",
                "epic",
                "vscode"
            ]
        );
        for r in RULES.iter().filter(|r| r.level == Level::Careful) {
            assert!(!r.cleanable(), "{} is left to Windows", r.id);
        }
    }

    #[test]
    fn rules_name_no_protected_folder_and_admin_rules_stay_out_of_the_profile() {
        for r in RULES {
            for s in r.spots {
                let (base, path) = match *s {
                    Folder(b, p, _) | Chromium(b, p) | Firefox(b, p) => (b, p),
                };
                assert!(!path.starts_with('\\') && !path.contains("..") && !path.contains('/'));
                for part in path.split('\\') {
                    assert!(!guard::is_protected_name(part), "{}: {part}", r.id);
                }
                let system = matches!(base, Windows | ProgramData | SystemDrive);
                assert_eq!(system, r.admin, "{}", r.id);
            }
            // A browser rule can only be made of the exact cache folders.
            if r.group == Group::Browsers {
                assert!(r
                    .spots
                    .iter()
                    .all(|s| matches!(s, Chromium(..) | Firefox(..))));
                assert!(!r.programs.is_empty());
            }
        }
        for name in CHROMIUM_CACHES.iter().chain(&FIREFOX_CACHES) {
            assert!(!guard::is_protected_name(name), "{name}");
            assert!(name.to_lowercase().contains("cache"));
        }
    }
}
