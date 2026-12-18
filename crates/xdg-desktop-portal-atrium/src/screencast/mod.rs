//! `org.freedesktop.impl.portal.ScreenCast` v6.
//!
//! The portal frontend supplies Request and Session object paths to the
//! backend. `CreateSession` exports the Session object, `SelectSources`
//! runs the source selection (compositor source picker, optional window pick, and
//! a compositor consent confirmation), and `Start` spawns the cast thread
//! (compositor frame stream → PipeWire producer). Blocking picker and
//! PipeWire work stays on the screencast worker; D-Bus methods
//! asynchronously await the backend `(response, results)` tuple.
//!
//! Capabilities key off the negotiated compositor protocol: against
//! protocol 29 the backend advertises monitor and window sources plus
//! Hidden and Embedded cursor modes; older compositors get monitor-only
//! and Hidden-only. Client source-type masks that offer more than the
//! backend can serve are accepted and served as their supported subset,
//! per the `types`-as-acceptable-set contract. Selection always requires
//! an explicit compositor confirmation identifying the requesting
//! application. A window selection goes through the compositor's
//! interactive toplevel pick; a per-output selection names the connector
//! (protocol 29 fails a connector target closed against older peers, so
//! the option only exists where it can be honored).
//!
//! Persistence follows the freedesktop ScreenCast v4 contract (ADR-0328):
//! with `persist_mode = 1` (while the application is running, in-memory) or
//! `persist_mode = 2` (until explicitly revoked, on-disk under
//! `$XDG_DATA_HOME/atrium-portal`) and the user's explicit opt-in in
//! `PickConfirm`, `Monitor` and `Workspace` selections yield an opaque
//! 128-bit restore token. `Window` selections auto-downgrade mode 2 to mode 1
//! (in-memory only, validated by exact live `WindowId`) and are never written
//! to disk. A later `SelectSources` presenting a valid token restores the
//! stored selection without any UI; invalid or unservable tokens fail closed
//! to the normal interactive Vista flow.
//! Version 5's `mapping_id` stream property is optional and omitted
//! because no RemoteDesktop coordinate mapping exists. Version 6's stable
//! PipeWire `object.serial` is resolved from the registry and returned as
//! `pipewire-serial`; Start fails rather than claim v6 without that stable
//! identifier.

mod permissions;
mod restore;
mod session;

pub(crate) use permissions::{PERMISSIONS_PATH, ScreenCastPermissionsIface};
pub(crate) use restore::{RestoreStore, data_dir};
pub(crate) use session::{CastSource, SessionRegistry};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use zbus::wire::StructureBuilder;
use zbus::{Array, Dict, ObjectPath, Structure, Variant};

use atrium_portal_request::{PortalResponse, RequestTracker, ResponseSender, sync};
use restore::{
    PERSIST_MODE_APPLICATION, PERSIST_MODE_NONE, PERSIST_MODE_REVOKABLE, StoredSelection,
    StoredSource,
};
use session::SessionIface;

/// Minimum compositor protocol supporting offscreen workspace streaming.
const WORKSPACE_PROTOCOL: u32 = 45;
/// Vendor tag and schema version for `org.freedesktop.impl.portal.ScreenCast`
/// `restore_data` (`(suv)`) payloads.
const RESTORE_DATA_VENDOR: &str = "ATRIUM";
const RESTORE_DATA_VERSION: u32 = 1;

const SESSION_IFACE: &str = "org.freedesktop.impl.portal.Session";

/// Version 6 adds the stable `pipewire-serial` stream property.
pub(crate) const SCREENCAST_VERSION: u32 = 6;
/// `AvailableSourceTypes` bit: monitor.
pub(crate) const SOURCE_TYPE_MONITOR: u32 = 1;
/// `AvailableSourceTypes` bit: window (protocol 29).
pub(crate) const SOURCE_TYPE_WINDOW: u32 = 2;
/// `AvailableSourceTypes` bit: virtual extend output (protocol 32, ADR-0024).
pub(crate) const SOURCE_TYPE_VIRTUAL: u32 = 4;
/// `AvailableCursorModes` bit: Hidden.
const CURSOR_MODE_HIDDEN: u32 = 1;
/// `AvailableCursorModes` bit: Embedded (protocol 29).
const CURSOR_MODE_EMBEDDED: u32 = 2;
/// The compositor protocol that adds output enumeration, per-output
/// stream targets, window streams, and cursor modes.
const PER_SOURCE_PROTOCOL: u32 = 29;
/// The compositor protocol that adds session-scoped virtual extend outputs (ADR-0024).
const VIRTUAL_SOURCE_PROTOCOL: u32 = 32;
/// Waiting for the PipeWire negotiation longer than this is a failure.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// One job handed from the bus methods to the screencast worker.
pub(crate) enum CastJob {
    SelectSources {
        request_path: String,
        session_path: String,
        app_id: String,
        source_types: u32,
        cursor_mode: u32,
        persist_mode: u32,
        restore_token: Option<String>,
        /// The caller's D-Bus unique name; mode-2 tokens are keyed by it.
        sender: Option<String>,
        reply: ResponseSender,
    },
    Start {
        request_path: String,
        session_path: String,
        app_id: String,
        reply: ResponseSender,
    },
    /// The client called `Session.Close`.
    CloseSession { session_path: String },
    /// The compositor ended the stream (scope revoked, lease lapsed,
    /// disconnect); reported by the cast thread.
    SessionEnded { session_path: String },
}

/// Options parsed out of the `SelectSources` argument.
pub(crate) struct SelectOptions {
    /// Requested source-type mask; must intersect what we offer.
    pub(crate) source_types: u32,
    pub(crate) cursor_mode: u32,
    pub(crate) persist_mode: u32,
    pub(crate) restore_token: Option<String>,
}

/// Parse `SelectSources` options. Unknown keys are ignored per spec.
pub(crate) fn parse_select_options(options: &HashMap<String, Variant<'_>>) -> SelectOptions {
    let source_types = options
        .get("types")
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(SOURCE_TYPE_MONITOR);
    let cursor_mode = options
        .get("cursor_mode")
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(1);
    let persist_mode = options
        .get("persist_mode")
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0);
    let restore_token = options.get("restore_data").and_then(parse_restore_data);
    SelectOptions {
        source_types,
        cursor_mode,
        persist_mode,
        restore_token,
    }
}

/// Why a `SelectSources` option set cannot be served, as a D-Bus message.
/// `types` is the set the client accepts; the backend may serve any subset,
/// so the mask only needs to intersect what the compositor's negotiated
/// protocol can serve. OBS's unified screen-capture source always offers
/// monitor|window and breaks on a strict equality check. The window bit and
/// the Embedded cursor mode need protocol 29.
/// The protocol-independent shape checks an interface method can run
/// without touching compositor IPC: no undefined source-type bits and a
/// defined persist mode. The capability-dependent half (servable subset,
/// cursor mode) lives in [`validate_select`] and runs on the worker, where
/// the live negotiated protocol is known — see `ipc::cached_protocol_version`.
fn validate_select_shape(options: &SelectOptions) -> Result<(), String> {
    if options.source_types & !(SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW | SOURCE_TYPE_VIRTUAL) != 0
    {
        return Err(format!(
            "source types {:#b} name undefined bits",
            options.source_types
        ));
    }
    if options.persist_mode > 2 {
        return Err(format!(
            "persist_mode {} is not defined by the ScreenCast contract",
            options.persist_mode
        ));
    }
    Ok(())
}

