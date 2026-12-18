//! The inward half of the bridge: the narrow, Portal-owned Tessera IPC client.
//!
//! The portal connects under the built-in owner-only `atrium-portal` scope
//! (`atrium_portal_ipc::LOCAL_PORTAL_SCOPE`) with `control` and a time-bounded
//! lease. This repository's wire projection admits only capture, stream, and
//! target-picking operations used by compositor-owned portal interfaces. The
//! wrapper keeps each connection alive across idle periods by renewing the
//! lease at half its TTL, and reconnects once on any failure so a compositor
//! restart or an expired lease self-heals on the next screenshot instead of
//! killing the D-Bus service.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atrium_portal_ipc::Client;

/// Lease TTL requested at handshake and renewal; matches the reference
/// client's default (`LeaseRequest::default`).
const LEASE_TTL_MS: u64 = 900_000;
/// Ordinary compositor RPCs must not retain a portal worker forever if a
/// local peer accepts the socket and then stops responding.
const RPC_TIMEOUT: Duration = Duration::from_secs(15);
/// Interactive compositor chrome is itself bounded at five minutes. Leave
/// a small transport margin so its typed cancellation/error can arrive.
const INTERACTION_TIMEOUT: Duration = Duration::from_secs(305);

/// The negotiated compositor protocol version, cached process-wide once
/// learned.
///
/// The version is advertised at every handshake, but a compositor's
/// capability set does not change over one login session, so D-Bus
/// property reads must not open a fresh socket per query: before this
/// cache, a wedged compositor could stall a zbus executor thread for the
/// full 15 s connect timeout on *every* `AvailableSourceTypes` read. Only
/// a successful negotiation writes the cache — an unreachable compositor
/// keeps returning [`atrium_portal_ipc::MIN_PROTOCOL_VERSION`] at the call
/// sites, which is the same conservative answer those callers already
/// degrade to. If the compositor is replaced mid-session by an older one,
/// the stale higher value only affects capability *advertising*; each
/// stream negotiates its own protocol at connect time and fails loudly.
static NEGOTIATED_PROTOCOL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// The compositor's protocol version: the cached negotiation when one has
/// succeeded, the conservative minimum otherwise. Never blocks: a
/// compositor that has not been reached yet is reported as the oldest
/// supported version, which advertises the smallest capability set.
///
/// The first successful capture/IPC operation fills the cache, so
/// property reads before any interaction stay conservative without ever
/// connecting.
pub(crate) fn cached_protocol_version() -> u32 {
    NEGOTIATED_PROTOCOL
        .get()
        .copied()
        .unwrap_or(atrium_portal_ipc::MIN_PROTOCOL_VERSION)
}

/// Record a successfully negotiated protocol version for
/// [`cached_protocol_version`].
pub(crate) fn remember_protocol_version(version: u32) {
    let _ = NEGOTIATED_PROTOCOL.set(version);
}

/// Open the one privileged runtime boundary used by capture and streaming.
/// Refuse a handshake that did not grant both scoped control and a renewable
/// lease instead of waiting for the first sensitive operation to fail.
pub(crate) fn connect_compositor(socket: &Path, timeout: Duration) -> io::Result<Client> {
    Client::connect_portal_scoped_with_timeout(socket, timeout)
}

/// A lazily connected, lease-renewing `CaptureOutput` client. One instance
/// lives on the capture worker thread; it is not `Sync` by design.
pub(crate) struct PortalCapture {
    socket: PathBuf,
    client: Option<Client>,
    renewed_at: Instant,
}

