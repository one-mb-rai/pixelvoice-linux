use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pixelvoice_core::OverlayState;
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, SK};
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, PropMode, Rectangle, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::focus::UiMessage;

const BUTTON_SIZE: u16 = 56;

#[derive(Clone)]
pub struct OverlayHandle {
    state: Arc<Mutex<SharedVisual>>,
}

struct SharedVisual {
    overlay_state: OverlayState,
    always_show: bool,
    visible: bool,
    user_positioned: bool,
    x: i32,
    y: i32,
    dirty: bool,
}

impl OverlayHandle {
    pub fn sync(&self, new_state: &OverlayState) {
        if let Ok(mut g) = self.state.lock() {
            g.overlay_state = new_state.clone();
            let should_show = g.always_show || !matches!(new_state, OverlayState::Hidden);
            g.visible = should_show;
            if !g.user_positioned {
                let rect = match new_state {
                    OverlayState::Ready { target }
                    | OverlayState::Listening { target, .. }
                    | OverlayState::Processing { target } => target.rect,
                    OverlayState::Error { target, .. } => target.as_ref().and_then(|t| t.rect),
                    OverlayState::Hidden => None,
                };
                if let Some(r) = rect {
                    g.x = (r.right - i32::from(BUTTON_SIZE) - 8).max(16);
                    g.y = (r.top - i32::from(BUTTON_SIZE) / 2).max(16);
                }
            }
            g.dirty = true;
        }
    }
}

pub fn spawn_floating_overlay(tx: Sender<UiMessage>, always_show: bool) -> Result<OverlayHandle, String> {
    let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let screen_w = i32::from(screen.width_in_pixels);
    let screen_h = i32::from(screen.height_in_pixels);

    let start_x = (screen_w - i32::from(BUTTON_SIZE) - 36).max(16);
    let start_y = (screen_h - i32::from(BUTTON_SIZE) - 96).max(16);

    let shared = Arc::new(Mutex::new(SharedVisual {
        overlay_state: OverlayState::Hidden,
        always_show,
        visible: always_show,
        user_positioned: false,
        x: start_x,
        y: start_y,
        dirty: true,
    }));

    let handle = OverlayHandle {
        state: shared.clone(),
    };

    let win = conn.generate_id().map_err(|e| e.to_string())?;
    let gc = conn.generate_id().map_err(|e| e.to_string())?;

    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        start_x as i16,
        start_y as i16,
        BUTTON_SIZE,
        BUTTON_SIZE,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .background_pixel(screen.black_pixel)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION,
            ),
    )
    .map_err(|e| e.to_string())?;

    conn.create_gc(gc, win, &CreateGCAux::new())
        .map_err(|e| e.to_string())?;

    apply_window_hints(&conn, win)?;
    apply_circle_shape(&conn, win, BUTTON_SIZE)?;

    if always_show {
        let _ = conn.map_window(win);
    }
    let _ = conn.flush();

    thread::spawn(move || {
        run_x11_loop(conn, win, gc, tx, shared, always_show);
    });

    Ok(handle)
}

