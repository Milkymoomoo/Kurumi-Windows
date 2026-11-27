#![cfg_attr(not(test), windows_subsystem = "windows")]

mod clock;
mod config;
mod format;
mod ntp;
mod sync;
mod ui;
mod util;

use std::collections::HashSet;
use std::net::{IpAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Console::{
    AttachConsole, GetStdHandle, SetConsoleOutputCP, WriteConsoleW, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadImageW, RegisterClassExW, UnregisterClassW, CS_HREDRAW,
    CS_VREDRAW, HICON, IMAGE_ICON, LR_SHARED, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::config::{DEFAULT_SERVER, VERSION};
use crate::ui::WM_TRAY;
use crate::util::wide;

const HELP: &str = "\
Kurumi.exe
    Open the window and sync the clock once a minute.

Kurumi.exe --check [server]
    Ask one time server whether it is live. The default is pool.ntp.org.

Kurumi.exe --self-test
    Run the built-in checks and print PASS or FAIL.

Kurumi.exe --no-elevate
    Open the window without asking for administrator approval.

Kurumi.exe --help
    Show this text.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse(&args) {
        Cmd::Help => {
            emit(&help_text());
            0
        }
        Cmd::Check(host) => cmd_check(&host),
        Cmd::SelfTest => cmd_self_test(),
        Cmd::Gui { elevate } => ui::run_gui(elevate),
        Cmd::Unknown(arg) => {
            ui::message_box(&format!("Kurumi does not recognize \"{arg}\".\n\n{}", help_text()), true);
            1
        }
    };
    std::process::exit(code);
}

enum Cmd {
    Help,
    Check(String),
    SelfTest,
    Gui { elevate: bool },
    Unknown(String),
}

fn parse(args: &[String]) -> Cmd {
    if args.is_empty() {
        return Cmd::Gui { elevate: true };
    }
    match args[0].as_str() {
        "--help" | "-h" | "/?" if args.len() == 1 => Cmd::Help,
        "--help" | "-h" | "/?" => Cmd::Unknown(args[1].clone()),
        "--check" if args.len() == 1 => Cmd::Check(DEFAULT_SERVER.to_string()),
        "--check" if args.len() == 2 => Cmd::Check(args[1].clone()),
        "--check" => Cmd::Unknown(args[2].clone()),
        "--self-test" if args.len() == 1 => Cmd::SelfTest,
        "--self-test" => Cmd::Unknown(args[1].clone()),
        "--no-elevate" if args.len() == 1 => Cmd::Gui { elevate: false },
        "--no-elevate" => Cmd::Unknown(args[1].clone()),
        other => Cmd::Unknown(other.to_string()),
    }
}

fn help_text() -> String {
    format!("Kurumi {VERSION}\n\n{HELP}")
}

fn cmd_check(host: &str) -> i32 {
    match ntp::measure(host) {
        Ok(sample) => {
            let text = format::check_live(
                host,
                sample.stratum,
                &ntp::format_reference(sample.stratum, sample.reference_id),
                sample.delay_ns,
                sample.version,
                -sample.offset_ns,
                sample.leap,
            );
            emit(&text);
            0
        }
        Err(error) => {
            emit(&format::check_down(host, &error.to_string()));
            1
        }
    }
}

struct Report {
    failed: bool,
}

impl Report {
    fn record(&mut self, name: &str, result: Result<String, String>) {
        match result {
            Ok(detail) if detail.is_empty() => emit(&format!("PASS {name}")),
            Ok(detail) => emit(&format!("PASS {name}: {detail}")),
            Err(error) => {
                self.failed = true;
                emit(&format!("FAIL {name}: {error}"));
            }
        }
    }
}

fn cmd_self_test() -> i32 {
    let mut report = Report { failed: false };
    report.record("icon-tray", probe_icons_and_tray());
    report.record("dns", dns_agrees());
    report.record("bad-host", bad_host());
    let pool = live_server("pool.ntp.org");
    let cloudflare = live_server("time.cloudflare.com");
    let agreement = match (&pool, &cloudflare) {
        (Ok(left), Ok(right)) => servers_agree(left, right),
        _ => Err("both servers have to answer before they can be compared".to_string()),
    };
    report.record("pool.ntp.org", pool.map(|sample| sample_summary(&sample)));
    report.record("time.cloudflare.com", cloudflare.map(|sample| sample_summary(&sample)));
    report.record("servers-agree", agreement);
    report.record("clock-guard", clock_guard());
    if report.failed {
        emit("SELFTEST FAIL");
        1
    } else {
        emit("SELFTEST PASS");
        0
    }
}

fn sample_summary(sample: &ntp::NtpSample) -> String {
    format!(
        "stratum {} delay {} ns offset {} ns",
        sample.stratum, sample.delay_ns, sample.offset_ns
    )
}

fn live_server(host: &str) -> Result<ntp::NtpSample, String> {
    let sample = ntp::measure(host).map_err(|error| error.to_string())?;
    if sample.delay_ns < 0 || sample.delay_ns >= 5_000_000_000 {
        return Err(format!("round trip was {} ns", sample.delay_ns));
    }
    let time = clock::systemtime_from_unix_ns(sample.server_unix_ns)?;
    if !(2024..=2040).contains(&time.wYear) {
        return Err(format!("server year was {}", time.wYear));
    }
    Ok(sample)
}

fn servers_agree(left: &ntp::NtpSample, right: &ntp::NtpSample) -> Result<String, String> {
    let delta = (left.server_unix_ns - right.server_unix_ns).abs();
    if delta >= 5_000_000_000 {
        return Err(format!("server clocks differ by {delta} ns"));
    }
    Ok(format!("server clocks differ by {delta} ns"))
}

fn dns_agrees() -> Result<String, String> {
    let ours = ntp::resolve_with_timeout("time.cloudflare.com", Duration::from_secs(5)).map_err(|error| error.to_string())?;
    let theirs = ("time.cloudflare.com", ntp::NTP_PORT)
        .to_socket_addrs()
        .map_err(|error| error.to_string())?
        .collect::<Vec<_>>();
    let ours_ips: HashSet<IpAddr> = ours.iter().map(|addr| addr.ip()).collect();
    let their_ips: HashSet<IpAddr> = theirs.iter().map(|addr| addr.ip()).collect();
    if ours_ips.is_empty() || their_ips.is_empty() || ours_ips.is_disjoint(&their_ips) {
        return Err(format!("resolver {ours_ips:?} standard library {their_ips:?}"));
    }
    Ok(format!("{} address(es) overlap", ours_ips.intersection(&their_ips).count()))
}

fn bad_host() -> Result<String, String> {
    match ntp::measure("not a host") {
        Err(ntp::NtpError::BadHost) => Ok(String::new()),
        Err(error) => Err(error.to_string()),
        Ok(_) => Err("an invalid name was accepted".to_string()),
    }
}

fn clock_guard() -> Result<String, String> {
    if clock::is_elevated() {
        return Ok("skipped SetSystemTime because this process is elevated".to_string());
    }
    let before = clock::now_unix_ns();
    let started = Instant::now();
    let result = clock::set_unix_ns(before);
    let after = clock::now_unix_ns();
    let _ = started;
    if (after - before).abs() >= 5_000_000_000 {
        return Err(format!("the clock jumped by {} ns", (after - before).abs()));
    }
    match result {
        Err(error) if error.contains("Administrator") => {
            Ok("set was denied and the clock did not jump".to_string())
        }
        Ok(()) => Err("SetSystemTime succeeded without elevation".to_string()),
        Err(error) => Err(error),
    }
}

fn probe_icons_and_tray() -> Result<String, String> {
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let icon = LoadImageW(instance, 1 as _, IMAGE_ICON, 0, 0, LR_SHARED) as HICON;
        if icon.is_null() {
            return Err("the program icon did not load".to_string());
        }
        let class = wide("Kurumi.Probe");
        let mut window_class = std::mem::zeroed::<WNDCLASSEXW>();
        window_class.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        window_class.style = CS_HREDRAW | CS_VREDRAW;
        window_class.lpfnWndProc = Some(probe_wndproc);
        window_class.hInstance = instance;
        window_class.hIcon = icon;
        window_class.lpszClassName = class.as_ptr();
        let atom = RegisterClassExW(&window_class);
        if atom == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("probe window class was not registered (error {})", GetLastError()));
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            wide("Kurumi").as_ptr(),
            WS_POPUP,
            0,
            0,
            100,
            100,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(format!("probe window was not created (error {})", GetLastError()));
        }
        let mut data = std::mem::zeroed::<NOTIFYICONDATAW>();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = icon;
        let tip = wide("Kurumi");
        let count = tip.len().min(data.szTip.len());
        data.szTip[..count].copy_from_slice(&tip[..count]);
        let added = Shell_NotifyIconW(NIM_ADD, &data) != 0;
        let add_error = GetLastError();
        ui::delete_tray_icon(hwnd);
        DestroyWindow(hwnd);
        UnregisterClassW(class.as_ptr(), instance);
        if !added {
            return Err(format!("tray icon was not added (error {add_error})"));
        }
        Ok(String::new())
    }
}