impl PortalCapture {
    pub(crate) fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            client: None,
            renewed_at: Instant::now(),
        }
    }

    fn connect(&self) -> io::Result<Client> {
        connect_compositor(&self.socket, RPC_TIMEOUT)
    }

    /// Hand out a live client, renewing an ageing lease or reconnecting an
    /// expired/broken one.
    fn client(&mut self) -> io::Result<&mut Client> {
        if let Some(client) = self.client.as_ref() {
            client.set_io_timeout(Some(RPC_TIMEOUT))?;
        }
        if let Some(client) = self.client.as_mut()
            && self.renewed_at.elapsed() >= Duration::from_millis(LEASE_TTL_MS / 2)
        {
            match client.renew_lease(LEASE_TTL_MS) {
                Ok(_) => self.renewed_at = Instant::now(),
                Err(error) => {
                    // An expired lease cannot be renewed; reconnecting is the
                    // recovery path. A vanished scope refuses the new
                    // handshake and surfaces here as a normal error.
                    log::info!("portal: lease renewal failed ({error}); reconnecting IPC");
                    self.client = None;
                }
            }
        }
        if self.client.is_none() {
            let connected = self.connect()?;
            self.renewed_at = Instant::now();
            return Ok(self.client.insert(connected));
        }
        match self.client.as_mut() {
            Some(client) => Ok(client),
            None => unreachable!("client is Some when is_none() was false"),
        }
    }

    /// Capture the focused output as PNG bytes. One automatic reconnect +
    /// retry hides transient failures (compositor restart, raced lease
    /// expiry); persistent failures surface as errors to the caller.
    pub(crate) fn capture_png(&mut self) -> io::Result<Vec<u8>> {
        match self.client()?.capture_output() {
            Ok((_, _, png)) => Ok(png),
            Err(first) => {
                log::info!("portal: capture failed ({first}); reconnecting IPC");
                self.client = None;
                let (_, _, png) = self.client()?.capture_output()?;
                Ok(png)
            }
        }
    }

    /// The protocol version negotiated with the compositor. Connects lazily
    /// like every other operation; callers treat a failure as the oldest
    /// supported version (conservative capability reporting). A successful
    /// read feeds the process-wide cache the D-Bus property getters use,
    /// so they never need to connect.
    pub(crate) fn protocol_version(&mut self) -> io::Result<u32> {
        let version = self.client()?.protocol_version();
        remember_protocol_version(version);
        Ok(version)
    }

    /// List the compositor's outputs (protocol 29), with the same
    /// reconnect + retry discipline as [`PortalCapture::capture_png`]. An
    /// older compositor's refusal of the op surfaces as an error, so
    /// callers must consult [`PortalCapture::protocol_version`] first.
    pub(crate) fn enumerate_outputs(&mut self) -> io::Result<Vec<atrium_portal_ipc::OutputInfo>> {
        match self.client()?.enumerate_outputs() {
            Ok(outputs) => Ok(outputs),
            Err(first) => {
                log::info!("portal: output enumeration failed ({first}); reconnecting IPC");
                self.client = None;
                self.client()?.enumerate_outputs()
            }
        }
    }

    /// Fetch the compositor's live workspace/output snapshot, with one
    /// reconnect + retry on transient failure.
    pub(crate) fn workspaces(&mut self) -> io::Result<atrium_portal_ipc::WorkspaceSnapshot> {
        match self.client()?.workspaces() {
            Ok(snapshot) => Ok(snapshot),
            Err(first) => {
                log::info!("portal: workspace query failed ({first}); reconnecting IPC");
                self.client = None;
                self.client()?.workspaces()
            }
        }
    }

    /// Capture a region of the focused output as PNG bytes (compositor
    /// logical pixels), with the same reconnect + retry discipline as
    /// [`PortalCapture::capture_png`].
    pub(crate) fn capture_region_png(
        &mut self,
        region: atrium_portal_ipc::Rect,
    ) -> io::Result<Vec<u8>> {
        match self.client()?.capture_output_region(Some(region)) {
            Ok((_, _, png)) => Ok(png),
            Err(first) => {
                log::info!("portal: region capture failed ({first}); reconnecting IPC");
                self.client = None;
                let (_, _, png) = self.client()?.capture_output_region(Some(region))?;
                Ok(png)
            }
        }
    }

    /// Run one interactive pick through compositor chrome. Blocks
    /// until the user confirms or cancels, so this can take far longer than
    /// any other call. No automatic retry: a reconnect would orphan the
    /// user-facing picker, and the compositor bounds the wait itself.
    pub(crate) fn pick(
        &mut self,
        kind: atrium_portal_ipc::PickKind,
    ) -> io::Result<atrium_portal_ipc::PickResult> {
        let client = self.client()?;
        client.set_io_timeout(Some(INTERACTION_TIMEOUT))?;
        client.pick_target(kind)
    }

    /// Ask the user a yes/no consent question through compositor chrome
    /// (portal consent dialogs). Same blocking, no-retry discipline as
    /// [`PortalCapture::pick`].
    pub(crate) fn pick_confirm(
        &mut self,
        title: String,
        body: String,
        accept_label: Option<String>,
    ) -> io::Result<atrium_portal_ipc::ConfirmPickResult> {
        self.pick_confirm_with_remember(title, body, accept_label, None)
    }

    /// Ask the user a yes/no consent question with an optional explicit
    /// "remember this choice" opt-in checkbox (protocol 46, ADR-0328).
    pub(crate) fn pick_confirm_with_remember(
        &mut self,
        title: String,
        body: String,
        accept_label: Option<String>,
        remember_label: Option<String>,
    ) -> io::Result<atrium_portal_ipc::ConfirmPickResult> {
        let client = self.client()?;
        client.set_io_timeout(Some(INTERACTION_TIMEOUT))?;
        client.pick_confirm_with_remember(title, body, accept_label, remember_label)
    }
}

