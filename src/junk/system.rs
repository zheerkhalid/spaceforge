//! What the cleaner asks of Windows besides files, behind a trait so that
//! tests never empty the real Recycle Bin.

use super::elevated;
use crate::sys;
use std::collections::HashSet;
use std::os::windows::process::CommandExt;

pub trait System {
    /// File names of all running programs, in lower case. `None` when
    /// Windows does not say: then nothing that needs a program closed is cleaned.
    fn running(&self) -> Option<HashSet<String>>;
    /// Does an installed update wait for a restart?
    fn restart_pending(&self) -> bool;
    /// Bytes and items in the Recycle Bins of all drives.
    fn recycle_bin(&self) -> Option<(u64, u64)>;
    fn empty_recycle_bin(&self) -> Result<(), String>;
    /// `Delete-DeliveryOptimizationCache`, the documented way to do it.
    fn clear_delivery_cache(&self) -> Result<(), String>;
}

pub struct RealSystem;

impl System for RealSystem {
    fn running(&self) -> Option<HashSet<String>> {
        super::not_in_tests();
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        let mut found = HashSet::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
            while more {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                found.insert(String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase());
                more = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
        }
        (!found.is_empty()).then_some(found)
    }

    fn restart_pending(&self) -> bool {
        super::not_in_tests();
        winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(
                "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WindowsUpdate\\Auto Update\\RebootRequired",
            )
            .is_ok()
    }

    fn recycle_bin(&self) -> Option<(u64, u64)> {
        super::not_in_tests();
        sys::recycle_bin_usage()
    }

    fn empty_recycle_bin(&self) -> Result<(), String> {
        super::not_in_tests();
        sys::guard_write()?;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::*;
        let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
        unsafe { SHEmptyRecycleBinW(HWND::default(), PCWSTR::null(), flags) }
            .map_err(|e| format!("Windows could not empty the Recycle Bin: {}", e.message()))
    }

    fn clear_delivery_cache(&self) -> Result<(), String> {
        super::not_in_tests();
        sys::guard_write()?;
        let shell = elevated::system_folder()?.join("WindowsPowerShell\\v1.0\\powershell.exe");
        let out = std::process::Command::new(shell)
            .args(DELIVERY_COMMAND)
            .creation_flags(sys::CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Windows PowerShell could not be started: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err("Windows could not clear the Delivery Optimization files.".into())
        }
    }
}

/// Fixed text: nothing from outside ever becomes part of this command.
pub const DELIVERY_COMMAND: [&str; 4] = [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    "$ErrorActionPreference='Stop'; Delete-DeliveryOptimizationCache -Force",
];
