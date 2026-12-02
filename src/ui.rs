//! UI thread: hidden window, tray icon, RegisterHotKey, release polling.
//!
//! Nothing here blocks. WM_HOTKEY and the release timer only send commands
//! to the recorder thread.

use crate::audio_logic::Mic;
use crate::config::{self, Config};
use crate::engine::{self, RecorderCmd, Status, Tray};
use crate::hotkey::Hotkey;
use crate::{capture, inject};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
pub const WM_STATUS: u32 = WM_APP + 2;
const HOTKEY_ID: i32 = 1;
const TIMER_RELEASE: usize = 1;
const TIMER_REGISTER: usize = 2;

const CMD_OPEN_LOG: usize = 10;
const CMD_EDIT_CONFIG: usize = 11;
const CMD_HEALTHCHECK: usize = 12;
const CMD_CALIBRATE: usize = 13;
const CMD_RESTART: usize = 20;
const CMD_EXIT: usize = 21;
const CMD_MIC_DEFAULT: usize = 100;

struct Ui {
    registered: bool,
    hold_started: Option<Instant>,
    shown: Option<(Tray, String)>,
}

struct App {
    hotkey: Hotkey,
    hotkey_text: String,
    max_recording: Duration,
    cfg: Arc<Mutex<Config>>,
    status: Arc<Status>,
    recorder: Sender<RecorderCmd>,
    icons: [isize; 5],
    taskbar_created: u32,
    ui: Mutex<Ui>,
}

static APP: OnceLock<App> = OnceLock::new();
static HWND_RAW: OnceLock<isize> = OnceLock::new();

/// Ask the UI thread to refresh the tray icon. Safe from any thread.
pub fn notify_status() {
    if let Some(&raw) = HWND_RAW.get() {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as _)), WM_STATUS, WPARAM(0), LPARAM(0));
        }
    }
}

fn icon_index(tray: Tray) -> usize {
    match tray {
        Tray::Loading => 0,
        Tray::Ready => 1,
        Tray::Recording => 2,
        Tray::Processing => 3,
        Tray::Error => 4,
    }
}

/// A filled anti-aliased circle as a 32x32 icon.
unsafe fn make_icon(rgb: (u8, u8, u8)) -> isize {
    const N: i32 = 32;
    let mut pixels = vec![0u8; (N * N * 4) as usize];
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let alpha = (14.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let i = ((y * N + x) * 4) as usize;
            // Premultiplied BGRA.
            pixels[i] = (rgb.2 as f32 * alpha) as u8;
            pixels[i + 1] = (rgb.1 as f32 * alpha) as u8;
            pixels[i + 2] = (rgb.0 as f32 * alpha) as u8;
            pixels[i + 3] = (255.0 * alpha) as u8;
        }
    }
    let color = CreateBitmap(N, N, 1, 32, Some(pixels.as_ptr() as _));
    let mask_bits = [0u8; (N * N / 8) as usize];
    let mask = CreateBitmap(N, N, 1, 1, Some(mask_bits.as_ptr() as _));
    let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&info).map(|h| h.0 as isize).unwrap_or(0);
    let _ = DeleteObject(color.into());
    let _ = DeleteObject(mask.into());
    icon
}

fn tray_data(hwnd: HWND, app: &App, tray: Tray, tip: &str) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: HICON(app.icons[icon_index(tray)] as _),
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *slot = unit;
    }
    data
}

fn refresh_tray(hwnd: HWND, app: &App, force_add: bool) {
    let (tray, tip) = app.status.snapshot(&app.hotkey_text);
    let mut ui = app.ui.lock().unwrap();
    if !force_add && ui.shown.as_ref() == Some(&(tray, tip.clone())) {
        return;
    }
    let action = if force_add || ui.shown.is_none() { NIM_ADD } else { NIM_MODIFY };
    unsafe {
        let _ = Shell_NotifyIconW(action, &tray_data(hwnd, app, tray, &tip));
    }
    ui.shown = Some((tray, tip));
}