fn validate_select(options: &SelectOptions, protocol: u32) -> Result<(), String> {
    validate_select_shape(options)?;
    // The mask must intersect what the compositor can serve. A window bit
    // alongside monitor is accepted everywhere and served as monitor on
    // pre-29 compositors; only a mask with no servable subset fails.
    let mut available = SOURCE_TYPE_MONITOR;
    if protocol >= PER_SOURCE_PROTOCOL {
        available |= SOURCE_TYPE_WINDOW;
    }
    if protocol >= VIRTUAL_SOURCE_PROTOCOL {
        available |= SOURCE_TYPE_VIRTUAL;
    }
    if options.source_types & available == 0 {
        return Err(if protocol >= VIRTUAL_SOURCE_PROTOCOL {
            "only monitor, window, and virtual sources are supported".to_string()
        } else if protocol >= PER_SOURCE_PROTOCOL {
            "only monitor and window sources are supported".to_string()
        } else {
            "only monitor sources are supported".to_string()
        });
    }
    match options.cursor_mode {
        CURSOR_MODE_HIDDEN => {}
        CURSOR_MODE_EMBEDDED if protocol >= PER_SOURCE_PROTOCOL => {}
        other => {
            return Err(format!(
                "cursor_mode {other} is not supported (Hidden{})",
                if protocol >= PER_SOURCE_PROTOCOL {
                    " or Embedded"
                } else {
                    " only"
                }
            ));
        }
    }
    Ok(())
}