unsafe extern "system" fn probe_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn emit(text: &str) {
    let mut line = text.replace('\n', "\r\n");
    if !line.ends_with("\r\n") {
        line.push_str("\r\n");
    }
    unsafe {
        let mut handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if !valid_handle(handle) {
            if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
                SetConsoleOutputCP(65001);
                handle = GetStdHandle(STD_OUTPUT_HANDLE);
            }
        }
        if !valid_handle(handle) {
            return;
        }
        let wide_line = wide(&line);
        let chars = wide_line.len().saturating_sub(1) as u32;
        let mut written = 0u32;
        if WriteConsoleW(handle, wide_line.as_ptr(), chars, &mut written, std::ptr::null()) == 0 {
            let bytes = line.as_bytes();
            let mut file_written = 0u32;
            WriteFile(handle, bytes.as_ptr(), bytes.len() as u32, &mut file_written, std::ptr::null_mut());
        }
    }
}

fn valid_handle(handle: windows_sys::Win32::Foundation::HANDLE) -> bool {
    !handle.is_null() && handle != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        assert!(matches!(parse(&[]), Cmd::Gui { elevate: true }));
        assert!(matches!(parse(&["--no-elevate".into()]), Cmd::Gui { elevate: false }));
        assert!(matches!(parse(&["--check".into()]), Cmd::Check(host) if host == "pool.ntp.org"));
        assert!(matches!(parse(&["--check".into(), "time.google.com".into()]), Cmd::Check(host) if host == "time.google.com"));
        assert!(matches!(parse(&["--self-test".into()]), Cmd::SelfTest));
        assert!(matches!(parse(&["--help".into()]), Cmd::Help));
        assert!(matches!(parse(&["-h".into()]), Cmd::Help));
        assert!(matches!(parse(&["/?".into()]), Cmd::Help));
        assert!(matches!(parse(&["--wat".into()]), Cmd::Unknown(_)));
        assert!(matches!(parse(&["--check".into(), "a".into(), "b".into()]), Cmd::Unknown(_)));
    }
}
