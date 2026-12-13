use eframe::egui;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
    POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, InvalidateRect,
    MonitorFromPoint, RoundRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HFONT, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PROOF_QUALITY,
    PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
const WM_MOUSELEAVE: u32 = 0x02A3;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CreateIconIndirect, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, DrawIconEx, EnumThreadWindows,
    FindWindowExW, FindWindowW, GetCursorPos, GetMessageW, GetWindow, GetWindowTextLengthW,
    IsWindow, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos,
    ShowWindow, ShowWindowAsync, SystemParametersInfoW, TranslateMessage, ASFW_ANY, CS_DROPSHADOW,
    DI_NORMAL, GW_OWNER, HICON, HWND_MESSAGE, HWND_TOPMOST, ICONINFO, IDC_ARROW, IDC_HAND,
    LWA_ALPHA, MSG, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE,
    SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WA_INACTIVE,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WM_TIMER, WNDCLASSW, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_SET_VISIBLE: u32 = WM_APP + 2;
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;
const WM_TRAY_SHOW_TOAST: u32 = WM_APP + 4;
const WM_TRAY_REFRESH_ICON: u32 = WM_APP + 5;
const WM_TRAY_RESTORE_EXISTING: u32 = WM_APP + 6;
const WM_TRAY_FORCE_QUIT: u32 = WM_APP + 7;

const TRAY_ICON_ID: u32 = 1;
const TOAST_TIMER_ID: usize = 1;

const POPUP_WIDTH: i32 = 236;
const POPUP_HEIGHT: i32 = 148;
const POPUP_ACTION_TOP_0: i32 = 70;
const POPUP_ACTION_BOT_0: i32 = 104;
const POPUP_ACTION_TOP_1: i32 = 106;
const POPUP_ACTION_BOT_1: i32 = 140;

const TOAST_WIDTH: i32 = 316;
const TOAST_HEIGHT: i32 = 68;
const TOAST_MAX_ALPHA: u64 = 246;
const TOAST_FADE_IN_MS: u64 = 140;
const TOAST_HOLD_MS: u64 = 1500;
const TOAST_FADE_OUT_MS: u64 = 220;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub is_hosting: bool,
    pub host_peers: usize,
}

struct TrayThreadState {
    egui_ctx: egui::Context,
    tray_hwnd: HWND,
    popup_hwnd: HWND,
    toast_hwnd: HWND,
    main_hwnd_raw: Arc<AtomicIsize>,
    restore_requested: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
    status: Arc<Mutex<TrayStatus>>,
    hicon_idle: Option<HICON>,
    hicon_live: Option<HICON>,
    icon_added: bool,
    icon_is_live: bool,
    hovered_row: Option<usize>,
    tracking_mouse: bool,
    toast_started_at: Option<Instant>,
    font_title: HFONT,
    font_status: HFONT,
    font_action: HFONT,
    font_toast_body: HFONT,
}

impl Drop for TrayThreadState {
    fn drop(&mut self) {
        unsafe {
            for font in [
                self.font_title,
                self.font_status,
                self.font_action,
                self.font_toast_body,
            ] {
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
        }
    }
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayThreadState>> = const { RefCell::new(None) };
}

pub(crate) fn viewer_count_label(count: usize) -> String {
    if count == 1 {
        "1 espectador".to_string()
    } else {
        format!("{count} espectadores")
    }
}

pub(crate) fn clamp_rect_to_work_area(
    cursor: (i32, i32),
    size: (i32, i32),
    work: RECT,
) -> (i32, i32) {
    let pad = 8;
    let (cursor_x, cursor_y) = cursor;
    let (width, height) = size;
    let min_x = work.left + pad;
    let max_x = (work.right - width - pad).max(work.left);
    let min_y = work.top + pad;
    let max_y = (work.bottom - height - pad).max(work.top);

    let desired_x = cursor_x - width / 2;
    let desired_y = cursor_y - height - 10;
    (desired_x.clamp(min_x, max_x), desired_y.clamp(min_y, max_y))
}

pub(crate) fn toast_position_bottom_right(work: RECT) -> (i32, i32) {
    let x = (work.right - TOAST_WIDTH - 16).max(work.left + 8);
    let y = (work.bottom - TOAST_HEIGHT - 16).max(work.top + 8);
    (x, y)
}

/// Brings the given main GUI `HWND` to the foreground (safe to call from the UI thread).
pub fn bring_hwnd_to_front(main_hwnd: isize) {
    if main_hwnd == 0 {
        return;
    }
    let hwnd = HWND(main_hwnd as *mut std::ffi::c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Holds the named Win32 single-instance mutex until the primary GUI exits.
pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    AlreadyRunning,
}

/// Attempts to acquire a named Win32 mutex for single-instance enforcement.
pub fn acquire_single_instance_mutex(name: &str) -> SingleInstanceOutcome {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let Ok(handle) = (unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }) else {
        // If mutex creation unexpectedly fails, allow running cleanly rather than blocking launch.
        return SingleInstanceOutcome::Primary(SingleInstanceGuard(HANDLE::default()));
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return SingleInstanceOutcome::AlreadyRunning;
    }
    SingleInstanceOutcome::Primary(SingleInstanceGuard(handle))
}

/// Acquires ShareXcreen's GUI single-instance mutex.
pub fn acquire_app_single_instance() -> SingleInstanceOutcome {
    acquire_single_instance_mutex("Local\\ShareXcreenSingleInstanceMutex")
}

/// Asks an already-running ShareXcreen instance (even minimized to tray) to open and focus.
pub fn signal_existing_instance_to_restore() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Ok(tray_hwnd) = FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("ShareXcreenTrayWindowClass"),
            PCWSTR::null(),
        ) {
            if !tray_hwnd.is_invalid() {
                let _ = PostMessageW(
                    Some(tray_hwnd),
                    WM_TRAY_RESTORE_EXISTING,
                    WPARAM(0),
                    LPARAM(0),
                );
                return;
            }
        }
        if let Ok(main_hwnd) = FindWindowW(
            PCWSTR::null(),
            w!("ShareXcreen — P2P Screen & Audio"),
        ) {
            if !main_hwnd.is_invalid() {
                let _ = ShowWindow(main_hwnd, SW_SHOW);
                let _ = ShowWindow(main_hwnd, SW_RESTORE);
                let _ = BringWindowToTop(main_hwnd);
                let _ = SetForegroundWindow(main_hwnd);
            }
        }
    }
}

