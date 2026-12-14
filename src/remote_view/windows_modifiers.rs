use std::{cell::Cell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LWIN, VK_RWIN},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
            HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_UP, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL,
        },
    },
};

thread_local! {
    static TARGET: Cell<HWND> = const { Cell::new(null_mut()) };
    static SWALLOWED: Cell<u8> = const { Cell::new(0) };
}

pub(super) struct Capture(HHOOK);

impl Capture {
    pub(super) fn new() -> Self {
        Self(unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(on_key),
                GetModuleHandleW(null_mut()),
                0,
            )
        })
    }

    pub(super) fn focus(&self, title: &str) {
        let window = unsafe { GetForegroundWindow() };
        if self.0.is_null() || window.is_null() {
            self.blur();
            return;
        }
        if TARGET.get() == window {
            return;
        }
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        if process != std::process::id() {
            self.blur();
            return;
        }
        let mut text = [0u16; 128];
        let len = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
        if len > 0
            && text[..len as usize]
                .iter()
                .copied()
                .eq(title.encode_utf16())
        {
            TARGET.set(window);
        } else {
            self.blur();
        }
    }

    pub(super) fn blur(&self) {
        TARGET.set(null_mut());
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.blur();
        if !self.0.is_null() {
            unsafe { UnhookWindowsHookEx(self.0) };
        }
        SWALLOWED.set(0);
    }
}

pub(super) fn pressed() -> bool {
    let target = TARGET.get();
    (!target.is_null() && target == unsafe { GetForegroundWindow() } && SWALLOWED.get() != 0)
        || unsafe { GetAsyncKeyState(VK_LWIN.into()) < 0 || GetAsyncKeyState(VK_RWIN.into()) < 0 }
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        let bit = match event.vkCode as u16 {
            VK_LWIN => 1,
            VK_RWIN => 2,
            _ => 0,
        };
        if bit != 0 {
            let swallowed = SWALLOWED.get();
            if event.flags & LLKHF_UP != 0 {
                if swallowed & bit != 0 {
                    SWALLOWED.set(swallowed & !bit);
                    return 1;
                }
            } else {
                let target = TARGET.get();
                let already_down = unsafe { GetAsyncKeyState(event.vkCode as i32) } < 0;
                if swallowed & bit != 0
                    || (!target.is_null()
                        && target == unsafe { GetForegroundWindow() }
                        && !already_down)
                {
                    SWALLOWED.set(swallowed | bit);
                    return 1;
                }
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}