/// Apply a staged wallpaper file through the compositor. The `SetWallpaper`
/// op predates the projection's version floor, so every negotiated protocol
/// speaks it; what the compositor's dispatch requires is what
/// [`connect_compositor`] already enforces at the handshake: scoped `control`
/// and a live renewable lease. Unlike capture, the connection is per call:
/// wallpaper changes are rare, so a fresh handshake (its lease dies with the
/// connection) beats carrying a renewing client on the worker. One reconnect
/// + retry hides transient failures, matching [`PortalCapture`]'s discipline.
pub(crate) fn set_wallpaper(socket: &Path, staged: &Path) -> io::Result<()> {
    let mut client = connect_compositor(socket, RPC_TIMEOUT)?;
    match client.set_wallpaper(staged) {
        Ok(()) => Ok(()),
        Err(first) => {
            log::info!("portal: wallpaper IPC failed ({first}); reconnecting IPC");
            connect_compositor(socket, RPC_TIMEOUT)?.set_wallpaper(staged)
        }
    }
}

/// The compositor's consent surface: a heading, an explanation, and one
/// affirmative label. The backends compose this from their interface's
/// arguments; the compositor owns the rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsentPrompt {
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) accept_label: Option<String>,
}

/// The compositor protocol that introduced user-consent confirmation
/// (`PickConfirm` → `ConfirmPicked`).
///
/// A compositor older than this cannot render the prompt at all, so an
/// interface that needs consent must answer a truthful failure rather than
/// send an op the peer cannot parse. The negotiated floor (24) is *not* this
/// value: it only says which ops the projection can speak, not which ones the
/// compositor implements.
pub(crate) const PICK_CONFIRM_PROTOCOL: u32 = 16;

/// The compositor protocol that introduced user-consent application picking
/// (`PickApp` → `AppPicked`).
pub(crate) const PICK_APP_PROTOCOL: u32 = 14;

/// The outcome of one compositor-rendered consent question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Consent {
    /// The user accepted.
    Granted,
    /// The user dismissed the prompt.
    Cancelled,
}

/// Ask one yes/no consent question through compositor chrome (ADR-0026).
///
/// `title` heads the dialog, `body` explains the request, and `accept_label`
/// overrides the affirmative button. The compositor owns the surface, the
/// interaction timeout, and the authorization; this helper owns only the
/// portal's mapping from that answer to a response code.
///
/// The connection is per call, like [`set_wallpaper`]: a consent question is
/// rare, and a fresh handshake means a compositor restart can never leave a
/// stale lease behind a prompt. No retry: reconnecting would orphan a prompt
/// the user may still be looking at, and the compositor bounds the wait
/// itself.
pub(crate) fn request_consent(
    socket: &Path,
    title: &str,
    body: &str,
    accept_label: Option<&str>,
) -> io::Result<Consent> {
    let mut client = connect_compositor(socket, RPC_TIMEOUT)?;
    // Gate on the version this handshake actually negotiated, not the cached
    // one: the cache is a property-read shortcut, and a prompt must reflect
    // the peer that is about to answer it.
    let negotiated = client.protocol_version();
    remember_protocol_version(negotiated);
    if negotiated < PICK_CONFIRM_PROTOCOL {
        return Err(io::Error::other(format!(
            "the compositor speaks protocol {negotiated}; consent prompts need \
             {PICK_CONFIRM_PROTOCOL} or newer"
        )));
    }
    client.set_io_timeout(Some(INTERACTION_TIMEOUT))?;
    match client.pick_confirm(
        title.to_owned(),
        body.to_owned(),
        accept_label.map(str::to_owned),
    )? {
        atrium_portal_ipc::ConfirmPickResult::Confirmed
        | atrium_portal_ipc::ConfirmPickResult::ConfirmedAndRemember => Ok(Consent::Granted),
        atrium_portal_ipc::ConfirmPickResult::Cancelled => Ok(Consent::Cancelled),
    }
}

