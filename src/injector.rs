use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use arboard::Clipboard;
use ashpd::desktop::remote_desktop::{
    DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions,
};
use ashpd::desktop::{PersistMode, Session};
use atspi::proxy::editable_text::EditableTextProxy;
use atspi::proxy::text::TextProxy;
use atspi::AccessibilityConnection;
use x11rb::connection::Connection;
use x11rb::protocol::xtest;
use zbus::names::BusName;

use crate::config_store::config_dir;
use crate::focus::FocusTarget;

const KEYCODE_CTRL_L: u8 = 37;
const KEYCODE_V: u8 = 55;
const KEYCODE_Z: u8 = 52;
const KEYCODE_A: u8 = 38;
const KEYCODE_BACKSPACE: u8 = 22;

const XK_BACKSPACE: i32 = 0xff08;
const XK_TAB: i32 = 0xff09;
const XK_RETURN: i32 = 0xff0d;
const XK_CONTROL_L: i32 = 0xffe3;

enum PortalCmd {
    TypeText(String, mpsc::Sender<bool>),
    Combo(i32, i32, mpsc::Sender<bool>),
    Tap(i32, mpsc::Sender<bool>),
}

static PORTAL_TX: OnceLock<Option<mpsc::Sender<PortalCmd>>> = OnceLock::new();
static CLIPBOARD: OnceLock<Mutex<Option<Clipboard>>> = OnceLock::new();

fn portal_token_path() -> PathBuf {
    config_dir().join("portal_token")
}

/// Initializes the XDG Desktop Portal RemoteDesktop session in a background thread
/// so Wayland keystrokes work across GNOME Terminal, browsers, and editors.
pub fn init_portal_input() {
    let _ = portal_sender();
}

fn portal_sender() -> Option<&'static mpsc::Sender<PortalCmd>> {
    PORTAL_TX
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<PortalCmd>();
            let (ready_tx, ready_rx) = mpsc::channel::<bool>();

            thread::spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(false);
                    return;
                };
                rt.block_on(async move {
                    match open_remote_desktop_session().await {
                        Ok((proxy, session)) => {
                            let _ = ready_tx.send(true);
                            run_portal_worker(proxy, session, rx).await;
                        }
                        Err(err) => {
                            log::warn!("RemoteDesktop portal unavailable: {err}");
                            let _ = ready_tx.send(false);
                            while let Ok(cmd) = rx.recv() {
                                match cmd {
                                    PortalCmd::TypeText(_, reply)
                                    | PortalCmd::Combo(_, _, reply)
                                    | PortalCmd::Tap(_, reply) => {
                                        let _ = reply.send(false);
                                    }
                                }
                            }
                        }
                    }
                });
            });

            // Wait briefly for saved-token auto-approve; if a user prompt is up, don't block UI forever.
            let _ = ready_rx.recv_timeout(Duration::from_secs(1));
            Some(tx)
        })
        .as_ref()
}

async fn open_remote_desktop_session() -> Result<(RemoteDesktop, Session<RemoteDesktop>), ashpd::Error> {
    let proxy = RemoteDesktop::new().await?;
    let session = proxy.create_session(Default::default()).await?;

    let saved_token = fs::read_to_string(portal_token_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut opts = SelectDevicesOptions::default()
        .set_devices(DeviceType::KEYBOARD)
        .set_persist_mode(PersistMode::ExplicitlyRevoked);
    if let Some(ref token) = saved_token {
        opts = opts.set_restore_token(token.as_str());
    }

    proxy.select_devices(&session, opts).await?;
    let selected = proxy.start(&session, None, Default::default()).await?.response()?;
    if let Some(token) = selected.restore_token() {
        let path = portal_token_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, token);
    }

    println!("Wayland RemoteDesktop keyboard portal ready.");
    Ok((proxy, session))
}