/// The served ScreenCast interface. Methods register request/session
/// objects and enqueue; the worker does everything blocking.
pub(crate) struct ScreenCastIface {
    /// Admission: only the portal frontend may call a private backend
    /// (see `atrium_portal_request::caller`).
    pub(crate) callers: Arc<atrium_portal_request::CallerGuard>,
    pub(crate) conn: zbus::Connection,
    pub(crate) tracker: Arc<Mutex<RequestTracker>>,
    pub(crate) sessions: Arc<Mutex<SessionRegistry>>,
    pub(crate) jobs: mpsc::SyncSender<CastJob>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCastIface {
    async fn create_session(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        app_id: &str,
        _options: HashMap<String, Variant<'_>>,

        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<PortalResponse> {
        // Admission first: `app_id` is caller-supplied and unverifiable, so
        // the only sound boundary is "is the sender the portal frontend?".
        // Nothing below may run for any other peer.
        self.callers
            .admit(header.sender().map(|sender| sender.as_str()))
            .map_err(zbus::fdo::Error::from)?;
        let request_path = handle.as_str().to_string();
        let session_path = session_handle.as_str().to_string();
        atrium_portal_request::register(&self.conn, &self.callers, &self.tracker, &request_path)
            .await?;

        if sync::lock(&self.tracker, "screencast tracker").was_closed(&request_path) {
            atrium_portal_request::finish(&self.conn, &self.tracker, &request_path).await;
            return Ok((1, HashMap::new()));
        }
        // The caller's unique name, so a session whose owner vanishes can be
        // torn down instead of holding a compositor capture for the session.
        let owner: Option<String> = header.sender().map(|sender| sender.as_str().to_string());
        let insert_result = {
            sync::lock(&self.sessions, "screencast sessions").insert(&session_path, app_id, owner)
        };
        if let Err(error) = insert_result {
            log::warn!("portal: CreateSession refused: {error}");
            atrium_portal_request::finish(&self.conn, &self.tracker, &request_path).await;
            return Ok((2, HashMap::new()));
        }
        let inserted = self
            .conn
            .object_server()
            .at(
                session_path.as_str(),
                SessionIface {
                    path: session_path.clone(),
                    jobs: self.jobs.clone(),
                    callers: Arc::clone(&self.callers),
                },
            )
            .await;
        let inserted = match inserted {
            Ok(inserted) => inserted,
            Err(error) => {
                let _ = sync::lock(&self.sessions, "screencast sessions").remove(&session_path);
                atrium_portal_request::finish(&self.conn, &self.tracker, &request_path).await;
                return Err(zbus::fdo::Error::from(error));
            }
        };
        if inserted.is_some() {
            let _ = sync::lock(&self.sessions, "screencast sessions").remove(&session_path);
            atrium_portal_request::finish(&self.conn, &self.tracker, &request_path).await;
            return Ok((2, HashMap::new()));
        }
        atrium_portal_request::finish(&self.conn, &self.tracker, &request_path).await;
        log::info!("portal: screencast session {session_path} created for '{app_id}'");
        Ok((0, HashMap::new()))
    }

    async fn select_sources(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        app_id: &str,
        options: HashMap<String, Variant<'_>>,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<PortalResponse> {
        // Admission first: `app_id` is caller-supplied and unverifiable, so
        // the only sound boundary is "is the sender the portal frontend?".
        // Nothing below may run for any other peer.
        self.callers
            .admit(header.sender().map(|sender| sender.as_str()))
            .map_err(zbus::fdo::Error::from)?;
        let session_path = session_handle.as_str().to_string();
        if !sync::lock(&self.sessions, "screencast sessions").contains(&session_path) {
            return Err(zbus::fdo::Error::Failed(format!(
                "unknown session {session_path}"
            )));
        }
        let options = parse_select_options(&options);
        // Only the protocol-independent shape here: the capability half of
        // the validation runs on the worker against the live negotiated
        // protocol (an interface method must not open compositor sockets).
        validate_select_shape(&options).map_err(zbus::fdo::Error::InvalidArgs)?;

        let path = handle.as_str().to_string();
        log::debug!("portal: SelectSources for '{app_id}' on {session_path} at {path}");

        atrium_portal_request::register(&self.conn, &self.callers, &self.tracker, &path).await?;
        let (reply, response) = async_channel::bounded(1);
        let queued = self.enqueue(CastJob::SelectSources {
            request_path: path.clone(),
            session_path,
            app_id: app_id.to_string(),
            source_types: options.source_types,
            cursor_mode: options.cursor_mode,
            persist_mode: options.persist_mode,
            restore_token: options.restore_token,
            sender: header.sender().map(|sender| sender.as_str().to_string()),
            reply,
        });
        match queued {
            Ok(true) => {}
            Ok(false) => {
                atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
                return Ok((2, HashMap::new()));
            }
            Err(error) => {
                atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
                return Err(error);
            }
        }
        let result = response.recv().await.map_err(|_| {
            zbus::fdo::Error::Failed("screencast worker dropped its response".to_string())
        });
        atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
        result
    }

    async fn start(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        _options: HashMap<String, Variant<'_>>,

        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<PortalResponse> {
        // Admission first: `app_id` is caller-supplied and unverifiable, so
        // the only sound boundary is "is the sender the portal frontend?".
        // Nothing below may run for any other peer.
        self.callers
            .admit(header.sender().map(|sender| sender.as_str()))
            .map_err(zbus::fdo::Error::from)?;
        let session_path = session_handle.as_str().to_string();
        if !sync::lock(&self.sessions, "screencast sessions").contains(&session_path) {
            return Err(zbus::fdo::Error::Failed(format!(
                "unknown session {session_path}"
            )));
        }
        let path = handle.as_str().to_string();
        log::debug!("portal: Start for '{app_id}' on {session_path} at {path}");

        atrium_portal_request::register(&self.conn, &self.callers, &self.tracker, &path).await?;
        let (reply, response) = async_channel::bounded(1);
        let queued = self.enqueue(CastJob::Start {
            request_path: path.clone(),
            session_path,
            app_id: app_id.to_string(),
            reply,
        });
        match queued {
            Ok(true) => {}
            Ok(false) => {
                atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
                return Ok((2, HashMap::new()));
            }
            Err(error) => {
                atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
                return Err(error);
            }
        }
        let result = response.recv().await.map_err(|_| {
            zbus::fdo::Error::Failed("screencast worker dropped its response".to_string())
        });
        atrium_portal_request::finish(&self.conn, &self.tracker, &path).await;
        result
    }

    #[zbus(property, name = "AvailableSourceTypes")]
    fn available_source_types(&self) -> u32 {
        let mut types = SOURCE_TYPE_MONITOR;
        if self.compositor_version() >= PER_SOURCE_PROTOCOL {
            types |= SOURCE_TYPE_WINDOW;
        }
        if self.compositor_version() >= VIRTUAL_SOURCE_PROTOCOL {
            types |= SOURCE_TYPE_VIRTUAL;
        }
        types
    }

    #[zbus(property, name = "AvailableCursorModes")]
    fn available_cursor_modes(&self) -> u32 {
        if self.compositor_version() >= PER_SOURCE_PROTOCOL {
            CURSOR_MODE_HIDDEN | CURSOR_MODE_EMBEDDED
        } else {
            CURSOR_MODE_HIDDEN
        }
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        SCREENCAST_VERSION
    }
}

impl ScreenCastIface {
    /// The live negotiated compositor protocol; a compositor that has not
    /// been reached yet reports the conservative minimum, which advertises
    /// monitor sources and the Hidden cursor mode only. Served from the
    /// process-wide cache so property reads never open a socket (see
    /// `ipc::cached_protocol_version`).
    fn compositor_version(&self) -> u32 {
        crate::ipc::cached_protocol_version()
    }

    /// `Ok(false)` is bounded backpressure, reported as portal response 2;
    /// disconnection remains a D-Bus service failure.
    fn enqueue(&self, job: CastJob) -> zbus::fdo::Result<bool> {
        match self.jobs.try_send(job) {
            Ok(()) => Ok(true),
            Err(mpsc::TrySendError::Full(_)) => {
                log::warn!("portal: refusing ScreenCast request: worker queue is full");
                Ok(false)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err(zbus::fdo::Error::Failed(
                "screencast worker is gone".to_string(),
            )),
        }
    }
}

/// Dispatch blocking selections, PipeWire negotiations, and session
/// teardowns independently. The dispatcher itself only touches the session
/// registry, so one application's open confirmation, slow negotiation, or
/// hung compositor teardown never delays another session's request.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cast_worker(
    rx: &mpsc::Receiver<CastJob>,
    jobs: mpsc::SyncSender<CastJob>,
    conn: zbus::Connection,
    tracker: Arc<Mutex<RequestTracker>>,
    sessions: Arc<Mutex<SessionRegistry>>,
    restore_store: Arc<Mutex<RestoreStore>>,
    socket: PathBuf,
) {
    const MAX_ACTIVE_CAST_REQUESTS: usize = 32;
    let pool = atrium_portal_request::worker::ActivePool::new(MAX_ACTIVE_CAST_REQUESTS);
    let closing: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
    while let Ok(job) = rx.recv() {
        match job {
            CastJob::SelectSources {
                request_path,
                session_path,
                app_id,
                source_types,
                cursor_mode,
                persist_mode,
                restore_token,
                sender,
                reply,
            } => {
                let task_tracker = Arc::clone(&tracker);
                let task_sessions = Arc::clone(&sessions);
                let task_store = Arc::clone(&restore_store);
                let task_socket = socket.clone();
                let failure_reply = reply.clone();
                match pool.try_spawn("atrium-portal-select-sources", move || {
                    let mut picker = crate::ipc::PortalCapture::new(task_socket);
                    let code = select_sources(
                        &task_tracker,
                        &task_sessions,
                        &task_store,
                        &mut picker,
                        &request_path,
                        &session_path,
                        &app_id,
                        SelectOptions {
                            source_types,
                            cursor_mode,
                            persist_mode,
                            restore_token,
                        },
                        sender.as_deref(),
                    );
                    log::debug!("portal: SelectSources for '{app_id}' → response {code}");
                    let _ = reply.send_blocking((code, HashMap::new()));
                }) {
                    Ok(()) => {}
                    Err(atrium_portal_request::worker::SpawnError::Busy) => {
                        let _ = failure_reply.send_blocking((2, HashMap::new()));
                    }
                    Err(atrium_portal_request::worker::SpawnError::Io(error)) => {
                        log::error!("portal: could not spawn SelectSources task: {error}");
                        let _ = failure_reply.send_blocking((2, HashMap::new()));
                    }
                }
            }
            CastJob::Start {
                request_path,
                session_path,
                app_id,
                reply,
            } => {
                let task_tracker = Arc::clone(&tracker);
                let task_sessions = Arc::clone(&sessions);
                let task_jobs = jobs.clone();
                let task_socket = socket.clone();
                let failure_reply = reply.clone();
                match pool.try_spawn("atrium-portal-start-cast", move || {
                    let response = start_cast(
                        &task_tracker,
                        &task_sessions,
                        &task_jobs,
                        &task_socket,
                        &request_path,
                        &session_path,
                        &app_id,
                    );
                    log::debug!("portal: Start for '{app_id}' → response {}", response.0);
                    let _ = reply.send_blocking(response);
                }) {
                    Ok(()) => {}
                    Err(atrium_portal_request::worker::SpawnError::Busy) => {
                        let _ = failure_reply.send_blocking((2, HashMap::new()));
                    }
                    Err(atrium_portal_request::worker::SpawnError::Io(error)) => {
                        log::error!("portal: could not spawn Start task: {error}");
                        let _ = failure_reply.send_blocking((2, HashMap::new()));
                    }
                }
            }
            CastJob::CloseSession { session_path } | CastJob::SessionEnded { session_path } => {
                let finish_conn = conn.clone();
                dispatch_close(&sessions, &closing, session_path, move |session, path| {
                    finish_close(&finish_conn, session, path);
                });
            }
        }
    }
}

/// Arm the session. Response codes: 0 ok, 1 cancelled, 2 refused.
#[allow(clippy::too_many_arguments)]
fn select_sources(
    tracker: &Arc<Mutex<RequestTracker>>,
    sessions: &Arc<Mutex<SessionRegistry>>,
    store: &Arc<Mutex<RestoreStore>>,
    picker: &mut crate::ipc::PortalCapture,
    request_path: &str,
    session_path: &str,
    app_id: &str,
    options: SelectOptions,
    sender: Option<&str>,
) -> u32 {
    if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
        return 1;
    }
    let protocol = picker
        .protocol_version()
        .unwrap_or(atrium_portal_ipc::MIN_PROTOCOL_VERSION);
    // The capability half of SelectSources validation, against the live
    // negotiated protocol (the interface method checked only the shape).
    if let Err(error) = validate_select(&options, protocol) {
        log::warn!("portal: refusing SelectSources: {error}");
        return 2;
    }

    // Valid `restore_data` skips every dialog: the stored selection is
    // restored as-is and the token stays valid. Anything else — an unknown,
    // foreign-vendor, mismatched, or unservable token — fails closed to the
    // normal interactive Vista flow, as the contract permits.
    if let Some(token) = options.restore_token.as_deref() {
        let outputs = enumerate_outputs(picker, protocol);
        let workspaces = fetch_workspaces(picker);
        let servable = |source: &StoredSource| {
            servable_source(source, protocol, &outputs, workspaces.as_ref())
        };
        let restored = sync::lock(store, "screencast restore store")
            .validate(token, app_id, sender, &servable);
        if workspaces.is_some() {
            sync::lock(store, "screencast restore store").prune(&servable);
        }
        if let Some((mode, selection)) = restored
            && let Some(source) = resolve_stored_source(&selection.source, workspaces.as_ref())
        {
            let grant = (options.persist_mode > PERSIST_MODE_NONE)
                .then(|| (mode.min(options.persist_mode), token.to_string()));
            log::info!("portal: SelectSources for '{app_id}' restored a persisted selection");
            return mark_selected(
                tracker,
                sessions,
                request_path,
                session_path,
                app_id,
                source,
                selection.cursor_mode,
                options.persist_mode,
                grant,
            );
        }
    }

    // Interactive selection is compositor chrome (ADR-0026): there is no
    // separate chooser process to offer a list to. A virtual-extend request
    // needs no picking (the connector is created later), a window-capable
    // request asks the compositor for a window, workspace, or output, and
    // everything else asks for an output when there is more than one.
    let source = if options.source_types == SOURCE_TYPE_VIRTUAL {
        CastSource::Virtual { connector: None }
    } else if options.source_types & SOURCE_TYPE_WINDOW != 0 && protocol >= PER_SOURCE_PROTOCOL {
        match pick_window_or_output(picker) {
            Ok(source) => {
                if matches!(
                    &source,
                    CastSource::Monitor { .. } | CastSource::Workspace { .. }
                ) && options.source_types & SOURCE_TYPE_MONITOR == 0
                {
                    log::warn!(
                        "portal: client did not accept monitor sources but desktop/workspace was picked"
                    );
                    return 1;
                }
                source
            }
            Err(code) => return code,
        }
    } else {
        let outputs = enumerate_outputs(picker, protocol);
        if outputs.len() > 1 && protocol >= PER_SOURCE_PROTOCOL {
            match picker.pick(atrium_portal_ipc::PickKind::Output) {
                Ok(atrium_portal_ipc::PickResult::Output { connector }) => {
                    CastSource::Monitor { output: connector }
                }
                Ok(atrium_portal_ipc::PickResult::Cancelled) => return 1,
                Ok(other) => {
                    log::warn!(
                        "portal: output target pick answered an unexpected result: {other:?}"
                    );
                    return 2;
                }
                Err(error) => {
                    log::warn!("portal: output target pick failed: {error}");
                    return 2;
                }
            }
        } else {
            CastSource::Monitor { output: None }
        }
    };
    if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
        return 1;
    }

    // Tiered persistence cap by target semantic stability (ADR-0328):
    // Virtual is never persisted; Window auto-downgrades to in-memory
    // application lifetime (mode 1); Monitor and Workspace may persist up to
    // the requested mode (1 or 2).
    let effective_persist_mode = match &source {
        CastSource::Virtual { .. } => PERSIST_MODE_NONE,
        CastSource::Window { .. } => options.persist_mode.min(PERSIST_MODE_APPLICATION),
        CastSource::Monitor { .. } | CastSource::Workspace { .. } => options.persist_mode,
    };
    let remember_label = match effective_persist_mode {
        PERSIST_MODE_REVOKABLE => Some("Remember this choice until revoked".to_string()),
        PERSIST_MODE_APPLICATION => Some("Remember while this app is running".to_string()),
        _ => None,
    };

    // Explicit compositor consent naming the concrete target.
    let body = match &source {
        CastSource::Virtual { .. } => {
            format!("Allow {app_id} to create and stream a wireless virtual display?")
        }
        CastSource::Monitor { output: None } => {
            format!("Allow {app_id} to record the entire desktop?")
        }
        CastSource::Monitor {
            output: Some(connector),
        } => format!("Allow {app_id} to record output {connector}?"),
        CastSource::Window { .. } => format!("Allow {app_id} to record the selected window?"),
        CastSource::Workspace { .. } => {
            format!("Allow {app_id} to record the selected workspace?")
        }
    };
    let user_remember = match picker.pick_confirm_with_remember(
        "Share Your Screen".to_string(),
        body,
        Some("Share".to_string()),
        remember_label,
    ) {
        Ok(atrium_portal_ipc::ConfirmPickResult::Confirmed) => false,
        Ok(atrium_portal_ipc::ConfirmPickResult::ConfirmedAndRemember) => true,
        Ok(atrium_portal_ipc::ConfirmPickResult::Cancelled) => return 1,
        Err(error) => {
            log::warn!("portal: screen sharing confirmation failed: {error}");
            return 2;
        }
    };
    if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
        return 1;
    }