fn action_row_at_y(y: i32) -> Option<usize> {
    if (POPUP_ACTION_TOP_0..POPUP_ACTION_BOT_0).contains(&y) {
        Some(0)
    } else if (POPUP_ACTION_TOP_1..POPUP_ACTION_BOT_1).contains(&y) {
        Some(1)
    } else {
        None
    }
}

/// Finds the top-level visible GUI window handle belonging to the current UI thread.
pub fn find_current_thread_main_hwnd() -> Option<isize> {
    let tid = unsafe { GetCurrentThreadId() };
    let mut found: isize = 0;
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if GetWindow(hwnd, GW_OWNER).is_ok() {
            return BOOL(1);
        }
        if GetWindowTextLengthW(hwnd) <= 0 {
            return BOOL(1);
        }
        let slot = &mut *(lparam.0 as *mut isize);
        *slot = hwnd.0 as isize;
        BOOL(0)
    }
    unsafe {
        let _ = EnumThreadWindows(tid, Some(enum_cb), LPARAM((&mut found as *mut isize) as isize));
    }
    (found != 0).then_some(found)
}

/// Native Win32 system tray controller with rounded Discord-style dark flyout and bottom-left toast.
pub struct SystemTray {
    hwnd_raw: Arc<AtomicIsize>,
    main_hwnd_raw: Arc<AtomicIsize>,
    desired_enabled: Arc<AtomicBool>,
    restore_requested: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
    status: Arc<Mutex<TrayStatus>>,
    last_hosting: AtomicBool,
    shut_down: AtomicBool,
    thread: Option<JoinHandle<()>>,
}

impl SystemTray {
    /// Spawns the tray UI thread and optionally registers the tray icon immediately.
    pub fn start(egui_ctx: egui::Context, initially_enabled: bool) -> Self {
        let hwnd_raw = Arc::new(AtomicIsize::new(0));
        let main_hwnd_raw = Arc::new(AtomicIsize::new(0));
        let desired_enabled = Arc::new(AtomicBool::new(initially_enabled));
        let restore_requested = Arc::new(AtomicBool::new(false));
        let quit_requested = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(TrayStatus::default()));

        let hwnd_clone = Arc::clone(&hwnd_raw);
        let main_clone = Arc::clone(&main_hwnd_raw);
        let desired_clone = Arc::clone(&desired_enabled);
        let restore_clone = Arc::clone(&restore_requested);
        let quit_clone = Arc::clone(&quit_requested);
        let status_clone = Arc::clone(&status);

        let thread = std::thread::Builder::new()
            .name("sxc-tray".to_string())
            .spawn(move || {
                run_tray_thread(
                    egui_ctx,
                    hwnd_clone,
                    main_clone,
                    desired_clone,
                    restore_clone,
                    quit_clone,
                    status_clone,
                );
            })
            .ok();

