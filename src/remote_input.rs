use crate::wire::{
    MOD_ALT, MOD_CTRL, MOD_MASK, MOD_SHIFT, MOD_SUPER, MouseButton, RemoteInput, RemoteKey,
    ScreenPoint,
};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;

pub fn check_permission(_view_only: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use core_graphics::access::ScreenCaptureAccess;
        let access = ScreenCaptureAccess;
        ensure!(
            access.preflight() || access.request(),
            "请为 EryFlow 授予屏幕与系统音频录制权限后重试"
        );
        if _view_only {
            return Ok(());
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGPreflightPostEventAccess() -> bool;
            fn CGRequestPostEventAccess() -> bool;
        }
        ensure!(
            unsafe { CGPreflightPostEventAccess() || CGRequestPostEventAccess() },
            "请在系统设置中为 EryFlow 授予辅助功能权限后重试"
        );
    }
    Ok(())
}

#[derive(Default)]
pub struct InputState {
    keys: BTreeSet<RemoteKey>,
    buttons: BTreeSet<MouseButton>,
    modifiers: u8,
    cursor: (i32, i32),
    #[cfg(target_os = "macos")]
    mouse: MacMouse,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct MacMouse {
    last_click: Option<(MouseButton, (i32, i32), std::time::Instant, i64)>,
    sequence: u16,
    pressed: std::collections::BTreeMap<MouseButton, (u16, i64)>,
}

#[cfg(any(target_os = "macos", test))]
impl MacMouse {
    fn needs_move(&self, previous: (i32, i32), next: (i32, i32)) -> bool {
        self.pressed.is_empty() || previous != next
    }

    fn drag_event(&self) -> Option<(MouseButton, (u16, i64))> {
        self.pressed
            .first_key_value()
            .map(|(&button, &click)| (button, click))
    }

    fn button_event(
        &mut self,
        button: MouseButton,
        down: bool,
        cursor: (i32, i32),
        now: std::time::Instant,
    ) -> Option<(u16, i64)> {
        if !down {
            return self.pressed.remove(&button);
        }
        let count = self
            .last_click
            .filter(|(previous, position, when, _)| {
                *previous == button
                    && now.duration_since(*when) <= std::time::Duration::from_millis(500)
                    && position.0.abs_diff(cursor.0) <= 4
                    && position.1.abs_diff(cursor.1) <= 4
            })
            .map_or(1, |(_, _, _, count)| (count + 1).min(3));
        self.last_click = Some((button, cursor, now, count));
        self.sequence = self.sequence.wrapping_add(1).max(1);
        let click = (self.sequence, count);
        self.pressed.insert(button, click);
        Some(click)
    }
}

#[cfg(test)]
mod mac_mouse_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn double_click_pairs_each_release_without_a_stationary_drag() {
        let mut mouse = MacMouse::default();
        let bounds = (-1920, 0, 1920, 1080);
        let start = cursor_position([32768, 32768], bounds);
        let end = cursor_position([32769, 32769], bounds);
        let now = Instant::now();
        for count in 1..=2 {
            let time = now + Duration::from_millis(150 * count);
            let down = mouse.button_event(MouseButton::Left, true, start, time);
            assert_eq!(down, Some((count as u16, count as i64)));
            assert!(!mouse.needs_move(start, end));
            assert_eq!(
                mouse.button_event(MouseButton::Left, false, end, time),
                down
            );
        }
    }

    #[test]
    fn drag_preserves_each_pressed_button_and_resets_click_count_after_timeout() {
        let mut mouse = MacMouse::default();
        let start = (200, 250);
        let end = (300, 320);
        let now = Instant::now();
        let left = mouse.button_event(MouseButton::Left, true, start, now);
        assert!(mouse.needs_move(start, end));
        let right = mouse.button_event(MouseButton::Right, true, end, now);
        assert_ne!(left, right);
        assert_eq!(
            mouse.drag_event(),
            left.map(|click| (MouseButton::Left, click))
        );
        assert_eq!(mouse.button_event(MouseButton::Left, false, end, now), left);
        assert_eq!(
            mouse.drag_event(),
            right.map(|click| (MouseButton::Right, click))
        );
        assert_eq!(
            mouse.button_event(MouseButton::Right, false, end, now),
            right
        );
        assert!(mouse.drag_event().is_none());
        let later = now + Duration::from_secs(1);
        assert_eq!(
            mouse.button_event(MouseButton::Right, true, end, later),
            Some((3, 1))
        );
    }
}