    // Persistence requires explicit user opt-in (`[INV-PERSIST-03]`).
    let grant = if user_remember && effective_persist_mode > PERSIST_MODE_NONE {
        let stored_source = match &source {
            CastSource::Monitor { output } => Some(match output {
                None => StoredSource::Desktop,
                Some(connector) => StoredSource::Output {
                    connector: connector.clone(),
                },
            }),
            CastSource::Workspace { workspace } => fetch_workspaces(picker)
                .as_ref()
                .and_then(|snapshot| snapshot_workspace_locator(snapshot, *workspace)),
            CastSource::Window { window } => Some(StoredSource::Window { window: window.0 }),
            CastSource::Virtual { .. } => None,
        };
        stored_source.and_then(|stored_source| {
            let stored = StoredSelection {
                app_id: app_id.to_string(),
                source: stored_source,
                cursor_mode: options.cursor_mode,
            };
            sync::lock(store, "screencast restore store")
                .issue(effective_persist_mode, sender.unwrap_or(""), stored)
                .map(|token| (effective_persist_mode, token))
        })
    } else {
        None
    };

    mark_selected(
        tracker,
        sessions,
        request_path,
        session_path,
        app_id,
        source,
        options.cursor_mode,
        options.persist_mode,
        grant,
    )
}

