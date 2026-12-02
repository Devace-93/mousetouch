//! Open the Start menu on the monitor the pointer is on.
//!
//! The Windows key (and so any keyboard) always opens it on the primary
//! monitor. Each monitor's taskbar has its own Start button, though, and
//! pressing that one opens the menu there. The button is reached through UI
//! Automation, like a screen reader would, so the pointer does not move.

use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, IUIAutomationTogglePattern, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_InvokePatternId, UIA_TogglePatternId,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, VK_LWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetCursorPos, SetCursorPos};

/// Returns how it was opened, for the log.
pub fn open_at_pointer() -> Result<String> {
    match press_start_button() {
        Ok(how) => Ok(how.to_string()),
        Err(e) => {
            // No taskbar on that monitor (Windows can be set to show it only on the
            // main one), or the shell changed: the key still opens the menu somewhere.
            press_windows_key()?;
            Ok(format!("Windows key, on the main monitor: {e:#}"))
        }
    }
}

/// The taskbar window that sits on the pointer's monitor.
fn taskbar_at_pointer() -> Result<HWND> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).context("pointer position")?;
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut after: Option<HWND> = None;
            while let Ok(hwnd) = FindWindowExW(None, after, class, PCWSTR::null()) {
                if hwnd.is_invalid() {
                    break;
                }
                if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == monitor {
                    return Ok(hwnd);
                }
                after = Some(hwnd);
            }
        }
    }
    anyhow::bail!("no taskbar on the pointer's monitor")
}

fn press_start_button() -> Result<&'static str> {
    let taskbar = taskbar_at_pointer()?;
    unsafe {
        // Fine to call again on a thread that already did.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).context("UI Automation")?;
        let bar = uia.ElementFromHandle(taskbar).context("taskbar element")?;
        // Windows 11 names the button by automation id; on Windows 10 it is a
        // child window of class "Start".
        let by = |property, value: &str| -> Result<_> {
            let mut v = VARIANT::default();
            (*v.Anonymous.Anonymous).vt = VT_BSTR;
            (*v.Anonymous.Anonymous).Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(value));
            let found = uia.CreatePropertyCondition(property, &v).and_then(|c| bar.FindFirst(TreeScope_Descendants, &c));
            let _ = VariantClear(&mut v);
            Ok(found?)
        };
        let button = by(UIA_AutomationIdPropertyId, "StartButton")
            .or_else(|_| by(UIA_ClassNamePropertyId, "Start"))
            .context("Start button")?;
        // Windows 11: the button is a toggle (or a plain button) that can be
        // pressed through automation. Windows 10: it offers neither, and its
        // legacy default action, posted mouse messages and BM_CLICK all report
        // success without opening anything (measured on 22H2), so there the only
        // thing that works is a real click.
        let force_click = std::env::var_os("MOUSETOUCH_START_CLICK").is_some(); // testing
        if force_click {
            click(button.CurrentBoundingRectangle().context("button position")?)?;
            Ok("click")
        } else if let Ok(p) = button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            p.Invoke().context("invoke")?;
            Ok("button on the pointer's monitor")
        } else if let Ok(p) = button.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            p.Toggle().context("toggle")?;
            Ok("button on the pointer's monitor")
        } else {
            click(button.CurrentBoundingRectangle().context("button position")?)?;
            Ok("click on the pointer's monitor")
        }
    }
}

/// Click the middle of `rect` and put the pointer back where it was. The jump
/// lasts a few milliseconds; nothing else opens the Windows 10 Start menu on a
/// given monitor.
fn click(rect: RECT) -> Result<()> {
    anyhow::ensure!(rect.right > rect.left && rect.bottom > rect.top, "the button has no size");
    let button = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } },
    };
    unsafe {
        let mut back = POINT::default();
        GetCursorPos(&mut back).context("pointer position")?;
        SetCursorPos((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2).context("move pointer")?;
        let inputs = [button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)];
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        // Let the shell take the click before the pointer leaves the button.
        std::thread::sleep(std::time::Duration::from_millis(40));
        let _ = SetCursorPos(back.x, back.y);
        anyhow::ensure!(sent == inputs.len() as u32, "SendInput was blocked");
    }
    Ok(())
}

/// See every monitor in real pixels: without this, positions on a monitor with
/// a different scale than the main one come back stretched and a click lands
/// in the wrong place.
pub fn dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn press_windows_key() -> Result<()> {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_LWIN, dwFlags: flags, ..Default::default() } },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    anyhow::ensure!(sent == inputs.len() as u32, "SendInput was blocked");
    Ok(())
}
