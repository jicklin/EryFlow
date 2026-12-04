use anyhow::{Context, Result, ensure};
use eframe::egui::{Event, Key, Modifiers};
use global_hotkey::hotkey::HotKey;

pub const DEFAULT: &str = "Ctrl+Shift+V";

pub fn parse(text: &str) -> Result<Option<HotKey>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let key: HotKey = text
        .trim()
        .parse()
        .context("快捷键格式无效，例如 Ctrl+Shift+V")?;
    ensure!(
        !key.mods.is_empty(),
        "请至少使用一个修饰键，如 Ctrl、Alt 或 Cmd"
    );
    Ok(Some(key))
}

pub enum Input {
    Cancel,
    Chord(Result<String>),
}

pub fn capture(events: &[Event]) -> Option<Input> {
    for event in events {
        match event {
            Event::Key {
                key: Key::Escape,
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_none() => {
                return Some(Input::Cancel);
            }
            Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                modifiers,
            } => {
                return Some(Input::Chord(chord(*key, *physical_key, *modifiers)));
            }
            Event::Key {
                key,
                physical_key,
                pressed: false,
                modifiers,
                ..
            } if clipboard_command(*key, *modifiers) => {
                return Some(Input::Chord(chord(*key, *physical_key, *modifiers)));
            }
            _ => {}
        }
    }
    None
}

fn clipboard_command(key: Key, modifiers: Modifiers) -> bool {
    (modifiers.command && matches!(key, Key::C | Key::V | Key::X))
        || (cfg!(windows)
            && ((key == Key::Insert && (modifiers.ctrl || modifiers.shift))
                || (key == Key::Delete && modifiers.shift)))
}

fn chord(key: Key, physical_key: Option<Key>, modifiers: Modifiers) -> Result<String> {
    let name = match key {
        Key::Backtick => "`",
        Key::OpenBracket | Key::OpenCurlyBracket => "[",
        Key::CloseBracket | Key::CloseCurlyBracket => "]",
        Key::Equals | Key::Plus => "=",
        Key::Colon => ";",
        Key::Pipe => "\\",
        Key::Questionmark => "/",
        Key::Exclamationmark => "1",
        _ => key.name(),
    };
    let mut prefix = String::new();
    for (enabled, label) in [
        (modifiers.ctrl, "Ctrl+"),
        (modifiers.alt, "Alt+"),
        (modifiers.shift, "Shift+"),
        (modifiers.mac_cmd, "Cmd+"),
    ] {
        if enabled {
            prefix.push_str(label);
        }
    }
    ensure!(
        !prefix.is_empty(),
        "请同时按下 Ctrl、Alt、Shift 或 Cmd 和一个普通键。"
    );
    let text = format!("{prefix}{name}");
    if parse(&text).is_err()
        && let Some(physical_key) = physical_key.filter(|physical| *physical != key)
    {
        return chord(physical_key, None, modifiers);
    }
    parse(&text).context("这个键不能用作热键，请换一个组合")?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn records_combinations_and_rejects_bare_keys() {
        let modifiers = Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::NONE
        };
        let Some(Input::Chord(Ok(captured))) = capture(&[key_event(Key::V, modifiers)]) else {
            panic!("missing chord")
        };
        assert_eq!(captured, "Ctrl+Alt+V");
        assert!(matches!(
            capture(&[key_event(Key::V, Modifiers::NONE)]),
            Some(Input::Chord(Err(_)))
        ));
        assert!(matches!(
            capture(&[key_event(Key::Escape, Modifiers::NONE)]),
            Some(Input::Cancel)
        ));
    }

    #[test]
    fn records_keys_that_egui_converts_into_clipboard_commands() {
        let windows = Modifiers {
            ctrl: true,
            shift: true,
            command: true,
            ..Modifiers::NONE
        };
        let mac = Modifiers {
            shift: true,
            command: true,
            mac_cmd: true,
            ..Modifiers::NONE
        };
        for (modifiers, expected) in [(windows, DEFAULT), (mac, "Shift+Cmd+V")] {
            let release = Event::Key {
                key: Key::V,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers,
            };
            let Some(Input::Chord(Ok(captured))) = capture(&[release]) else {
                panic!("missing chord")
            };
            assert_eq!(captured, expected);
        }
        assert!(capture(&[Event::Paste(String::new())]).is_none());
    }
}