        Self {
            hwnd_raw,
            main_hwnd_raw,
            desired_enabled,
            restore_requested,
            quit_requested,
            status,
            last_hosting: AtomicBool::new(false),
            shut_down: AtomicBool::new(false),
            thread,
        }
    }

    pub fn set_main_hwnd(&self, main_hwnd: isize) {
        if main_hwnd != 0 {
            self.main_hwnd_raw.store(main_hwnd, Ordering::SeqCst);
        }
    }

    pub fn hide_main_window(&self) {
        let raw = self.main_hwnd_raw.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }

    pub fn update_status(&self, new_status: TrayStatus) {
        let is_hosting = new_status.is_hosting;
        if let Ok(mut g) = self.status.lock() {
            *g = new_status;
        }
        if self.last_hosting.swap(is_hosting, Ordering::SeqCst) != is_hosting {
            let raw = self.hwnd_raw.load(Ordering::SeqCst);
            if raw != 0 {
                let hwnd = HWND(raw as *mut std::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH_ICON, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    /// Shows ShareXcreen's own bottom-left monochrome toast notifying the app is in the tray.
    pub fn show_minimized_toast(&self) {
        let raw = self.hwnd_raw.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_SHOW_TOAST, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Shows or hides the tray icon dynamically.
    pub fn set_enabled(&self, enabled: bool) {
        self.desired_enabled.store(enabled, Ordering::SeqCst);
        let raw = self.hwnd_raw.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_TRAY_SET_VISIBLE,
                    WPARAM(usize::from(enabled)),
                    LPARAM(0),
                );
            }
        }
    }

    /// Consumes a pending window-restore signal triggered from the tray icon or menu.
    pub fn take_restore_requested(&self) -> bool {
        self.restore_requested.swap(false, Ordering::SeqCst)
    }

    /// Returns `true` once the user clicks "Fechar" in the tray flyout.
    pub fn is_quit_requested(&self) -> bool {
        self.quit_requested.load(Ordering::SeqCst)
    }

    /// Marks the application as intentionally quitting (e.g., handing off to `Updater.exe`)
    /// so `minimize_to_tray` does not intercept and cancel the close request.
    pub fn request_quit(&self) {
        self.quit_requested.store(true, Ordering::SeqCst);
    }

    /// Removes the tray icon and cleanly exits the tray thread (idempotent).
    pub fn shutdown(&mut self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        let raw = self.hwnd_raw.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn create_segoe_font(height: i32, semibold: bool) -> HFONT {
    let weight = if semibold {
        FW_SEMIBOLD.0 as i32
    } else {
        FW_NORMAL.0 as i32
    };
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            PROOF_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn apply_rounded_dark_window(hwnd: HWND, width: i32, height: i32, radius: i32, border: COLORREF) {
    let corner_pref = DWMWCP_ROUND;
    let dwm_ok = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const _) as *const std::ffi::c_void,
            std::mem::size_of_val(&corner_pref) as u32,
        )
    }
    .is_ok();

    let border_u32 = border.0;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_u32 as *const u32) as *const std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };

    if !dwm_ok {
        unsafe {
            let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
            if !rgn.is_invalid() && SetWindowRgn(hwnd, Some(rgn), true) == 0 {
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
        }
    }
}

fn run_tray_thread(
    egui_ctx: egui::Context,
    hwnd_raw: Arc<AtomicIsize>,
    main_hwnd_raw: Arc<AtomicIsize>,
    desired_enabled: Arc<AtomicBool>,
    restore_requested: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
    status: Arc<Mutex<TrayStatus>>,
) {
    let icon_data = crate::brand::generate_app_icon();
    let hicon_idle = create_hicon_from_rgba(&icon_data.rgba, icon_data.width, icon_data.height);
    let live_icon_data = crate::brand::generate_live_app_icon();
    let hicon_live =
        create_hicon_from_rgba(&live_icon_data.rgba, live_icon_data.width, live_icon_data.height);
    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();

    let tray_class = w!("ShareXcreenTrayWindowClass");
    let popup_class = w!("ShareXcreenTrayPopupClass");
    let toast_class = w!("ShareXcreenTrayToastClass");

    unsafe {
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: tray_class,
            ..Default::default()
        });
        let _ = RegisterClassW(&WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: popup_class,
            ..Default::default()
        });
        let _ = RegisterClassW(&WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: toast_class,
            ..Default::default()
        });
    }

    let tray_hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            tray_class,
            w!("ShareXcreenTray"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            for ic in [hicon_idle, hicon_live].into_iter().flatten() {
                unsafe {
                    let _ = DestroyIcon(ic);
                }
            }
            return;
        }
    };

    let popup_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            popup_class,
            w!("ShareXcreenTrayMenu"),
            WS_POPUP | WS_CLIPSIBLINGS,
            0,
            0,
            POPUP_WIDTH,
            POPUP_HEIGHT,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .unwrap_or_default();

    if !popup_hwnd.is_invalid() {
        apply_rounded_dark_window(popup_hwnd, POPUP_WIDTH, POPUP_HEIGHT, 14, rgb(46, 48, 56));
    }

    let toast_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            toast_class,
            w!("ShareXcreenTrayToast"),
            WS_POPUP | WS_CLIPSIBLINGS,
            0,
            0,
            TOAST_WIDTH,
            TOAST_HEIGHT,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .unwrap_or_default();

    if !toast_hwnd.is_invalid() {
        apply_rounded_dark_window(toast_hwnd, TOAST_WIDTH, TOAST_HEIGHT, 14, rgb(48, 50, 58));
    }

    let font_title = create_segoe_font(-14, true);
    let font_status = create_segoe_font(-13, false);
    let font_action = create_segoe_font(-14, true);
    let font_toast_body = create_segoe_font(-12, false);

    TRAY_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayThreadState {
            egui_ctx,
            tray_hwnd,
            popup_hwnd,
            toast_hwnd,
            main_hwnd_raw,
            restore_requested,
            quit_requested,
            status,
            hicon_idle,
            hicon_live,
            icon_added: false,
            icon_is_live: false,
            hovered_row: None,
            tracking_mouse: false,
            toast_started_at: None,
            font_title,
            font_status,
            font_action,
            font_toast_body,
        });
    });

    hwnd_raw.store(tray_hwnd.0 as isize, Ordering::SeqCst);

    if desired_enabled.load(Ordering::SeqCst) {
        set_tray_icon_visible(tray_hwnd, true);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    hwnd_raw.store(0, Ordering::SeqCst);
    set_tray_icon_visible(tray_hwnd, false);

    let old_icons = TRAY_STATE.with(|cell| {
        cell.borrow_mut()
            .take()
            .map(|s| (s.hicon_idle, s.hicon_live))
            .unwrap_or((None, None))
    });
    for ic in [old_icons.0, old_icons.1].into_iter().flatten() {
        unsafe {
            let _ = DestroyIcon(ic);
        }
    }
    unsafe {
        if !popup_hwnd.is_invalid() {
            let _ = DestroyWindow(popup_hwnd);
        }
        if !toast_hwnd.is_invalid() {
            let _ = DestroyWindow(toast_hwnd);
        }
        let _ = DestroyWindow(tray_hwnd);
    }
}