/// Record the armed selection on the session. Response codes as above.
#[allow(clippy::too_many_arguments)]
fn mark_selected(
    tracker: &Arc<Mutex<RequestTracker>>,
    sessions: &Arc<Mutex<SessionRegistry>>,
    request_path: &str,
    session_path: &str,
    app_id: &str,
    source: CastSource,
    cursor_mode: u32,
    persist_mode: u32,
    persist_grant: Option<(u32, String)>,
) -> u32 {
    if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
        return 1;
    }
    match sync::lock(sessions, "screencast sessions").mark_sources_selected(
        session_path,
        app_id,
        source,
        cursor_mode,
        persist_mode,
        persist_grant,
    ) {
        Ok(()) => 0,
        Err(error) => {
            log::warn!("portal: SelectSources refused: {error}");
            2
        }
    }
}

/// List the compositor's outputs when the protocol speaks enumeration;
/// any failure (including an older compositor's refusal) is an empty list,
/// which simply yields no per-output chooser entries.
fn enumerate_outputs(
    picker: &mut crate::ipc::PortalCapture,
    protocol: u32,
) -> Vec<atrium_portal_ipc::OutputInfo> {
    if protocol < PER_SOURCE_PROTOCOL {
        return Vec::new();
    }
    picker.enumerate_outputs().unwrap_or_else(|error| {
        log::info!("portal: output enumeration unavailable: {error}");
        Vec::new()
    })
}

/// Fetch the compositor's live workspace snapshot; any failure returns `None`
/// so callers fail closed without pruning persisted workspace tokens.
fn fetch_workspaces(
    picker: &mut crate::ipc::PortalCapture,
) -> Option<atrium_portal_ipc::WorkspaceSnapshot> {
    picker
        .workspaces()
        .map_err(|error| {
            log::info!("portal: workspace snapshot unavailable: {error}");
            error
        })
        .ok()
}

/// Locate a live workspace in `snapshot` by `(connector, label | index)`.
fn resolve_workspace(
    snapshot: &atrium_portal_ipc::WorkspaceSnapshot,
    connector: &str,
    label: Option<&str>,
    index: usize,
) -> Option<atrium_portal_ipc::WorkspaceId> {
    let output = snapshot
        .outputs
        .iter()
        .find(|output| output.connector == connector)?;
    if let Some(label) = label {
        output
            .workspaces
            .iter()
            .find(|ws| ws.label.as_deref() == Some(label))
            .map(|ws| ws.id)
    } else {
        output.workspaces.get(index).map(|ws| ws.id)
    }
}

/// Build a stable [`StoredSource::Workspace`] locator from a live `WorkspaceId`.
fn snapshot_workspace_locator(
    snapshot: &atrium_portal_ipc::WorkspaceSnapshot,
    workspace: atrium_portal_ipc::WorkspaceId,
) -> Option<StoredSource> {
    for output in &snapshot.outputs {
        if let Some((index, entry)) = output
            .workspaces
            .iter()
            .enumerate()
            .find(|(_, ws)| ws.id == workspace)
        {
            return Some(StoredSource::Workspace {
                connector: output.connector.clone(),
                label: entry.label.clone(),
                index,
            });
        }
    }
    None
}

/// Resolve a validated [`StoredSource`] back into a live [`CastSource`].
fn resolve_stored_source(
    source: &StoredSource,
    workspaces: Option<&atrium_portal_ipc::WorkspaceSnapshot>,
) -> Option<CastSource> {
    match source {
        StoredSource::Desktop => Some(CastSource::Monitor { output: None }),
        StoredSource::Output { connector } => Some(CastSource::Monitor {
            output: Some(connector.clone()),
        }),
        StoredSource::Workspace {
            connector,
            label,
            index,
        } => {
            let id = resolve_workspace(workspaces?, connector, label.as_deref(), *index)?;
            Some(CastSource::Workspace { workspace: id })
        }
        StoredSource::Window { window } => Some(CastSource::Window {
            window: atrium_portal_ipc::WindowId(*window),
        }),
    }
}

/// Whether a stored selection can still be captured: the whole desktop
/// always; a connector only against protocol 29 with the connector present;
/// a workspace against protocol 45 with the matching workspace present; a
/// window against protocol 29 with that exact live `WindowId` still open.
fn servable_source(
    source: &StoredSource,
    protocol: u32,
    outputs: &[atrium_portal_ipc::OutputInfo],
    workspaces: Option<&atrium_portal_ipc::WorkspaceSnapshot>,
) -> bool {
    match source {
        StoredSource::Desktop => true,
        StoredSource::Output { connector } => {
            protocol >= PER_SOURCE_PROTOCOL
                && outputs.iter().any(|output| &output.connector == connector)
        }
        StoredSource::Workspace {
            connector,
            label,
            index,
        } => {
            protocol >= WORKSPACE_PROTOCOL
                && workspaces.is_some_and(|snapshot| {
                    resolve_workspace(snapshot, connector, label.as_deref(), *index).is_some()
                })
        }
        StoredSource::Window { window } => {
            protocol >= PER_SOURCE_PROTOCOL
                && workspaces.is_some_and(|snapshot| {
                    snapshot.outputs.iter().any(|output| {
                        output
                            .workspaces
                            .iter()
                            .any(|ws| ws.toplevels.iter().any(|id| id.0 == *window))
                    })
                })
        }
    }
}

/// Pick a window or whole desktop through compositor chrome.
fn pick_window_or_output(picker: &mut crate::ipc::PortalCapture) -> Result<CastSource, u32> {
    match picker.pick(atrium_portal_ipc::PickKind::Window) {
        Ok(atrium_portal_ipc::PickResult::Window { id }) => Ok(CastSource::Window { window: id }),
        Ok(atrium_portal_ipc::PickResult::Workspace { id }) => {
            Ok(CastSource::Workspace { workspace: id })
        }
        Ok(atrium_portal_ipc::PickResult::Output { connector }) => {
            Ok(CastSource::Monitor { output: connector })
        }
        Ok(atrium_portal_ipc::PickResult::Cancelled) => Err(1),
        Ok(other) => {
            log::warn!("portal: window target pick answered an unexpected result: {other:?}");
            Err(2)
        }
        Err(error) => {
            log::warn!("portal: window target pick failed: {error}");
            Err(2)
        }
    }
}