fn run_x11_loop(
    conn: RustConnection,
    win: Window,
    gc: u32,
    tx: Sender<UiMessage>,
    shared: Arc<Mutex<SharedVisual>>,
    initially_mapped: bool,
) {
    let mut currently_mapped = initially_mapped;
    let mut last_pos = (i32::MIN, i32::MIN);
    let mut dragging = false;
    let mut drag_moved = false;
    let mut drag_start_root = (0i16, 0i16);
    let mut drag_start_win = (0i32, 0i32);

    loop {
        while let Ok(Some(ev)) = conn.poll_for_event() {
            match ev {
                Event::Expose(_) => {
                    if let Ok(g) = shared.lock() {
                        draw_button(&conn, win, gc, &g.overlay_state);
                    }
                }
                Event::ButtonPress(bp) => {
                    if bp.detail == 1 {
                        dragging = true;
                        drag_moved = false;
                        drag_start_root = (bp.root_x, bp.root_y);
                        if let Ok(g) = shared.lock() {
                            drag_start_win = (g.x, g.y);
                        }
                    } else if bp.detail == 2 {
                        let _ = tx.send(UiMessage::ToggleMode);
                    } else if bp.detail == 3 {
                        let _ = tx.send(UiMessage::CycleBackend);
                    }
                }
                Event::MotionNotify(mn) => {
                    if dragging {
                        let dx = i32::from(mn.root_x - drag_start_root.0);
                        let dy = i32::from(mn.root_y - drag_start_root.1);
                        if dx.abs() > 4 || dy.abs() > 4 {
                            drag_moved = true;
                            let nx = drag_start_win.0 + dx;
                            let ny = drag_start_win.1 + dy;
                            if let Ok(mut g) = shared.lock() {
                                g.user_positioned = true;
                                g.x = nx;
                                g.y = ny;
                            }
                            let _ = conn.configure_window(
                                win,
                                &ConfigureWindowAux::new().x(nx).y(ny),
                            );
                            let _ = conn.flush();
                        }
                    }
                }
                Event::ButtonRelease(br) => {
                    if br.detail == 1 && dragging {
                        let tapped = !drag_moved;
                        dragging = false;
                        drag_moved = false;
                        if tapped {
                            let _ = tx.send(UiMessage::MicTapped);
                        }
                    }
                }
                _ => {}
            }
        }

        if let Ok(mut g) = shared.lock() {
            if g.dirty {
                g.dirty = false;
                if g.visible && !currently_mapped {
                    let _ = conn.map_window(win);
                    currently_mapped = true;
                } else if !g.visible && currently_mapped {
                    let _ = conn.unmap_window(win);
                    currently_mapped = false;
                }
                if g.visible {
                    if last_pos != (g.x, g.y) {
                        last_pos = (g.x, g.y);
                        let _ = conn.configure_window(
                            win,
                            &ConfigureWindowAux::new().x(g.x).y(g.y),
                        );
                    }
                    draw_button(&conn, win, gc, &g.overlay_state);
                }
                let _ = conn.flush();
            }
        }

        thread::sleep(Duration::from_millis(25));
    }
}

fn apply_window_hints(conn: &RustConnection, win: Window) -> Result<(), String> {
    // WM_HINTS with InputHint=1 and input=0 so clicking the floating mic never steals focus.
    let wm_hints: [u32; 9] = [1, 0, 1, 0, 0, 0, 0, 0, 0];
    let wm_hints_atom = conn
        .intern_atom(false, b"WM_HINTS")
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    conn.change_property32(
        PropMode::REPLACE,
        win,
        wm_hints_atom,
        AtomEnum::WM_HINTS,
        &wm_hints,
    )
    .map_err(|e| e.to_string())?;

    let wm_type = intern(conn, b"_NET_WM_WINDOW_TYPE")?;
    let wm_type_utility = intern(conn, b"_NET_WM_WINDOW_TYPE_UTILITY")?;
    conn.change_property32(PropMode::REPLACE, win, wm_type, AtomEnum::ATOM, &[wm_type_utility])
        .map_err(|e| e.to_string())?;

    let wm_state = intern(conn, b"_NET_WM_STATE")?;
    let states = [
        intern(conn, b"_NET_WM_STATE_ABOVE")?,
        intern(conn, b"_NET_WM_STATE_STICKY")?,
        intern(conn, b"_NET_WM_STATE_SKIP_TASKBAR")?,
        intern(conn, b"_NET_WM_STATE_SKIP_PAGER")?,
    ];
    conn.change_property32(PropMode::REPLACE, win, wm_state, AtomEnum::ATOM, &states)
        .map_err(|e| e.to_string())?;

    // Motif WM hints to remove titlebar / window decorations.
    let motif = intern(conn, b"_MOTIF_WM_HINTS")?;
    conn.change_property32(PropMode::REPLACE, win, motif, motif, &[2, 0, 0, 0, 0])
        .map_err(|e| e.to_string())?;

    Ok(())
}