pub(crate) fn copy_utf16_into(s: &str, buf: &mut [u16]) {
    if buf.is_empty() {
        return;
    }
    buf.fill(0);
    for (i, unit) in s.encode_utf16().take(buf.len() - 1).enumerate() {
        buf[i] = unit;
    }
}

fn build_notify_icon_data(hwnd: HWND, hicon: Option<HICON>) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: hicon.unwrap_or_default(),
        ..Default::default()
    };
    copy_utf16_into("ShareXcreen", &mut nid.szTip);
    nid
}

#[derive(Clone, Copy)]
struct PopupPaintSnapshot {
    hicon: Option<HICON>,
    hovered_row: Option<usize>,
    font_title: HFONT,
    font_status: HFONT,
    font_action: HFONT,
}

#[derive(Clone, Copy)]
struct ToastPaintSnapshot {
    hicon: Option<HICON>,
    font_title: HFONT,
    font_toast_body: HFONT,
}

fn set_tray_icon_visible(hwnd: HWND, visible: bool) {
    let action = TRAY_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return None;
        };
        let state = borrow.as_ref()?;
        let is_live = state.status.lock().map(|g| g.is_hosting).unwrap_or(false);
        let hicon = if is_live {
            state.hicon_live.or(state.hicon_idle)
        } else {
            state.hicon_idle
        };
        if visible && !state.icon_added {
            Some((true, is_live, hicon))
        } else if !visible && state.icon_added {
            Some((false, is_live, hicon))
        } else {
            None
        }
    });

    let Some((add, is_live, hicon)) = action else {
        return;
    };

    if add {
        let nid = build_notify_icon_data(hwnd, hicon);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
            TRAY_STATE.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        state.icon_added = true;
                        state.icon_is_live = is_live;
                    }
                }
            });
        }
    } else {
        let mut nid = build_notify_icon_data(hwnd, hicon);
        nid.uFlags = windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(0);
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        TRAY_STATE.with(|cell| {
            if let Ok(mut borrow) = cell.try_borrow_mut() {
                if let Some(state) = borrow.as_mut() {
                    state.icon_added = false;
                    state.icon_is_live = false;
                }
            }
        });
    }
}

fn refresh_tray_icon(hwnd: HWND) {
    let update = TRAY_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return None;
        };
        let state = borrow.as_ref()?;
        if !state.icon_added {
            return None;
        }
        let desired_live = state.status.lock().map(|g| g.is_hosting).unwrap_or(false);
        if desired_live == state.icon_is_live {
            return None;
        }
        let hicon = if desired_live {
            state.hicon_live.or(state.hicon_idle)
        } else {
            state.hicon_idle
        };
        Some((desired_live, hicon))
    });

    let Some((desired_live, hicon)) = update else {
        return;
    };

    let mut nid = build_notify_icon_data(hwnd, hicon);
    nid.uFlags = NIF_ICON;
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
        TRAY_STATE.with(|cell| {
            if let Ok(mut borrow) = cell.try_borrow_mut() {
                if let Some(state) = borrow.as_mut() {
                    state.icon_is_live = desired_live;
                }
            }
        });
    }
}