/// Spawn the cast and report the negotiated stream. Response codes follow
/// the portal spec (0 ok, 1 cancelled, 2 error).
#[allow(clippy::too_many_arguments)]
fn start_cast(
    tracker: &Arc<Mutex<RequestTracker>>,
    sessions: &Arc<Mutex<SessionRegistry>>,
    jobs: &mpsc::SyncSender<CastJob>,
    socket: &std::path::Path,
    request_path: &str,
    session_path: &str,
    app_id: &str,
) -> (u32, HashMap<String, Variant<'static>>) {
    if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
        return (1, HashMap::new());
    }
    let selection = {
        let mut sessions = sync::lock(sessions, "screencast sessions");
        match sessions.reserve_start(session_path, app_id) {
            Ok(selection) => selection,
            Err(error) => {
                log::warn!("portal: Start refused: {error}");
                return (2, HashMap::new());
            }
        }
    };
    let cursor = match selection.cursor_mode {
        CURSOR_MODE_EMBEDDED => atrium_portal_ipc::StreamCursorMode::Embedded,
        _ => atrium_portal_ipc::StreamCursorMode::Hidden,
    };
    // The cast thread reports a compositor-side stream end back to this
    // worker by re-entering its own job channel, so the session teardown path
    // is the same one `Close` uses.
    let (ended_tx, ended_rx) = mpsc::sync_channel(1);
    let ended_session = session_path.to_string();
    let ended: atrium_portal_cast::SessionEnded = std::sync::Arc::new({
        let ended_session = ended_session.clone();
        move || {
            let _ = ended_tx.try_send(ended_session.clone());
        }
    });
    // A compositor-side end re-enters the worker's own job channel, so the
    // teardown path is the same one `Close` uses. The watcher exits with the
    // cast: once the handle is dropped the callback is gone, so the channel
    // closes and the loop ends.
    {
        let jobs = jobs.clone();
        std::thread::Builder::new()
            .name("atrium-portal-cast-end".to_owned())
            .spawn(move || {
                while let Ok(session_path) = ended_rx.recv() {
                    if jobs
                        .try_send(CastJob::SessionEnded { session_path })
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .map_err(|error| {
                log::warn!("portal: could not spawn the cast-end watcher: {error}");
            })
            .ok();
    }
    let handle = match atrium_portal_cast::spawn(
        socket.to_path_buf(),
        session_path.to_string(),
        ended,
        selection.source.clone(),
        cursor,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            sync::lock(sessions, "screencast sessions").clear_start(session_path);
            log::warn!("portal: could not spawn cast for {session_path}: {error}");
            return (2, HashMap::new());
        }
    };
    match handle.started.recv_timeout(START_TIMEOUT) {
        Ok(Ok(started)) => {
            // A Close racing the negotiation wins over a started cast.
            if sync::lock(tracker, "screencast tracker").was_closed(request_path) {
                drop(handle.stop);
                let _ = handle.thread.join();
                sync::lock(sessions, "screencast sessions").clear_start(session_path);
                return (1, HashMap::new());
            }
            if let Err((stop, thread)) = sync::lock(sessions, "screencast sessions").mark_started(
                session_path,
                handle.stop,
                handle.thread,
            ) {
                drop(stop);
                let _ = thread.join();
                return (1, HashMap::new());
            }
            log::info!(
                "portal: cast for {session_path} live as pipewire node {} serial {} ({}x{}, {:?})",
                started.node_id,
                started.serial,
                started.width,
                started.height,
                selection.source
            );
            let source_type = match &selection.source {
                CastSource::Monitor { .. } | CastSource::Workspace { .. } => SOURCE_TYPE_MONITOR,
                CastSource::Window { .. } => SOURCE_TYPE_WINDOW,
                CastSource::Virtual { .. } => SOURCE_TYPE_VIRTUAL,
            };
            let mut results = HashMap::from([(
                "streams".to_string(),
                streams_value(
                    started.node_id,
                    started.serial,
                    source_type,
                    started.position,
                    (started.width as i32, started.height as i32),
                ),
            )]);
            match &selection.persist_grant {
                // A granted or restored token is reported as `restore_data`
                // (`(suv)`) per `org.freedesktop.impl.portal.ScreenCast` v4+;
                // `xdg-desktop-portal` stores it and hands the app an opaque
                // `restore_token` string.
                Some((mode, token)) => {
                    results.insert("persist_mode".to_string(), Variant::from(*mode));
                    results.insert("restore_data".to_string(), restore_data_value(token));
                }
                // Omitting this would make the frontend assume the
                // requested nonzero mode was granted. Report the safe
                // reduction (no remember tick, or an unpersistable
                // selection such as a window).
                None if selection.requested_persist_mode != 0 => {
                    results.insert("persist_mode".to_string(), Variant::from(0_u32));
                }
                None => {}
            }
            (0, results)
        }
        Ok(Err(error)) => {
            log::warn!("portal: cast for {session_path} failed: {error}");
            drop(handle.stop);
            let _ = handle.thread.join();
            sync::lock(sessions, "screencast sessions").clear_start(session_path);
            (2, HashMap::new())
        }
        Err(_) => {
            log::warn!("portal: cast for {session_path} timed out during negotiation");
            drop(handle.stop);
            let _ = handle.thread.join();
            sync::lock(sessions, "screencast sessions").clear_start(session_path);
            (2, HashMap::new())
        }
    }
}

/// Detach the session from the registry and finish its teardown off the
/// dispatcher.
///
/// Removal happens here, on the dispatcher, so it stays the single ordering
/// point for the registry. The teardown — joining the cast thread, whose
/// compositor IPC is bounded only by its per-call timeout — runs on its own
/// thread and emits `Closed` only after the cast has stopped.
///
/// Idempotent, and the registry is *not* the gate on the object teardown. A
/// session can be detached twice — `CloseSession` from the client and
/// `SessionEnded` from the cast or the bus-name GC can both arrive, in either
/// order — and the second arrival must still finish the object teardown the
/// first may not have reached. While the first arrival's teardown is still
/// running, a second one is dropped: that teardown emits `Closed` once the
/// cast has stopped, and emitting it earlier would tell the frontend a
/// still-running cast had ended.
fn dispatch_close<F>(
    sessions: &Arc<Mutex<SessionRegistry>>,
    closing: &Arc<Mutex<std::collections::HashSet<String>>>,
    session_path: String,
    finish: F,
) where
    F: FnOnce(Option<session::CastSession>, &str) + Send + 'static,
{
    let session = sync::lock(sessions, "screencast sessions").remove(&session_path);
    {
        let mut closing = sync::lock(closing, "screencast closing");
        match &session {
            Some(_) => {
                closing.insert(session_path.clone());
            }
            None if closing.contains(&session_path) => return,
            None => {}
        }
    }
    // Shared so the inline fallback can still run `finish` if the thread
    // cannot be spawned (the unspawned closure is dropped with its captures).
    let finish = Arc::new(Mutex::new(Some(finish)));
    let task_finish = Arc::clone(&finish);
    let task_closing = Arc::clone(closing);
    let task_path = session_path.clone();
    let spawned = std::thread::Builder::new()
        .name("atrium-portal-close-session".to_owned())
        .spawn(move || {
            if let Some(finish) = sync::lock(&task_finish, "screencast close").take() {
                finish(session, &task_path);
            }
            sync::lock(&task_closing, "screencast closing").remove(&task_path);
        });
    if let Err(error) = spawned {
        // The unspawned closure dropped the session, and dropping its stop
        // handle already quits the cast (as an owner-left reclaim does); only
        // the object teardown is left, and it does not block.
        log::warn!("portal: could not spawn teardown for {session_path}: {error}");
        if let Some(finish) = sync::lock(&finish, "screencast close").take() {
            finish(None, &session_path);
        }
        sync::lock(closing, "screencast closing").remove(&session_path);
    }
}

/// Stop the cast (if any), emit `Closed`, and remove the session object.
fn finish_close(
    conn: &zbus::Connection,
    session: Option<session::CastSession>,
    session_path: &str,
) {
    match session {
        Some(session) => {
            session::stop_cast(session);
            log::debug!("portal: screencast session {session_path} closed");
        }
        None => {
            // Already detached; the cast is gone but the object may not be.
            log::debug!("portal: session {session_path} was already detached; finishing teardown");
        }
    }
    if let Err(error) = atrium_portal_request::block_on(conn.emit_signal(
        None::<&str>,
        session_path,
        SESSION_IFACE,
        "Closed",
        &(),
    )) {
        log::debug!("portal: no Closed emitted for {session_path}: {error}");
    }
    if let Err(error) = atrium_portal_request::block_on(
        conn.object_server().remove::<SessionIface, _>(session_path),
    ) {
        log::debug!("portal: could not remove {session_path}: {error}");
    }
}

/// The `streams` result: `a(ua{sv})` with the PipeWire node id, the
/// source's position and size in compositor coordinates, and its source
/// type (monitor or window).
fn streams_value(
    node_id: u32,
    pipewire_serial: u64,
    source_type: u32,
    position: (i32, i32),
    size: (i32, i32),
) -> Variant<'static> {
    let properties: HashMap<String, Variant<'static>> = HashMap::from([
        (
            "position".to_string(),
            Variant::Structure(Structure::from(position)),
        ),
        (
            "size".to_string(),
            Variant::Structure(Structure::from(size)),
        ),
        ("source_type".to_string(), Variant::U32(source_type)),
        ("pipewire-serial".to_string(), Variant::U64(pipewire_serial)),
    ]);
    // `append_field` keeps each field's dynamic signature, so the structure
    // types as `(ua{sv})`; `Structure::from` would route the fields through
    // `Value::new` and wrap them as variants (`(vv)`).
    let stream = StructureBuilder::new()
        .append_field(Variant::U32(node_id))
        .append_field(Variant::Dict(Dict::from(properties)))
        .build()
        .expect("non-empty structure");
    // The array must carry the element signature `(ua{sv})` — building it
    // from a `Vec<Value>` would type it as `av`, which the frontend cannot
    // deserialize as the spec's `a(ua{sv})`.
    let mut streams = Array::new(&zbus::Signature::try_from("(ua{sv})").expect("valid signature"));
    streams
        .append(Variant::Structure(stream))
        .expect("stream element matches");
    Variant::Array(streams)
}

