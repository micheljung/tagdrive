//! Conflict copies: `<stem> (conflict <host> <YYYY-MM-DD>).<ext>` (plan §3.11).

use std::time::{SystemTime, UNIX_EPOCH};

/// Name of the conflict copy of `name` created now on this host.
pub fn conflict_name(name: &str) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    conflict_name_at(name, &host(), secs)
}

/// Name of the conflict copy of `name` for `host` at unix time `secs` (UTC date).
pub fn conflict_name_at(name: &str, host: &str, secs: u64) -> String {
    let (y, m, d) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(0));
    tagdrive_core::name::with_suffix(name, &format!("conflict {host} {y:04}-{m:02}-{d:02}"))
}

/// Short host name, restricted to characters valid in node names.
pub fn host() -> String {
    let raw = std::env::var("TAGDRIVE_CLI_HOST")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(system_host)
        .unwrap_or_else(|| "unknown".to_owned());
    let short = raw.split('.').next().unwrap_or("").trim();
    let clean: String = short
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(64)
        .collect();
    if clean.is_empty() {
        "unknown".to_owned()
    } else {
        clean
    }
}

#[cfg(unix)]
fn system_host() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for `buf.len()` bytes; gethostname writes at most that many.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok()
}

#[cfg(not(unix))]
fn system_host() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian calendar (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_names() {
        // 2026-12-22T10:00:00Z
        let t = 1_797_933_600;
        assert_eq!(
            conflict_name_at("report.pdf", "laptop", t),
            "report (conflict laptop 2026-12-22).pdf"
        );
        assert_eq!(
            conflict_name_at(".bashrc", "pc", 0),
            ".bashrc (conflict pc 1970-01-01)"
        );
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }
}