fn apply_circle_shape(conn: &RustConnection, win: Window, size: u16) -> Result<(), String> {
    let r = i32::from(size) / 2;
    let mut rects = Vec::with_capacity(usize::from(size));
    for y in 0..i32::from(size) {
        let dy = y - r;
        let dx_sq = (r * r) - (dy * dy);
        if dx_sq > 0 {
            let half_w = (dx_sq as f32).sqrt().floor() as i32;
            rects.push(Rectangle {
                x: (r - half_w) as i16,
                y: y as i16,
                width: (half_w * 2) as u16,
                height: 1,
            });
        }
    }
    shape::rectangles(
        conn,
        shape::SO::SET,
        SK::BOUNDING,
        x11rb::protocol::xproto::ClipOrdering::UNSORTED,
        win,
        0,
        0,
        &rects,
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn draw_button(conn: &RustConnection, win: Window, gc: u32, state: &OverlayState) {
    let (fill_bgra, border_bgra) = match state {
        OverlayState::Hidden => ([0x2C, 0x24, 0x24, 0xFF], [0x55, 0x44, 0x44, 0xFF]),
        OverlayState::Ready { .. } => ([0x2A, 0x5D, 0xE8, 0xFF], [0xFF, 0xFF, 0xFF, 0xFF]),
        OverlayState::Listening { audio_level, .. } => {
            if *audio_level > 0.25 {
                ([0x33, 0x33, 0xFF, 0xFF], [0xFF, 0xFF, 0xFF, 0xFF])
            } else {
                ([0x2F, 0x2F, 0xD3, 0xFF], [0x99, 0xCC, 0xFF, 0xFF])
            }
        }
        OverlayState::Processing { .. } => ([0x00, 0x8C, 0xFB, 0xFF], [0xFF, 0xFF, 0xFF, 0xFF]),
        OverlayState::Error { .. } => ([0x4F, 0x0E, 0x88, 0xFF], [0x88, 0x88, 0xFF, 0xFF]),
    };

    let s = usize::from(BUTTON_SIZE);
    let mut pixels = vec![0u8; s * s * 4];
    let center = (s as f32) / 2.0;
    let outer_r = center - 1.0;
    let inner_r = center - 3.5;

    for y in 0..s {
        for x in 0..s {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let px = if dist <= inner_r {
                if is_mic_glyph(dx, dy) {
                    [0xFF, 0xFF, 0xFF, 0xFF]
                } else {
                    fill_bgra
                }
            } else if dist <= outer_r {
                border_bgra
            } else {
                [0, 0, 0, 0]
            };
            let idx = (y * s + x) * 4;
            pixels[idx..idx + 4].copy_from_slice(&px);
        }
    }

    let _ = conn.put_image(
        ImageFormat::Z_PIXMAP,
        win,
        gc,
        BUTTON_SIZE,
        BUTTON_SIZE,
        0,
        0,
        0,
        24,
        &pixels,
    );
}

fn is_mic_glyph(dx: f32, dy: f32) -> bool {
    // Capsule body: |dx| <= 4.5, dy in [-11, 2]
    let in_capsule = dx.abs() <= 4.2 && (-10.0..=1.5).contains(&dy)
        && (dy >= -6.0 || (dx * dx + (dy + 6.0) * (dy + 6.0)) <= 4.2 * 4.2)
        && (dy <= -2.0 || (dx * dx + (dy + 2.0) * (dy + 2.0)) <= 4.2 * 4.2);

    // U-shaped cradle arc: radius ~8.0 around (0, -2) for dy >= -2
    let cradle_r = (dx * dx + (dy + 2.0) * (dy + 2.0)).sqrt();
    let in_cradle = dy >= -2.0 && (6.8..=8.8).contains(&cradle_r);

    // Stand stem & base
    let in_stem = dx.abs() <= 1.2 && (6.5..=12.0).contains(&dy);
    let in_base = dx.abs() <= 6.0 && (11.2..=13.2).contains(&dy);

    in_capsule || in_cradle || in_stem || in_base
}

fn intern(conn: &RustConnection, name: &[u8]) -> Result<u32, String> {
    conn.intern_atom(false, name)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())
        .map(|r| r.atom)
}