fn try_register(hwnd: HWND, app: &App) {
    let ok = unsafe {
        RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(app.hotkey.modifiers), app.hotkey.vk).is_ok()
    };
    let mut ui = app.ui.lock().unwrap();
    if ok && !ui.registered {
        log::info!("Hotkey '{}' registered", app.hotkey_text);
        ui.registered = true;
        drop(ui);
        let hotkey_problem =
            app.status.problem.lock().unwrap().as_deref().is_some_and(|p| p.starts_with("Hotkey"));
        if hotkey_problem {
            app.status.set_problem(None);
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_REGISTER);
        }
    } else if !ok && !ui.registered {
        drop(ui);
        let already_reported = app.status.problem.lock().unwrap().is_some();
        if !already_reported {
            log::error!("Hotkey '{}' is owned by another application; retrying every 5s", app.hotkey_text);
            engine::error_tone();
            app.status.set_problem(Some(format!(
                "Hotkey {} is in use by another app",
                app.hotkey_text.to_uppercase()
            )));
        }
        unsafe {
            SetTimer(Some(hwnd), TIMER_REGISTER, 5000, None);
        }
    }
}

fn on_hotkey(hwnd: HWND, app: &App) {
    let mut ui = app.ui.lock().unwrap();
    if ui.hold_started.is_some() {
        log::debug!("WM_HOTKEY while already holding; ignored");
        return;
    }
    // WM_HOTKEY is only a hint: confirm against the physical key state so a
    // message that arrives late never starts a phantom recording.
    if !app.hotkey.is_held(inject::is_key_down) {
        log::info!("Hotkey message arrived but the keys are not held; ignored");
        return;
    }
    if app.hotkey.needs_menu_mask() {
        if let Err(e) = inject::send_menu_mask() {
            log::warn!("Could not send the menu mask key: {e:#}");
        }
    }
    ui.hold_started = Some(Instant::now());
    let _ = app.recorder.send(RecorderCmd::Start);
    unsafe {
        SetTimer(Some(hwnd), TIMER_RELEASE, 10, None);
    }
}

fn on_release_timer(hwnd: HWND, app: &App) {
    let mut ui = app.ui.lock().unwrap();
    let Some(started) = ui.hold_started else {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_RELEASE);
        }
        return;
    };
    let timed_out = started.elapsed() > app.max_recording;
    if app.hotkey.is_held(inject::is_key_down) && !timed_out {
        return;
    }
    if timed_out {
        log::warn!("Recording hit the {}s limit; stopping", app.max_recording.as_secs());
    }
    ui.hold_started = None;
    let _ = app.recorder.send(RecorderCmd::Stop);
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_RELEASE);
    }
}

unsafe fn add_item(menu: HMENU, id: usize, label: &str, flags: MENU_ITEM_FLAGS) {
    let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
    let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(wide.as_ptr()));
}

fn show_menu(hwnd: HWND, app: &App) {
    let (mics, default_id) = capture::list_mics().unwrap_or_else(|e| {
        log::warn!("Could not list microphones: {e:#}");
        (Vec::new(), None)
    });
    let (saved_id, model) = {
        let cfg = app.cfg.lock().unwrap();
        (cfg.mic_id.clone(), cfg.model.clone())
    };
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let Ok(mic_menu) = CreatePopupMenu() else { return };
        let checked = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
        let default_name = default_id
            .as_ref()
            .and_then(|id| mics.iter().find(|m| &m.id == id))
            .map(|m| format!("System default ({})", m.name))
            .unwrap_or_else(|| "System default".into());
        add_item(mic_menu, CMD_MIC_DEFAULT, &default_name, checked(saved_id.is_empty()));
        for (i, mic) in mics.iter().enumerate() {
            add_item(mic_menu, CMD_MIC_DEFAULT + 1 + i, &mic.name, checked(mic.id == saved_id));
        }
        if mics.is_empty() {
            add_item(mic_menu, 0, "No microphones connected", MF_GRAYED);
        }
        let label = w!("Microphone");
        let _ = AppendMenuW(menu, MF_POPUP, mic_menu.0 as usize, label);
        add_item(menu, 0, &format!("Hotkey: {}", app.hotkey_text.to_uppercase()), MF_GRAYED);
        add_item(menu, 0, &format!("Model: {model}"), MF_GRAYED);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(menu, CMD_HEALTHCHECK, "Run healthcheck...", MF_ENABLED);
        add_item(menu, CMD_CALIBRATE, "Calibrate speech threshold...", MF_ENABLED);
        add_item(menu, CMD_EDIT_CONFIG, "Edit config...", MF_ENABLED);
        add_item(menu, CMD_OPEN_LOG, "Open log folder", MF_ENABLED);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(menu, CMD_RESTART, "Restart", MF_ENABLED);
        add_item(menu, CMD_EXIT, "Exit", MF_ENABLED);

        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    on_command(hwnd, app, chosen, &mics);
}