pub(super) fn cursor_position(
    point: ScreenPoint,
    (left, top, width, height): (i32, i32, u32, u32),
) -> (i32, i32) {
    let scale = |value: u16, extent: u32| {
        let range = i64::from(u16::MAX);
        let offset = i64::from(value) * i64::from(extent.saturating_sub(1));
        ((offset + range / 2) / range) as i32
    };
    (left + scale(point[0], width), top + scale(point[1], height))
}

impl InputState {
    pub fn apply(&mut self, input: RemoteInput, bounds: (i32, i32, u32, u32)) -> Result<()> {
        match input {
            RemoteInput::Move(point) => self.move_cursor(point, bounds)?,
            RemoteInput::Button(point, button, down) => {
                self.move_cursor(point, bounds)?;
                if self.buttons.contains(&button) != down {
                    self.post_button(button, down)?;
                    if down {
                        self.buttons.insert(button);
                    } else {
                        self.buttons.remove(&button);
                    }
                }
            }
            RemoteInput::Wheel(point, x, y) => {
                self.move_cursor(point, bounds)?;
                self.post_wheel(x.clamp(-480, 480), y.clamp(-480, 480))?;
            }
            RemoteInput::Key(key, down) => {
                if down || self.keys.contains(&key) {
                    self.post_key(key, down)?;
                    if down {
                        self.keys.insert(key);
                    } else {
                        self.keys.remove(&key);
                    }
                }
            }
            RemoteInput::Modifiers(modifiers) => self.set_modifiers(modifiers & MOD_MASK)?,
            RemoteInput::Release => self.release(),
        }
        Ok(())
    }

    fn set_modifiers(&mut self, next: u8) -> Result<()> {
        for bit in [MOD_CTRL, MOD_SHIFT, MOD_ALT, MOD_SUPER] {
            if (self.modifiers ^ next) & bit != 0 {
                let down = next & bit != 0;
                self.post_modifier(bit, down)?;
                self.modifiers ^= bit;
            }
        }
        Ok(())
    }

    fn move_cursor(&mut self, point: ScreenPoint, bounds: (i32, i32, u32, u32)) -> Result<()> {
        ensure!(bounds.2 > 0 && bounds.3 > 0, "显示器不可用");
        let next = cursor_position(point, bounds);
        #[cfg(target_os = "macos")]
        if !self.mouse.needs_move(self.cursor, next) {
            return Ok(());
        }
        self.cursor = next;
        self.post_move()
    }

    fn release(&mut self) {
        for button in std::mem::take(&mut self.buttons) {
            let _ = self.post_button(button, false);
        }
        for key in std::mem::take(&mut self.keys) {
            let _ = self.post_key(key, false);
        }
        let _ = self.set_modifiers(0);
        #[cfg(target_os = "macos")]
        {
            self.mouse = MacMouse::default();
        }
    }
}

impl Drop for InputState {
    fn drop(&mut self) {
        self.release();
    }
}

