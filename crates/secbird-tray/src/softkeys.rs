//! The keyboard hook for keys remapped in software ([`secbird_core::softkeys`]). It runs
//! only while a connected keyboard's active profile remaps a key: no remaps, no hook. It
//! sees key codes and nothing else, keeps none of them, and lets every key that isn't
//! remapped through untouched. Keys other programs send (injected) are left alone, which
//! also keeps it from catching the keys it sends itself.

use secbird_core::softkeys::{Event, Output, Remapper, Scan};
use std::collections::BTreeMap;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION,
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, PM_NOREMOVE, WH_KEYBOARD_LL, WM_QUIT,
};

/// Marks the keys this module sends.
const TAG: usize = 0x5EC8_B1D0;

struct Hook {
    remap: Remapper,
    /// The hook's thread, while it runs.
    thread: Option<u32>,
}

static HOOK: Mutex<Hook> = Mutex::new(Hook { remap: Remapper::new(), thread: None });

fn lock() -> std::sync::MutexGuard<'static, Hook> {
    HOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Remap by `table` from now on; an empty one takes the hook away.
pub fn set(table: BTreeMap<Scan, Output>) {
    let mut hook = lock();
    let released = hook.remap.set_table(table);
    let on = !hook.remap.table().is_empty();
    match (on, hook.thread) {
        (true, None) => {
            hook.thread = start();
            secbird_core::log::append(&format!("software key remap on: {} key(s)", hook.remap.table().len()));
        }
        (false, Some(id)) => {
            unsafe { PostThreadMessageW(id, WM_QUIT, 0, 0) };
            hook.thread = None;
            secbird_core::log::append("software key remap off");
        }
        _ => {}
    }
    drop(hook);
    send(&released);
}

/// Release anything held and take the hook away (tray exit).
pub fn stop() {
    set(BTreeMap::new());
}

/// The hook on a thread of its own, with the message loop a low-level hook needs.
fn start() -> Option<u32> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let mut msg = zeroed();
        // Make the thread's message queue before anyone posts WM_QUIT to it.
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(null()), 0);
        if hook.is_null() {
            secbird_core::log::append("software key remap: Windows refused the keyboard hook");
            let _ = tx.send(None);
            return;
        }
        let _ = tx.send(Some(GetCurrentThreadId()));
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
        UnhookWindowsHookEx(hook);
    });
    rx.recv().ok().flatten()
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lparam as *const KBDLLHOOKSTRUCT);
        if k.flags & LLKHF_INJECTED == 0 {
            let scan = (k.scanCode as u16 & 0xFF) | if k.flags & LLKHF_EXTENDED != 0 { 0xE000 } else { 0 };
            let up = k.flags & LLKHF_UP != 0;
            // Decide under the lock, send after it: what we send comes back through here.
            let events = lock().remap.key(scan, up);
            if let Some(events) = events {
                send(&events);
                return 1;
            }
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

fn send(events: &[Event]) {
    if events.is_empty() {
        return;
    }
    let inputs: Vec<INPUT> = events
        .iter()
        .map(|e| {
            let (vk, scan, mut flags, up) = match *e {
                Event::Scan { scan, up } => {
                    let ext = if scan & 0xFF00 != 0 { KEYEVENTF_EXTENDEDKEY } else { 0 };
                    (0, scan & 0xFF, KEYEVENTF_SCANCODE | ext, up)
                }
                // Media keys and Num Lock are extended keys; Pause isn't.
                Event::Vk { vk, up } => (vk as u16, 0, if vk == 0x13 { 0 } else { KEYEVENTF_EXTENDEDKEY }, up),
            };
            if up {
                flags |= KEYEVENTF_KEYUP;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: TAG } },
            }
        })
        .collect();
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}
