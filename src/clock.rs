use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, FILETIME, SYSTEMTIME};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::SystemInformation::{GetSystemTimePreciseAsFileTime, SetSystemTime};
#[cfg(test)]
use windows_sys::Win32::System::SystemInformation::GetSystemTime;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

const FILETIME_UNIX_DELTA_100NS: i128 = 11_644_473_600 * 10_000_000;
const ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;
const ERROR_ACCESS_DENIED: u32 = 5;

pub fn now_unix_ns() -> i128 {
    let mut filetime = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { GetSystemTimePreciseAsFileTime(&mut filetime) };
    filetime_to_unix_ns(filetime)
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut length = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

pub fn set_unix_ns(unix_ns: i128) -> Result<(), String> {
    enable_systemtime_privilege()?;
    apply_system_time(unix_ns)
}

/// Enable `SeSystemtimePrivilege` first, then read the clock and add `offset_ns`.
/// Reading the clock before the privilege call would bake that delay into the step.
pub fn adjust_by_ns(offset_ns: i128) -> Result<(), String> {
    enable_systemtime_privilege()?;
    let target = now_unix_ns().saturating_add(offset_ns);
    apply_system_time(target)
}

fn apply_system_time(unix_ns: i128) -> Result<(), String> {
    // SYSTEMTIME only stores milliseconds.
    let rounded = round_to_millis(unix_ns);
    let filetime = unix_ns_to_filetime(rounded)?;
    let mut system = zero_systemtime();
    unsafe {
        if FileTimeToSystemTime(&filetime, &mut system) == 0 {
            return Err(format!("Could not convert the corrected time (Windows error {}).", GetLastError()));
        }
        if SetSystemTime(&system) == 0 {
            return Err(set_time_error(GetLastError()));
        }
    }
    Ok(())
}

pub fn systemtime_from_unix_ns(unix_ns: i128) -> Result<SYSTEMTIME, String> {
    let filetime = unix_ns_to_filetime(unix_ns)?;
    let mut system = zero_systemtime();
    unsafe {
        if FileTimeToSystemTime(&filetime, &mut system) == 0 {
            return Err(format!("Could not convert the time (Windows error {}).", GetLastError()));
        }
    }
    Ok(system)
}

pub fn format_local_from_unix_ns(unix_ns: i128) -> String {
    let Ok(utc) = systemtime_from_unix_ns(unix_ns) else {
        return "--".to_string();
    };
    let mut local = zero_systemtime();
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) };
    let shown = if ok == 0 { utc } else { local };
    format!(
        "{:04}-{:02}-{:02}  {:02}:{:02}:{:02}",
        shown.wYear, shown.wMonth, shown.wDay, shown.wHour, shown.wMinute, shown.wSecond
    )
}

#[cfg(test)]
pub fn utc_system_time() -> SYSTEMTIME {
    let mut system = zero_systemtime();
    unsafe { GetSystemTime(&mut system) };
    system
}

fn enable_systemtime_privilege() -> Result<(), String> {
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Err(set_time_error(GetLastError()));
        }
        let mut luid = windows_sys::Win32::Foundation::LUID { LowPart: 0, HighPart: 0 };
        let name: Vec<u16> = "SeSystemtimePrivilege".encode_utf16().chain(std::iter::once(0)).collect();
        if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
            let error = GetLastError();
            CloseHandle(token);
            return Err(set_time_error(error));
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        // AdjustTokenPrivileges can return success and still report a failure
        // through GetLastError. ERROR_NOT_ALL_ASSIGNED means the privilege is
        // not on this token.
        if AdjustTokenPrivileges(token, 0, &privileges, 0, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            let error = GetLastError();
            CloseHandle(token);
            return Err(set_time_error(error));
        }
        let error = GetLastError();
        CloseHandle(token);
        if error == ERROR_NOT_ALL_ASSIGNED {
            return Err(set_time_error(error));
        }
        Ok(())
    }
}

fn set_time_error(code: u32) -> String {
    match code {
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD | ERROR_NOT_ALL_ASSIGNED => {
            "Administrator approval is required to set the clock.".to_string()
        }
        _ => format!("Windows did not set the clock (error {code})."),
    }
}

fn round_to_millis(ns: i128) -> i128 {
    if ns >= 0 {
        (ns + 500_000) / 1_000_000 * 1_000_000
    } else {
        (ns - 500_000) / 1_000_000 * 1_000_000
    }
}

fn filetime_to_unix_ns(filetime: FILETIME) -> i128 {
    let ticks = ((filetime.dwHighDateTime as u64) << 32) | filetime.dwLowDateTime as u64;
    (ticks as i128 - FILETIME_UNIX_DELTA_100NS) * 100
}

fn unix_ns_to_filetime(ns: i128) -> Result<FILETIME, String> {
    let ticks = ns.div_euclid(100) + FILETIME_UNIX_DELTA_100NS;
    if ticks < 0 || ticks > u64::MAX as i128 {
        return Err("The corrected time is outside the range Windows can set.".to_string());
    }
    let ticks = ticks as u64;
    Ok(FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    })
}

fn zero_systemtime() -> SYSTEMTIME {
    SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_utc_instant_converts_through_windows() {
        let ns = 1_793_145_600_i128 * 1_000_000_000;
        let system = systemtime_from_unix_ns(ns).unwrap();
        assert_eq!(system.wYear, 2026);
        assert_eq!(system.wMonth, 10);
        assert_eq!(system.wDay, 28);
        assert_eq!(system.wHour, 0);
        assert_eq!(system.wMinute, 0);
        assert_eq!(system.wSecond, 0);
    }

    #[test]
    fn current_conversion_matches_get_system_time() {
        let converted = systemtime_from_unix_ns(now_unix_ns()).unwrap();
        let actual = utc_system_time();
        assert_eq!(converted.wYear, actual.wYear);
        assert_eq!(converted.wMonth, actual.wMonth);
        assert_eq!(converted.wDay, actual.wDay);
        let converted_s = i32::from(converted.wHour) * 3600 + i32::from(converted.wMinute) * 60 + i32::from(converted.wSecond);
        let actual_s = i32::from(actual.wHour) * 3600 + i32::from(actual.wMinute) * 60 + i32::from(actual.wSecond);
        let delta = (converted_s - actual_s).abs();
        assert!(delta <= 2, "converted {converted_s} actual {actual_s}");
    }
}
