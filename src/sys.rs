//! Thin wrappers over the Win32 calls SpaceForge needs outside the scanner.

use crate::util::long_path;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{
    SHFileOperationW, SHQueryRecycleBinW, ShellExecuteExW, ShellExecuteW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SEE_MASK_INVOKEIDLIST,
    SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SHQUERYRBINFO,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static DEMO: AtomicBool = AtomicBool::new(false);

/// Demo mode: invented data on screen, and nothing on the PC may be touched.
pub fn set_demo(on: bool) {
    DEMO.store(on, Ordering::SeqCst);
}

pub fn is_demo() -> bool {
    DEMO.load(Ordering::SeqCst)
}

/// Every function that changes or opens something real calls this first.
pub fn guard_write() -> Result<(), String> {
    if is_demo() {
        Err("Demo mode: nothing on this PC is opened or changed.".into())
    } else {
        Ok(())
    }
}

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Is this process running with administrator rights?
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn shell_execute(verb: &str, file: &str, params: &str) -> Result<(), String> {
    let (v, f, p) = (wide(verb), wide(file), wide(params));
    let r = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(v.as_ptr()),
            PCWSTR(f.as_ptr()),
            if params.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(p.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if r.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not open \"{file}\" (code {}).",
            r.0 as usize
        ))
    }
}

/// Opens a folder, file or web address with its default program.
pub fn open_path(target: &str) -> Result<(), String> {
    guard_write()?;
    shell_execute("open", target, "")
}

/// Opens a web address. Allowed in demo mode too (it changes nothing).
pub fn open_url(url: &str) -> Result<(), String> {
    shell_execute("open", url, "")
}

/// Opens Explorer with the item selected.
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    guard_write()?;
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Explorer: {e}"))
}

/// Shows the Explorer "Properties" sheet of a file or folder.
pub fn show_properties(path: &str) -> Result<(), String> {
    guard_write()?;
    let (verb, file) = (wide("properties"), wide(path));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| format!("Could not show the properties: {}", e.message()))
}

/// Starts a new elevated copy of SpaceForge with the given arguments. The
/// caller should then close this one.
pub fn restart_as_admin(args: &str) -> Result<(), String> {
    guard_write()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    shell_execute("runas", &exe.to_string_lossy(), args)
        .map_err(|_| "The administrator prompt was declined.".to_string())
}

/// The local UTC offset in seconds (east of Greenwich is positive).
pub fn utc_offset_secs() -> i64 {
    let (l, u) = unsafe { (GetLocalTime(), GetSystemTime()) };
    let secs = |t: &windows::Win32::Foundation::SYSTEMTIME| {
        let days = days_from_civil(t.wYear as i64, t.wMonth as i64, t.wDay as i64);
        days * 86_400 + t.wHour as i64 * 3600 + t.wMinute as i64 * 60 + t.wSecond as i64
    };
    let diff = secs(&l) - secs(&u);
    // Round to a quarter of an hour: the two clocks are read a moment apart.
    (diff as f64 / 900.0).round() as i64 * 900
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Lets `println!` reach the console SpaceForge was started from, even though
/// the release build is a windowed program. Harmless when there is none.
pub fn attach_parent_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// `%LOCALAPPDATA%\SpaceForge`: settings and snapshots.
pub fn app_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SpaceForge")
}

/// Paths SpaceForge refuses to delete no matter what: drive roots, the
/// Windows folder, the program folders and the profile roots.
pub fn is_protected_path(path: &str) -> bool {
    let p = path.trim().trim_end_matches('\\').to_lowercase();
    if p.len() <= 2 || !p.contains('\\') {
        return true; // "", "c:" and anything that is not a full path
    }
    if p.starts_with("\\\\") && p.matches('\\').count() <= 3 {
        return true; // \\server\share
    }
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim_end_matches('\\').to_lowercase())
    };
    let mut fixed: Vec<String> = [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "USERPROFILE",
        "PUBLIC",
        "APPDATA",
        "LOCALAPPDATA",
    ]
    .iter()
    .filter_map(|n| env(n))
    .collect();
    if let Some(root) = env("SystemRoot") {
        fixed.push(format!("{root}\\system32"));
        fixed.push(format!("{}\\users", &root[..2.min(root.len())]));
    }
    fixed.contains(&p)
}

/// The longest path the Recycle Bin takes (`MAX_PATH`, with its closing NUL).
const RECYCLE_MAX_PATH: usize = 259;

/// Why the Recycle Bin did not take `path`, in words the user can act on.
fn recycle_refusal(path: &str, code: i32) -> String {
    if path.encode_utf16().count() > RECYCLE_MAX_PATH {
        "The path is longer than 260 characters, which the Recycle Bin cannot take. \
         Use \"Delete permanently\" for this item instead."
            .to_string()
    } else {
        format!("The Recycle Bin refused it (code {code:#x}). The item may be in use.")
    }
}

