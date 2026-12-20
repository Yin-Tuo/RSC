//! Notification-area icon (idle / recording variants) and the "start with
//! Windows" toggle. Thin Win32: Shell_NotifyIconW for the icon, the per-user
//! Run key for autostart.

use std::sync::atomic::{AtomicU8, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{LoadIconW, HICON, IDI_APPLICATION};

use crate::strutil::{self, Locale, S};
use super::win;
use super::MSG_TRAY;

const ICON_APP: u16 = 1; // resource id 1: the app mark
const ICON_REC: u16 = 2; // resource id 2: the recording mark

// Last pushed look: 0 = none, else (icon id) | (language bit << 4) | 0x80.
static PUSHED: AtomicU8 = AtomicU8::new(0);

fn icon(id: u16) -> HICON {
    unsafe {
        GetModuleHandleW(None)
            .ok()
            .and_then(|m| LoadIconW(HINSTANCE(m.0), PCWSTR(id as usize as *const u16)).ok())
            .or_else(|| LoadIconW(HINSTANCE::default(), IDI_APPLICATION).ok())
            .unwrap_or_default()
    }
}

fn tray_data(bar: HWND, icon_id: u16, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: bar,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: MSG_TRAY,
        hIcon: icon(icon_id),
        ..Default::default()
    };
    let wide: Vec<u16> = tip.encode_utf16().take(nid.szTip.len() - 1).collect();
    nid.szTip[..wide.len()].copy_from_slice(&wide);
    nid
}

/// (icon id, tooltip) for the current recording state and language.
fn look(recording: bool, locale: Locale) -> (u16, &'static str) {
    if recording {
        (ICON_REC, strutil::t(locale, S::TrayRec))
    } else {
        (ICON_APP, strutil::t(locale, S::TrayIdle))
    }
}

/// Add the tray icon; also remembered as the toast anchor.
pub fn add(bar: HWND, recording: bool, locale: Locale) {
    win::set_toast_owner(bar);
    let (id, msg) = look(recording, locale);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(bar, id, msg));
    }
    PUSHED.store(look_key(id, locale), Ordering::Relaxed);
}

/// Keep the icon and tooltip in sync with the recording state; cheap enough
/// to call from every repaint.
pub fn sync(bar: HWND, recording: bool, locale: Locale) {
    let (id, msg) = look(recording, locale);
    let key = look_key(id, locale);
    let pushed = PUSHED.load(Ordering::Relaxed);
    if pushed == key || pushed == 0 {
        return; // unchanged, or the icon was never added
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(bar, id, msg));
    }
    PUSHED.store(key, Ordering::Relaxed);
}

fn look_key(id: u16, locale: Locale) -> u8 {
    id as u8 | (((locale == Locale::Zh) as u8) << 4) | 0x80
}

/// Remove the tray icon.
pub fn remove(bar: HWND) {
    if PUSHED.swap(0, Ordering::Relaxed) != 0 {
        let (id, _) = look(false, Locale::En);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(bar, id, ""));
        }
    }
}

// ── Autostart ───────────────────────────────────────────────────────────────

const RUN_KEY: PCWSTR = windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = windows::core::w!("RSC");

fn exe_command() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("\"{exe}\"")
}

unsafe fn open(access: REG_SAM_FLAGS) -> Option<HKEY> {
    let mut hkey = HKEY::default();
    let rc = RegCreateKeyExW(
        HKEY_CURRENT_USER,
        RUN_KEY,
        0,
        PCWSTR::null(),
        REG_OPTION_NON_VOLATILE,
        access,
        None,
        &mut hkey,
        None,
    );
    (rc == ERROR_SUCCESS).then_some(hkey)
}

fn read_value() -> Option<String> {
    unsafe {
        let hkey = open(KEY_READ)?;
        let mut buf = vec![0u8; 2048];
        let mut size = buf.len() as u32;
        let mut kind = REG_VALUE_TYPE::default();
        let rc = RegQueryValueExW(
            hkey,
            RUN_VALUE,
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if rc != ERROR_SUCCESS || size < 2 {
            return None;
        }
        // REG_SZ data is UTF-16 including a trailing NUL.
        let n = (size as usize / 2).saturating_sub(1);
        let units = std::slice::from_raw_parts(buf.as_ptr() as *const u16, n);
        Some(String::from_utf16_lossy(units))
    }
}

/// True when the Run entry exists and points at the current executable.
pub fn is_enabled() -> bool {
    match read_value() {
        Some(stored) => stored.eq_ignore_ascii_case(&exe_command()),
        None => false,
    }
}

fn set(enabled: bool) -> Result<(), String> {
    unsafe {
        let Some(hkey) = open(KEY_READ | KEY_WRITE) else {
            return Err("cannot open the Run registry key".into());
        };
        let rc = if enabled {
            let cmd = exe_command();
            let mut data: Vec<u16> = cmd.encode_utf16().collect();
            data.push(0);
            let bytes =
                std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            RegSetValueExW(hkey, RUN_VALUE, 0, REG_SZ, Some(bytes))
        } else {
            let rc = RegDeleteValueW(hkey, RUN_VALUE);
            // Removing an absent value is success from the caller's view.
            if rc == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                rc
            }
        };
        let _ = RegCloseKey(hkey);
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("registry write failed (code {})", rc.0))
        }
    }
}

/// Flip the setting; returns the new state on success.
pub fn toggle() -> Result<bool, String> {
    let next = !is_enabled();
    set(next).map(|()| next)
}