async fn run_portal_worker(
    proxy: RemoteDesktop,
    session: Session<RemoteDesktop>,
    rx: mpsc::Receiver<PortalCmd>,
) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            PortalCmd::TypeText(text, reply) => {
                let mut ok = true;
                for ch in text.chars() {
                    let keysym = char_to_keysym(ch);
                    if keysym == 0 {
                        continue;
                    }
                    if proxy
                        .notify_keyboard_keysym(&session, keysym, KeyState::Pressed, Default::default())
                        .await
                        .is_err()
                        || proxy
                            .notify_keyboard_keysym(
                                &session,
                                keysym,
                                KeyState::Released,
                                Default::default(),
                            )
                            .await
                            .is_err()
                    {
                        ok = false;
                        break;
                    }
                }
                let _ = reply.send(ok);
            }
            PortalCmd::Combo(mod_sym, key_sym, reply) => {
                let ok = proxy
                    .notify_keyboard_keysym(&session, mod_sym, KeyState::Pressed, Default::default())
                    .await
                    .is_ok()
                    && proxy
                        .notify_keyboard_keysym(&session, key_sym, KeyState::Pressed, Default::default())
                        .await
                        .is_ok()
                    && proxy
                        .notify_keyboard_keysym(&session, key_sym, KeyState::Released, Default::default())
                        .await
                        .is_ok()
                    && proxy
                        .notify_keyboard_keysym(&session, mod_sym, KeyState::Released, Default::default())
                        .await
                        .is_ok();
                let _ = reply.send(ok);
            }
            PortalCmd::Tap(key_sym, reply) => {
                let ok = proxy
                    .notify_keyboard_keysym(&session, key_sym, KeyState::Pressed, Default::default())
                    .await
                    .is_ok()
                    && proxy
                        .notify_keyboard_keysym(&session, key_sym, KeyState::Released, Default::default())
                        .await
                        .is_ok();
                let _ = reply.send(ok);
            }
        }
    }
}

fn char_to_keysym(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => XK_RETURN,
        '\t' => XK_TAB,
        '\u{0008}' => XK_BACKSPACE,
        ' '..='~' => ch as i32,
        other => 0x0100_0000 | (other as i32),
    }
}

fn try_portal_type(text: &str) -> bool {
    let Some(tx) = portal_sender() else {
        return false;
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if tx.send(PortalCmd::TypeText(text.to_string(), reply_tx)).is_err() {
        return false;
    }
    reply_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}

fn try_portal_combo(mod_sym: i32, key_sym: i32) -> bool {
    let Some(tx) = portal_sender() else {
        return false;
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if tx.send(PortalCmd::Combo(mod_sym, key_sym, reply_tx)).is_err() {
        return false;
    }
    reply_rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

fn try_portal_tap(key_sym: i32) -> bool {
    let Some(tx) = portal_sender() else {
        return false;
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    if tx.send(PortalCmd::Tap(key_sym, reply_tx)).is_err() {
        return false;
    }
    reply_rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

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

/// Injects text into the focused Linux input control across Wayland and X11:
/// 1) AT-SPI2 `EditableText::insert_text`
/// 2) XDG `RemoteDesktop` portal keysyms (works in GNOME Wayland Terminal, browsers, editors)
/// 3) `wtype` if installed
/// 4) Persistent Clipboard + X11 XTest `Ctrl+V` fallback
pub fn inject_text(text: &str, target: Option<&FocusTarget>) {
    if text.is_empty() {
        return;
    }

    if let Some(t) = target {
        if try_atspi_insert(t, text) {
            return;
        }
    }

    if try_portal_type(text) {
        return;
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
    if !try_portal_combo(XK_CONTROL_L, b'z' as i32) {
        let _ = try_xtest_combo(KEYCODE_CTRL_L, KEYCODE_Z);
    }
}

pub fn send_clear_all() {
    if try_portal_combo(XK_CONTROL_L, b'a' as i32) {
        let _ = try_portal_tap(XK_BACKSPACE);
        return;
    }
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