/// Sends a file or folder to the Recycle Bin.
pub fn recycle(path: &str) -> Result<(), String> {
    guard_write()?;
    if is_protected_path(path) {
        return Err(format!("\"{path}\" is protected and will not be deleted."));
    }
    // SHFileOperation wants a double-NUL-terminated list.
    let mut from = wide(path);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0) as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(recycle_refusal(path, code));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("The operation was cancelled.".into());
    }
    if Path::new(&long_path(path)).symlink_metadata().is_ok() {
        return Err("Windows reported success but the item is still there.".into());
    }
    Ok(())
}

/// What the Recycle Bins of all drives hold together: `(bytes, items)`.
/// `None` when Windows does not say (or in demo mode, where nothing is read).
pub fn recycle_bin_usage() -> Option<(u64, u64)> {
    if is_demo() {
        return None;
    }
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // A null root asks for every drive.
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some((info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64))
}

/// Opens the Recycle Bin in Explorer, where items can be restored or the bin emptied.
pub fn open_recycle_bin() -> Result<(), String> {
    guard_write()?;
    shell_execute("open", "shell:RecycleBinFolder", "")
}

/// Deletes a file or folder for good. Junctions and symbolic links are
/// removed themselves; their targets are never touched.
pub fn delete_permanently(path: &str) -> Result<(), String> {
    guard_write()?;
    if is_protected_path(path) {
        return Err(format!("\"{path}\" is protected and will not be deleted."));
    }
    let long = long_path(path);
    let p = Path::new(&long);
    let meta = p
        .symlink_metadata()
        .map_err(|e| format!("Could not read \"{path}\": {e}"))?;
    let result = if meta.is_dir() && !meta.file_type().is_symlink() {
        std::fs::remove_dir_all(p)
    } else if meta.is_dir() {
        std::fs::remove_dir(p)
    } else {
        std::fs::remove_file(p).or_else(|e| {
            // Read-only files: clear the attribute and try once more.
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                std::fs::set_permissions(p, perms)?;
                std::fs::remove_file(p)
            } else {
                Err(e)
            }
        })
    };
    result.map_err(|e| format!("Could not delete \"{path}\": {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths() {
        assert!(is_protected_path(""));
        assert!(is_protected_path("C:"));
        assert!(is_protected_path("C:\\"));
        assert!(is_protected_path("D:\\"));
        assert!(is_protected_path("\\\\nas\\share"));
        let root = std::env::var("SystemRoot").unwrap();
        assert!(is_protected_path(&root));
        assert!(is_protected_path(&format!("{root}\\System32\\")));
        assert!(is_protected_path(&std::env::var("USERPROFILE").unwrap()));
        assert!(!is_protected_path("C:\\Temp\\old.log"));
        assert!(!is_protected_path("\\\\nas\\share\\dir\\file"));
    }

    #[test]
    fn delete_only_inside_a_temp_folder() {
        let base = std::env::temp_dir().join(format!("spaceforge-sys-test-{}", std::process::id()));
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), b"hello").unwrap();
        let ro = base.join("readonly.txt");
        std::fs::write(&ro, b"x").unwrap();
        let mut perms = std::fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro, perms).unwrap();

        delete_permanently(&ro.to_string_lossy()).unwrap();
        assert!(!ro.exists());
        delete_permanently(&sub.to_string_lossy()).unwrap();
        assert!(!sub.exists());
        assert!(delete_permanently(&sub.to_string_lossy()).is_err());
        assert!(delete_permanently("C:\\").is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_refusal_names_the_long_path_when_that_is_the_reason() {
        let short = recycle_refusal("C:\\Temp\\a.txt", 0x7c);
        assert!(
            short.contains("0x7c") && short.contains("in use"),
            "{short}"
        );
        let long = format!("C:\\Temp\\{}", "x".repeat(300));
        let said = recycle_refusal(&long, 0x7c);
        assert!(said.contains("260 characters") && said.contains("Delete permanently"));
        // Counted in UTF-16 units, as Windows does: 250 Kurdish letters fit.
        let kurdish = format!("C:\\{}", "ڕ".repeat(250));
        assert!(recycle_refusal(&kurdish, 2).contains("refused"));
    }

    #[test]
    fn recycle_bin_usage_is_readable() {
        // Only the totals are read; nothing in the bin is touched.
        if let Some((bytes, items)) = recycle_bin_usage() {
            assert!(items > 0 || bytes == 0);
        }
    }

    #[test]
    fn clock_offset_is_plausible() {
        let off = utc_offset_secs();
        assert!(off.abs() <= 14 * 3600 && off % 900 == 0);
    }

    #[test]
    fn demo_guard() {
        // Not switched on in tests.
        assert!(guard_write().is_ok());
    }
}
