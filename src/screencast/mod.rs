mod capture;
mod dispatch;
#[cfg(feature = "picker")]
mod pick;
mod request;

#[cfg(test)]
mod lifecycle_tests;

#[cfg(feature = "picker")]
pub use pick::{run_picker_process, PickerChoice as DebugPickerChoice};

use std::collections::HashMap;
use std::sync::Arc;

use request::Request;
use tokio::sync::{watch, Mutex};
use zbus::fdo;
use zbus::interface;
use zbus::zvariant::{Array, ObjectPath, OwnedValue, Signature, Value};
use zbus::Connection;

use crate::mango_ipc;

/// Portal cursor modes: 1 = Hidden, 2 = Embedded, 4 = Metadata.
/// Mango captures via Wayshot, which supports Hidden and Embedded.
const PORTAL_CURSOR_HIDDEN: u32 = 1;
const PORTAL_CURSOR_EMBEDDED: u32 = 2;
const AVAILABLE_CURSOR_MODES: u32 = PORTAL_CURSOR_HIDDEN | PORTAL_CURSOR_EMBEDDED;
const AVAILABLE_SOURCE_TYPES: u32 = 1 | 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureState {
    Created,
    Starting,
    Started,
}

struct ScreenCastInterface {
    state: Arc<Mutex<HashMap<String, CaptureSession>>>,
    conn: Connection,
    operations: Mutex<()>,
    #[cfg(feature = "picker")]
    picker: Arc<PickerCoordinator>,
}

struct CaptureSession {
    state: CaptureState,
    closed: watch::Sender<bool>,
    capture: Option<capture::CaptureStream>,
    cursor_mode: u32,
    target: Option<CaptureTarget>,
    node_id: u32,
}

#[derive(Clone)]
struct SessionHandler {
    state: Arc<Mutex<HashMap<String, CaptureSession>>>,
    session_id: String,
    conn: Connection,
    #[cfg(feature = "picker")]
    picker: Arc<PickerCoordinator>,
}

/// Tracks picker child processes by portal session so unrelated capture requests
/// cannot reuse, replace, or cancel one another's consent UI.
#[cfg(feature = "picker")]
struct PickerCoordinator {
    children: std::sync::Mutex<HashMap<String, pick::PickerChildSlot>>,
}

