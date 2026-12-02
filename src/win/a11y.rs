//! What a screen reader sees of the settings window.
//!
//! The window is drawn by hand, so Windows knows nothing about its rows and
//! buttons. Each paint leaves a list of them here (`publish`), and this module
//! serves that list through UI Automation: the window is the root and every
//! row text and control is a child that can be read and, for controls,
//! pressed. Pressing goes back to the window as a message, so the action runs
//! in the same place as a click.

use std::sync::Mutex;
use windows::core::{implement, IUnknown, Result, BSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Text,
    Button,
    /// A switch, with its state.
    Switch(bool),
    Edit,
    Link,
}

#[derive(Clone)]
pub struct Node {
    pub name: String,
    pub role: Role,
    /// Screen pixels: left, top, width, height.
    pub rect: [f64; 4],
    /// Index of the control to press (the window's hit list), if it is one.
    pub hit: Option<usize>,
}

static NODES: Mutex<Vec<Node>> = Mutex::new(Vec::new());

/// The window posts itself this (wparam = hit index) when a screen reader
/// presses a control.
pub const WM_PRESS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;

/// Called after every paint with what is on screen now.
pub fn publish(nodes: Vec<Node>) {
    *NODES.lock().unwrap() = nodes;
}

fn node(index: usize) -> Result<Node> {
    NODES.lock().unwrap().get(index).cloned().ok_or_else(|| UIA_E_ELEMENTNOTAVAILABLE_ERROR())
}

#[allow(non_snake_case)]
fn UIA_E_ELEMENTNOTAVAILABLE_ERROR() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// "Nothing there" for a method that returns an optional object.
fn none<T>() -> Result<T> {
    Err(windows::core::Error::empty())
}

/// Answer WM_GETOBJECT.
pub fn on_get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let root: IRawElementProviderSimple = Provider { hwnd: hwnd.0 as isize, index: None }.into();
    unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &root) }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IInvokeProvider, IToggleProvider)]
struct Provider {
    hwnd: isize,
    /// `None`: the window itself.
    index: Option<usize>,
}

impl Provider {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn child(&self, index: usize) -> Result<IRawElementProviderFragment> {
        if index < NODES.lock().unwrap().len() {
            Ok(Provider { hwnd: self.hwnd, index: Some(index) }.into())
        } else {
            none()
        }
    }

    fn press(&self) -> Result<()> {
        let hit = node(self.index.ok_or_else(UIA_E_ELEMENTNOTAVAILABLE_ERROR)?)?.hit.ok_or_else(UIA_E_ELEMENTNOTAVAILABLE_ERROR)?;
        unsafe { PostMessageW(Some(self.hwnd()), WM_PRESS, WPARAM(hit), LPARAM(0)) }
    }
}

fn variant_i4(value: i32) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        (*v.Anonymous.Anonymous).vt = VT_I4;
        (*v.Anonymous.Anonymous).Anonymous.lVal = value;
    }
    v
}

fn variant_bool(value: bool) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        (*v.Anonymous.Anonymous).vt = VT_BOOL;
        (*v.Anonymous.Anonymous).Anonymous.boolVal = windows::Win32::Foundation::VARIANT_BOOL(if value { -1 } else { 0 });
    }
    v
}

fn variant_text(value: &str) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        (*v.Anonymous.Anonymous).vt = VT_BSTR;
        (*v.Anonymous.Anonymous).Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(value));
    }
    v
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let Some(index) = self.index else { return none() };
        let n = node(index)?;
        let me = || -> IUnknown { Provider { hwnd: self.hwnd, index: self.index }.into() };
        match n.role {
            Role::Switch(_) if pattern == UIA_TogglePatternId => Ok(me()),
            Role::Button | Role::Edit | Role::Link if pattern == UIA_InvokePatternId && n.hit.is_some() => Ok(me()),
            _ => none(),
        }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let Some(index) = self.index else {
            return Ok(match property {
                p if p == UIA_ControlTypePropertyId => variant_i4(UIA_WindowControlTypeId.0),
                _ => VARIANT::default(),
            });
        };
        let n = node(index)?;
        Ok(match property {
            p if p == UIA_NamePropertyId => variant_text(&n.name),
            p if p == UIA_ControlTypePropertyId => variant_i4(
                match n.role {
                    Role::Text => UIA_TextControlTypeId,
                    Role::Button => UIA_ButtonControlTypeId,
                    Role::Switch(_) => UIA_CheckBoxControlTypeId,
                    Role::Edit => UIA_EditControlTypeId,
                    Role::Link => UIA_HyperlinkControlTypeId,
                }
                .0,
            ),
            p if p == UIA_IsControlElementPropertyId || p == UIA_IsContentElementPropertyId || p == UIA_IsEnabledPropertyId => variant_bool(true),
            p if p == UIA_IsKeyboardFocusablePropertyId => variant_bool(n.hit.is_some()),
            p if p == UIA_AutomationIdPropertyId => variant_text(&format!("item{index}")),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        match self.index {
            None => unsafe { UiaHostProviderFromHwnd(self.hwnd()) },
            Some(_) => none(),
        }
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let count = NODES.lock().unwrap().len();
        match (self.index, direction) {
            (None, d) if d == NavigateDirection_FirstChild && count > 0 => self.child(0),
            (None, d) if d == NavigateDirection_LastChild && count > 0 => self.child(count - 1),
            (Some(_), d) if d == NavigateDirection_Parent => Ok(Provider { hwnd: self.hwnd, index: None }.into()),
            (Some(i), d) if d == NavigateDirection_NextSibling => self.child(i + 1),
            (Some(i), d) if d == NavigateDirection_PreviousSibling && i > 0 => self.child(i - 1),
            _ => none(),
        }
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let Some(index) = self.index else { return Ok(std::ptr::null_mut()) }; // the host window supplies it
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, 2);
            for (at, value) in [UiaAppendRuntimeId as i32, index as i32].into_iter().enumerate() {
                SafeArrayPutElement(array, &(at as i32), (&value as *const i32).cast())?;
            }
            Ok(array)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        match self.index {
            None => Ok(UiaRect::default()), // the host window supplies it
            Some(index) => {
                let [left, top, width, height] = node(index)?.rect;
                Ok(UiaRect { left, top, width, height })
            }
        }
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Provider { hwnd: self.hwnd, index: None }.into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        // Later nodes are on top (a control inside a row).
        let found = NODES.lock().unwrap().iter().rposition(|n| {
            let [left, top, width, height] = n.rect;
            x >= left && x < left + width && y >= top && y < top + height
        });
        match found {
            Some(index) => self.child(index),
            None => none(),
        }
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        none()
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> Result<()> {
        self.press()
    }
}

impl IToggleProvider_Impl for Provider_Impl {
    fn Toggle(&self) -> Result<()> {
        self.press()
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        match node(self.index.ok_or_else(UIA_E_ELEMENTNOTAVAILABLE_ERROR)?)?.role {
            Role::Switch(true) => Ok(ToggleState_On),
            _ => Ok(ToggleState_Off),
        }
    }
}