// ANSI positions for macOS and virtual key codes for Windows.
fn key_codes(key: RemoteKey) -> (u16, u16) {
    use RemoteKey::*;
    match key {
        A => (0x00, 0x41),
        B => (0x0b, 0x42),
        C => (0x08, 0x43),
        D => (0x02, 0x44),
        E => (0x0e, 0x45),
        F => (0x03, 0x46),
        G => (0x05, 0x47),
        H => (0x04, 0x48),
        I => (0x22, 0x49),
        J => (0x26, 0x4a),
        K => (0x28, 0x4b),
        L => (0x25, 0x4c),
        M => (0x2e, 0x4d),
        N => (0x2d, 0x4e),
        O => (0x1f, 0x4f),
        P => (0x23, 0x50),
        Q => (0x0c, 0x51),
        R => (0x0f, 0x52),
        S => (0x01, 0x53),
        T => (0x11, 0x54),
        U => (0x20, 0x55),
        V => (0x09, 0x56),
        W => (0x0d, 0x57),
        X => (0x07, 0x58),
        Y => (0x10, 0x59),
        Z => (0x06, 0x5a),
        Num0 => (0x1d, 0x30),
        Num1 => (0x12, 0x31),
        Num2 => (0x13, 0x32),
        Num3 => (0x14, 0x33),
        Num4 => (0x15, 0x34),
        Num5 => (0x17, 0x35),
        Num6 => (0x16, 0x36),
        Num7 => (0x1a, 0x37),
        Num8 => (0x1c, 0x38),
        Num9 => (0x19, 0x39),
        F1 => (0x7a, 0x70),
        F2 => (0x78, 0x71),
        F3 => (0x63, 0x72),
        F4 => (0x76, 0x73),
        F5 => (0x60, 0x74),
        F6 => (0x61, 0x75),
        F7 => (0x62, 0x76),
        F8 => (0x64, 0x77),
        F9 => (0x65, 0x78),
        F10 => (0x6d, 0x79),
        F11 => (0x67, 0x7a),
        F12 => (0x6f, 0x7b),
        ArrowDown => (0x7d, 0x28),
        ArrowLeft => (0x7b, 0x25),
        ArrowRight => (0x7c, 0x27),
        ArrowUp => (0x7e, 0x26),
        Escape => (0x35, 0x1b),
        Tab => (0x30, 0x09),
        Backspace => (0x33, 0x08),
        Enter => (0x24, 0x0d),
        Space => (0x31, 0x20),
        Insert => (0x72, 0x2d),
        Delete => (0x75, 0x2e),
        Home => (0x73, 0x24),
        End => (0x77, 0x23),
        PageUp => (0x74, 0x21),
        PageDown => (0x79, 0x22),
        Comma => (0x2b, 0xbc),
        Backslash => (0x2a, 0xdc),
        Slash => (0x2c, 0xbf),
        OpenBracket => (0x21, 0xdb),
        CloseBracket => (0x1e, 0xdd),
        Backtick => (0x32, 0xc0),
        Minus => (0x1b, 0xbd),
        Period => (0x2f, 0xbe),
        Equals => (0x18, 0xbb),
        Semicolon => (0x29, 0xba),
        Quote => (0x27, 0xde),
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::*, WindowsAndMessaging::SetPhysicalCursorPos,
    };

    fn send(input: INPUT) -> Result<()> {
        ensure!(
            unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } == 1,
            "Windows 拒绝输入，请确认当前桌面已解锁且目标窗口权限相同"
        );
        Ok(())
    }

    fn mouse(flags: u32, data: i16) -> Result<()> {
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    mouseData: i32::from(data) as u32,
                    ..Default::default()
                },
            },
        })
    }

    fn key(code: u16, down: bool, extended: bool) -> Result<()> {
        let flags = if down { 0 } else { KEYEVENTF_KEYUP }
            | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: code,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        })
    }

    impl InputState {
        pub(super) fn post_move(&self) -> Result<()> {
            ensure!(
                unsafe { SetPhysicalCursorPos(self.cursor.0, self.cursor.1) } != 0,
                "无法移动指针"
            );
            Ok(())
        }

        pub(super) fn post_button(&self, button: MouseButton, down: bool) -> Result<()> {
            mouse(
                match (button, down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                },
                0,
            )
        }

        pub(super) fn post_wheel(&self, x: i16, y: i16) -> Result<()> {
            if y != 0 {
                mouse(MOUSEEVENTF_WHEEL, y)?;
            }
            if x != 0 {
                mouse(MOUSEEVENTF_HWHEEL, -x)?;
            }
            Ok(())
        }

        pub(super) fn post_key(&self, pressed: RemoteKey, down: bool) -> Result<()> {
            let (_, code) = key_codes(pressed);
            key(code, down, matches!(code, 0x21..=0x28 | 0x2d | 0x2e))
        }

        pub(super) fn post_modifier(&self, bit: u8, down: bool) -> Result<()> {
            let code = match bit {
                MOD_CTRL => VK_LCONTROL,
                crate::wire::MOD_SHIFT => VK_LSHIFT,
                crate::wire::MOD_ALT => VK_LMENU,
                _ => VK_LWIN,
            };
            key(code, down, bit == MOD_SUPER)
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use core_graphics::{
        event::{
            CGEvent, CGEventFlags as Flags, CGEventTapLocation, CGEventType as Kind,
            CGMouseButton as Button, EventField, KeyCode, ScrollEventUnit,
        },
        event_source::{CGEventSource, CGEventSourceStateID},
        geometry::CGPoint,
    };
    use std::time::Instant;

    fn source() -> Result<CGEventSource> {
        CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| anyhow::anyhow!("无法创建远程输入源"))
    }

    fn flags(modifiers: u8) -> Flags {
        let mut flags = Flags::empty();
        for (bit, flag) in [
            (MOD_CTRL, Flags::CGEventFlagControl),
            (MOD_SHIFT, Flags::CGEventFlagShift),
            (MOD_ALT, Flags::CGEventFlagAlternate),
            (MOD_SUPER, Flags::CGEventFlagCommand),
        ] {
            flags.set(flag, modifiers & bit != 0);
        }
        flags
    }

    fn post(event: Result<CGEvent, ()>, modifiers: u8) -> Result<()> {
        let event = event.map_err(|_| anyhow::anyhow!("无法创建远程输入事件"))?;
        event.set_flags(flags(modifiers));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    fn set_click(event: &CGEvent, (number, count): (u16, i64)) {
        event.set_integer_value_field(EventField::MOUSE_EVENT_NUMBER, i64::from(number));
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, count);
    }

    fn kind(button: MouseButton) -> (Button, Kind, Kind, Kind) {
        match button {
            MouseButton::Left => (
                Button::Left,
                Kind::LeftMouseDown,
                Kind::LeftMouseUp,
                Kind::LeftMouseDragged,
            ),
            MouseButton::Right => (
                Button::Right,
                Kind::RightMouseDown,
                Kind::RightMouseUp,
                Kind::RightMouseDragged,
            ),
            MouseButton::Middle => (
                Button::Center,
                Kind::OtherMouseDown,
                Kind::OtherMouseUp,
                Kind::OtherMouseDragged,
            ),
        }
    }

    impl InputState {
        fn point(&self) -> CGPoint {
            CGPoint::new(f64::from(self.cursor.0), f64::from(self.cursor.1))
        }

        pub(super) fn post_move(&self) -> Result<()> {
            let drag = self.mouse.drag_event();
            let (button, movement) = match drag {
                Some((button, _)) => {
                    let (native, _, _, dragged) = kind(button);
                    (native, dragged)
                }
                None => (Button::Left, Kind::MouseMoved),
            };
            let event = CGEvent::new_mouse_event(source()?, movement, self.point(), button);
            if let (Ok(event), Some((_, click))) = (&event, drag) {
                set_click(event, click);
            }
            post(event, self.modifiers)
        }

        pub(super) fn post_button(&mut self, button: MouseButton, down: bool) -> Result<()> {
            let (native_button, press, release, _) = kind(button);
            let event = CGEvent::new_mouse_event(
                source()?,
                if down { press } else { release },
                self.point(),
                native_button,
            );
            if let Ok(event) = &event
                && let Some((number, count)) =
                    self.mouse
                        .button_event(button, down, self.cursor, Instant::now())
            {
                set_click(event, (number, count));
            }
            post(event, self.modifiers)
        }

        pub(super) fn post_wheel(&self, x: i16, y: i16) -> Result<()> {
            post(
                CGEvent::new_scroll_event(
                    source()?,
                    ScrollEventUnit::PIXEL,
                    2,
                    i32::from(y) / 3,
                    i32::from(x) / 3,
                    0,
                ),
                self.modifiers,
            )
        }

        pub(super) fn post_key(&self, key: RemoteKey, down: bool) -> Result<()> {
            let event = CGEvent::new_keyboard_event(source()?, key_codes(key).0, down);
            if down
                && self.keys.contains(&key)
                && let Ok(event) = &event
            {
                event.set_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT, 1);
            }
            post(event, self.modifiers)
        }

        pub(super) fn post_modifier(&self, bit: u8, down: bool) -> Result<()> {
            let key = match bit {
                MOD_CTRL => KeyCode::CONTROL,
                MOD_SHIFT => KeyCode::SHIFT,
                MOD_ALT => KeyCode::OPTION,
                _ => KeyCode::COMMAND,
            };
            let event = CGEvent::new_keyboard_event(source()?, key, down);
            if let Ok(event) = &event {
                event.set_type(Kind::FlagsChanged);
            }
            post(event, self.modifiers ^ bit)
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl InputState {
    fn post_move(&self) -> Result<()> {
        anyhow::bail!("当前平台不支持远程输入")
    }
    fn post_button(&self, _: MouseButton, _: bool) -> Result<()> {
        self.post_move()
    }
    fn post_wheel(&self, _: i16, _: i16) -> Result<()> {
        self.post_move()
    }
    fn post_key(&self, _: RemoteKey, _: bool) -> Result<()> {
        self.post_move()
    }
    fn post_modifier(&self, _: u8, _: bool) -> Result<()> {
        self.post_move()
    }
}