/// Encode a backend restore token into the freedesktop
/// `org.freedesktop.impl.portal.ScreenCast` `restore_data` (`(suv)`) tuple.
fn restore_data_value(token: &str) -> Variant<'static> {
    let structure = StructureBuilder::new()
        .append_field(Variant::from(RESTORE_DATA_VENDOR.to_string()))
        .append_field(Variant::U32(RESTORE_DATA_VERSION))
        .append_field(Variant::Variant(Box::new(Variant::from(token.to_string()))))
        .build()
        .expect("non-empty restore_data structure");
    Variant::Structure(structure)
}

/// Extract an Atrium restore token from a `restore_data` (`(suv)`) variant.
/// Foreign vendors, unknown versions, or malformed payloads fail closed to
/// `None`.
fn parse_restore_data(value: &Variant<'_>) -> Option<String> {
    let value = match value {
        Variant::Variant(inner) => inner.as_ref(),
        other => other,
    };
    let Variant::Structure(structure) = value else {
        return None;
    };
    let [
        Variant::Str(vendor),
        Variant::U32(version),
        Variant::Variant(inner),
    ] = structure.fields()
    else {
        return None;
    };
    if vendor.as_str() != RESTORE_DATA_VENDOR || *version != RESTORE_DATA_VERSION {
        return None;
    }
    let Variant::Str(token) = inner.as_ref() else {
        return None;
    };
    (!token.is_empty()).then(|| token.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_data_encodes_as_suv_and_rejects_foreign_vendors() {
        let encoded = restore_data_value("0123456789abcdef0123456789abcdef");
        assert_eq!(encoded.value_signature().to_string(), "(suv)");
        assert_eq!(
            parse_restore_data(&encoded).as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );

        let foreign = Variant::Structure(
            StructureBuilder::new()
                .append_field(Variant::from("GNOME".to_string()))
                .append_field(Variant::U32(1))
                .append_field(Variant::Variant(Box::new(Variant::from("abc".to_string()))))
                .build()
                .unwrap(),
        );
        assert_eq!(parse_restore_data(&foreign), None);
    }

    #[test]
    fn a_slow_teardown_neither_holds_the_dispatcher_nor_races_a_duplicate_close() {
        use std::io::Read as _;
        use std::time::{Duration, Instant};

        let path = "/org/freedesktop/portal/desktop/session/1/slow";
        let sessions = Arc::new(Mutex::new(SessionRegistry::default()));
        let closing: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
        sessions
            .lock()
            .unwrap()
            .insert(path, "org.example.App", None)
            .unwrap();
        // A cast thread that, once told to stop, takes until the test
        // releases it: a teardown stuck on an unresponsive compositor.
        let (stop, mut stop_seen) = std::os::unix::net::UnixStream::pair().unwrap();
        let (release, released) = mpsc::channel::<()>();
        let cast = std::thread::spawn(move || {
            let mut byte = [0u8; 1];
            let _ = stop_seen.read(&mut byte);
            let _ = released.recv_timeout(Duration::from_secs(10));
        });
        assert!(
            sessions
                .lock()
                .unwrap()
                .mark_started(path, stop, cast)
                .is_ok()
        );

        let (done_tx, done_rx) = mpsc::channel::<(bool, String)>();
        let first = done_tx.clone();
        let dispatched = Instant::now();
        dispatch_close(
            &sessions,
            &closing,
            path.to_owned(),
            move |session, path| {
                let had_session = session.is_some();
                if let Some(session) = session {
                    session::stop_cast(session);
                }
                first.send((had_session, path.to_owned())).unwrap();
            },
        );
        assert!(
            dispatched.elapsed() < Duration::from_millis(500),
            "the dispatcher must not wait for the cast thread"
        );
        assert!(closing.lock().unwrap().contains(path));
        assert!(!sessions.lock().unwrap().contains(path));

        // A second close while the first teardown runs must not emit
        // `Closed` ahead of the cast actually stopping.
        let second = done_tx.clone();
        dispatch_close(
            &sessions,
            &closing,
            path.to_owned(),
            move |session, path| {
                second.send((session.is_some(), path.to_owned())).unwrap();
            },
        );
        assert!(done_rx.recv_timeout(Duration::from_millis(200)).is_err());

        release.send(()).unwrap();
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (true, path.to_owned())
        );
        assert!(done_rx.recv_timeout(Duration::from_millis(200)).is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        while closing.lock().unwrap().contains(path) {
            assert!(
                Instant::now() < deadline,
                "the teardown never cleared its mark"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // A late arrival after the teardown still finishes the object side.
        let late = done_tx.clone();
        dispatch_close(
            &sessions,
            &closing,
            path.to_owned(),
            move |session, path| {
                late.send((session.is_some(), path.to_owned())).unwrap();
            },
        );
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (false, path.to_owned())
        );
    }

    fn options(pairs: &[(&str, Variant<'static>)]) -> HashMap<String, Variant<'static>> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn select_options_default_to_monitor_with_hidden_cursor() {
        let parsed = parse_select_options(&HashMap::new());
        assert_eq!(parsed.source_types, SOURCE_TYPE_MONITOR);
        assert_eq!(parsed.cursor_mode, 1);
        assert_eq!(parsed.persist_mode, 0);
        assert_eq!(parsed.restore_token, None);
        assert!(validate_select(&parsed, 24).is_ok());
        assert!(validate_select(&parsed, 29).is_ok());
    }

    #[test]
    fn select_shape_rejects_protocol_independent_garbage() {
        // Undefined source-type bits are malformed on every protocol.
        let mut garbage = parse_select_options(&HashMap::new());
        garbage.source_types |= 1 << 9;
        assert!(validate_select_shape(&garbage).is_err());
        assert!(validate_select(&garbage, 29).is_err());
        // An undefined persist mode likewise.
        let mut persist = parse_select_options(&HashMap::new());
        persist.persist_mode = 3;
        assert!(validate_select_shape(&persist).is_err());
        assert!(validate_select(&persist, 29).is_err());
        // The shape check is protocol-free: a monitor-only mask passes it
        // even where the capability half would still reject other masks.
        let monitor_only = parse_select_options(&HashMap::new());
        assert!(validate_select_shape(&monitor_only).is_ok());
    }

    #[test]
    fn select_options_accept_monitor_and_window_mix() {
        // Clients such as OBS's unified screen capture offer every type they
        // can take; serving the supported subset is the contract.
        let parsed = parse_select_options(&options(&[("types", Variant::from(0b11u32))]));
        assert!(validate_select(&parsed, 24).is_ok());
        assert!(validate_select(&parsed, 29).is_ok());
    }

    #[test]
    fn embedded_cursor_mode_needs_protocol_29() {
        for unsupported in [0u32, 3, 4, 5] {
            let parsed =
                parse_select_options(&options(&[("cursor_mode", Variant::from(unsupported))]));
            assert!(validate_select(&parsed, 29).is_err());
        }
        let parsed = parse_select_options(&options(&[("cursor_mode", Variant::from(2u32))]));
        assert!(validate_select(&parsed, 28).is_err());
        assert!(validate_select(&parsed, 29).is_ok());
    }

    #[test]
    fn window_only_sources_need_protocol_29() {
        let window_only = parse_select_options(&options(&[("types", Variant::from(0b10u32))]));
        assert_eq!(window_only.source_types, 2);
        assert!(validate_select(&window_only, 28).is_err());
        assert!(validate_select(&window_only, 29).is_ok());
    }

    #[test]
    fn select_options_refuse_unknown_source_bits() {
        let unknown = parse_select_options(&options(&[("types", Variant::from(0b100u32))]));
        assert!(validate_select(&unknown, 29).is_err());
        let empty = parse_select_options(&options(&[("types", Variant::from(0u32))]));
        assert!(validate_select(&empty, 29).is_err());
    }

    #[test]
    fn restore_data_is_parsed_and_empty_tokens_ignored() {
        let parsed = parse_select_options(&options(&[(
            "restore_data",
            restore_data_value("0123456789abcdef0123456789abcdef"),
        )]));
        assert_eq!(
            parsed.restore_token.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        let parsed = parse_select_options(&options(&[("restore_data", restore_data_value(""))]));
        assert_eq!(parsed.restore_token, None);
        let parsed = parse_select_options(&options(&[("restore_data", Variant::from(7u32))]));
        assert_eq!(parsed.restore_token, None);
    }

    #[test]
    fn screencast_version_is_6() {
        assert_eq!(SCREENCAST_VERSION, 6);
    }

    #[test]
    fn persist_modes_are_parsed_and_unknown_values_refused() {
        for mode in 0_u32..=2 {
            let parsed = parse_select_options(&options(&[("persist_mode", Variant::from(mode))]));
            assert_eq!(parsed.persist_mode, mode);
            assert!(validate_select(&parsed, 29).is_ok());
        }
        let parsed = parse_select_options(&options(&[("persist_mode", Variant::from(3_u32))]));
        assert!(validate_select(&parsed, 29).is_err());
    }

    #[test]
    fn select_options_ignore_wrong_types() {
        let parsed = parse_select_options(&options(&[("types", Variant::from("monitor"))]));
        assert!(validate_select(&parsed, 29).is_ok());
    }

    #[test]
    fn streams_value_has_portal_shape() {
        let value = streams_value(42, 9001, SOURCE_TYPE_MONITOR, (0, 0), (1920, 1080));
        let Variant::Array(array) = &value else {
            panic!("streams must be an array");
        };
        assert_eq!(array.len(), 1);
        // Signature: a(ua{sv}) — the frontend's deserialize expects exactly
        // this shape, so pin it.
        assert_eq!(
            value.value_signature().to_string(),
            "a(ua{sv})",
            "streams signature"
        );
        let stream: &Variant<'_> = &array.get(0).expect("read").expect("one stream");
        let Variant::Structure(stream) = stream else {
            panic!("stream element must be a structure");
        };
        let Variant::Dict(properties) = &stream.fields()[1] else {
            panic!("stream properties must be a dict");
        };
        assert!(properties.iter().any(|(key, value)| {
            matches!(key, Variant::Str(key) if key.as_str() == "pipewire-serial")
                && matches!(value, Variant::Variant(value) if **value == Variant::U64(9001))
        }));
    }

    #[test]
    fn virtual_source_type_is_accepted_on_protocol_32() {
        let parsed =
            parse_select_options(&options(&[("types", Variant::from(SOURCE_TYPE_VIRTUAL))]));
        assert!(validate_select(&parsed, 32).is_ok());
        assert!(validate_select(&parsed, 29).is_err());
    }
}
