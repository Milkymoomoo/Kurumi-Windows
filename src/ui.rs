//! Kurumi window, tray icon, and background time jobs.
//!
//! The window procedure must not keep a Rust reference to [`App`] across a
//! Win32 call that can send a nested message. Nested paints and size messages
//! go to `DefWindowProc`. Nested commands, timers, and job results are queued
//! and run after the outer call returns.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_CLASS_ALREADY_EXISTS, HWND,
    LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetSysColorBrush, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::BST_CHECKED;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsDialogMessageW, KillTimer, LoadCursorW, LoadImageW,
    MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TrackPopupMenu, TranslateMessage,
    ASFW_ANY, AllowSetForegroundWindow, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CBN_CLOSEUP, CBN_DROPDOWN, CBN_KILLFOCUS, CBN_SELCHANGE, CBS_AUTOHSCROLL, CBS_DROPDOWN,
    CBS_HASSTRINGS, CB_ADDSTRING, CB_ERR, CB_FINDSTRINGEXACT, CB_LIMITTEXT, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW,
    GWL_EXSTYLE, HICON, HMENU, HWND_TOP, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, IMAGE_ICON,
    LR_SHARED, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MF_STRING,
    MSG, MSGFLT_ALLOW, SC_MINIMIZE, SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYICON, SM_CYSCREEN, SM_CYSMICON,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOW, SW_SHOWNORMAL, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDBLCLK, WM_NULL,
    WM_RBUTTONUP, WM_SETFONT, WM_SETICON, WM_SYSCOMMAND, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::Win32::System::SystemServices::{SS_NOPREFIX as SS_NOPREFIX_STYLE, SS_NOTIFY as SS_NOTIFY_STYLE};

use crate::clock::is_elevated;
use crate::config::{self, normalize_server, Config, SERVERS, VERSION};
use crate::format::{self, format_offset};
use crate::ntp::{format_reference, measure, NtpSample};
use crate::sync::{self, SyncReport};
use crate::util::wide;

pub const CLASS_NAME: &str = "Kurumi.Window";
pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_APP_JOB: u32 = WM_APP + 2;
pub const WM_APP_SHOW: u32 = WM_APP + 3;
const WM_APP_QUIT: u32 = WM_APP + 4;

const ID_STATUS: i32 = 1001;
const ID_OWN_LABEL: i32 = 1002;
const ID_OWN_CLOCK: i32 = 1003;
const ID_NET_LABEL: i32 = 1004;
const ID_NET_CLOCK: i32 = 1005;
const ID_DIFFERENCE: i32 = 1006;
const ID_SERVER_LABEL: i32 = 1007;
const ID_COMBO: i32 = 1008;
const ID_CHECK: i32 = 1009;
const ID_CHECK_RESULT: i32 = 1010;
const ID_NEXT: i32 = 1011;
const ID_TRAY: i32 = 1012;
const ID_EXIT: i32 = 1013;
const ID_FIX: i32 = 1014;
const ID_LINK: i32 = 1015;

const TIMER_CLOCK: usize = 1;
const TIMER_SYNC: usize = 2;
const TIMER_FIRST: usize = 3;
const TRAY_ID: u32 = 1;
const BASE_W: i32 = 680;
const BASE_H: i32 = 450;
const LINK_COLOR: COLORREF = 0x00CC_6600;
const SYNC_EVERY: Duration = Duration::from_secs(60);

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static LINK_HWND: AtomicIsize = AtomicIsize::new(0);
static DEPTH: AtomicU32 = AtomicU32::new(0);
static DESTROYING: AtomicBool = AtomicBool::new(false);
static MUTEX: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<VecDeque<Deferred>> = Mutex::new(VecDeque::new());
static JOB: OnceLock<Mutex<Option<JobOutcome>>> = OnceLock::new();
static PANIC_HOOK: Once = Once::new();

struct Deferred {
    hwnd: isize,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
}

#[derive(Clone, Copy)]
enum JobKind {
    Sync,
    Check,
}

#[derive(Clone, Copy)]
enum Line {
    Status,
    Own,
    Net,
    Diff,
    Next,
    Check,
}

enum JobOutcome {
    Sync(SyncReport),
    Check(Result<NtpSample, String>),
}

struct Controls {
    status: HWND,
    own_label: HWND,
    own_clock: HWND,
    net_label: HWND,
    net_clock: HWND,
    difference: HWND,
    server_label: HWND,
    combo: HWND,
    check: HWND,
    check_result: HWND,
    next: HWND,
    tray: HWND,
    exit: HWND,
    fix: HWND,
    link: HWND,
}

