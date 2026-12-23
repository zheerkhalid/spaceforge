//! Small pure helpers: sizes, counts, dates, paths.

/// Human readable size, e.g. `1.4 GB` (binary units, as Explorer shows them).
pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else if v >= 99.95 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// A signed size difference, e.g. `+1.4 GB` or `-12.0 MB`.
pub fn fmt_delta(delta: i64) -> String {
    let sign = match delta {
        d if d > 0 => "+",
        d if d < 0 => "-",
        _ => "",
    };
    format!("{sign}{}", fmt_size(delta.unsigned_abs()))
}

/// `1234567` becomes `1,234,567`.
pub fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Percentage of `part` in `whole`, 0.0 when `whole` is 0.
pub fn percent(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 100.0 / whole as f64) as f32
    }
}

/// `12.3 %`, `<0.1 %`, `100 %`.
pub fn fmt_percent(p: f32) -> String {
    if p >= 99.95 {
        "100 %".into()
    } else if p > 0.0 && p < 0.05 {
        "<0.1 %".into()
    } else {
        format!("{p:.1} %")
    }
}

/// Windows FILETIME (100 ns ticks since 1601) to Unix seconds.
pub fn filetime_to_unix(ft: u64) -> i64 {
    (ft / 10_000_000) as i64 - 11_644_473_600
}