#[cfg(feature = "picker")]
impl PickerCoordinator {
    fn new() -> Self {
        Self {
            children: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn begin(&self, session_id: &str) -> pick::PickerChildSlot {
        let slot = Arc::new(std::sync::Mutex::new(pick::PickerChild::default()));
        let old = self
            .children
            .lock()
            .ok()
            .and_then(|mut children| children.insert(session_id.to_string(), slot.clone()));
        if let Some(old) = old {
            pick::kill_slotted_picker(&old);
        }
        slot
    }

    fn finish(&self, session_id: &str, slot: &pick::PickerChildSlot) {
        if let Ok(mut children) = self.children.lock() {
            let is_current = children
                .get(session_id)
                .is_some_and(|current| Arc::ptr_eq(current, slot));
            if is_current {
                children.remove(session_id);
            }
        }
    }

    fn cancel(&self, session_id: &str) {
        let slot = self
            .children
            .lock()
            .ok()
            .and_then(|mut children| children.remove(session_id));
        if let Some(slot) = slot {
            pick::kill_slotted_picker(&slot);
        }
    }
}

pub async fn register(conn: &Connection) -> zbus::Result<()> {
    conn.object_server()
        .at(
            "/org/freedesktop/portal/desktop",
            dispatch::OrderedScreenCast::new(ScreenCastInterface::new(conn.clone())),
        )
        .await?;
    Ok(())
}

impl ScreenCastInterface {
    fn new(conn: Connection) -> Self {
        Self {
            state: Arc::new(Mutex::new(HashMap::new())),
            conn,
            operations: Mutex::new(()),
            #[cfg(feature = "picker")]
            picker: Arc::new(PickerCoordinator::new()),
        }
    }

    fn session_handler(&self, session_id: &str) -> SessionHandler {
        SessionHandler {
            state: self.state.clone(),
            session_id: session_id.to_string(),
            conn: self.conn.clone(),
            #[cfg(feature = "picker")]
            picker: self.picker.clone(),
        }
    }
}

impl SessionHandler {
    async fn terminate(&self, compositor_closed: bool) {
        // Removing the state elects a single closer, including when the client
        // and compositor end the session concurrently.
        let Some(mut session) = self.state.lock().await.remove(&self.session_id) else {
            return;
        };
        session.closed.send_replace(true);
        #[cfg(feature = "picker")]
        self.picker.cancel(&self.session_id);

        if compositor_closed {
            match zbus::object_server::SignalEmitter::new(&self.conn, self.session_id.as_str()) {
                Ok(emitter) => {
                    if let Err(e) = Self::closed(&emitter).await {
                        tracing::warn!("failed to emit Session.Closed: {e}");
                    }
                }
                Err(e) => tracing::warn!("invalid session signal path: {e}"),
            }
        }
        if let Some(mut capture) = session.capture.take() {
            capture.stop();
        }

        if let Err(e) = self
            .conn
            .object_server()
            .remove::<SessionHandler, _>(self.session_id.as_str())
            .await
        {
            tracing::debug!("failed to unregister session {}: {e}", self.session_id);
        }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionHandler {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    async fn close(&self) -> fdo::Result<()> {
        tracing::info!("Session.Close: session={}", self.session_id);
        self.terminate(false).await;
        Ok(())
    }

    #[zbus(signal)]
    async fn closed(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCastInterface {
    // Version 4 introduced persistence/restore_data. We intentionally advertise
    // v3 until those semantics are implemented rather than claiming support.
    #[zbus(property, name = "version")]
    fn version_prop(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        AVAILABLE_SOURCE_TYPES
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        AVAILABLE_CURSOR_MODES
    }

    async fn create_session(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: &str,
        _options: HashMap<String, OwnedValue>,
    ) -> fdo::Result<(u32, HashMap<String, OwnedValue>)> {
        tracing::info!("CreateSession: session={}", session_handle);
        let request = Request::pending(&self.conn, handle).await?;
        let _operation = self.operations.lock().await;
        let handler = self.session_handler(session_handle.as_str());
        let result = async {
            let mut sessions = self.state.lock().await;
            if !self
                .conn
                .object_server()
                .at(session_handle.clone(), handler.clone())
                .await
                .map_err(|e| fdo::Error::Failed(format!("register session: {e}")))?
            {
                return Err(fdo::Error::Failed("session path already registered".into()));
            }
            sessions.insert(
                session_handle.to_string(),
                CaptureSession {
                    state: CaptureState::Created,
                    closed: watch::channel(false).0,
                    capture: None,
                    // XDG ScreenCast defaults cursor_mode to Hidden.
                    cursor_mode: PORTAL_CURSOR_HIDDEN,
                    target: None,
                    node_id: 0,
                },
            );
            Ok((0, HashMap::new()))
        }
        .await;
        if request.finish().await {
            if result.is_ok() {
                handler.terminate(false).await;
            }
            return Ok((1, HashMap::new()));
        }
        result
    }

    async fn select_sources(
        &self,
        request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: &str,
        options: HashMap<String, OwnedValue>,
    ) -> fdo::Result<(u32, HashMap<String, OwnedValue>)> {
        tracing::info!("SelectSources: session={}", session_handle);
        let request = Request::pending(&self.conn, request_handle).await?;
        let _operation = self.operations.lock().await;
        let result = async {
            let requested_types = normalize_source_types(options.get("types").and_then(value_u32))
                .ok_or_else(|| {
                    fdo::Error::InvalidArgs("no supported source type requested".into())
                })?;
            let cursor_mode = portal_cursor_mode(options.get("cursor_mode").and_then(value_u32));

            #[cfg(feature = "picker")]
            let mut session_closed;
            {
                let mut state = self.state.lock().await;
                let session = state.get_mut(session_handle.as_str()).ok_or_else(|| {
                    fdo::Error::Failed(format!("session {} not found", session_handle))
                })?;
                if session.state != CaptureState::Created {
                    return Err(fdo::Error::Failed(
                        "cannot select sources after Start".into(),
                    ));
                }
                session.cursor_mode = cursor_mode;
                session.target = None;
                #[cfg(feature = "picker")]
                {
                    session_closed = session.closed.subscribe();
                }
            }

            #[cfg(feature = "picker")]
            if std::env::var("MANGO_SCREENSHARE_NO_PICKER").is_err() {
                let outputs = if requested_types & 1 != 0 {
                    match mango_ipc::list_outputs() {
                        Ok(outputs) => outputs,
                        Err(e) => {
                            tracing::error!("list_outputs failed: {e}");
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                };
                let windows = if requested_types & 2 != 0 {
                    match mango_ipc::list_windows() {
                        Ok(windows) => windows,
                        Err(e) => {
                            tracing::error!("list_windows failed: {e}");
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                };

                if outputs.is_empty() && windows.is_empty() {
                    tracing::warn!("SelectSources: no requested capture targets available");
                    return Ok((2, HashMap::new()));
                }

                tracing::info!(
                    "picker targets: {} monitor(s), {} window(s) (requested types={requested_types})",
                    outputs.len(),
                    windows.len()
                );

                let window_identifiers: HashMap<u64, String> = windows
                    .iter()
                    .map(|window| (window.id, window.foreign_toplevel_id.clone()))
                    .collect();
                let session_id = session_handle.to_string();
                let child_slot = self.picker.begin(&session_id);
                let slot_for_task = child_slot.clone();
                let mut picker_task = tokio::task::spawn_blocking(move || {
                    pick::show_picker_cancellable(&outputs, &windows, slot_for_task)
                });
                let joined = tokio::select! {
                    biased;
                    _ = request.cancelled() => {
                        pick::kill_slotted_picker(&child_slot);
                        picker_task.await
                    }
                    _ = wait_for_session_close(&mut session_closed) => {
                        pick::kill_slotted_picker(&child_slot);
                        picker_task.await
                    }
                    result = &mut picker_task => result,
                };
                self.picker.finish(&session_id, &child_slot);

                let choice =
                    joined.map_err(|e| fdo::Error::Failed(format!("picker task failed: {e}")))?;

                let mut state = self.state.lock().await;
                let Some(session) = state.get_mut(session_handle.as_str()) else {
                    // Session.Close can legitimately race with the picker.
                    return Ok((1, HashMap::new()));
                };

                session.target = Some(match choice {
                    Some(pick::PickerChoice::Monitor(name)) => CaptureTarget::Monitor(name),
                    Some(pick::PickerChoice::Window(id)) => {
                        let Some(foreign_toplevel_id) = window_identifiers.get(&id).cloned() else {
                            tracing::info!("SelectSources: selected window disappeared");
                            return Ok((1, HashMap::new()));
                        };
                        CaptureTarget::Window {
                            foreign_toplevel_id,
                        }
                    }
                    None => {
                        tracing::info!("SelectSources: user cancelled");
                        return Ok((1, HashMap::new()));
                    }
                });

                tracing::info!(cursor = cursor_mode, target = ?session.target);

                return Ok((0, select_sources_results()));
            }

            // Pickerless builds are intentionally conservative: they can auto-pick
            // a monitor but will not silently choose an arbitrary window.
            if requested_types & 1 == 0 {
                tracing::warn!("pickerless mode cannot satisfy a window-only request");
                return Ok((2, HashMap::new()));
            }

            let output_name = mango_ipc::focused_output_name().ok().or_else(|| {
                mango_ipc::list_outputs()
                    .ok()?
                    .into_iter()
                    .next()
                    .map(|output| output.name)
            });
            let Some(output_name) = output_name else {
                return Ok((2, HashMap::new()));
            };

            let mut state = self.state.lock().await;
            let session = state.get_mut(session_handle.as_str()).ok_or_else(|| {
                fdo::Error::Failed(format!("session {} not found", session_handle))
            })?;
            session.target = Some(CaptureTarget::Monitor(output_name));

            tracing::info!(cursor = cursor_mode, target = ?session.target);

            Ok((0, select_sources_results()))
        }
        .await;
        if request.finish().await {
            return Ok((1, HashMap::new()));
        }
        result
    }

    async fn start(
        &self,
        request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: &str,
        _parent_window: &str,
        _options: HashMap<String, OwnedValue>,
    ) -> fdo::Result<(u32, HashMap<String, OwnedValue>)> {
        tracing::info!("Start: session={}", session_handle);
        let request = Request::pending(&self.conn, request_handle).await?;
        let _operation = self.operations.lock().await;
        let handler = self.session_handler(session_handle.as_str());
        let result = async {
            let (target, cursor_mode, mut session_closed) = {
                let mut sessions = self.state.lock().await;
                let session = sessions.get_mut(session_handle.as_str()).ok_or_else(|| {
                    fdo::Error::Failed(format!("session {} not found", session_handle))
                })?;
                let target = session
                    .target
                    .clone()
                    .ok_or_else(|| fdo::Error::Failed("no source selected".into()))?;

                match session.state {
                    CaptureState::Created => session.state = CaptureState::Starting,
                    CaptureState::Starting => {
                        return Err(fdo::Error::Failed("session is already starting".into()))
                    }
                    CaptureState::Started => {
                        return Err(fdo::Error::Failed("session already started".into()))
                    }
                }

                (target, session.cursor_mode, session.closed.subscribe())
            };
            drop(_operation);

            let attempt = start_capture(&target, cursor_mode, &request, &mut session_closed).await;
            let mut capture = match attempt {
                Ok(Some(capture)) => capture,
                Ok(None) => {
                    handler.terminate(false).await;
                    return Ok((1, HashMap::new()));
                }
                Err(e) => {
                    if let Some(session) = self.state.lock().await.get_mut(session_handle.as_str())
                    {
                        if session.state == CaptureState::Starting {
                            session.state = CaptureState::Created;
                        }
                    }
                    return Err(fdo::Error::Failed(format!("start: {e}")));
                }
            };
            let closed = capture.take_closed();
            let node_id = capture.node_id();
            let size = capture.size();

            let committed = {
                let mut sessions = self.state.lock().await;
                if let Some(session) = sessions.get_mut(session_handle.as_str()) {
                    if session.state == CaptureState::Starting {
                        session.state = CaptureState::Started;
                        session.capture = Some(capture);
                        session.node_id = node_id;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };

            if !committed {
                return Err(fdo::Error::Failed("session closed while starting".into()));
            }

            let monitor = handler.clone();
            if let Some(closed) = closed {
                tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = wait_for_session_close(&mut session_closed) => {}
                        result = closed => {
                            if result.is_ok() {
                                monitor.terminate(true).await;
                            }
                        }
                    }
                });
            }

            tracing::info!("node={} size={:?} target={:?}", node_id, size, target);

            let mut results = HashMap::new();
            let mut stream_properties: HashMap<String, Value<'_>> = HashMap::new();
            stream_properties.insert(
                "source_type".into(),
                Value::from(if matches!(target, CaptureTarget::Monitor(_)) {
                    1u32
                } else {
                    2u32
                }),
            );
            if size.0 > 0 && size.1 > 0 {
                stream_properties
                    .insert("size".into(), Value::from((size.0 as i32, size.1 as i32)));
            }

            let stream_value: Value<'_> = (node_id, stream_properties).into();
            let mut streams = Array::new(&Signature::from_bytes(b"(ua{sv})").unwrap());
            streams.append(stream_value).unwrap();
            results.insert(
                "streams".into(),
                Value::Array(streams).try_to_owned().unwrap(),
            );
            Ok((0, results))
        }
        .await;
        if request.finish().await {
            handler.terminate(false).await;
            return Ok((1, HashMap::new()));
        }
        result
    }
}

fn value_u32(v: &OwnedValue) -> Option<u32> {
    let value: &Value<'_> = v;
    match value {
        Value::U32(value) => Some(*value),
        _ => None,
    }
}

fn normalize_source_types(value: Option<u32>) -> Option<u32> {
    let supported = value.unwrap_or(1) & 3;
    (supported != 0).then_some(supported)
}

fn portal_cursor_mode(value: Option<u32>) -> u32 {
    match value {
        Some(PORTAL_CURSOR_EMBEDDED) => PORTAL_CURSOR_EMBEDDED,
        Some(4) => {
            // Metadata cursors are not available through libwayshot; use the
            // embedded overlay as the closest visible cursor mode.
            PORTAL_CURSOR_EMBEDDED
        }
        _ => PORTAL_CURSOR_HIDDEN,
    }
}

fn select_sources_results() -> HashMap<String, OwnedValue> {
    let mut results = HashMap::new();
    results.insert(
        "available_source_types".into(),
        OwnedValue::from(AVAILABLE_SOURCE_TYPES),
    );
    results.insert(
        "available_cursor_modes".into(),
        OwnedValue::from(AVAILABLE_CURSOR_MODES),
    );
    results
}

async fn wait_for_session_close(receiver: &mut watch::Receiver<bool>) {
    let _ = receiver.wait_for(|closed| *closed).await;
}

#[derive(Debug, Clone)]
enum CaptureTarget {
    Monitor(String),
    #[cfg_attr(not(feature = "picker"), allow(dead_code))]
    Window {
        foreign_toplevel_id: String,
    },
}

async fn start_capture(
    target: &CaptureTarget,
    cursor_mode: u32,
    request: &Request,
    session_closed: &mut watch::Receiver<bool>,
) -> anyhow::Result<Option<capture::CaptureStream>> {
    let spec = match target {
        CaptureTarget::Monitor(name) => capture::CaptureSpec::Monitor(name.clone()),
        CaptureTarget::Window {
            foreign_toplevel_id,
        } => capture::CaptureSpec::Window {
            foreign_toplevel_id: foreign_toplevel_id.clone(),
        },
    };
    let overlay_cursor = cursor_mode == PORTAL_CURSOR_EMBEDDED;
    let mut started = Box::pin(capture::start(spec, overlay_cursor));
    tokio::select! {
        biased;
        _ = request.cancelled() => Ok(None),
        _ = wait_for_session_close(session_closed) => Ok(None),
        result = &mut started => result.map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_types_use_portal_types_option_semantics() {
        assert_eq!(normalize_source_types(None), Some(1));
        assert_eq!(normalize_source_types(Some(1)), Some(1));
        assert_eq!(normalize_source_types(Some(2)), Some(2));
        assert_eq!(normalize_source_types(Some(3)), Some(3));
        assert_eq!(normalize_source_types(Some(0)), None);
        assert_eq!(normalize_source_types(Some(4)), None);
        assert_eq!(normalize_source_types(Some(5)), Some(1));
    }

    #[test]
    fn cursor_defaults_to_hidden_and_only_advertises_supported_modes() {
        assert_eq!(portal_cursor_mode(None), PORTAL_CURSOR_HIDDEN);
        assert_eq!(
            portal_cursor_mode(Some(PORTAL_CURSOR_HIDDEN)),
            PORTAL_CURSOR_HIDDEN
        );
        assert_eq!(
            portal_cursor_mode(Some(PORTAL_CURSOR_EMBEDDED)),
            PORTAL_CURSOR_EMBEDDED
        );
        assert_eq!(portal_cursor_mode(Some(4)), PORTAL_CURSOR_EMBEDDED);
        assert_eq!(portal_cursor_mode(Some(99)), PORTAL_CURSOR_HIDDEN);
        assert_eq!(AVAILABLE_CURSOR_MODES, 3);
    }
}