struct Place {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

struct App {
    hwnd: HWND,
    dpi: u32,
    config: Config,
    saved: Config,
    offset_ns: Option<i128>,
    busy: bool,
    busy_sync: bool,
    next_sync: Instant,
    font_ui: HFONT,
    font_clock: HFONT,
    font_link: HFONT,
    tray_added: bool,
    controls: Controls,
    combo_place: Place,
    last_status: String,
    last_own: String,
    last_net: String,
    last_diff: String,
    last_next: String,
    last_check: String,
}

pub fn run_gui(elevate: bool) -> i32 {
    if let Some(hwnd) = find_main_window() {
        summon_existing(hwnd);
        return 0;
    }
    if elevate && !is_elevated() {
        return relaunch_elevated();
    }
    if !acquire_mutex() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Some(hwnd) = find_main_window() {
                summon_existing(hwnd);
                return 0;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        message_box(
            "Kurumi is already running, but its window could not be opened.",
            true,
        );
        return 1;
    }
    let config = config::load_from(&config::config_path());
    run(config)
}

pub fn message_box(text: &str, warning: bool) {
    let text_w = wide(text);
    let title = wide("Kurumi");
    let style = MB_OK
        | MB_SETFOREGROUND
        | MB_TOPMOST
        | if warning { MB_ICONWARNING } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text_w.as_ptr(), title.as_ptr(), style);
    }
}

pub fn delete_tray_icon(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let mut data = blank_notify(hwnd);
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
    let _ = &mut data;
}

fn run(config: Config) -> i32 {
    install_panic_hook();
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if register_class(instance).is_err() {
        message_box("Kurumi could not create its window class.", true);
        return 1;
    }
    let app = Box::new(App::new(config));
    APP.store(Box::into_raw(app), Ordering::SeqCst);
    let hwnd = create_main_window(instance);
    if hwnd.is_null() {
        free_app();
        message_box("Kurumi could not open its window.", true);
        return 1;
    }
    let mut message = unsafe { std::mem::zeroed::<MSG>() };
    loop {
        let code = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if code == 0 || code < 0 {
            break;
        }
        let window = WINDOW.load(Ordering::SeqCst) as HWND;
        let dialog = !window.is_null() && unsafe { IsDialogMessageW(window, &message) } != 0;
        if !dialog {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    0
}

fn find_main_window() -> Option<HWND> {
    let class = wide(CLASS_NAME);
    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if hwnd.is_null() {
        None
    } else {
        Some(hwnd)
    }
}

fn summon_existing(hwnd: HWND) {
    unsafe {
        AllowSetForegroundWindow(ASFW_ANY);
        PostMessageW(hwnd, WM_APP_SHOW, 0, 0);
    }
}

fn relaunch_elevated() -> i32 {
    let exe = current_exe_wide();
    let verb = wide("runas");
    let mut info = unsafe { std::mem::zeroed::<SHELLEXECUTEINFOW>() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = exe.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok != 0 {
        return 0;
    }
    let error = unsafe { GetLastError() };
    if error == ERROR_CANCELLED {
        message_box(
            "Administrator approval is required to set the clock. Kurumi will close.",
            true,
        );
    } else {
        message_box(
            &format!("Windows did not start Kurumi with administrator approval (error {error})."),
            true,
        );
    }
    1
}

fn current_exe_wide() -> Vec<u16> {
    let mut buffer = vec![0u16; 32768];
    let length = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 || length as usize >= buffer.len() {
        return wide("Kurumi.exe");
    }
    buffer.truncate(length as usize);
    buffer.push(0);
    buffer
}

fn acquire_mutex() -> bool {
    let name = wide("Local\\Kurumi.TimeSync.Mutex");
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle) };
        return false;
    }
    MUTEX.store(handle as isize, Ordering::SeqCst);
    true
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            delete_tray_icon(TRAY_HWND.load(Ordering::SeqCst) as HWND);
            previous(info);
        }));
    });
}

fn register_class(instance: windows_sys::Win32::Foundation::HINSTANCE) -> Result<(), ()> {
    let class = class_wide();
    let big = load_icon(instance, unsafe { GetSystemMetrics(SM_CXICON) }, unsafe { GetSystemMetrics(SM_CYICON) });
    let small = load_icon(
        instance,
        unsafe { GetSystemMetrics(SM_CXSMICON) },
        unsafe { GetSystemMetrics(SM_CYSMICON) },
    );
    let mut window_class = unsafe { std::mem::zeroed::<WNDCLASSEXW>() };
    window_class.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    window_class.style = CS_HREDRAW | CS_VREDRAW;
    window_class.lpfnWndProc = Some(wndproc);
    window_class.hInstance = instance;
    window_class.hIcon = big;
    window_class.hCursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) };
    window_class.hbrBackground = (COLOR_BTNFACE + 1) as _;
    window_class.lpszClassName = class.as_ptr();
    window_class.hIconSm = small;
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom != 0 {
        return Ok(());
    }
    if unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS {
        Ok(())
    } else {
        Err(())
    }
}

fn create_main_window(instance: windows_sys::Win32::Foundation::HINSTANCE) -> HWND {
    let class = class_wide();
    let title = wide("Kurumi");
    let tray = unsafe { (*APP.load(Ordering::SeqCst)).config.tray };
    let ex = ex_style(tray);
    unsafe {
        CreateWindowExW(
            ex,
            class.as_ptr(),
            title.as_ptr(),
            window_style(),
            0,
            0,
            680,
            450,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    }
}

fn window_style() -> WINDOW_STYLE {
    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
}

fn ex_style(tray: bool) -> WINDOW_EX_STYLE {
    let mut style = WS_EX_TOPMOST;
    if tray {
        style |= WS_EX_TOOLWINDOW;
    } else {
        style |= WS_EX_APPWINDOW;
    }
    style
}

fn class_wide() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| wide(CLASS_NAME))
}

