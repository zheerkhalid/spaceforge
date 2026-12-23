//! The part that runs with administrator rights.
//!
//! SpaceForge starts itself once with the ids of the ticked rules. That copy
//! takes nothing else: no paths, no patterns, no options. It looks the rules
//! up in its own catalogue, finds the folders by asking Windows, scans and
//! cleans by itself, reports over a one-way pipe and ends. The exclusion list
//! is read from the user's own settings, not from the command line.

use super::rules::{rule, Rule};
use super::{Options, Outcome, Places, Progress, RealSystem, System};
use crate::settings::Settings;
use crate::sys;
use std::io::{Read, Write};
use std::path::PathBuf;

pub const FLAG: &str = "--clean-elevated";
const REPLY: &str = "--reply";

/// Exit codes of the elevated copy.
pub const EXIT_BAD_CALL: i32 = 2;
pub const EXIT_NO_RIGHTS: i32 = 3;
pub const EXIT_NO_REPLY: i32 = 4;

/// What the command line of the elevated copy asks for. Anything but known
/// administrator rules and a plain hexadecimal token is refused as a whole.
pub fn parse(args: &[String]) -> Result<(Vec<&'static Rule>, String), String> {
    let [flag, ids, reply, token] = args else {
        return Err("wrong number of arguments".into());
    };
    if flag != FLAG || reply != REPLY {
        return Err("unknown argument".into());
    }
    if token.len() != 32
        || !token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("bad token".into());
    }
    let mut rules: Vec<&'static Rule> = Vec::new();
    for id in ids.split(',') {
        let r = rule(id).ok_or("unknown rule")?;
        if !r.admin || !r.cleanable() {
            return Err("not a rule for administrators".into());
        }
        if rules.contains(&r) {
            return Err("a rule was named twice".into());
        }
        rules.push(r);
    }
    Ok((rules, token.clone()))
}

/// Scans and cleans administrator rules in one go.
pub fn run_rules(
    rules: &[&'static Rule],
    places: &Places,
    system: &dyn System,
    opts: &Options,
) -> Result<Outcome, String> {
    let ids: Vec<&str> = rules.iter().map(|r| r.id).collect();
    let progress = Progress::default();
    let report = super::scan(places, system, opts, Some(&ids), &progress);
    super::clean(places, system, &report, &ids, opts, &progress)
}

fn work(rules: &[&'static Rule]) -> Result<Outcome, String> {
    let dir =
        super::places::known_app_dir().ok_or("Windows does not say where the settings are")?;
    let (settings, damaged) = Settings::load_reporting(&dir);
    if damaged.is_some() {
        return Err("The settings file is damaged, so the exclusion list is not certain.".into());
    }
    let opts = settings.clean_options(crate::util::now_unix());
    run_rules(rules, &Places::real()?, &RealSystem, &opts)
}

fn pipe_name(token: &str) -> String {
    format!("\\\\.\\pipe\\SpaceForge-clean-{token}")
}

/// Connects to the waiting window.
fn connect(token: &str) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // The other end may learn who we are, but may not act as us.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(pipe_name(token))
}

fn send(mut pipe: std::fs::File, result: &Result<Outcome, String>) -> std::io::Result<()> {
    pipe.write_all(&serde_json::to_vec(result)?)?;
    pipe.flush()
}

/// The whole life of the elevated copy. Returns the exit code.
pub fn child(args: &[String]) -> i32 {
    let Ok((rules, token)) = parse(args) else {
        return EXIT_BAD_CALL;
    };
    if !sys::is_elevated() {
        return EXIT_NO_RIGHTS;
    }
    // Nobody to tell the result to: then nothing is cleaned either.
    let Ok(pipe) = connect(&token) else {
        return EXIT_NO_REPLY;
    };
    match send(pipe, &work(&rules)) {
        Ok(()) => 0,
        Err(_) => EXIT_NO_REPLY,
    }
}

/// The window's end of the pipe.
struct Listener(std::fs::File);

impl Listener {
    fn new(token: &str) -> Result<Listener, String> {
        use std::os::windows::io::FromRawHandle;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND,
        };
        use windows::Win32::System::Pipes::*;
        let name = sys::wide(&pipe_name(token));
        unsafe {
            let pipe = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                1 << 16,
                0,
                None,
            );
            if pipe.is_invalid() {
                return Err("The connection to the administrator part could not be made.".into());
            }
            Ok(Listener(std::fs::File::from_raw_handle(pipe.0)))
        }
    }

    /// Reads the result of process `expected`. `ended` waits a moment and
    /// says whether that process is over.
    fn receive(
        mut self,
        expected: u32,
        mut ended: impl FnMut() -> bool,
    ) -> Result<Outcome, String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Pipes::{ConnectNamedPipe, GetNamedPipeClientProcessId};
        let handle = HANDLE(self.0.as_raw_handle());
        let mut json = Vec::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut connected = false;
        loop {
            // First ask whether it ended, then read what is left.
            let last = ended();
            if !connected {
                let mut client = 0u32;
                unsafe {
                    let _ = ConnectNamedPipe(handle, None);
                    if GetNamedPipeClientProcessId(handle, &mut client).is_err() {
                        client = 0;
                    }
                }
                if client != 0 && client != expected {
                    return Err("Another program answered for the administrator part.".into());
                }
                connected = client != 0;
            }
            if connected {
                while let Ok(n @ 1..) = self.0.read(&mut buf) {
                    json.extend_from_slice(&buf[..n]);
                }
            }
            if last {
                break;
            }
        }
        if json.is_empty() {
            return Err("The administrator part ended without a result.".into());
        }
        serde_json::from_slice::<Result<Outcome, String>>(&json)
            .map_err(|_| "The administrator part sent an unreadable result.".to_string())?
    }
}

