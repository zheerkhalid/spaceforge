//! The well-known folders the rules start from.
//!
//! They are always handed in: the tests build a whole invented profile in a
//! temp folder, and [`Places::real`] refuses to run in a unit test.

use std::path::PathBuf;

/// Which well-known folder a rule starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    /// `%LOCALAPPDATA%`
    Local,
    /// `%APPDATA%`
    Roaming,
    /// `AppData\LocalLow`
    LocalLow,
    /// `%USERPROFILE%`
    Profile,
    /// `%ProgramData%`
    ProgramData,
    /// `%SystemRoot%`
    Windows,
    /// The top of the drive Windows is on.
    SystemDrive,
}

#[derive(Clone, Debug, Default)]
pub struct Places {
    pub local: PathBuf,
    pub roaming: PathBuf,
    pub local_low: PathBuf,
    pub profile: PathBuf,
    pub program_data: PathBuf,
    pub windows: PathBuf,
    pub system_drive: PathBuf,
    /// Documents, Desktop, Pictures, Downloads, cloud folders: nothing in,
    /// at or above one of these is ever cleaned.
    pub personal: Vec<PathBuf>,
}

impl Places {
    pub fn base(&self, base: Base) -> &PathBuf {
        match base {
            Base::Local => &self.local,
            Base::Roaming => &self.roaming,
            Base::LocalLow => &self.local_low,
            Base::Profile => &self.profile,
            Base::ProgramData => &self.program_data,
            Base::Windows => &self.windows,
            Base::SystemDrive => &self.system_drive,
        }
    }

    /// The folders of this PC, asked from Windows and not from environment
    /// variables, which any program can change.
    pub fn real() -> Result<Places, String> {
        super::not_in_tests();
        use windows::Win32::UI::Shell::*;
        let need = |id, what: &str| {
            known_folder(id).ok_or_else(|| format!("Windows does not say where {what} is."))
        };
        let profile = need(&FOLDERID_Profile, "your profile folder")?;
        let windows = need(&FOLDERID_Windows, "the Windows folder")?;
        let system_drive: PathBuf = windows.ancestors().last().unwrap_or(&windows).into();
        let mut personal: Vec<PathBuf> = [
            &FOLDERID_Documents,
            &FOLDERID_Desktop,
            &FOLDERID_Pictures,
            &FOLDERID_Music,
            &FOLDERID_Videos,
            &FOLDERID_Downloads,
            &FOLDERID_SavedGames,
            &FOLDERID_Favorites,
            &FOLDERID_Contacts,
            &FOLDERID_SkyDrive,
            &FOLDERID_PublicDocuments,
            &FOLDERID_PublicDesktop,
            &FOLDERID_PublicPictures,
            &FOLDERID_PublicDownloads,
        ]
        .into_iter()
        .filter_map(known_folder)
        .collect();
        // Known by name: the usual places, whatever Windows has been told.
        for name in [
            "Documents",
            "Desktop",
            "Pictures",
            "Downloads",
            "OneDrive",
            "Dropbox",
            "Google Drive",
            "iCloudDrive",
            "Nextcloud",
            "Box",
        ] {
            personal.push(profile.join(name));
        }
        for name in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            personal.extend(std::env::var_os(name).map(PathBuf::from));
        }
        personal.retain(|p| p.is_absolute());
        personal.sort();
        personal.dedup();
        Ok(Places {
            local: need(&FOLDERID_LocalAppData, "your local app data")?,
            roaming: need(&FOLDERID_RoamingAppData, "your app data")?,
            local_low: need(&FOLDERID_LocalAppDataLow, "your low app data")?,
            program_data: need(&FOLDERID_ProgramData, "the shared app data")?,
            profile,
            windows,
            system_drive,
            personal,
        })
    }
}

/// `%LOCALAPPDATA%\SpaceForge` as Windows itself gives it.
pub fn known_app_dir() -> Option<PathBuf> {
    super::not_in_tests();
    known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData).map(|p| p.join("SpaceForge"))
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let text = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        text.filter(|t| !t.is_empty()).map(PathBuf::from)
    }
}
