#![windows_subsystem = "windows"]

use dictate_rust::config::{self, Config};
use dictate_rust::engine::{self, Status};
use dictate_rust::{cli, hotkey, logger, transcribe, ui};
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Console::{AllocConsole, AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

fn fatal(message: &str) -> ! {
    log::error!("{message}");
    let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(wide.as_ptr()), w!("dictate-rust"), MB_OK | MB_ICONERROR);
    }
    std::process::exit(1);
}

fn wait_for_pid(pid: u32) {
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(handle, 15_000);
            let _ = CloseHandle(handle);
        }
    }
}

fn run_cli(args: &[String], mut cfg: Config) -> ! {
    unsafe {
        // Started from a terminal: use it. Started from the tray: open one.
        let from_tray = AttachConsole(ATTACH_PARENT_PROCESS).is_err() && AllocConsole().is_ok();
        let result = match args[0].as_str() {
            "healthcheck" => cli::healthcheck(&cfg),
            "calibrate" => cli::calibrate(&mut cfg),
            "transcribe" => match args.get(1) {
                Some(path) => cli::transcribe_wav(&cfg, path),
                None => Err(anyhow::anyhow!("usage: dictate-rust transcribe <file.wav>")),
            },
            "import-config" => match args.get(1) {
                Some(path) => cli::import_config(path),
                None => Err(anyhow::anyhow!("usage: dictate-rust import-config <path to config.py>")),
            },
            "type-test" => match args.get(1) {
                Some(text) => cli::type_test(&cfg, text, args.get(2).and_then(|n| n.parse().ok()).unwrap_or(1)),
                None => Err(anyhow::anyhow!("usage: dictate-rust type-test <text> [repeats]")),
            },
            "download-model" => cli::download_model(&cfg, args.get(1).map(String::as_str)),
            other => Err(anyhow::anyhow!(
                "unknown command '{other}'. Commands: healthcheck, calibrate, transcribe <wav>, \
                 import-config <config.py>, download-model [name]"
            )),
        };
        let code = match result {
            Ok(()) => 0,
            Err(e) => {
                println!("[FAIL] {e:#}");
                1
            }
        };
        if from_tray {
            println!("\nPress Enter to close...");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
        std::process::exit(code);
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let echo = args.first().is_some_and(|a| a == "--console");
    if echo {
        args.remove(0);
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    let waiting_on = (args.first().map(String::as_str) == Some("--wait-pid"))
        .then(|| args.get(1).and_then(|p| p.parse::<u32>().ok()))
        .flatten();
    let is_cli = !args.is_empty() && waiting_on.is_none();

    let cfg = Config::load(&config::config_path());
    let level = cfg.as_ref().map(|c| logger::parse_level(&c.log_level)).unwrap_or(log::LevelFilter::Info);
    let log_name = if is_cli { "dictate-rust-cli.log" } else { "dictate-rust.log" };
    logger::init(&config::data_dir().join(log_name), level, echo);
    transcribe::quiet_native_logging();
    // A GUI-subsystem app has no stderr: without this a panic leaves no trace.
    std::panic::set_hook(Box::new(|info| {
        log::error!("PANIC: {info}");
        engine::error_tone();
    }));
    let cfg = cfg.unwrap_or_else(|e| fatal(&format!("Config file is invalid: {e:#}\n\n{}", config::config_path().display())));

    if is_cli {
        run_cli(&args, cfg);
    }
    if let Some(pid) = waiting_on {
        wait_for_pid(pid);
    }

    // Single instance. The handle is intentionally held for the process lifetime.
    // One instance per data folder, so a second profile (DICTATE_RUST_DIR) can coexist.
    let profile: String = config::data_dir()
        .to_string_lossy()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let mutex_name: Vec<u16> = format!("Local\\DictateRust-{profile}").encode_utf16().chain(Some(0)).collect();
    let already_running = unsafe {
        CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).is_err() || GetLastError() == ERROR_ALREADY_EXISTS
    };
    if already_running {
        log::info!("Another dictate-rust instance is already running; exiting");
        return;
    }

    log::info!("==== dictate-rust {} starting (pid {}) ====", env!("CARGO_PKG_VERSION"), std::process::id());
    engine::write_state("starting", None);
    engine::set_tone_lead_in(cfg.tone_lead_in_ms);
    let hotkey = hotkey::parse(&cfg.hotkey).unwrap_or_else(|e| fatal(&format!("Invalid hotkey in config: {e}")));
    if !config::config_path().exists() {
        if let Err(e) = cfg.save(&config::config_path()) {
            log::warn!("Could not write default config: {e:#}");
        }
    }

    let status = Status::new(Box::new(ui::notify_status));
    let ((recorder_tx, recorder_rx), (clips_tx, clips_rx)) = engine::channels();
    let shared_cfg = Arc::new(Mutex::new(cfg.clone()));
    {
        let (cfg, status) = (shared_cfg.clone(), status.clone());
        std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || engine::run_recorder(cfg, status, recorder_rx, clips_tx))
            .expect("spawn recorder thread");
    }
    {
        let status = status.clone();
        std::thread::Builder::new()
            .name("transcriber".into())
            .spawn(move || engine::run_transcriber(cfg, status, clips_rx))
            .expect("spawn transcriber thread");
    }

    if let Err(e) = ui::run(hotkey, shared_cfg, status, recorder_tx) {
        fatal(&format!("UI failed: {e:#}"));
    }
    engine::write_state("shutdown", None);
    log::info!("Exited cleanly");
    // Worker threads may be mid-transcription; nothing they hold needs unwinding.
    std::process::exit(0);
}