fn hide_popup_window() {
    let popup_hwnd = TRAY_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return HWND::default();
        };
        let Some(state) = borrow.as_mut() else {
            return HWND::default();
        };
        state.hovered_row = None;
        state.tracking_mouse = false;
        state.popup_hwnd
    });
    if !popup_hwnd.is_invalid() {
        unsafe {
            let _ = ShowWindow(popup_hwnd, SW_HIDE);
        }
    }
}

fn hide_toast_window() {
    let toast_hwnd = TRAY_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return HWND::default();
        };
        let Some(state) = borrow.as_mut() else {
            return HWND::default();
        };
        state.toast_started_at = None;
        state.toast_hwnd
    });
    if !toast_hwnd.is_invalid() {
        unsafe {
            let _ = KillTimer(Some(toast_hwnd), TOAST_TIMER_ID);
            let _ = ShowWindow(toast_hwnd, SW_HIDE);
        }
    }
}

fn primary_work_area() -> RECT {
    let mut work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast::<std::ffi::c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    work
}

fn work_area_for_point(pt: POINT) -> RECT {
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        primary_work_area()
    }
}

fn show_custom_popup() {
    let popup_hwnd = TRAY_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return HWND::default();
        };
        let Some(state) = borrow.as_mut() else {
            return HWND::default();
        };
        state.hovered_row = None;
        state.tracking_mouse = false;
        state.popup_hwnd
    });
    if popup_hwnd.is_invalid() {
        return;
    }

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let work = work_area_for_point(pt);
    let (x, y) = clamp_rect_to_work_area((pt.x, pt.y), (POPUP_WIDTH, POPUP_HEIGHT), work);

    unsafe {
        let _ = SetWindowPos(
            popup_hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            POPUP_WIDTH,
            POPUP_HEIGHT,
            SWP_NOSIZE,
        );
        let _ = InvalidateRect(Some(popup_hwnd), None, false);
        let _ = ShowWindow(popup_hwnd, SW_SHOW);
        let _ = BringWindowToTop(popup_hwnd);
        let _ = SetForegroundWindow(popup_hwnd);
    }
}

fn show_custom_toast() {
    let toast_hwnd = TRAY_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return HWND::default();
        };
        let Some(state) = borrow.as_mut() else {
            return HWND::default();
        };
        if state.toast_hwnd.is_invalid() {
            return HWND::default();
        }
        state.toast_started_at = Some(Instant::now());
        state.toast_hwnd
    });
    if toast_hwnd.is_invalid() {
        return;
    }

    let work = primary_work_area();
    let (x, y) = toast_position_bottom_right(work);

    unsafe {
        let _ = SetLayeredWindowAttributes(toast_hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = SetWindowPos(
            toast_hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            TOAST_WIDTH,
            TOAST_HEIGHT,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
        );
        let _ = InvalidateRect(Some(toast_hwnd), None, false);
        let _ = ShowWindow(toast_hwnd, SW_SHOWNOACTIVATE);
        let _ = SetTimer(Some(toast_hwnd), TOAST_TIMER_ID, 16, None);
    }
}

fn wake_main_window_win32_async(main_hwnd: isize) {
    if main_hwnd == 0 {
        return;
    }
    let hwnd = HWND(main_hwnd as *mut std::ffi::c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        let _ = ShowWindowAsync(hwnd, SW_SHOW);
        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn trigger_restore() {
    hide_popup_window();
    hide_toast_window();

    let ctx_and_hwnd = TRAY_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return None;
        };
        let state = borrow.as_ref()?;
        state.restore_requested.store(true, Ordering::SeqCst);
        Some((
            state.egui_ctx.clone(),
            state.main_hwnd_raw.load(Ordering::SeqCst),
        ))
    });

    if let Some((egui_ctx, main_hwnd)) = ctx_and_hwnd {
        wake_main_window_win32_async(main_hwnd);
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        egui_ctx.request_repaint();
    }
}

fn trigger_quit() {
    hide_popup_window();
    hide_toast_window();

    let handles = TRAY_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return None;
        };
        let state = borrow.as_ref()?;
        state.quit_requested.store(true, Ordering::SeqCst);
        Some((
            state.tray_hwnd,
            state.main_hwnd_raw.load(Ordering::SeqCst),
            state.egui_ctx.clone(),
        ))
    });

    let Some((tray_hwnd, main_hwnd, egui_ctx)) = handles else {
        return;
    };

    // Immediately remove the icon from the system tray so exit feels instant.
    set_tray_icon_visible(tray_hwnd, false);

    // NEVER call ShowWindow(SW_SHOW) on the hidden main window here — showing an unpainted
    // hidden OpenGL/winit window triggers a white "Not Responding" flash while closing.
    if main_hwnd != 0 {
        let hwnd = HWND(main_hwnd as *mut std::ffi::c_void);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    egui_ctx.request_repaint();

    // Safety net: if winit/eframe stalls pumping a hidden viewport, force a clean process exit
    // after 1.5s once sessions have had their bounded shutdown window.
    let _ = std::thread::Builder::new()
        .name("sxc-exit-watchdog".to_string())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            std::process::exit(0);
        });
}