/// Writes a file in one step: what was there before stays until the new
/// content is complete, so a full disk or a crash never leaves half a file.
pub fn write_file<T>(
    path: &std::path::Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut temp = path.as_os_str().to_os_string();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = std::path::PathBuf::from(temp);
    let write = || {
        let mut file = std::fs::File::create(&temp)?;
        let out = fill(&mut file)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(out)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Seconds since 1970, UTC.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Civil date from days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

/// `2026-01-31` for a Unix time shifted by `offset_secs` (the local UTC offset).
/// Empty for 0 / unknown times.
pub fn fmt_date(unix: i64, offset_secs: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let (y, m, d) = civil_from_days((unix + offset_secs).div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `2026-01-31 14:05`.
pub fn fmt_datetime(unix: i64, offset_secs: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let t = unix + offset_secs;
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s % 3600 / 60)
}

/// "3 days", "5 months", "2.5 years": how long ago `unix` was, seen from `now`.
pub fn fmt_age(unix: i64, now: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let days = (now - unix).max(0) / 86_400;
    match days {
        0 => "today".into(),
        1 => "1 day".into(),
        2..=59 => format!("{days} days"),
        60..=729 => format!("{} months", days / 30),
        _ => format!("{:.1} years", days as f64 / 365.25),
    }
}

/// Duration as `850 ms`, `3.2 s`, `2 min 05 s`.
pub fn fmt_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        format!("{} min {:02} s", ms / 60_000, ms % 60_000 / 1000)
    }
}

/// Prefixes a path with `\\?\` so that Win32 accepts more than 260 characters.
pub fn long_path(p: &str) -> String {
    if p.starts_with("\\\\?\\") {
        p.to_string()
    } else if let Some(unc) = p.strip_prefix("\\\\") {
        format!("\\\\?\\UNC\\{unc}")
    } else {
        format!("\\\\?\\{p}")
    }
}

/// Normalises what the user typed or picked into a scan root: backslashes,
/// no quotes, `C:` becomes `C:\`, no trailing separator on folders.
pub fn normalize_root(p: &str) -> String {
    let mut s = p.trim().trim_matches('"').trim().replace('/', "\\");
    if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
        s = format!("\\\\{rest}");
    } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
        s = rest.to_string();
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let mut t = String::with_capacity(s.len() + 1);
        t.push(b[0].to_ascii_uppercase() as char);
        t.push_str(&s[1..]);
        s = t;
    }
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Is this a drive root such as `C:\`?
pub fn is_drive_root(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Escapes text for HTML.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Case-insensitive wildcard match with `*` and `?`. A pattern without
/// wildcards matches when it is contained in the text. `pattern_lower` must
/// already be lower case.
pub fn wildcard_match(pattern_lower: &str, text: &str) -> bool {
    if !pattern_lower.contains(['*', '?']) {
        return contains_ignore_case(text, pattern_lower);
    }
    if pattern_lower.is_ascii() && text.is_ascii() {
        // The common case, without allocating.
        return glob(
            pattern_lower.as_bytes(),
            text.as_bytes(),
            |c| *c == b'*',
            |c| *c == b'?',
            |p, t| *p == t.to_ascii_lowercase(),
        );
    }
    let p: Vec<char> = pattern_lower.chars().collect();
    let t: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    glob(&p, &t, |c| *c == '*', |c| *c == '?', |p, t| p == t)
}

/// Iterative wildcard matching with backtracking to the last star.
fn glob<T>(
    p: &[T],
    t: &[T],
    is_star: impl Fn(&T) -> bool,
    is_any: impl Fn(&T) -> bool,
    same: impl Fn(&T, &T) -> bool,
) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && !is_star(&p[pi]) && (is_any(&p[pi]) || same(&p[pi], &t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && is_star(&p[pi]) {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && is_star(&p[pi]) {
        pi += 1;
    }
    pi == p.len()
}

/// Does `text` contain `needle_lower` (already lower case), ignoring case?
pub fn contains_ignore_case(text: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_lower.is_ascii() {
        let (t, n) = (text.as_bytes(), needle_lower.as_bytes());
        if n.len() > t.len() {
            return false;
        }
        return t
            .windows(n.len())
            .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b));
    }
    text.to_lowercase().contains(needle_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_counts() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(1023), "1023 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(250 * 1024 * 1024), "250 MB");
        assert_eq!(fmt_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        assert_eq!(fmt_size(1024 * 1024 * 1024 * 1024 * 3), "3.0 TB");
        assert_eq!(fmt_delta(-1536), "-1.5 KB");
        assert_eq!(fmt_delta(1536), "+1.5 KB");
        assert_eq!(fmt_delta(0), "0 B");
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1000), "1,000");
        assert_eq!(fmt_count(1234567), "1,234,567");
        assert_eq!(fmt_percent(percent(1, 3)), "33.3 %");
        assert_eq!(fmt_percent(100.0), "100 %");
        assert_eq!(fmt_percent(0.01), "<0.1 %");
        assert_eq!(percent(5, 0), 0.0);
    }

    #[test]
    fn dates_and_ages() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10957), (2000, 1, 1));
        assert_eq!(civil_from_days(19782), (2024, 2, 29));
        assert_eq!(fmt_date(951_782_400, 0), "2000-02-29");
        assert_eq!(fmt_date(0, 0), "");
        assert_eq!(fmt_datetime(951_782_400 + 3661, 0), "2000-02-29 01:01");
        // A positive UTC offset can move the date forward.
        assert_eq!(fmt_date(951_782_400 + 23 * 3600, 3 * 3600), "2000-03-01");
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), 0);
        assert_eq!(filetime_to_unix(125_911_584_000_000_000), 946_684_800);
        let now = 1_000_000_000;
        assert_eq!(fmt_age(now, now), "today");
        assert_eq!(fmt_age(now - 3 * 86_400, now), "3 days");
        assert_eq!(fmt_age(now - 90 * 86_400, now), "3 months");
        assert_eq!(fmt_age(now - 1461 * 86_400, now), "4.0 years");
        assert_eq!(fmt_duration_ms(850), "850 ms");
        assert_eq!(fmt_duration_ms(3200), "3.2 s");
        assert_eq!(fmt_duration_ms(125_000), "2 min 05 s");
    }

    #[test]
    fn paths() {
        assert_eq!(normalize_root("c:"), "C:\\");
        // What a quoted drive root from the Explorer menu arrives as.
        assert_eq!(normalize_root("C:\""), "C:\\");
        assert_eq!(normalize_root("\"d:/Projects/\""), "D:\\Projects");
        assert_eq!(normalize_root("C:\\"), "C:\\");
        assert_eq!(normalize_root("\\\\?\\C:\\Temp\\"), "C:\\Temp");
        assert_eq!(normalize_root("\\\\?\\UNC\\nas\\share"), "\\\\nas\\share");
        assert!(is_drive_root("C:\\"));
        assert!(!is_drive_root("C:\\Temp"));
        assert_eq!(long_path("C:\\a"), "\\\\?\\C:\\a");
        assert_eq!(long_path("\\\\nas\\share\\a"), "\\\\?\\UNC\\nas\\share\\a");
        assert_eq!(long_path("\\\\?\\C:\\a"), "\\\\?\\C:\\a");
    }

    #[test]
    fn text_helpers() {
        assert_eq!(
            html_escape("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert!(wildcard_match("*.log", "Setup.LOG"));
        assert!(wildcard_match("set??.log", "Setup.log"));
        assert!(!wildcard_match("*.log", "setup.log.bak"));
        assert!(wildcard_match("setup", "My Setup File.exe"));
        assert!(wildcard_match("*", ""));
        assert!(!wildcard_match("a*b", "acd"));
        assert!(wildcard_match("*é?.txt", "CAFÉ1.TXT"));
        assert!(wildcard_match("a*b*c", "aXXbYYbZZc"));
        assert!(!wildcard_match("a?c", "ac"));
        assert!(wildcard_match("???", "abc"));
        assert!(contains_ignore_case("Ünïcode Report", "ünï"));
        assert!(contains_ignore_case("abc", ""));
        assert!(!contains_ignore_case("ab", "abc"));
    }
}
