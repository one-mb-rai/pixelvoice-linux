use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use arboard::Clipboard;
use atspi::proxy::editable_text::EditableTextProxy;
use atspi::proxy::text::TextProxy;
use atspi::AccessibilityConnection;
use x11rb::connection::Connection;
use x11rb::protocol::xtest;
use zbus::names::BusName;

use crate::focus::FocusTarget;

const KEYCODE_CTRL_L: u8 = 37;
const KEYCODE_V: u8 = 55;
const KEYCODE_Z: u8 = 52;
const KEYCODE_A: u8 = 38;
const KEYCODE_BACKSPACE: u8 = 22;

static CLIPBOARD: OnceLock<Mutex<Option<Clipboard>>> = OnceLock::new();

fn set_persistent_clipboard(text: &str) {
    let lock = CLIPBOARD.get_or_init(|| Mutex::new(Clipboard::new().ok()));
    if let Ok(mut guard) = lock.lock() {
        if guard.is_none() {
            *guard = Clipboard::new().ok();
        }
        if let Some(cb) = guard.as_mut() {
            let _ = cb.set_text(text.to_string());
        }
    }
}

/// Injects text into the focused Linux input control.
/// Order:
/// 1) AT-SPI2 `EditableText::insert_text` (works natively on GTK/Firefox Wayland apps)
/// 2) `wtype` if installed (Wayland virtual-keyboard)
/// 3) Persistent Clipboard (`arboard`) + X11 XTest `Ctrl+V` (works on X11 / XWayland apps)
/// Always leaves the dictated text on the clipboard if paste isn't accepted by a restricted Wayland surface.
pub fn inject_text(text: &str, target: Option<&FocusTarget>) {
    if text.is_empty() {
        return;
    }

    if let Some(t) = target {
        if try_atspi_insert(t, text) {
            return;
        }
    }

    if try_wtype(text) {
        return;
    }

    set_persistent_clipboard(text);

    if !try_xtest_combo(KEYCODE_CTRL_L, KEYCODE_V) {
        notify("PixelVoice", "Copied dictated text to clipboard (Ctrl+V to paste)");
    }
}

pub fn send_undo() {
    let _ = try_xtest_combo(KEYCODE_CTRL_L, KEYCODE_Z);
}

pub fn send_clear_all() {
    if try_xtest_combo(KEYCODE_CTRL_L, KEYCODE_A) {
        let _ = try_xtest_tap(KEYCODE_BACKSPACE);
    }
}

pub fn notify(title: &str, body: &str) {
    let _ = Command::new("notify-send").arg(title).arg(body).spawn();
}

fn try_atspi_insert(target: &FocusTarget, text: &str) -> bool {
    let (Some(sender), Some(path)) = (&target.sender, &target.path) else {
        return false;
    };
    let sender = sender.clone();
    let path = path.clone();
    let payload = text.to_string();

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };

    rt.block_on(async move {
        let fut = async move {
            let Ok(conn) = AccessibilityConnection::new().await else {
                return false;
            };
            let Ok(bus) = BusName::try_from(sender.as_str()) else {
                return false;
            };
            let caret = match TextProxy::builder(conn.connection())
                .destination(bus.clone())
                .ok()
                .and_then(|b| b.path(path.as_str()).ok())
            {
                Some(builder) => match builder.build().await {
                    Ok(tp) => tp.caret_offset().await.unwrap_or(0).max(0),
                    Err(_) => 0,
                },
                None => 0,
            };

            let Some(builder) = EditableTextProxy::builder(conn.connection())
                .destination(bus)
                .ok()
                .and_then(|b| b.path(path.as_str()).ok())
            else {
                return false;
            };
            let Ok(editable) = builder.build().await else {
                return false;
            };
            editable
                .insert_text(caret, &payload, payload.chars().count() as i32)
                .await
                .unwrap_or(false)
        };
        tokio::time::timeout(Duration::from_millis(400), fut)
            .await
            .unwrap_or(false)
    })
}

fn try_wtype(text: &str) -> bool {
    Command::new("wtype")
        .arg(text)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn try_xtest_combo(modifier_keycode: u8, keycode: u8) -> bool {
    let Ok((conn, _)) = x11rb::connect(None) else {
        return false;
    };
    let ok = xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_PRESS_EVENT, modifier_keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_PRESS_EVENT, keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_RELEASE_EVENT, keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_RELEASE_EVENT, modifier_keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && conn.flush().is_ok();
    ok
}

fn try_xtest_tap(keycode: u8) -> bool {
    let Ok((conn, _)) = x11rb::connect(None) else {
        return false;
    };
    xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_PRESS_EVENT, keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && xtest::fake_input(&conn, x11rb::protocol::xproto::KEY_RELEASE_EVENT, keycode, 0, x11rb::NONE, 0, 0, 0).is_ok()
        && conn.flush().is_ok()
}
