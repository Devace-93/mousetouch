//! Open the Start menu on the monitor the pointer is on.
//!
//! The Windows key (and so any keyboard) always opens it on the primary
//! monitor. Each monitor's taskbar has its own Start button, though, and
//! pressing that one opens the menu there. The button is reached through UI
//! Automation, like a screen reader would, so the pointer does not move.

use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationTogglePattern, TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_InvokePatternId,
    UIA_LegacyIAccessiblePatternId, UIA_TogglePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_LWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetCursorPos};

pub fn open_at_pointer() -> Result<()> {
    match press_start_button() {
        Ok(()) => Ok(()),
        Err(e) => {
            // No taskbar on that monitor (Windows can be set to show it only on the
            // main one), or the shell changed: the key still opens the menu somewhere.
            log::debug!("start button not reachable ({e:#}); pressing the Windows key");
            press_windows_key()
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

fn press_start_button() -> Result<()> {
    let taskbar = taskbar_at_pointer()?;
    unsafe {
        // Fine to call again on a thread that already did.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).context("UI Automation")?;
        let bar = uia.ElementFromHandle(taskbar).context("taskbar element")?;
        let mut id = VARIANT::default();
        (*id.Anonymous.Anonymous).vt = VT_BSTR;
        (*id.Anonymous.Anonymous).Anonymous.bstrVal = ManuallyDrop::new(BSTR::from("StartButton"));
        let is_start = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id);
        let _ = VariantClear(&mut id);
        let is_start = is_start.context("condition")?;
        let button = bar.FindFirst(TreeScope_Descendants, &is_start).context("Start button")?;
        // The button is a plain one on some Windows versions and a toggle on others.
        if let Ok(p) = button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            p.Invoke().context("invoke")?;
        } else if let Ok(p) = button.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            p.Toggle().context("toggle")?;
        } else {
            let p: IUIAutomationLegacyIAccessiblePattern =
                button.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId).context("no way to press the button")?;
            p.DoDefaultAction().context("default action")?;
        }
    }
    Ok(())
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
