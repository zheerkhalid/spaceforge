//! The optional Explorer context menu entry "Analyze with SpaceForge" for
//! folders and drives. Per user (HKCU), switched on and off in Settings and
//! removed by the uninstaller.

use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
use winreg::RegKey;

/// Where per-user shell verbs live.
pub const CLASSES: &str = "Software\\Classes";
const VERB: &str = "SpaceForge";
pub const MENU_TEXT: &str = "Analyze with SpaceForge";

/// (class, argument placeholder): folders, drives and the background of an open folder.
const TARGETS: [(&str, &str); 3] = [
    ("Directory", "%1"),
    ("Drive", "%1"),
    ("Directory\\Background", "%V"),
];

fn verb_key(base: &str, class: &str) -> String {
    format!("{base}\\{class}\\shell\\{VERB}")
}

/// Is the menu entry present (for all three targets) below `base`?
pub fn is_registered_in(base: &str) -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    TARGETS.iter().all(|(class, _)| {
        hkcu.open_subkey_with_flags(format!("{}\\command", verb_key(base, class)), KEY_READ)
            .is_ok()
    })
}

/// Adds the menu entry below `base`, pointing at `exe`.
pub fn register_in(base: &str, exe: &str) -> Result<(), String> {
    crate::sys::guard_write()?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for (class, arg) in TARGETS {
        let path = verb_key(base, class);
        let (key, _) = hkcu
            .create_subkey(&path)
            .map_err(|e| format!("Could not write the registry: {e}"))?;
        key.set_value("", &MENU_TEXT).map_err(|e| e.to_string())?;
        key.set_value("Icon", &format!("\"{exe}\",0"))
            .map_err(|e| e.to_string())?;
        let (cmd, _) = hkcu
            .create_subkey(format!("{path}\\command"))
            .map_err(|e| e.to_string())?;
        cmd.set_value("", &format!("\"{exe}\" \"{arg}\""))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Removes the menu entry below `base`. Missing keys are fine.
pub fn unregister_in(base: &str) -> Result<(), String> {
    crate::sys::guard_write()?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for (class, _) in TARGETS {
        match hkcu.delete_subkey_all(verb_key(base, class)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Could not remove the menu entry: {e}")),
        }
    }
    Ok(())
}

pub fn is_registered() -> bool {
    is_registered_in(CLASSES)
}

/// Registers the running program.
pub fn register() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    register_in(CLASSES, &exe.to_string_lossy())
}

pub fn unregister() -> Result<(), String> {
    unregister_in(CLASSES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_and_unregister_in_a_throwaway_key() {
        // Never touches the real Software\Classes.
        let base = format!("Software\\SpaceForgeTest\\menu-{}", std::process::id());
        assert!(!is_registered_in(&base));
        register_in(&base, "C:\\Apps\\SpaceForge.exe").unwrap();
        assert!(is_registered_in(&base));
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let cmd: String = hkcu
            .open_subkey(format!("{base}\\Directory\\shell\\SpaceForge\\command"))
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(cmd, "\"C:\\Apps\\SpaceForge.exe\" \"%1\"");
        let bg: String = hkcu
            .open_subkey(format!(
                "{base}\\Directory\\Background\\shell\\SpaceForge\\command"
            ))
            .unwrap()
            .get_value("")
            .unwrap();
        assert!(bg.ends_with("\"%V\""));
        let text: String = hkcu
            .open_subkey(format!("{base}\\Drive\\shell\\SpaceForge"))
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(text, MENU_TEXT);
        unregister_in(&base).unwrap();
        assert!(!is_registered_in(&base));
        unregister_in(&base).unwrap(); // twice is fine
        hkcu.delete_subkey_all(&base).unwrap();
        let _ = hkcu.delete_subkey("Software\\SpaceForgeTest");
    }
}