unsafe fn draw_utf16_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    font: HFONT,
    color: COLORREF,
    rect: &RECT,
    text: &str,
) {
    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, color);
    let mut rc = *rect;
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut wide, &mut rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let _ = SelectObject(hdc, old_font);
}

unsafe fn paint_popup_contents(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    snap: &PopupPaintSnapshot,
    st: &TrayStatus,
) {
    let full = RECT {
        left: 0,
        top: 0,
        right: POPUP_WIDTH,
        bottom: POPUP_HEIGHT,
    };
    let bg_brush = CreateSolidBrush(rgb(20, 21, 24));
    let _ = FillRect(hdc, &full, bg_brush);
    let _ = DeleteObject(HGDIOBJ(bg_brush.0));

    // App icon + brand header row.
    if let Some(hicon) = snap.hicon {
        let _ = DrawIconEx(hdc, 14, 15, hicon, 16, 16, 0, None, DI_NORMAL);
    }
    draw_utf16_text(
        hdc,
        snap.font_title,
        rgb(185, 189, 198),
        &RECT {
            left: 38,
            top: 13,
            right: POPUP_WIDTH - 12,
            bottom: 33,
        },
        "ShareXcreen",
    );

    // Status dot + live broadcast info.
    let null_pen = GetStockObject(NULL_PEN);
    let old_pen = SelectObject(hdc, null_pen);
    let dot_color = if st.is_hosting {
        rgb(74, 222, 128)
    } else {
        rgb(108, 112, 122)
    };
    let dot_brush = CreateSolidBrush(dot_color);
    let old_brush = SelectObject(hdc, HGDIOBJ(dot_brush.0));
    let _ = Ellipse(hdc, 18, 41, 26, 49);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(dot_brush.0));

    let (status_text, status_color) = if st.is_hosting {
        (
            format!("Transmitindo • {}", viewer_count_label(st.host_peers)),
            rgb(238, 240, 244),
        )
    } else {
        ("Não transmitindo".to_string(), rgb(148, 152, 162))
    };
    draw_utf16_text(
        hdc,
        snap.font_status,
        status_color,
        &RECT {
            left: 34,
            top: 35,
            right: POPUP_WIDTH - 12,
            bottom: 55,
        },
        &status_text,
    );

    // Subtle horizontal separator matching Discord's flyout divider.
    let sep_brush = CreateSolidBrush(rgb(44, 46, 52));
    let _ = FillRect(
        hdc,
        &RECT {
            left: 10,
            top: 63,
            right: POPUP_WIDTH - 10,
            bottom: 64,
        },
        sep_brush,
    );
    let _ = DeleteObject(HGDIOBJ(sep_brush.0));

    let rows = [
        (POPUP_ACTION_TOP_0, POPUP_ACTION_BOT_0, "Abrir ShareXcreen", false),
        (POPUP_ACTION_TOP_1, POPUP_ACTION_BOT_1, "Fechar", true),
    ];

    for (idx, (top, bot, label, is_danger)) in rows.iter().enumerate() {
        let hovered = snap.hovered_row == Some(idx);
        if hovered {
            let hover_brush = CreateSolidBrush(rgb(38, 40, 46));
            let old_p = SelectObject(hdc, GetStockObject(NULL_PEN));
            let old_b = SelectObject(hdc, HGDIOBJ(hover_brush.0));
            let _ = RoundRect(hdc, 8, *top, POPUP_WIDTH - 8, *bot, 8, 8);
            let _ = SelectObject(hdc, old_b);
            let _ = SelectObject(hdc, old_p);
            let _ = DeleteObject(HGDIOBJ(hover_brush.0));
        }

        let text_color = if *is_danger {
            if hovered {
                rgb(255, 118, 115)
            } else {
                rgb(242, 95, 92)
            }
        } else {
            rgb(242, 243, 246)
        };
        draw_utf16_text(
            hdc,
            snap.font_action,
            text_color,
            &RECT {
                left: 18,
                top: *top,
                right: POPUP_WIDTH - 16,
                bottom: *bot,
            },
            label,
        );
    }
}