fn spawn_self(args: &[&str]) {
    match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn()) {
        Ok(_) => {}
        Err(e) => log::error!("Could not launch {args:?}: {e}"),
    }
}

fn open_with_shell(target: &std::path::Path) {
    if let Err(e) = std::process::Command::new("explorer.exe").arg(target).spawn() {
        log::error!("Could not open {}: {e}", target.display());
    }
}

fn on_command(hwnd: HWND, app: &App, id: usize, mics: &[Mic]) {
    match id {
        0 => {}
        CMD_OPEN_LOG => open_with_shell(&config::data_dir()),
        CMD_EDIT_CONFIG => {
            let path = config::config_path();
            if !path.exists() {
                let _ = app.cfg.lock().unwrap().save(&path);
            }
            if let Err(e) = std::process::Command::new("notepad.exe").arg(&path).spawn() {
                log::error!("Could not open config: {e}");
            }
        }
        CMD_HEALTHCHECK => spawn_self(&["healthcheck"]),
        CMD_CALIBRATE => spawn_self(&["calibrate"]),
        CMD_RESTART => {
            log::info!("Restart requested");
            spawn_self(&["--wait-pid", &std::process::id().to_string()]);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        CMD_EXIT => {
            log::info!("Exit requested");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        id if id >= CMD_MIC_DEFAULT => {
            // The only place a microphone preference is ever saved. Start from
            // the file on disk so hand edits made since launch are kept.
            let mut on_disk = Config::load(&config::config_path()).unwrap_or_else(|_| app.cfg.lock().unwrap().clone());
            let mut live = app.cfg.lock().unwrap();
            let cfg = &mut on_disk;
            match mics.get(id.wrapping_sub(CMD_MIC_DEFAULT + 1)) {
                Some(mic) if id > CMD_MIC_DEFAULT => {
                    log::info!("Microphone selected: {}", mic.name);
                    cfg.mic_id = mic.id.clone();
                    cfg.mic_name = mic.name.clone();
                }
                _ => {
                    log::info!("Microphone selected: system default");
                    cfg.mic_id.clear();
                    cfg.mic_name.clear();
                }
            }
            live.mic_id = cfg.mic_id.clone();
            live.mic_name = cfg.mic_name.clone();
            if let Err(e) = cfg.save(&config::config_path()) {
                log::error!("Could not save config: {e:#}");
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(app) = APP.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_HOTKEY => on_hotkey(hwnd, app),
        WM_TIMER if wparam.0 == TIMER_RELEASE => on_release_timer(hwnd, app),
        WM_TIMER if wparam.0 == TIMER_REGISTER => try_register(hwnd, app),
        WM_STATUS => refresh_tray(hwnd, app, false),
        WM_TRAY if matches!(lparam.0 as u32, WM_RBUTTONUP | WM_LBUTTONUP) => show_menu(hwnd, app),
        WM_DESTROY => {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            let (tray, tip) = app.status.snapshot(&app.hotkey_text);
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd, app, tray, &tip));
            PostQuitMessage(0);
        }
        // Explorer restarted: the tray icon must be added again.
        _ if msg == app.taskbar_created => refresh_tray(hwnd, app, true),
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

/// Create the window, tray icon and hotkey, then run the message loop until exit.
pub fn run(
    hotkey: Hotkey,
    cfg: Arc<Mutex<Config>>,
    status: Arc<Status>,
    recorder: Sender<RecorderCmd>,
) -> anyhow::Result<()> {
    let (hotkey_text, max_recording) = {
        let c = cfg.lock().unwrap();
        (c.hotkey.clone(), Duration::from_secs(c.max_recording_seconds))
    };
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("DictateRustWindow");
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&class);
        let icons = [
            make_icon((156, 163, 175)),
            make_icon((34, 197, 94)),
            make_icon((239, 68, 68)),
            make_icon((234, 179, 8)),
            make_icon((249, 115, 22)),
        ];
        let app = App {
            hotkey,
            hotkey_text,
            max_recording,
            cfg,
            status,
            recorder,
            icons,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            ui: Mutex::new(Ui { registered: false, hold_started: None, shown: None }),
        };
        let _ = APP.set(app);
        let app = APP.get().expect("app state set above");

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("dictate-rust"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let _ = HWND_RAW.set(hwnd.0 as isize);
        refresh_tray(hwnd, app, true);
        try_register(hwnd, app);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