fn load_icon(instance: windows_sys::Win32::Foundation::HINSTANCE, cx: i32, cy: i32) -> HICON {
    unsafe { LoadImageW(instance, 1 as _, IMAGE_ICON, cx, cy, LR_SHARED) as HICON }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CTLCOLORSTATIC {
        return paint_link(hwnd, wparam, lparam);
    }
    if msg == WM_DESTROY {
        on_destroy();
        return 0;
    }
    if DEPTH.load(Ordering::SeqCst) > 0 {
        if deferrable(msg) {
            queue_message(hwnd, msg, wparam, lparam);
            return 0;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    #[cfg(debug_assertions)]
    {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| enter_dispatch(hwnd, msg, wparam, lparam)));
        match result {
            Ok(value) => value,
            Err(_) => {
                DEPTH.store(0, Ordering::SeqCst);
                delete_tray_icon(TRAY_HWND.load(Ordering::SeqCst) as HWND);
                std::process::abort();
            }
        }
    }
    #[cfg(not(debug_assertions))]
    {
        enter_dispatch(hwnd, msg, wparam, lparam)
    }
}

fn enter_dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DEPTH.fetch_add(1, Ordering::SeqCst);
    let result = dispatch(hwnd, msg, wparam, lparam);
    finish_message();
    result
}

fn finish_message() {
    DEPTH.fetch_sub(1, Ordering::SeqCst);
    loop {
        if DEPTH.load(Ordering::SeqCst) != 0 {
            return;
        }
        if DESTROYING.swap(false, Ordering::SeqCst) {
            free_app();
            unsafe { PostQuitMessage(0) };
            return;
        }
        let Some(item) = pop_pending() else {
            return;
        };
        if APP.load(Ordering::SeqCst).is_null() {
            return;
        }
        DEPTH.store(1, Ordering::SeqCst);
        dispatch(item.hwnd as HWND, item.msg, item.wparam, item.lparam);
        DEPTH.store(0, Ordering::SeqCst);
    }
}

fn deferrable(msg: u32) -> bool {
    matches!(
        msg,
        WM_TIMER | WM_COMMAND | WM_CLOSE | WM_SYSCOMMAND | WM_DPICHANGED | WM_TRAY | WM_APP_JOB | WM_APP_SHOW | WM_APP_QUIT
    )
}

fn queue_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    let mut pending = PENDING.lock().unwrap_or_else(|error| error.into_inner());
    pending.push_back(Deferred { hwnd: hwnd as isize, msg, wparam, lparam });
}

fn pop_pending() -> Option<Deferred> {
    let mut pending = PENDING.lock().unwrap_or_else(|error| error.into_inner());
    pending.pop_front()
}

fn on_destroy() {
    DESTROYING.store(true, Ordering::SeqCst);
    if DEPTH.load(Ordering::SeqCst) == 0 {
        free_app();
        unsafe { PostQuitMessage(0) };
        DESTROYING.store(false, Ordering::SeqCst);
    }
}

fn free_app() {
    let ptr = APP.swap(std::ptr::null_mut(), Ordering::SeqCst);
    if ptr.is_null() {
        return;
    }
    let app = unsafe { Box::from_raw(ptr) };
    app.shutdown();
    drop(app);
    WINDOW.store(0, Ordering::SeqCst);
    TRAY_HWND.store(0, Ordering::SeqCst);
    LINK_HWND.store(0, Ordering::SeqCst);
}

fn paint_link(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if lparam != LINK_HWND.load(Ordering::SeqCst) {
        return unsafe { DefWindowProcW(hwnd, WM_CTLCOLORSTATIC, wparam, lparam) };
    }
    let dc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
    unsafe {
        SetTextColor(dc, LINK_COLOR);
        SetBkMode(dc, TRANSPARENT as i32);
        GetSysColorBrush(COLOR_BTNFACE) as LRESULT
    }
}

fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = APP.load(Ordering::SeqCst);
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match msg {
        WM_CREATE => {
            let ok = unsafe { (*ptr).on_create(hwnd) };
            if ok {
                0
            } else {
                -1
            }
        }
        WM_CLOSE => {
            let hide = unsafe { (*ptr).tray_checked() };
            if hide {
                unsafe { (*ptr).hide_to_tray() };
            } else {
                unsafe { DestroyWindow(hwnd) };
            }
            0
        }
        WM_SYSCOMMAND => {
            let minimize = (wparam & 0xFFF0) == SC_MINIMIZE as usize;
            if minimize && unsafe { (*ptr).tray_checked() } {
                unsafe { (*ptr).hide_to_tray() };
                0
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as u16;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            unsafe { (*ptr).on_command(id, code) };
            0
        }
        WM_TIMER => {
            unsafe { (*ptr).on_timer(wparam) };
            0
        }
        WM_APP_JOB => {
            unsafe { (*ptr).on_job() };
            0
        }
        WM_APP_SHOW => {
            unsafe { (*ptr).summon() };
            0
        }
        WM_TRAY => {
            let event = lparam as u32;
            if event == WM_LBUTTONDBLCLK {
                unsafe { (*ptr).summon() };
            } else if event == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            0
        }
        WM_APP_QUIT => {
            if !DESTROYING.load(Ordering::SeqCst) {
                unsafe { DestroyWindow(hwnd) };
            }
            0
        }
        WM_DPICHANGED => {
            let dpi = ((wparam >> 16) & 0xFFFF) as u32;
            unsafe { (*ptr).on_dpi(dpi, lparam as *const RECT) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl App {
    fn new(config: Config) -> Self {
        Self {
            hwnd: std::ptr::null_mut(),
            dpi: 96,
            saved: config.clone(),
            config,
            offset_ns: None,
            busy: false,
            busy_sync: false,
            next_sync: Instant::now(),
            font_ui: std::ptr::null_mut(),
            font_clock: std::ptr::null_mut(),
            font_link: std::ptr::null_mut(),
            tray_added: false,
            controls: Controls::empty(),
            combo_place: Place { x: 0, y: 0, w: 0, h: 0 },
            last_status: String::new(),
            last_own: String::new(),
            last_net: String::new(),
            last_diff: String::new(),
            last_next: String::new(),
            last_check: String::new(),
        }
    }

    fn on_create(&mut self, hwnd: HWND) -> bool {
        self.hwnd = hwnd;
        WINDOW.store(hwnd as isize, Ordering::SeqCst);
        let mut dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi < 96 {
            dpi = unsafe { GetDpiForSystem() };
        }
        if dpi < 96 {
            dpi = 96;
        }
        self.dpi = dpi;
        self.rebuild_fonts();
        if !self.create_controls() {
            return false;
        }
        LINK_HWND.store(self.controls.link as isize, Ordering::SeqCst);
        self.fill_combo();
        if self.config.tray {
            self.set_check(true);
        }
        self.layout();
        self.resize_and_center();
        self.apply_icons();
        unsafe {
            ChangeWindowMessageFilterEx(hwnd, WM_APP_SHOW, MSGFLT_ALLOW, std::ptr::null_mut());
        }
        self.set_status("Ready.");
        self.set_line(Line::Check, "Use Check server to test the selected time server.");
        if !self.add_tray() {
            self.set_status("The tray icon could not be added.");
            if self.config.tray {
                self.set_check(false);
                self.set_taskbar_button(true);
            }
        }
        self.refresh_clocks();
        self.next_sync = Instant::now() + Duration::from_millis(400);
        unsafe {
            SetTimer(hwnd, TIMER_CLOCK, 200, None);
            SetTimer(hwnd, TIMER_FIRST, 400, None);
        }
        if !self.tray_checked() {
            unsafe {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
            }
        }
        true
    }

    fn shutdown(&self) {
        delete_tray_icon(self.hwnd);
        unsafe {
            KillTimer(self.hwnd, TIMER_CLOCK);
            KillTimer(self.hwnd, TIMER_SYNC);
            KillTimer(self.hwnd, TIMER_FIRST);
            for font in [self.font_ui, self.font_clock, self.font_link] {
                if !font.is_null() {
                    DeleteObject(font as HGDIOBJ);
                }
            }
        }
    }

    fn create_controls(&mut self) -> bool {
        let child = WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS;
        let label = child | SS_NOPREFIX_STYLE;
        let button = child | WS_TABSTOP | BS_PUSHBUTTON as u32;
        let combo = child
            | WS_TABSTOP
            | WS_VSCROLL
            | CBS_DROPDOWN as u32
            | CBS_HASSTRINGS as u32
            | CBS_AUTOHSCROLL as u32;
        self.controls.status = child_window(self.hwnd, "STATIC", "", label, ID_STATUS);
        self.controls.own_label = child_window(self.hwnd, "STATIC", "This computer", label, ID_OWN_LABEL);
        self.controls.own_clock = child_window(self.hwnd, "STATIC", "--", label, ID_OWN_CLOCK);
        self.controls.net_label = child_window(self.hwnd, "STATIC", "Network time", label, ID_NET_LABEL);
        self.controls.net_clock = child_window(self.hwnd, "STATIC", "--", label, ID_NET_CLOCK);
        self.controls.difference = child_window(self.hwnd, "STATIC", "Difference  --", label, ID_DIFFERENCE);
        self.controls.next = child_window(self.hwnd, "STATIC", "", label, ID_NEXT);
        self.controls.check_result = child_window(self.hwnd, "STATIC", "", label, ID_CHECK_RESULT);
        self.controls.server_label = child_window(self.hwnd, "STATIC", "Time server", label, ID_SERVER_LABEL);
        self.controls.combo = child_window(self.hwnd, "COMBOBOX", "", combo, ID_COMBO);
        self.controls.check = child_window(self.hwnd, "BUTTON", "Check server", button, ID_CHECK);
        self.controls.tray = child_window(
            self.hwnd,
            "BUTTON",
            "Run in the system tray and hide from the taskbar",
            child | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            ID_TRAY,
        );
        self.controls.link = child_window(
            self.hwnd,
            "STATIC",
            "osk.sh",
            child | WS_TABSTOP | SS_NOTIFY_STYLE | SS_NOPREFIX_STYLE,
            ID_LINK,
        );
        self.controls.exit = child_window(self.hwnd, "BUTTON", "Exit", button, ID_EXIT);
        self.controls.fix = child_window(
            self.hwnd,
            "BUTTON",
            "Fix",
            child | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            ID_FIX,
        );
        self.controls.all().iter().all(|hwnd| !hwnd.is_null())
    }

    fn fill_combo(&self) {
        unsafe {
            SendMessageW(self.controls.combo, CB_LIMITTEXT, 253, 0);
        }
        for server in SERVERS {
            self.add_combo_string(server);
        }
        self.select_server(&self.config.server);
    }

    fn add_combo_string(&self, text: &str) {
        let wide_text = wide(text);
        unsafe {
            SendMessageW(self.controls.combo, CB_ADDSTRING, 0, wide_text.as_ptr() as LPARAM);
        }
    }

    fn select_server(&self, server: &str) {
        let wide_text = wide(server);
        let mut index = unsafe {
            SendMessageW(
                self.controls.combo,
                CB_FINDSTRINGEXACT,
                usize::MAX,
                wide_text.as_ptr() as LPARAM,
            )
        };
        if index == CB_ERR as isize {
            self.add_combo_string(server);
            index = unsafe {
                SendMessageW(
                    self.controls.combo,
                    CB_FINDSTRINGEXACT,
                    usize::MAX,
                    wide_text.as_ptr() as LPARAM,
                )
            };
        }
        if index != CB_ERR as isize {
            unsafe { SendMessageW(self.controls.combo, CB_SETCURSEL, index as WPARAM, 0) };
        }
    }

    fn rebuild_fonts(&mut self) {
        unsafe {
            for font in [self.font_ui, self.font_clock, self.font_link] {
                if !font.is_null() {
                    DeleteObject(font as HGDIOBJ);
                }
            }
        }
        self.font_ui = make_font(self.s(15), FW_NORMAL as i32, false);
        self.font_clock = make_font(self.s(26), FW_SEMIBOLD as i32, false);
        self.font_link = make_font(self.s(15), FW_NORMAL as i32, true);
        if !self.controls.status.is_null() {
            self.apply_fonts();
        }
    }

    fn apply_fonts(&self) {
        let ui = [
            self.controls.status,
            self.controls.own_label,
            self.controls.net_label,
            self.controls.server_label,
            self.controls.combo,
            self.controls.check,
            self.controls.check_result,
            self.controls.next,
            self.controls.tray,
            self.controls.exit,
            self.controls.fix,
        ];
        for hwnd in ui {
            set_font(hwnd, self.font_ui);
        }
        set_font(self.controls.own_clock, self.font_clock);
        set_font(self.controls.net_clock, self.font_clock);
        set_font(self.controls.difference, self.font_clock);
        set_font(self.controls.link, self.font_link);
    }

    fn layout(&mut self) {
        self.place(self.controls.status, 20, 12, 640, 52);
        self.place(self.controls.own_label, 20, 70, 640, 18);
        self.place(self.controls.own_clock, 20, 90, 640, 34);
        self.place(self.controls.net_label, 20, 130, 640, 18);
        self.place(self.controls.net_clock, 20, 150, 640, 34);
        self.place(self.controls.difference, 20, 190, 640, 32);
        self.place(self.controls.next, 20, 226, 640, 20);
        self.place(self.controls.check_result, 20, 250, 640, 58);
        self.place(self.controls.server_label, 20, 314, 640, 18);
        self.combo_place = Place { x: self.s(20), y: self.s(334), w: self.s(430), h: self.s(28) };
        // The closed combo is only as tall as its edit box. A tall combo window
        // keeps receiving clicks in the invisible list area and steals them
        // from the buttons underneath. The list grows while it is open.
        unsafe {
            MoveWindow(
                self.controls.combo,
                self.combo_place.x,
                self.combo_place.y,
                self.combo_place.w,
                self.combo_place.h,
                1,
            );
        }
        self.place(self.controls.check, 460, 334, 200, 28);
        self.place(self.controls.tray, 20, 374, 640, 24);
        self.place(self.controls.link, 20, 410, 160, 24);
        self.place(self.controls.exit, 400, 406, 120, 30);
        self.place(self.controls.fix, 530, 406, 130, 30);
        self.apply_fonts();
    }

    fn place(&self, hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
        unsafe { MoveWindow(hwnd, self.s(x), self.s(y), self.s(w), self.s(h), 1) };
    }

    fn s(&self, px: i32) -> i32 {
        px * self.dpi as i32 / 96
    }

    fn resize_and_center(&self) {
        let (width, height) = self.outer_size();
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = (screen_w - width).max(0) / 2;
        let y = (screen_h - height).max(0) / 2;
        unsafe {
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE);
        }
    }

    fn outer_size(&self) -> (i32, i32) {
        let mut rect = RECT { left: 0, top: 0, right: self.s(BASE_W), bottom: self.s(BASE_H) };
        let ex = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 };
        unsafe {
            AdjustWindowRectExForDpi(&mut rect, window_style(), 0, ex, self.dpi);
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    fn on_dpi(&mut self, dpi: u32, suggested: *const RECT) {
        if dpi >= 96 {
            self.dpi = dpi;
        }
        self.rebuild_fonts();
        let (width, height) = self.outer_size();
        let (x, y) = if suggested.is_null() {
            (0, 0)
        } else {
            let rect = unsafe { *suggested };
            (rect.left, rect.top)
        };
        unsafe {
            SetWindowPos(self.hwnd, std::ptr::null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.layout();
    }

    fn apply_icons(&self) {
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let big = load_icon(instance, unsafe { GetSystemMetrics(SM_CXICON) }, unsafe { GetSystemMetrics(SM_CYICON) });
        let small = load_icon(
            instance,
            unsafe { GetSystemMetrics(SM_CXSMICON) },
            unsafe { GetSystemMetrics(SM_CYSMICON) },
        );
        unsafe {
            SendMessageW(self.hwnd, WM_SETICON, ICON_BIG as WPARAM, big as LPARAM);
            SendMessageW(self.hwnd, WM_SETICON, ICON_SMALL as WPARAM, small as LPARAM);
        }
    }

    fn add_tray(&mut self) -> bool {
        if self.tray_added {
            return true;
        }
        for _ in 0..5 {
            if self.shell_add() {
                self.tray_added = true;
                TRAY_HWND.store(self.hwnd as isize, Ordering::SeqCst);
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn shell_add(&self) -> bool {
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let icon = load_icon(
            instance,
            unsafe { GetSystemMetrics(SM_CXSMICON) },
            unsafe { GetSystemMetrics(SM_CYSMICON) },
        );
        if icon.is_null() {
            return false;
        }
        let mut data = blank_notify(self.hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = icon;
        let tip = wide("Kurumi");
        let count = tip.len().min(data.szTip.len());
        data.szTip[..count].copy_from_slice(&tip[..count]);
        unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 }
    }

    fn on_command(&mut self, id: u16, code: u16) {
        match id {
            2 => {
                if self.tray_checked() {
                    self.hide_to_tray();
                }
            }
            id if id == ID_TRAY as u16 && code == BN_CLICKED as u16 => self.on_tray_clicked(),
            id if id == ID_EXIT as u16 => {
                unsafe { PostMessageW(self.hwnd, WM_APP_QUIT, 0, 0) };
            }
            id if id == ID_FIX as u16 && code == BN_CLICKED as u16 => self.on_fix(),
            id if id == ID_CHECK as u16 && code == BN_CLICKED as u16 => self.on_check(),
            id if id == ID_LINK as u16 && code == 0 => self.open_site(),
            id if id == ID_COMBO as u16 && code == CBN_DROPDOWN as u16 => self.set_combo_open(true),
            id if id == ID_COMBO as u16 && code == CBN_CLOSEUP as u16 => self.set_combo_open(false),
            id if id == ID_COMBO as u16 && code == CBN_SELCHANGE as u16 => {
                let _ = self.accept_server();
                self.start_sync();
            }
            id if id == ID_COMBO as u16 && code == CBN_KILLFOCUS as u16 => self.on_combo_focus_lost(),
            _ => {}
        }
    }

    fn on_timer(&mut self, id: usize) {
        if id == TIMER_CLOCK {
            self.refresh_clocks();
            return;
        }
        if id == TIMER_FIRST {
            unsafe { KillTimer(self.hwnd, TIMER_FIRST) };
            unsafe { SetTimer(self.hwnd, TIMER_SYNC, SYNC_EVERY.as_millis() as u32, None) };
            self.arm_next_sync();
            self.start_sync();
            return;
        }
        if id == TIMER_SYNC {
            self.arm_next_sync();
            self.refresh_next_label();
            self.start_sync();
        }
    }

    fn arm_next_sync(&mut self) {
        self.next_sync = Instant::now() + SYNC_EVERY;
    }

    fn on_tray_clicked(&mut self) {
        if self.tray_checked() {
            if !self.tray_added && !self.add_tray() {
                self.set_check(false);
                self.set_status("The tray icon could not be added, so Kurumi stays in the taskbar.");
                return;
            }
            self.config.tray = true;
            self.persist();
            self.hide_to_tray();
        } else {
            self.config.tray = false;
            self.persist();
            self.summon();
        }
    }

    fn on_fix(&mut self) {
        if self.accept_server().is_err() {
            return;
        }
        self.start_sync();
    }

    fn on_check(&mut self) {
        if self.accept_server().is_err() {
            return;
        }
        self.start_check();
    }

    fn on_combo_focus_lost(&mut self) {
        if self.accept_server() != Ok(true) {
            return;
        }
        let focus = unsafe { GetFocus() };
        if focus != self.controls.check && focus != self.controls.exit {
            self.start_sync();
        }
    }

    fn accept_server(&mut self) -> Result<bool, ()> {
        let text = window_text(self.controls.combo);
        let Some(server) = normalize_server(&text) else {
            self.set_status("Enter a hostname or an IP address.");
            let current = self.config.server.clone();
            self.select_server(&current);
            return Err(());
        };
        let changed = server != self.config.server;
        if changed {
            self.config.server = server.clone();
            self.persist();
        }
        self.select_server(&server);
        Ok(changed)
    }

    fn start_sync(&mut self) {
        if self.busy {
            return;
        }
        let server = self.config.server.clone();
        self.busy = true;
        self.busy_sync = true;
        self.set_enabled(false);
        self.set_status(&format!("Syncing with {server}…"));
        self.refresh_next_label();
        spawn_job(self.hwnd, JobKind::Sync, server);
    }

    fn start_check(&mut self) {
        if self.busy {
            return;
        }
        let server = self.config.server.clone();
        self.busy = true;
        self.busy_sync = false;
        self.set_enabled(false);
        self.set_line(Line::Check, &format!("Checking {server}…"));
        spawn_job(self.hwnd, JobKind::Check, server);
    }

    fn on_job(&mut self) {
        let outcome = JOB.get().and_then(|slot| slot.lock().unwrap_or_else(|error| error.into_inner()).take());
        self.busy = false;
        self.busy_sync = false;
        self.set_enabled(true);
        if let Some(outcome) = outcome {
            match outcome {
                JobOutcome::Sync(report) => self.apply_sync(report),
                JobOutcome::Check(result) => self.apply_check(result),
            }
        }
        self.refresh_next_label();
    }

    fn apply_sync(&mut self, report: SyncReport) {
        match report {
            SyncReport::Exact { server, error_ns, offset_ns } => {
                self.offset_ns = Some(offset_ns);
                self.set_status(&format::sync_ok(&server, error_ns, error_ns, false));
            }
            SyncReport::Synced { server, before_error_ns, after_error_ns, after_offset_ns } => {
                self.offset_ns = Some(after_offset_ns);
                self.set_status(&format::sync_ok(&server, before_error_ns, after_error_ns, true));
            }
            SyncReport::Unconfirmed { server, before_error_ns, error } => {
                self.offset_ns = Some(0);
                self.set_status(&format::sync_unconfirmed(&server, before_error_ns, &error));
            }
            SyncReport::Failed { server, error, offset_ns } => {
                if let Some(offset_ns) = offset_ns {
                    self.offset_ns = Some(offset_ns);
                }
                self.set_status(&format::sync_failed(&server, &error));
            }
        }
        self.refresh_clocks();
    }

    fn apply_check(&mut self, result: Result<NtpSample, String>) {
        let server = self.config.server.clone();
        match result {
            Ok(sample) => {
                let error_ns = -sample.offset_ns;
                let reference = format_reference(sample.stratum, sample.reference_id);
                let text = format::check_live(
                    &server,
                    sample.stratum,
                    &reference,
                    sample.delay_ns,
                    sample.version,
                    error_ns,
                    sample.leap,
                );
                self.offset_ns = Some(sample.offset_ns);
                self.set_line(Line::Check, &text);
                self.refresh_clocks();
            }
            Err(error) => {
                self.set_line(Line::Check, &format::check_down(&server, &error));
            }
        }
    }

    fn refresh_clocks(&mut self) {
        let now = crate::clock::now_unix_ns();
        let own = crate::clock::format_local_from_unix_ns(now);
        self.set_line(Line::Own, &own);
        if let Some(offset) = self.offset_ns {
            let net = crate::clock::format_local_from_unix_ns(now.saturating_add(offset));
            let difference = format!("Difference  {}", format_offset(-offset));
            self.set_line(Line::Net, &net);
            self.set_line(Line::Diff, &difference);
        } else {
            self.set_line(Line::Net, "--");
            self.set_line(Line::Diff, "Difference  --");
        }
        self.refresh_next_label();
    }

    fn refresh_next_label(&mut self) {
        let text = if self.busy_sync {
            "Syncing…".to_string()
        } else {
            let seconds = self.next_sync.saturating_duration_since(Instant::now()).as_secs();
            if seconds == 1 {
                "Next sync in 1 second".to_string()
            } else {
                format!("Next sync in {seconds} seconds")
            }
        };
        self.set_line(Line::Next, &text);
    }

    fn set_status(&mut self, text: &str) {
        self.set_line(Line::Status, text);
    }

    fn set_line(&mut self, line: Line, text: &str) {
        let hwnd = self.line_hwnd(line);
        let slot = self.line_slot(line);
        if slot == text {
            return;
        }
        *slot = text.to_string();
        set_window_text(hwnd, text);
    }

    fn line_hwnd(&self, line: Line) -> HWND {
        match line {
            Line::Status => self.controls.status,
            Line::Own => self.controls.own_clock,
            Line::Net => self.controls.net_clock,
            Line::Diff => self.controls.difference,
            Line::Next => self.controls.next,
            Line::Check => self.controls.check_result,
        }
    }

    fn line_slot(&mut self, line: Line) -> &mut String {
        match line {
            Line::Status => &mut self.last_status,
            Line::Own => &mut self.last_own,
            Line::Net => &mut self.last_net,
            Line::Diff => &mut self.last_diff,
            Line::Next => &mut self.last_next,
            Line::Check => &mut self.last_check,
        }
    }

    fn set_enabled(&self, enabled: bool) {
        let flag = if enabled { 1 } else { 0 };
        unsafe {
            EnableWindow(self.controls.fix, flag);
            EnableWindow(self.controls.check, flag);
            EnableWindow(self.controls.combo, flag);
        }
    }

    fn set_combo_open(&self, open: bool) {
        let height = if open { self.combo_place.h + self.s(180) } else { self.combo_place.h };
        unsafe {
            SetWindowPos(
                self.controls.combo,
                HWND_TOP,
                self.combo_place.x,
                self.combo_place.y,
                self.combo_place.w,
                height,
                SWP_NOACTIVATE,
            );
        }
    }

    fn tray_checked(&self) -> bool {
        unsafe { SendMessageW(self.controls.tray, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT }
    }

    fn set_check(&self, checked: bool) {
        let state = if checked { BST_CHECKED as WPARAM } else { 0 };
        unsafe { SendMessageW(self.controls.tray, BM_SETCHECK, state, 0) };
    }

    fn hide_to_tray(&mut self) {
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.set_taskbar_button(false);
    }

    fn summon(&mut self) {
        self.set_taskbar_button(true);
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
            SetForegroundWindow(self.hwnd);
        }
    }

    fn set_taskbar_button(&self, visible: bool) {
        let mut ex = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 };
        if visible {
            ex &= !WS_EX_TOOLWINDOW;
            ex |= WS_EX_APPWINDOW;
        } else {
            ex |= WS_EX_TOOLWINDOW;
            ex &= !WS_EX_APPWINDOW;
        }
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    fn persist(&mut self) {
        if self.config == self.saved {
            return;
        }
        match config::save_to(&config::config_path(), &self.config) {
            Ok(()) => self.saved = self.config.clone(),
            Err(error) => self.set_status(&error),
        }
    }

    fn open_site(&mut self) {
        let operation = wide("open");
        let file = wide("https://osk.sh/");
        let result = unsafe {
            ShellExecuteW(
                self.hwnd,
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (result as isize) <= 32 {
            self.set_status("Could not open https://osk.sh/.");
        }
    }
}

impl Controls {
    fn empty() -> Self {
        Self {
            status: std::ptr::null_mut(),
            own_label: std::ptr::null_mut(),
            own_clock: std::ptr::null_mut(),
            net_label: std::ptr::null_mut(),
            net_clock: std::ptr::null_mut(),
            difference: std::ptr::null_mut(),
            server_label: std::ptr::null_mut(),
            combo: std::ptr::null_mut(),
            check: std::ptr::null_mut(),
            check_result: std::ptr::null_mut(),
            next: std::ptr::null_mut(),
            tray: std::ptr::null_mut(),
            exit: std::ptr::null_mut(),
            fix: std::ptr::null_mut(),
            link: std::ptr::null_mut(),
        }
    }

    fn all(&self) -> [HWND; 15] {
        [
            self.status,
            self.own_label,
            self.own_clock,
            self.net_label,
            self.net_clock,
            self.difference,
            self.server_label,
            self.combo,
            self.check,
            self.check_result,
            self.next,
            self.tray,
            self.exit,
            self.fix,
            self.link,
        ]
    }
}

fn child_window(parent: HWND, class: &str, text: &str, style: WINDOW_STYLE, id: i32) -> HWND {
    let class = wide(class);
    let text = wide(text);
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            style,
            0,
            0,
            10,
            10,
            parent,
            id as isize as HMENU,
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    }
}

fn make_font(px: i32, weight: i32, underline: bool) -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -px.max(1),
            0,
            0,
            0,
            weight,
            0,
            if underline { 1 } else { 0 },
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            DEFAULT_PITCH as u32 | FF_SWISS as u32,
            face.as_ptr(),
        )
    }
}

fn set_font(hwnd: HWND, font: HFONT) {
    if hwnd.is_null() || font.is_null() {
        return;
    }
    unsafe { SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1) };
}

fn set_window_text(hwnd: HWND, text: &str) {
    let text = wide(text);
    unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
}

fn window_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let written = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    if written <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buffer[..written as usize])
    }
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let about = wide("About");
        let exit = wide("Exit");
        AppendMenuW(menu, MF_STRING, 1, about.as_ptr());
        AppendMenuW(menu, MF_STRING, 2, exit.as_ptr());
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        if command == 1 {
            show_about(hwnd);
        } else if command == 2 {
            PostMessageW(hwnd, WM_APP_QUIT, 0, 0);
        }
    }
}

fn show_about(hwnd: HWND) {
    let text = format!(
        "Kurumi {VERSION}\n\n\
         Synchronizes this computer's clock once a minute.\n\
         Setting the clock requires administrator approval.\n\n\
         Original program by osk\n\
         https://kurumi.osk.sh/\n\
         https://github.com/o5k/kurumi\n\n\
         Double-click the tray icon to show this window.\n\
         Right-click the tray icon for About and Exit.\n\n\
         Released under the MIT license."
    );
    let text = wide(&text);
    let title = wide("Kurumi");
    unsafe {
        MessageBoxW(
            hwnd,
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

fn blank_notify(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = unsafe { std::mem::zeroed::<NOTIFYICONDATAW>() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ID;
    data
}

fn spawn_job(hwnd: HWND, kind: JobKind, server: String) {
    let bits = hwnd as isize;
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
            JobKind::Sync => JobOutcome::Sync(sync::perform_sync(&server)),
            JobKind::Check => JobOutcome::Check(measure(&server).map_err(|error| error.to_string())),
        }));
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(_) => match kind {
                JobKind::Sync => JobOutcome::Sync(SyncReport::Failed {
                    server: server.clone(),
                    error: "The sync task stopped unexpectedly.".to_string(),
                    offset_ns: None,
                }),
                JobKind::Check => JobOutcome::Check(Err("The check stopped unexpectedly.".to_string())),
            },
        };
        let slot = JOB.get_or_init(|| Mutex::new(None));
        *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(outcome);
        unsafe { PostMessageW(bits as HWND, WM_APP_JOB, 0, 0) };
    });
}