unsafe fn paint_toast_contents(hdc: windows::Win32::Graphics::Gdi::HDC, snap: &ToastPaintSnapshot) {
    let full = RECT {
        left: 0,
        top: 0,
        right: TOAST_WIDTH,
        bottom: TOAST_HEIGHT,
    };
    let bg_brush = CreateSolidBrush(rgb(18, 19, 22));
    let _ = FillRect(hdc, &full, bg_brush);
    let _ = DeleteObject(HGDIOBJ(bg_brush.0));

    // Rounded dark badge behind app logo.
    let badge_brush = CreateSolidBrush(rgb(30, 32, 37));
    let badge_pen = CreatePen(PS_SOLID, 1, rgb(48, 50, 58));
    let old_p = SelectObject(hdc, HGDIOBJ(badge_pen.0));
    let old_b = SelectObject(hdc, HGDIOBJ(badge_brush.0));
    let _ = RoundRect(hdc, 14, 15, 52, 53, 10, 10);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(badge_brush.0));
    let _ = DeleteObject(HGDIOBJ(badge_pen.0));

    if let Some(hicon) = snap.hicon {
        let _ = DrawIconEx(hdc, 21, 22, hicon, 24, 24, 0, None, DI_NORMAL);
    }

    draw_utf16_text(
        hdc,
        snap.font_title,
        rgb(245, 245, 247),
        &RECT {
            left: 64,
            top: 14,
            right: TOAST_WIDTH - 14,
            bottom: 34,
        },
        "ShareXcreen na bandeja",
    );
    draw_utf16_text(
        hdc,
        snap.font_toast_body,
        rgb(154, 158, 168),
        &RECT {
            left: 64,
            top: 34,
            right: TOAST_WIDTH - 14,
            bottom: 53,
        },
        "O aplicativo continua ativo em segundo plano.",
    );
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    trigger_restore();
                }
                WM_RBUTTONUP => {
                    show_custom_popup();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_SET_VISIBLE => {
            set_tray_icon_visible(hwnd, wparam.0 != 0);
            LRESULT(0)
        }
        WM_TRAY_SHOW_TOAST => {
            show_custom_toast();
            LRESULT(0)
        }
        WM_TRAY_REFRESH_ICON => {
            refresh_tray_icon(hwnd);
            LRESULT(0)
        }
        WM_TRAY_RESTORE_EXISTING => {
            trigger_restore();
            LRESULT(0)
        }
        WM_TRAY_FORCE_QUIT => {
            trigger_quit();
            LRESULT(0)
        }
        WM_TRAY_SHUTDOWN => {
            hide_popup_window();
            hide_toast_window();
            set_tray_icon_visible(hwnd, false);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let paint_data = TRAY_STATE.with(|cell| {
                let Ok(borrow) = cell.try_borrow() else {
                    return None;
                };
                let state = borrow.as_ref()?;
                let st = state.status.lock().map(|g| g.clone()).unwrap_or_default();
                let snap = PopupPaintSnapshot {
                    hicon: state.hicon_idle,
                    hovered_row: state.hovered_row,
                    font_title: state.font_title,
                    font_status: state.font_status,
                    font_action: state.font_action,
                };
                Some((snap, st))
            });
            if let Some((snap, st)) = paint_data {
                let mem_dc = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, POPUP_WIDTH, POPUP_HEIGHT);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                paint_popup_contents(mem_dc, &snap, &st);
                let _ = BitBlt(hdc, 0, 0, POPUP_WIDTH, POPUP_HEIGHT, Some(mem_dc), 0, 0, SRCCOPY);
                let _ = SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem_dc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let row = action_row_at_y(y);
            let (need_track, need_repaint) = TRAY_STATE.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(state) = borrow.as_mut() else {
                    return (false, false);
                };
                let track = !state.tracking_mouse;
                if track {
                    state.tracking_mouse = true;
                }
                let changed = state.hovered_row != row;
                if changed {
                    state.hovered_row = row;
                }
                (track, changed)
            });
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_err() {
                    TRAY_STATE.with(|cell| {
                        if let Ok(mut borrow) = cell.try_borrow_mut() {
                            if let Some(state) = borrow.as_mut() {
                                state.tracking_mouse = false;
                            }
                        }
                    });
                }
            }
            if need_repaint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let need_repaint = TRAY_STATE.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(state) = borrow.as_mut() else {
                    return false;
                };
                state.tracking_mouse = false;
                state.hovered_row.take().is_some()
            });
            if need_repaint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut rc = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc);
            let over_action = action_row_at_y(pt.y - rc.top).is_some();
            let cursor_id = if over_action { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            match action_row_at_y(y) {
                Some(0) => trigger_restore(),
                Some(1) => trigger_quit(),
                _ => hide_popup_window(),
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                hide_popup_window();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                hide_popup_window();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let snap = TRAY_STATE.with(|cell| {
                let Ok(borrow) = cell.try_borrow() else {
                    return None;
                };
                let state = borrow.as_ref()?;
                Some(ToastPaintSnapshot {
                    hicon: state.hicon_idle,
                    font_title: state.font_title,
                    font_toast_body: state.font_toast_body,
                })
            });
            if let Some(snap) = snap {
                let mem_dc = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, TOAST_WIDTH, TOAST_HEIGHT);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                paint_toast_contents(mem_dc, &snap);
                let _ = BitBlt(hdc, 0, 0, TOAST_WIDTH, TOAST_HEIGHT, Some(mem_dc), 0, 0, SRCCOPY);
                let _ = SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem_dc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TOAST_TIMER_ID {
                let started_opt = TRAY_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|b| b.as_ref().and_then(|s| s.toast_started_at))
                });
                let Some(started) = started_opt else {
                    hide_toast_window();
                    return LRESULT(0);
                };
                let ms = started.elapsed().as_millis() as u64;
                let total = TOAST_FADE_IN_MS + TOAST_HOLD_MS + TOAST_FADE_OUT_MS;
                if ms >= total {
                    hide_toast_window();
                    return LRESULT(0);
                }
                let alpha = if ms <= TOAST_FADE_IN_MS {
                    ((ms * TOAST_MAX_ALPHA) / TOAST_FADE_IN_MS) as u8
                } else if ms <= TOAST_FADE_IN_MS + TOAST_HOLD_MS {
                    TOAST_MAX_ALPHA as u8
                } else {
                    let out_ms = ms - (TOAST_FADE_IN_MS + TOAST_HOLD_MS);
                    TOAST_MAX_ALPHA.saturating_sub((out_ms * TOAST_MAX_ALPHA) / TOAST_FADE_OUT_MS)
                        as u8
                };
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            trigger_restore();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Creates a Win32 `HICON` from top-down RGBA8888 pixel data.
pub fn create_hicon_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<HICON> {
    if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
        return None;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let hdc = unsafe { CreateCompatibleDC(None) };
    let Ok(hbm_color) =
        (unsafe { CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) })
    else {
        unsafe {
            let _ = DeleteDC(hdc);
        }
        return None;
    };

    if !bits_ptr.is_null() {
        let pixel_count = (width * height) as usize;
        let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, pixel_count * 4) };
        for i in 0..pixel_count {
            let si = i * 4;
            dst[si] = rgba[si + 2];
            dst[si + 1] = rgba[si + 1];
            dst[si + 2] = rgba[si];
            dst[si + 3] = rgba[si + 3];
        }
    }

    let hbm_mask = unsafe { CreateBitmap(width as i32, height as i32, 1, 1, None) };
    let icon_info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };

    let hicon = unsafe { CreateIconIndirect(&icon_info) }.ok();

    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        let _ = DeleteDC(hdc);
    }

    hicon
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_hicon_from_app_icon_succeeds() {
        let icon = crate::brand::generate_app_icon();
        let hicon = create_hicon_from_rgba(&icon.rgba, icon.width, icon.height)
            .expect("Expected HICON creation from app RGBA icon to succeed");
        assert!(!hicon.is_invalid());
        unsafe {
            let _ = DestroyIcon(hicon);
        }
    }

    #[test]
    fn create_live_hicon_from_live_app_icon_succeeds() {
        let icon = crate::brand::generate_live_app_icon();
        let hicon = create_hicon_from_rgba(&icon.rgba, icon.width, icon.height)
            .expect("Expected HICON creation from live app RGBA icon to succeed");
        assert!(!hicon.is_invalid());
        unsafe {
            let _ = DestroyIcon(hicon);
        }
    }

    #[test]
    fn utf16_copy_truncates_safely() {
        let mut small = [0u16; 8];
        copy_utf16_into("ShareXcreen Transmissão", &mut small);
        assert_eq!(small[7], 0);
        assert_eq!(String::from_utf16_lossy(&small[..7]), "ShareXc");
    }

    #[test]
    fn viewer_count_label_formats_singular_and_plural() {
        assert_eq!(viewer_count_label(0), "0 espectadores");
        assert_eq!(viewer_count_label(1), "1 espectador");
        assert_eq!(viewer_count_label(4), "4 espectadores");
    }

    #[test]
    fn clamp_rect_to_work_area_stays_in_bounds() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (x, y) = clamp_rect_to_work_area((1915, 1038), (236, 148), work);
        assert!(x >= 8 && x + 236 <= 1912);
        assert!(y >= 8 && y + 148 <= 1032);

        let (x2, y2) = clamp_rect_to_work_area((0, 5), (236, 148), work);
        assert_eq!((x2, y2), (8, 8));
    }

    #[test]
    fn toast_position_bottom_right_stays_in_bounds() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (x, y) = toast_position_bottom_right(work);
        assert_eq!(x, 1920 - TOAST_WIDTH - 16);
        assert_eq!(y, 1040 - TOAST_HEIGHT - 16);
    }

    #[test]
    fn single_instance_guard_detects_second_acquisition() {
        let name = format!("Local\\ShareXcreenTestMutex_{}", std::process::id());
        let first = acquire_single_instance_mutex(&name);
        let guard = match first {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::AlreadyRunning => panic!("first acquisition should be Primary"),
        };
        assert!(matches!(
            acquire_single_instance_mutex(&name),
            SingleInstanceOutcome::AlreadyRunning
        ));
        drop(guard);
        assert!(matches!(
            acquire_single_instance_mutex(&name),
            SingleInstanceOutcome::Primary(_)
        ));
    }
}