/// Ask the user to choose one application through compositor chrome
/// (ADR-0026: the AppChooser portal's compositor side). `choices` are desktop
/// file ids; `subject` is a human-readable context line. Same
/// per-call connection and no-retry discipline as [`request_consent`].
/// Upper bound on candidate desktop ids offered to the compositor's `PickApp`
/// chrome.
pub(crate) const MAX_APP_CHOICE_CANDIDATES: usize = 64;

/// Validate a candidate desktop-id list before sending it to `PickApp`.
pub(crate) fn validate_app_choice_ids<S: AsRef<str>>(choices: &[S]) -> Result<(), String> {
    if choices.is_empty() || choices.len() > MAX_APP_CHOICE_CANDIDATES {
        return Err(format!(
            "app chooser needs 1..={MAX_APP_CHOICE_CANDIDATES} candidates"
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for choice in choices {
        let id = choice.as_ref();
        if id.is_empty() || id.contains('\0') {
            return Err("app ids must be non-empty and NUL-free".into());
        }
        if !seen.insert(id) {
            return Err(format!("duplicate app candidate {id:?}"));
        }
    }
    Ok(())
}

pub(crate) fn request_app_choice(
    socket: &Path,
    choices: Vec<String>,
    subject: Option<String>,
    last_choice: Option<String>,
) -> io::Result<atrium_portal_ipc::AppPickResult> {
    let mut client = connect_compositor(socket, RPC_TIMEOUT)?;
    let negotiated = client.protocol_version();
    remember_protocol_version(negotiated);
    if negotiated < PICK_APP_PROTOCOL {
        return Err(io::Error::other(format!(
            "the compositor speaks protocol {negotiated}; application picking needs \
             {PICK_APP_PROTOCOL} or newer"
        )));
    }
    client.set_io_timeout(Some(INTERACTION_TIMEOUT))?;
    client.pick_app(choices, subject, last_choice)
}

/// Push one notification into the compositor's queue (the Notification
/// portal, ADR-0026). The connection is per call like [`request_consent`]: a
/// notification is cheap and independent, and a fresh handshake means a
/// compositor restart can never leave a stale lease behind a delivery.
pub(crate) fn post_notification(
    socket: &Path,
    summary: &str,
    body: &str,
    app_id: Option<String>,
    external_id: Option<String>,
) -> io::Result<()> {
    let mut client = connect_compositor(socket, RPC_TIMEOUT)?;
    client.notify(summary.to_owned(), body.to_owned(), app_id, external_id)
}

/// Resolve the compositor socket from `$XDG_RUNTIME_DIR`, the same rule
/// [`crate::run`] applies at startup.
pub(crate) fn compositor_socket() -> io::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| PathBuf::from(dir).join("tessera.sock"))
        .ok_or_else(|| io::Error::other("$XDG_RUNTIME_DIR is unset; cannot locate tessera.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_portal_ipc::testing::{CaptureOutputPayload, Handler, Server};
    use std::sync::Arc;

    /// A compositor whose capture answers a fixed PNG, until the test flips
    /// it to failing (a wedged compositor's op error).
    struct FakeCompositor {
        fail: std::sync::atomic::AtomicBool,
    }

    impl Handler for FakeCompositor {
        fn capture_output(
            &self,
            _region: Option<atrium_portal_ipc::Rect>,
        ) -> Result<CaptureOutputPayload, String> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("simulated capture failure".into());
            }
            Ok(CaptureOutputPayload {
                width: 2,
                height: 2,
                png: vec![0x89, b'P', b'N', b'G'],
            })
        }

        fn pick_confirm(
            &self,
            _connection: u64,
            _title: String,
            _body: String,
            _accept_label: Option<String>,
        ) -> Result<atrium_portal_ipc::ConfirmPickResult, String> {
            Ok(atrium_portal_ipc::ConfirmPickResult::Confirmed)
        }

        fn pick_app(
            &self,
            _connection: u64,
            choices: Vec<String>,
            _subject: Option<String>,
            _last_choice: Option<String>,
        ) -> Result<atrium_portal_ipc::AppPickResult, String> {
            choices
                .first()
                .cloned()
                .map(|id| atrium_portal_ipc::AppPickResult::App { id })
                .ok_or_else(|| "no application offered".to_string())
        }
    }

    fn temp_socket(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tessera-ipc-tests-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("tessera.sock")
    }

    #[test]
    fn capture_reconnects_after_a_server_restart() {
        let socket = temp_socket("restart");
        let fake = Arc::new(FakeCompositor {
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let server = Server::start(&socket, Arc::clone(&fake)).expect("server starts");
        let mut capture = PortalCapture::new(socket.clone());

        // Baseline: the first capture connects and succeeds.
        capture.capture_png().expect("the first capture succeeds");

        // The compositor goes away entirely (restart). The next capture
        // fails — one reconnect attempt cannot reach a dead socket — but
        // the client keeps its failure isolated to this call.
        drop(server);
        assert!(
            capture.capture_png().is_err(),
            "a vanished compositor surfaces as an error"
        );

        // The compositor comes back on the same path; the next capture
        // transparently reconnects and succeeds again.
        let server = Server::start(&socket, Arc::clone(&fake)).expect("server restarts");
        capture
            .capture_png()
            .expect("the client reconnects after the compositor returns");
        drop(server);
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn capture_retries_once_through_an_op_failure() {
        let socket = temp_socket("retry");
        let fake = Arc::new(FakeCompositor {
            fail: std::sync::atomic::AtomicBool::new(true),
        });
        let _server = Server::start(&socket, Arc::clone(&fake)).expect("server starts");
        let mut capture = PortalCapture::new(socket.clone());

        // The op itself fails (a wedged compositor). The automatic
        // reconnect+retry runs, and because the failure is the handler's
        // and not the transport's, the retried op fails the same way —
        // the important property is that it surfaces as an Err, never a
        // hang or a panic.
        let error = capture
            .capture_png()
            .expect_err("a persistent op failure surfaces");
        assert!(
            error.to_string().contains("simulated capture failure"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn protocol_version_is_remembered_process_wide() {
        // The cache is process-global; this test only asserts the
        // documented contract rather than a fresh-cache transition, since
        // test ordering is not defined.
        let remembered = cached_protocol_version();
        assert!(
            remembered >= atrium_portal_ipc::MIN_PROTOCOL_VERSION,
            "the cached value is never below the floor"
        );
    }

    /// A compositor that predates `PickConfirm` must be refused a consent
    /// prompt rather than sent an op it cannot parse. This is the regression
    /// the prompt re-ownership would otherwise introduce for old peers: before
    /// ADR-0026 these interfaces worked through the (unbuilt) prompter binary.
    #[test]
    fn consent_degrades_on_a_compositor_without_pick_confirm() {
        let socket = temp_socket("gate-confirm");
        let fake = Arc::new(FakeCompositor {
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let _server = Server::start_capped(&socket, Arc::clone(&fake), 15)
            .expect("a protocol-15 server starts");
        let error = request_consent(&socket, "Share", "Allow?", Some("Share"))
            .expect_err("a protocol-15 compositor cannot render consent");
        assert!(
            error.to_string().contains("protocol 15"),
            "the error must name the shortfall: {error}"
        );
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    /// The same for `PickApp`: protocol 13 predates application picking.
    #[test]
    fn app_choice_degrades_on_a_compositor_without_pick_app() {
        let socket = temp_socket("gate-app");
        let fake = Arc::new(FakeCompositor {
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let _server = Server::start_capped(&socket, Arc::clone(&fake), 13)
            .expect("a protocol-13 server starts");
        let error = request_app_choice(&socket, vec!["a.desktop".to_owned()], None, None)
            .expect_err("a protocol-13 compositor cannot render an app picker");
        assert!(
            error.to_string().contains("protocol 13"),
            "the error must name the shortfall: {error}"
        );
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    /// At or above the introducing version the prompt is actually delivered.
    #[test]
    fn prompts_reach_a_compositor_that_supports_them() {
        let socket = temp_socket("gate-ok");
        let fake = Arc::new(FakeCompositor {
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let _server = Server::start_capped(&socket, Arc::clone(&fake), 16)
            .expect("a protocol-16 server starts");
        assert_eq!(
            request_consent(&socket, "Share", "Allow?", Some("Share")).unwrap(),
            Consent::Granted
        );
        assert_eq!(
            request_app_choice(&socket, vec!["a.desktop".to_owned()], None, None).unwrap(),
            atrium_portal_ipc::AppPickResult::App {
                id: "a.desktop".to_owned()
            }
        );
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }
}
