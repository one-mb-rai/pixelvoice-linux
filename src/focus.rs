use std::sync::mpsc::Sender;
use std::thread;

use atspi::events::focus::FocusEvent;
use atspi::events::object::StateChangedEvent;
use atspi::events::Event;
use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::bus::StatusProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::{AccessibilityConnection, CoordType, ObjectRefOwned, Role, State};
use futures_lite::StreamExt;
use pixelvoice_core::{InputTargetInfo, TargetRect, VoiceCommand};
use zbus::names::BusName;

#[derive(Debug, Clone)]
pub struct FocusTarget {
    pub info: InputTargetInfo,
    pub sender: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UiMessage {
    FocusChanged(FocusTarget),
    MicTapped,
    AudioLevel(f32, usize),
    TranscriptionDone(VoiceCommand),
    TranscriptionError(String),
    CycleBackend,
    ToggleMode,
}

/// Spawns a Tokio runtime thread listening to Linux AT-SPI2 focus events over D-Bus.
pub fn spawn_focus_watcher(tx: Sender<UiMessage>) {
    thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        else {
            log::error!("Failed to initialize tokio runtime for AT-SPI watcher");
            return;
        };

        rt.block_on(async move {
            if let Err(err) = run_atspi_loop(tx).await {
                log::warn!("AT-SPI focus watcher exited: {err}");
            }
        });
    });
}

async fn run_atspi_loop(tx: Sender<UiMessage>) -> Result<(), Box<dyn std::error::Error>> {
    // Encourage GTK/Qt/Chromium toolkits to emit accessibility focus events while running.
    if let Ok(session_bus) = zbus::Connection::session().await {
        if let Ok(status) = StatusProxy::new(&session_bus).await {
            let _ = status.set_is_enabled(true).await;
        }
    }

    let conn = AccessibilityConnection::new().await?;
    conn.register_event::<StateChangedEvent>().await?;
    conn.register_event::<FocusEvent>().await?;

    let mut events = conn.event_stream();
    std::pin::pin!(&mut events);

    while let Some(ev_res) = events.next().await {
        let Ok(ev) = ev_res else {
            continue;
        };
        let item: Option<ObjectRefOwned> = match &ev {
            Event::Object(atspi::events::ObjectEvents::StateChanged(sc))
                if sc.state == State::Focused && sc.enabled =>
            {
                Some(sc.item.clone())
            }
            Event::Focus(atspi::events::FocusEvents::Focus(fe)) => Some(fe.item.clone()),
            _ => None,
        };

        let Some(obj) = item else {
            continue;
        };

        if let Some(target) = inspect_accessible(&conn, &obj).await {
            if tx.send(UiMessage::FocusChanged(target)).is_err() {
                break;
            }
        }
    }

    Ok(())
}

async fn inspect_accessible(
    conn: &AccessibilityConnection,
    obj: &ObjectRefOwned,
) -> Option<FocusTarget> {
    let name_str = obj.name_as_str()?;
    let path_str = obj.path_as_str();
    let bus_name = BusName::try_from(name_str).ok()?;

    let proxy = AccessibleProxy::builder(conn.connection())
        .destination(bus_name.clone())
        .ok()?
        .path(path_str)
        .ok()?
        .build()
        .await
        .ok()?;

    let role = proxy.get_role().await.unwrap_or(Role::Invalid);
    let states = proxy.get_state().await.unwrap_or_default();

    let is_password = role == Role::PasswordText;
    let is_text_role = matches!(
        role,
        Role::Entry
            | Role::Text
            | Role::DocumentText
            | Role::DocumentWeb
            | Role::Paragraph
            | Role::ComboBox
            | Role::SpinButton
            | Role::Terminal
    );
    let is_editable = !is_password
        && (states.contains(State::Editable)
            || (is_text_role && !states.contains(State::ReadOnly)));

    let hint = proxy.name().await.unwrap_or_default();
    let rect = ComponentProxy::builder(conn.connection())
        .destination(bus_name)
        .ok()
        .and_then(|b| b.path(path_str).ok())
        .map(|b| async move { b.build().await.ok() });

    let target_rect = if let Some(fut) = rect {
        if let Some(comp) = fut.await {
            comp.get_extents(CoordType::Screen)
                .await
                .ok()
                .map(|(x, y, w, h)| TargetRect {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                })
        } else {
            None
        }
    } else {
        None
    };

    Some(FocusTarget {
        info: InputTargetInfo {
            is_editable,
            is_password,
            app_id: name_str.to_string(),
            field_hint: hint,
            rect: target_rect,
        },
        sender: Some(name_str.to_string()),
        path: Some(path_str.to_string()),
    })
}
