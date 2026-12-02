//! Text injection into the focused window via Unicode SendInput.

use crate::text;
use anyhow::{anyhow, Result};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_RETURN,
};

const CF_UNICODETEXT: u32 = 13;
// Ctrl, Alt, Left/Right Win: held, they turn typed characters into shortcuts.
const SHORTCUT_MODIFIERS: [i32; 4] = [0x11, 0x12, 0x5B, 0x5C];
// Unassigned virtual key: no application binds it.
const MENU_MASK_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

pub fn is_key_down(vk: u32) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn key(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(anyhow!("SendInput delivered {sent}/{} events (elevated window in focus?)", inputs.len()));
    }
    Ok(())
}

/// Wait until no shortcut modifier is physically down, so typed characters
/// are not turned into Alt/Ctrl/Win shortcuts. Returns false on timeout.
pub fn wait_for_modifiers_released(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while SHORTCUT_MODIFIERS.iter().any(|&vk| is_key_down(vk as u32)) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Type `text` in bursts of `chunk_chars`, pausing `pause` between bursts so
/// terminal UIs can drain their input queue. Before every burst it waits (up
/// to `modifier_timeout`) for Alt/Ctrl/Win to be up, so pressing the hotkey
/// mid-typing pauses the text instead of turning it into shortcuts.
pub fn type_text(text: &str, chunk_chars: usize, pause: Duration, modifier_timeout: Duration) -> Result<()> {
    let per_char = if chunk_chars == 0 { Duration::from_millis(10) } else { pause };
    for (i, chunk) in text::chunks(text, chunk_chars).into_iter().enumerate() {
        if i > 0 {
            std::thread::sleep(per_char);
        }
        if !wait_for_modifiers_released(modifier_timeout) {
            log::warn!("A modifier key is still down; typing anyway");
        }
        let mut inputs = Vec::with_capacity(chunk.len() * 2);
        for unit in chunk.encode_utf16() {
            inputs.push(key(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
            inputs.push(key(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        send(&inputs)?;
    }
    Ok(())
}

/// Tap an unassigned key while Alt is held, so the focused app sees an Alt
/// combination rather than a bare Alt tap and leaves its menu bar closed.
pub fn send_menu_mask() -> Result<()> {
    send(&[key(MENU_MASK_KEY, 0, KEYBD_EVENT_FLAGS(0)), key(MENU_MASK_KEY, 0, KEYEVENTF_KEYUP)])
}

pub fn press_enter() -> Result<()> {
    send(&[key(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)), key(VK_RETURN, 0, KEYEVENTF_KEYUP)])
}

pub fn set_clipboard(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        OpenClipboard(None)?;
        let result = (|| -> Result<()> {
            EmptyClipboard()?;
            let handle: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
            let dest = GlobalLock(handle) as *mut u16;
            if dest.is_null() {
                return Err(anyhow!("GlobalLock failed"));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dest, wide.len());
            let _ = GlobalUnlock(handle);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0)))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}