/// The System32 folder, from Windows and not from the environment.
pub fn system_folder() -> Result<PathBuf, String> {
    let mut buf = [0u16; 260];
    let n =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) }
            as usize;
    if n == 0 || n >= buf.len() {
        return Err("Windows does not say where its system folder is.".into());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Would the administrator prompt keep the same user? For a standard user
/// somebody else signs in there, whose settings do not hold this user's
/// exclusion list.
fn same_user_after_prompt() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut kind = TOKEN_ELEVATION_TYPE::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevationType,
            Some(&mut kind as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && kind == TokenElevationTypeLimited
    }
}

/// 128 bits nobody can guess (the standard library seeds its hashers from
/// the random generator of Windows).
fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || {
        let state = std::collections::hash_map::RandomState::new();
        let mut h = state.build_hasher();
        h.write_u32(std::process::id());
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// Asks for administrator rights once and cleans these rules with them.
/// Blocks until that is done; call it on a thread of its own.
pub fn ask(ids: &[&str], has_exclusions: bool) -> Result<Outcome, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    sys::guard_write()?;
    super::not_in_tests();
    if has_exclusions && !same_user_after_prompt() {
        return Err(
            "Another account would answer the administrator prompt, and your exclusion list would \
             not apply there. These items were left alone."
                .into(),
        );
    }
    let token = token();
    let args = [FLAG, &ids.join(","), REPLY, &token].map(String::from);
    parse(&args)?;
    let listener = Listener::new(&token)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (verb, file, params) = (
        sys::wide("runas"),
        sys::wide(&exe.to_string_lossy()),
        sys::wide(&args.join(" ")),
    );
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut info).is_err() || info.hProcess.is_invalid() {
            return Err(
                "The administrator prompt was declined. These items were left alone.".into(),
            );
        }
        let process = info.hProcess;
        let result = listener.receive(GetProcessId(process), || {
            WaitForSingleObject(process, 50) == WAIT_OBJECT_0
        });
        let _ = CloseHandle(process);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::junk::RULES;

    fn call(parts: &[&str]) -> Result<(Vec<&'static Rule>, String), String> {
        parse(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn only_known_administrator_rules_get_through() {
        let t = "0123456789abcdef0123456789abcdef";
        let (rules, token) = call(&[FLAG, "windows-temp,windows-logs", REPLY, t]).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(token, t);
        for ids in [
            "",
            "C:\\Windows",
            "windows-temp,C:\\Users",
            "windows-temp;windows-logs",
            "..\\windows-temp",
            "windows-temp ",
            "WINDOWS-TEMP",
            "windows-temp,",
            "windows-temp,windows-temp",
            "user-temp",
            "chrome",
            "recycle-bin",
            "windows-old",
            "*",
        ] {
            assert!(call(&[FLAG, ids, REPLY, t]).is_err(), "{ids}");
        }
        for bad in [
            "",
            "..\\x",
            "0123456789abcdef0123456789abcdeg",
            "0123456789ABCDEF0123456789abcdef",
        ] {
            assert!(call(&[FLAG, "windows-temp", REPLY, bad]).is_err(), "{bad}");
        }
        assert!(call(&[FLAG, "windows-temp"]).is_err());
        assert!(call(&[FLAG, "windows-temp", REPLY, t, "--path"]).is_err());
        assert!(call(&["--clean", "windows-temp", REPLY, t]).is_err());
    }

    #[test]
    fn without_rights_or_with_a_bad_call_the_child_does_nothing() {
        assert_eq!(child(&["--clean-elevated".into()]), EXIT_BAD_CALL);
        let args = [FLAG, "C:\\", REPLY, "0123456789abcdef0123456789abcdef"];
        assert_eq!(child(&args.map(String::from)), EXIT_BAD_CALL);
    }

    #[test]
    fn tokens_are_accepted_by_our_own_check_and_differ() {
        let (a, b) = (token(), token());
        assert_ne!(a, b);
        let ids: Vec<&str> = RULES
            .iter()
            .filter(|r| r.admin && r.cleanable())
            .map(|r| r.id)
            .collect();
        assert!(call(&[FLAG, &ids.join(","), REPLY, &a]).is_ok());
    }

    #[test]
    fn a_result_travels_through_the_pipe_and_strangers_are_refused() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let mut sent = Outcome::default();
        for i in 0..3000 {
            // More than the pipe holds at once.
            sent.rules.push(crate::junk::RuleOutcome {
                id: format!("rule-{i}"),
                freed: i,
                note: Some("x".repeat(50)),
                ..Default::default()
            });
        }
        let run = |pid: u32| {
            let token = token();
            let listener = Listener::new(&token).unwrap();
            let (done, result) = (AtomicBool::new(false), Ok(sent.clone()));
            std::thread::scope(|s| {
                s.spawn(|| {
                    let _ = connect(&token).and_then(|p| send(p, &result));
                    done.store(true, Ordering::SeqCst);
                });
                listener.receive(pid, || {
                    std::thread::sleep(Duration::from_millis(5));
                    done.load(Ordering::SeqCst)
                })
            })
        };
        assert_eq!(run(std::process::id()).unwrap(), sent);
        assert!(run(1).unwrap_err().contains("Another program"));
        // The other side never came.
        let listener = Listener::new(&token()).unwrap();
        let said = listener.receive(1, || true).unwrap_err();
        assert!(said.contains("without a result"));
    }
}
