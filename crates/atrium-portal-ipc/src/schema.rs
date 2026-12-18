//! Portal-owned projection of Tessera IPC protocol version 46.
//!
//! Only compositor-owned portal resources belong here. The wire types are
//! implemented independently from the compositor's Rust model so an internal
//! Tessera refactor cannot become a Portal build dependency.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Newest protocol version this projection speaks. The handshake asks for
/// this version and accepts a downgrade to [`MIN_PROTOCOL_VERSION`] when the
/// compositor is older (version-gated features, such as dmabuf slot
/// streaming at 25, the protocol-29 additions — output enumeration,
/// per-output stream targets, the stream cursor mode, and the
/// `StreamGeometryChanged` event — the protocol-32 additions —
/// session-scoped virtual extend outputs, in-place stream renegotiation, and
/// `OutputInfo::kind` — and the protocol-46 additions — workspace enumeration,
/// workspace stream targets, and `PickConfirm.remember_label` — key off the
/// negotiated version).
/// Intermediate protocol versions without Portal-relevant additions are
/// deliberately not projected.
pub const PROTOCOL_VERSION: u32 = 46;
/// Oldest protocol version this projection can negotiate down to.
pub const MIN_PROTOCOL_VERSION: u32 = 24;
pub const LOCAL_PORTAL_SCOPE: &str = "atrium-portal";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionCapabilities {
    pub query: bool,
    pub control: bool,
    #[serde(default)]
    pub input: bool,
    pub session: bool,
    #[serde(default)]
    pub interaction_domain: bool,
}

impl ConnectionCapabilities {
    pub const QUERY: Self = Self {
        query: true,
        control: false,
        input: false,
        session: false,
        interaction_domain: false,
    };

    pub fn privileged(self) -> bool {
        self.control || self.input || self.session || self.interaction_domain
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LeaseRequest {
    pub ttl_ms: u64,
}

impl Default for LeaseRequest {
    fn default() -> Self {
        Self { ttl_ms: 900_000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGrant {
    pub id: u64,
    pub ttl_ms: u64,
    pub renewable: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    #[must_use]
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            origin: Point { x, y },
            size: Size { w, h },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorScheme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Contrast {
    #[default]
    Normal,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccentColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl AccentColor {
    #[must_use]
    pub fn normalized(self) -> (f64, f64, f64) {
        (
            f64::from(self.red) / 255.0,
            f64::from(self.green) / 255.0,
            f64::from(self.blue) / 255.0,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopPreferences {
    pub color_scheme: ColorScheme,
    pub accent_color: Option<AccentColor>,
    pub contrast: Contrast,
    pub reduced_motion: bool,
    pub font_name: String,
    pub monospace_font_name: String,
    pub text_scale: f64,
    pub icon_theme: String,
    pub cursor_theme: String,
    pub cursor_size: u32,
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            color_scheme: ColorScheme::System,
            accent_color: None,
            contrast: Contrast::Normal,
            reduced_motion: false,
            font_name: "Sans 10".into(),
            monospace_font_name: "Monospace 10".into(),
            text_scale: 1.0,
            icon_theme: "hicolor".into(),
            cursor_theme: "default".into(),
            cursor_size: 24,
        }
    }
}

/// Partial settings snapshot. Serde intentionally ignores the compositor's
/// touchpad, display, and idle fields because the Settings portal exposes
/// only desktop preferences.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsSnapshot {
    pub preferences: DesktopPreferences,
}

/// Placement and backing class of a compositor output (protocol 32,
/// ADR-0186). `external` is the wire default and is omitted, so a pre-32 peer
/// shape is unchanged; `virtual` is a session-scoped headless extend output a
/// caster streams (`VIRTUAL-*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Internal,
    #[default]
    External,
    Virtual,
}

impl OutputKind {
    /// Serde skip helper: `external` is the default and stays off the wire.
    pub(crate) fn is_external(&self) -> bool {
        matches!(self, Self::External)
    }

    /// Whether this output is a headless virtual extend output.
    #[must_use]
    pub fn is_virtual(self) -> bool {
        matches!(self, Self::Virtual)
    }
}

/// A physical display mode (protocol 32): the resolution and refresh a virtual
/// extend output runs at, or that a resize request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputMode {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
}

/// A logical-to-physical scale factor (protocol 32). A newtype, so it crosses
/// the wire as a bare number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Scale(pub f32);

impl Default for Scale {
    fn default() -> Self {
        Self(1.0)
    }
}

/// Specification for creating a session-scoped virtual extend output
/// (protocol 32, ADR-0186). `connector` is omitted to let the compositor
/// allocate the lowest unused `VIRTUAL-n`; `persistent` is omitted for the
/// session-scoped default a Portal session uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualOutputSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<String>,
    pub mode: OutputMode,
    #[serde(default)]
    pub scale: Scale,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_origin: Option<Point>,
    #[serde(default)]
    pub persistent: bool,
}

/// One compositor output as `EnumerateOutputs` reports it (protocol 29;
/// `kind` is protocol 32).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputInfo {
    pub connector: String,
    pub primary: bool,
    pub rect: Rect,
    /// Placement and backing class (protocol 32). Omitted when `external`, so
    /// a projection negotiating below 32 sees the shape it always has.
    #[serde(default, skip_serializing_if = "OutputKind::is_external")]
    pub kind: OutputKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StreamPixelFormat {
    Bgra8,
    Rgba8,
    Dmabuf { drm_format: u32, modifier: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StreamTarget {
    /// An output stream. `output` names the connector to stream (protocol
    /// 29); `None` streams the whole desktop and is the only shape protocol
    /// 28 and older speak, so it serializes as bare `{"type":"Output"}`.
    Output {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    Window {
        window: WindowId,
    },
    Workspace {
        workspace: WorkspaceId,
    },
}

impl Default for StreamTarget {
    fn default() -> Self {
        Self::Output { output: None }
    }
}

impl StreamTarget {
    /// True for the default whole-desktop output target: the wire default,
    /// omitted from `StreamOutputStart`. A connector-named output target is
    /// not the default and always crosses the wire.
    pub(crate) fn is_output(&self) -> bool {
        matches!(self, Self::Output { output: None })
    }
}

/// Cursor composition mode of a stream (protocol 29). `hidden` — the wire
/// and compositor default — never paints the cursor; `embedded` composites
/// it into the frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamCursorMode {
    #[default]
    Hidden,
    Embedded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutputId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WindowId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub id: WorkspaceId,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub tiled: bool,
    #[serde(default)]
    pub toplevels: Vec<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSnapshot {
    pub id: OutputId,
    pub connector: String,
    #[serde(default)]
    pub current: Option<WorkspaceId>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    #[serde(default)]
    pub outputs: Vec<OutputSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PickKind {
    Region,
    Pixel,
    Window,
    Output,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PickResult {
    Region {
        rect: Rect,
    },
    Pixel {
        point: Point,
        rgb: [u8; 3],
    },
    Window {
        id: WindowId,
    },
    Workspace {
        id: WorkspaceId,
    },
    /// The picked output. `connector` names it (protocol 29); older
    /// compositors report no connector, so a bare `{"type":"Output"}` still
    /// deserializes with `connector: None`.
    Output {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connector: Option<String>,
    },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ConfirmPickResult {
    Confirmed,
    ConfirmedAndRemember,
    Cancelled,
}

/// The outcome of a `Request::PickApp`, delivered as `Response::AppPicked`.
/// The compositor renders the chooser chrome; the backend only names the
/// candidates and reads back the confirmed desktop file id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AppPickResult {
    /// The confirmed application's desktop file id.
    App { id: String },
    /// The user dismissed the picker without confirming.
    Cancelled,
}

/// The compositor's `SetWallpaper` path rule
/// (`ActorResource::FilesystemPath { access: Read }::validate`), mirrored so
/// the client refuses a request the compositor would reject anyway: a
/// bounded absolute path in its one canonical lexical spelling. The bound is
/// 4_096 bytes, like the real check.
pub(crate) fn valid_wallpaper_path(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    if !path.is_absolute()
        || path.as_os_str().len() > 4_096
        || path.as_os_str().as_bytes().contains(&0)
    {
        return false;
    }
    if path.components().any(|component| {
        matches!(
            component,
            std::path::Component::CurDir | std::path::Component::ParentDir
        )
    }) {
        return false;
    }
    let normalized = path.components().collect::<PathBuf>();
    normalized.as_os_str().as_bytes() == path.as_os_str().as_bytes()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    SettingsChanged {
        revision: u64,
    },
    StreamFrame {
        stream_id: u64,
        sequence: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: StreamPixelFormat,
        damage: Vec<Rect>,
        dropped: u64,
        byte_len: u64,
        /// dmabuf slot index (protocol 25); no blob follows such frames.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<u32>,
    },
    StreamEnded {
        stream_id: u64,
        reason: String,
    },
    /// The stream's output geometry changed (protocol 29). After this
    /// event the compositor produces no further frames for the stream
    /// until the client restarts it (`StreamOutputStop` +
    /// `StreamOutputStart`).
    StreamGeometryChanged {
        stream_id: u64,
        width: u32,
        height: u32,
    },
    #[serde(skip)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum Request {
    Hello {
        version: u32,
        caps: ConnectionCapabilities,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<LeaseRequest>,
    },
    GetSettings,
    Subscribe,
    RenewLease {
        ttl_ms: u64,
    },
    /// List the compositor's outputs (protocol 29).
    EnumerateOutputs,
    CaptureOutput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<Rect>,
    },
    StreamOutputStart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_fps: Option<u32>,
        #[serde(default, skip_serializing_if = "StreamTarget::is_output")]
        target: StreamTarget,
        /// Opt in to a zero-copy dmabuf slot stream (protocol 25). A client
        /// that does not opt in never receives a dmabuf announcement.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dmabuf: Option<bool>,
        /// Cursor composition mode (protocol 29); absent asks for the
        /// compositor default (`hidden`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<StreamCursorMode>,
    },
    /// Release a dmabuf stream slot (protocol 25) after the PipeWire
    /// consumer returned the buffer bound to it.
    StreamBufferRelease {
        stream_id: u64,
        slot: u32,
    },
    StreamOutputStop {
        stream_id: u64,
    },
    /// Renegotiate a frozen or live stream in place after a target geometry
    /// change (protocol 32, ADR-0186). Rebuilds the backing dmabuf slot ring
    /// (when `dmabuf` is `Some(true)`) or SHM readback at the target's current
    /// dimensions while preserving `stream_id`, `sequence`, and `dropped`, and
    /// replies with [`Response::StreamOutputStarted`].
    StreamOutputRenegotiate {
        stream_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_fps: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dmabuf: Option<bool>,
    },
    /// Create a session-scoped virtual extend output (protocol 32, ADR-0186).
    /// A Portal session uses it to implement `ScreenCast` with a
    /// `SourceType::VIRTUAL` source. Omitted `spec.persistent` binds the output
    /// to this connection, so it is reclaimed if the session dies.
    CreateVirtualOutput {
        spec: VirtualOutputSpec,
    },
    /// Resize, rescale, or reposition a live virtual extend output
    /// (protocol 32, ADR-0186). A live stream targeting the connector freezes
    /// with [`Event::StreamGeometryChanged`] and renegotiates in place.
    ResizeVirtualOutput {
        connector: String,
        mode: OutputMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<Scale>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        logical_origin: Option<Point>,
    },
    /// Destroy a live virtual extend output (protocol 32, ADR-0186), ending
    /// any stream targeting it and relocating its windows to the primary
    /// physical output.
    DestroyVirtualOutput {
        connector: String,
    },
    GetWorkspaces,
    PickTarget {
        kind: PickKind,
    },
    PickConfirm {
        title: String,
        body: String,
        accept_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remember_label: Option<String>,
    },
    /// Ask the user to choose one application out of `choices` (desktop file
    /// ids) through compositor chrome (the AppChooser portal's compositor
    /// side, protocol 14). `subject` is a human-readable context line and
    /// `last_choice` pre-highlights the previously used application. It is
    /// fail-closed: `control`, a live lease, and an explicit `PickApp` scope
    /// operation.
    PickApp {
        choices: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_choice: Option<String>,
    },
    /// Run one compositor command. The `Command` projection carries the
    /// fire-and-forget actions the Notification portal needs; unlike the
    /// top-level ops it is not version-gated, because `Notify` predates this
    /// projection's floor.
    Do {
        cmd: Command,
    },
    /// Replace the desktop wallpaper with the image at `path` (the
    /// Wallpaper portal). The op predates this projection's version floor
    /// (the compositor has spoken it since protocol 17), so no version gate
    /// applies. The compositor decodes on its main loop and swaps live; the
    /// reply is an authoritative receipt, not a queue acknowledgment. It is
    /// fail-closed: `control`, a live lease, an explicit scope op, and a
    /// bounded absolute lexically-normalized path
    /// ([`valid_wallpaper_path`]).
    SetWallpaper {
        path: PathBuf,
    },
}

/// The compositor commands this projection admits.
///
/// Only the Portal-owned, fire-and-forget actions live here. Every command is
/// authorized by the compositor's scope (`control` plus the matching
/// operation), and the reply is a bare receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    /// Push one notification into the compositor's queue (the Notification
    /// portal). `external_id` is the portal's per-application id, stored on
    /// the entry so the compositor can match a withdrawal back to it.
    Notify {
        summary: String,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_id: Option<String>,
    },
    /// Dismiss a queued notification before its retention window expires.
    /// Addressed by the compositor's own entry id.
    DismissNotification { id: u64 },
}

/// Partial response projection. Unknown fields inside known responses are
/// intentionally ignored, while unknown response variants fail closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum Response {
    Hello {
        version: u32,
        caps: ConnectionCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<LeaseGrant>,
    },
    Settings {
        snapshot: SettingsSnapshot,
    },
    /// Reply to [`Request::EnumerateOutputs`] (protocol 29).
    Outputs {
        outputs: Vec<OutputInfo>,
    },
    /// Reply to [`Request::GetWorkspaces`].
    Workspaces {
        snapshot: WorkspaceSnapshot,
    },
    CaptureOutput {
        width: u32,
        height: u32,
        png_bytes: u64,
    },
    StreamOutputStarted {
        stream_id: u64,
        width: u32,
        height: u32,
        format: StreamPixelFormat,
        /// dmabuf slot count (protocol 25); the reply is followed by this
        /// many slot descriptors on the blob channel, in slot order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slots: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot_stride: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot_bytes: Option<u64>,
    },
    /// Reply to [`Request::StreamBufferRelease`] (protocol 25).
    StreamBufferReleased {
        stream_id: u64,
        slot: u32,
    },
    StreamOutputStopped {
        stream_id: u64,
    },
    /// Reply to [`Request::CreateVirtualOutput`] (protocol 32, ADR-0186).
    VirtualOutputCreated {
        output: OutputInfo,
    },
    /// Reply to [`Request::ResizeVirtualOutput`] (protocol 32, ADR-0186).
    VirtualOutputResized {
        output: OutputInfo,
    },
    /// Reply to [`Request::DestroyVirtualOutput`] (protocol 32, ADR-0186).
    VirtualOutputDestroyed {
        connector: String,
    },
    Picked {
        result: PickResult,
    },
    ConfirmPicked {
        result: ConfirmPickResult,
    },
    /// Reply to [`Request::PickApp`] (protocol 14).
    AppPicked {
        result: AppPickResult,
    },
    /// Reply to [`Request::SetWallpaper`]: the wallpaper was decoded and
    /// swapped (an authoritative main-loop receipt). Refusals arrive as
    /// `Error`.
    WallpaperSet {},
    /// Reply to [`Request::Do`]: the command was applied (an authoritative
    /// main-loop receipt). Refusals arrive as `Error`.
    Ok,
    LeaseRenewed {
        lease: LeaseGrant,
    },
    Subscribed,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_stream_frames_match_the_v24_wire_shape() {
        // DRM_FORMAT_XRGB8888 with DRM_FORMAT_MOD_LINEAR.
        let format = StreamPixelFormat::Dmabuf {
            drm_format: 0x3432_5258,
            modifier: 0,
        };
        assert_eq!(
            serde_json::to_value(format).unwrap(),
            serde_json::json!({
                "type": "Dmabuf",
                "drm_format": 875713112,
                "modifier": 0
            })
        );
        // A full StreamFrame event as the compositor emits it for a
        // single-plane dmabuf: the descriptor follows out of band and the
        // header carries the plane stride and the buffer's byte length.
        let event: Event = serde_json::from_value(serde_json::json!({
            "type": "StreamFrame",
            "stream_id": 3,
            "sequence": 41,
            "width": 1920,
            "height": 1080,
            "stride": 7680,
            "format": {
                "type": "Dmabuf",
                "drm_format": 875713112,
                "modifier": 72057594037927937_u64
            },
            "damage": [{ "origin": { "x": 0, "y": 0 }, "size": { "w": 1920, "h": 1080 } }],
            "dropped": 0,
            "byte_len": 8294400
        }))
        .unwrap();
        let Event::StreamFrame {
            stream_id,
            stride,
            format,
            byte_len,
            ..
        } = event
        else {
            panic!("dmabuf stream frame");
        };
        assert_eq!(stream_id, 3);
        assert_eq!(stride, 7680);
        assert_eq!(byte_len, 8294400);
        assert_eq!(
            format,
            StreamPixelFormat::Dmabuf {
                drm_format: 0x3432_5258,
                modifier: 0x0100_0000_0000_0001
            }
        );
    }

    #[test]
    fn hello_matches_the_v46_wire_shape() {
        // The literal 46 pins this fixture to the v46 shape; PROTOCOL_VERSION
        // must equal it.
        let request = Request::Hello {
            version: PROTOCOL_VERSION,
            caps: ConnectionCapabilities::QUERY,
            scope: None,
            lease: None,
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "type": "Hello",
                "version": 46,
                "caps": {
                    "query": true,
                    "control": false,
                    "input": false,
                    "session": false,
                    "interaction_domain": false
                },
                "scope": null
            })
        );
    }

    #[test]
    fn virtual_output_operations_match_the_real_wire_fixtures() {
        // The literals below were produced by serializing the compositor's own
        // schema types (tessera-protocol `Request`/`Response`) with serde_json.
        // An auto-allocated create omits `connector` and `logical_origin`.
        assert_eq!(
            serde_json::to_value(Request::CreateVirtualOutput {
                spec: VirtualOutputSpec {
                    connector: None,
                    mode: OutputMode {
                        width: 1920,
                        height: 1080,
                        refresh_mhz: 60_000,
                    },
                    scale: Scale::default(),
                    logical_origin: None,
                    persistent: false,
                },
            })
            .unwrap(),
            serde_json::json!({
                "type": "CreateVirtualOutput",
                "spec": {
                    "mode": { "width": 1920, "height": 1080, "refresh_mhz": 60000 },
                    "scale": 1.0,
                    "persistent": false
                }
            })
        );
        // A named, scaled, positioned create carries every field.
        let request: Request = serde_json::from_value(serde_json::json!({
            "type": "CreateVirtualOutput",
            "spec": {
                "connector": "VIRTUAL-1",
                "mode": { "width": 2560, "height": 1440, "refresh_mhz": 60000 },
                "scale": 2.0,
                "logical_origin": { "x": 1280, "y": 0 },
                "persistent": true
            }
        }))
        .unwrap();
        assert_eq!(
            request,
            Request::CreateVirtualOutput {
                spec: VirtualOutputSpec {
                    connector: Some("VIRTUAL-1".into()),
                    mode: OutputMode {
                        width: 2560,
                        height: 1440,
                        refresh_mhz: 60_000,
                    },
                    scale: Scale(2.0),
                    logical_origin: Some(Point { x: 1280, y: 0 }),
                    persistent: true,
                },
            }
        );

        // Resize omits `scale` and `logical_origin` when absent.
        assert_eq!(
            serde_json::to_value(Request::ResizeVirtualOutput {
                connector: "VIRTUAL-1".into(),
                mode: OutputMode {
                    width: 1280,
                    height: 720,
                    refresh_mhz: 59_940,
                },
                scale: None,
                logical_origin: None,
            })
            .unwrap(),
            serde_json::json!({
                "type": "ResizeVirtualOutput",
                "connector": "VIRTUAL-1",
                "mode": { "width": 1280, "height": 720, "refresh_mhz": 59940 }
            })
        );

        assert_eq!(
            serde_json::to_value(Request::DestroyVirtualOutput {
                connector: "VIRTUAL-1".into(),
            })
            .unwrap(),
            serde_json::json!({ "type": "DestroyVirtualOutput", "connector": "VIRTUAL-1" })
        );

        // Renegotiate omits the optional re-negotiation hints when absent.
        assert_eq!(
            serde_json::to_value(Request::StreamOutputRenegotiate {
                stream_id: 7,
                max_fps: None,
                dmabuf: None,
            })
            .unwrap(),
            serde_json::json!({ "type": "StreamOutputRenegotiate", "stream_id": 7 })
        );

        // A created reply carries the compositor's full output projection, and
        // an external output omits `kind`.
        let created: Response = serde_json::from_value(serde_json::json!({
            "type": "VirtualOutputCreated",
            "output": {
                "connector": "eDP-1",
                "primary": true,
                "rect": { "origin": { "x": 0, "y": 0 }, "size": { "w": 0, "h": 0 } },
                "geometry": {
                    "mode": { "width": 0, "height": 0, "refresh_mhz": 0 },
                    "scale": 1.0,
                    "transform": "Normal",
                    "logical_origin": { "x": 0, "y": 0 }
                },
                "available_modes": []
            }
        }))
        .unwrap();
        let Response::VirtualOutputCreated { output } = created else {
            panic!("VirtualOutputCreated");
        };
        assert_eq!(output.connector, "eDP-1");
        assert_eq!(output.kind, OutputKind::External);

        // An `Outputs` list marks a virtual extend output and leaves an
        // external one unmarked.
        let outputs: Response = serde_json::from_value(serde_json::json!({
            "type": "Outputs",
            "outputs": [{
                "connector": "VIRTUAL-1",
                "primary": false,
                "rect": { "origin": { "x": 0, "y": 0 }, "size": { "w": 0, "h": 0 } },
                "kind": "virtual"
            }]
        }))
        .unwrap();
        let Response::Outputs { outputs } = outputs else {
            panic!("Outputs");
        };
        assert_eq!(outputs[0].kind, OutputKind::Virtual);
        assert!(outputs[0].kind.is_virtual());

        assert_eq!(
            serde_json::to_value(Response::VirtualOutputDestroyed {
                connector: "VIRTUAL-1".into(),
            })
            .unwrap(),
            serde_json::json!({ "type": "VirtualOutputDestroyed", "connector": "VIRTUAL-1" })
        );
    }

    #[test]
    fn external_output_omits_kind_on_the_wire() {
        // A projection negotiating below 32 must see the shape it always has:
        // `kind` is absent for an external output and present for a virtual one.
        assert_eq!(
            serde_json::to_value(OutputInfo {
                connector: "eDP-1".into(),
                primary: true,
                rect: Rect::new(0, 0, 1920, 1080),
                kind: OutputKind::External,
            })
            .unwrap(),
            serde_json::json!({
                "connector": "eDP-1",
                "primary": true,
                "rect": { "origin": { "x": 0, "y": 0 }, "size": { "w": 1920, "h": 1080 } }
            })
        );
        assert_eq!(
            serde_json::to_value(OutputInfo {
                connector: "VIRTUAL-1".into(),
                primary: false,
                rect: Rect::new(1920, 0, 1920, 1080),
                kind: OutputKind::Virtual,
            })
            .unwrap(),
            serde_json::json!({
                "connector": "VIRTUAL-1",
                "primary": false,
                "rect": { "origin": { "x": 1920, "y": 0 }, "size": { "w": 1920, "h": 1080 } },
                "kind": "virtual"
            })
        );
    }

    #[test]
    fn wallpaper_operations_match_the_real_wire_fixtures() {
        // The literals below were produced by serializing the compositor's
        // own schema types (tessera-ipc `Request`/`Response`) with serde_json,
        // and deserialize against it in both directions.
        let request = Request::SetWallpaper {
            path: PathBuf::from("/run/user/1000/atrium-portal/wallpaper/current.png"),
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "type": "SetWallpaper",
                "path": "/run/user/1000/atrium-portal/wallpaper/current.png"
            })
        );
        let request: Request = serde_json::from_value(serde_json::json!({
            "type": "SetWallpaper",
            "path": "/run/user/1000/atrium-portal/wallpaper/current.png"
        }))
        .unwrap();
        assert_eq!(
            request,
            Request::SetWallpaper {
                path: PathBuf::from("/run/user/1000/atrium-portal/wallpaper/current.png"),
            }
        );

        assert_eq!(
            serde_json::to_value(Response::WallpaperSet {}).unwrap(),
            serde_json::json!({ "type": "WallpaperSet" })
        );
        let response: Response =
            serde_json::from_value(serde_json::json!({ "type": "WallpaperSet" })).unwrap();
        assert_eq!(response, Response::WallpaperSet {});
    }

    #[test]
    fn wallpaper_path_validation_matches_the_compositor_rule() {
        assert!(valid_wallpaper_path(Path::new(
            "/run/user/1000/atrium-portal/wallpaper/current.png"
        )));
        assert!(valid_wallpaper_path(Path::new("/a")));
        // Relative paths, dot components, redundant separators, trailing
        // slashes, and oversized paths are all refused.
        assert!(!valid_wallpaper_path(Path::new("wall.png")));
        assert!(!valid_wallpaper_path(Path::new("relative/wall.png")));
        assert!(!valid_wallpaper_path(Path::new("/run/../etc/wall.png")));
        assert!(!valid_wallpaper_path(Path::new("/run/./wall.png")));
        assert!(!valid_wallpaper_path(Path::new("/run//wall.png")));
        assert!(!valid_wallpaper_path(Path::new("/run/wall.png/")));
        let oversized = PathBuf::from(format!("/{}", "a".repeat(4_096)));
        assert!(!valid_wallpaper_path(&oversized));
        let at_bound = PathBuf::from(format!("/{}", "a".repeat(4_095)));
        assert!(valid_wallpaper_path(&at_bound));
    }

    #[test]
    fn portal_operations_match_v24_wire_fixtures() {
        let fixtures = [
            (
                Request::CaptureOutput { region: None },
                serde_json::json!({ "type": "CaptureOutput" }),
            ),
            (
                Request::CaptureOutput {
                    region: Some(Rect::new(1, 2, 3, 4)),
                },
                serde_json::json!({
                    "type": "CaptureOutput",
                    "region": {
                        "origin": { "x": 1, "y": 2 },
                        "size": { "w": 3, "h": 4 }
                    }
                }),
            ),
            (
                Request::PickTarget {
                    kind: PickKind::Pixel,
                },
                serde_json::json!({
                    "type": "PickTarget",
                    "kind": { "type": "Pixel" }
                }),
            ),
            (
                Request::PickConfirm {
                    title: "Capture".into(),
                    body: "Allow capture?".into(),
                    accept_label: None,
                    remember_label: None,
                },
                serde_json::json!({
                    "type": "PickConfirm",
                    "title": "Capture",
                    "body": "Allow capture?",
                    "accept_label": null
                }),
            ),
            (
                Request::PickApp {
                    choices: vec!["org.example.A.desktop".into()],
                    subject: Some("a text file".into()),
                    last_choice: None,
                },
                serde_json::json!({
                    "type": "PickApp",
                    "choices": ["org.example.A.desktop"],
                    "subject": "a text file"
                }),
            ),
            (
                Request::StreamOutputStart {
                    max_fps: Some(30),
                    target: StreamTarget::Output { output: None },
                    dmabuf: None,
                    cursor: None,
                },
                serde_json::json!({
                    "type": "StreamOutputStart",
                    "max_fps": 30
                }),
            ),
            (
                Request::StreamOutputStart {
                    max_fps: Some(60),
                    target: StreamTarget::Output { output: None },
                    dmabuf: Some(true),
                    cursor: None,
                },
                serde_json::json!({
                    "type": "StreamOutputStart",
                    "max_fps": 60,
                    "dmabuf": true
                }),
            ),
            (
                Request::StreamBufferRelease {
                    stream_id: 7,
                    slot: 2,
                },
                serde_json::json!({
                    "type": "StreamBufferRelease",
                    "stream_id": 7,
                    "slot": 2
                }),
            ),
            (
                Request::StreamOutputStop { stream_id: 7 },
                serde_json::json!({
                    "type": "StreamOutputStop",
                    "stream_id": 7
                }),
            ),
        ];
        for (request, fixture) in fixtures {
            assert_eq!(serde_json::to_value(request).unwrap(), fixture);
        }
    }

    #[test]
    fn v29_operations_match_their_wire_fixtures() {
        // EnumerateOutputs, both directions.
        assert_eq!(
            serde_json::to_value(Request::EnumerateOutputs).unwrap(),
            serde_json::json!({ "type": "EnumerateOutputs" })
        );
        let request: Request =
            serde_json::from_value(serde_json::json!({ "type": "EnumerateOutputs" })).unwrap();
        assert_eq!(request, Request::EnumerateOutputs);
        let outputs = Response::Outputs {
            outputs: vec![
                OutputInfo {
                    connector: "HDMI-A-1".into(),
                    primary: true,
                    rect: Rect::new(0, 0, 1920, 1080),
                    kind: OutputKind::External,
                },
                OutputInfo {
                    connector: "DP-1".into(),
                    primary: false,
                    rect: Rect::new(1920, 0, 2560, 1440),
                    kind: OutputKind::External,
                },
            ],
        };
        let fixture = serde_json::json!({
            "type": "Outputs",
            "outputs": [
                {
                    "connector": "HDMI-A-1",
                    "primary": true,
                    "rect": { "origin": { "x": 0, "y": 0 }, "size": { "w": 1920, "h": 1080 } }
                },
                {
                    "connector": "DP-1",
                    "primary": false,
                    "rect": { "origin": { "x": 1920, "y": 0 }, "size": { "w": 2560, "h": 1440 } }
                }
            ]
        });
        assert_eq!(serde_json::to_value(&outputs).unwrap(), fixture);
        let parsed: Response = serde_json::from_value(fixture).unwrap();
        assert_eq!(parsed, outputs);

        // StreamTarget: the legacy bare `{"type":"Output"}` (v≤28) and the
        // connector-carrying v29 shape, both directions.
        let legacy = serde_json::json!({ "type": "Output" });
        assert_eq!(
            serde_json::to_value(StreamTarget::Output { output: None }).unwrap(),
            legacy
        );
        let parsed: StreamTarget = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed, StreamTarget::Output { output: None });
        let addressed = serde_json::json!({ "type": "Output", "output": "HDMI-A-1" });
        assert_eq!(
            serde_json::to_value(StreamTarget::Output {
                output: Some("HDMI-A-1".into())
            })
            .unwrap(),
            addressed
        );
        let parsed: StreamTarget = serde_json::from_value(addressed).unwrap();
        assert_eq!(
            parsed,
            StreamTarget::Output {
                output: Some("HDMI-A-1".into())
            }
        );

        // StreamOutputStart with a cursor mode and a connector target.
        let request = Request::StreamOutputStart {
            max_fps: Some(60),
            target: StreamTarget::Output {
                output: Some("HDMI-A-1".into()),
            },
            dmabuf: Some(true),
            cursor: Some(StreamCursorMode::Embedded),
        };
        let fixture = serde_json::json!({
            "type": "StreamOutputStart",
            "max_fps": 60,
            "target": { "type": "Output", "output": "HDMI-A-1" },
            "dmabuf": true,
            "cursor": "embedded"
        });
        assert_eq!(serde_json::to_value(&request).unwrap(), fixture);
        let parsed: Request = serde_json::from_value(fixture).unwrap();
        assert_eq!(parsed, request);
        // The cursor modes are kebab-case on the wire; `hidden` is the
        // default and serializes inside the option only when asked for.
        assert_eq!(
            serde_json::to_value(StreamCursorMode::Hidden).unwrap(),
            serde_json::json!("hidden")
        );
        assert_eq!(
            serde_json::to_value(StreamCursorMode::Embedded).unwrap(),
            serde_json::json!("embedded")
        );

        // StreamGeometryChanged: after it the compositor sends no further
        // frames until the client restarts the stream.
        let event: Event = serde_json::from_value(serde_json::json!({
            "type": "StreamGeometryChanged",
            "stream_id": 3,
            "width": 2560,
            "height": 1440
        }))
        .unwrap();
        assert_eq!(
            event,
            Event::StreamGeometryChanged {
                stream_id: 3,
                width: 2560,
                height: 1440
            }
        );

        // PickTarget for an output, and the picked result with and without
        // a connector. The legacy bare `{"type":"Output"}` result (v≤28)
        // deserializes with `connector: None`.
        assert_eq!(
            serde_json::to_value(Request::PickTarget {
                kind: PickKind::Output
            })
            .unwrap(),
            serde_json::json!({
                "type": "PickTarget",
                "kind": { "type": "Output" }
            })
        );
        let legacy_result = serde_json::json!({ "type": "Output" });
        let parsed: PickResult = serde_json::from_value(legacy_result).unwrap();
        assert_eq!(parsed, PickResult::Output { connector: None });
        assert_eq!(
            serde_json::to_value(PickResult::Output { connector: None }).unwrap(),
            serde_json::json!({ "type": "Output" })
        );
        let addressed_result = serde_json::json!({ "type": "Output", "connector": "DP-1" });
        let parsed: PickResult = serde_json::from_value(addressed_result).unwrap();
        assert_eq!(
            parsed,
            PickResult::Output {
                connector: Some("DP-1".into())
            }
        );
        assert_eq!(
            serde_json::to_value(PickResult::Output {
                connector: Some("DP-1".into())
            })
            .unwrap(),
            serde_json::json!({ "type": "Output", "connector": "DP-1" })
        );
    }

    #[test]
    fn hello_response_ignores_non_portal_v24_fields() {
        let response: Response = serde_json::from_value(serde_json::json!({
            "type": "Hello",
            "version": 24,
            "caps": {
                "query": true,
                "control": true,
                "input": false,
                "session": false,
                "interaction_domain": false
            },
            "scope": { "name": "atrium-portal", "ops": ["CaptureOutput"] },
            "lease": { "id": 9, "ttl_ms": 900000, "renewable": true },
            "session": { "id": "ignored" },
            "agent": null
        }))
        .unwrap();
        let Response::Hello {
            version,
            caps,
            lease,
        } = response
        else {
            panic!("hello response");
        };
        assert_eq!(version, MIN_PROTOCOL_VERSION);
        assert!(caps.control);
        assert_eq!(lease.unwrap().id, 9);
    }

    #[test]
    fn real_settings_response_ignores_non_portal_fields() {
        let response: Response = serde_json::from_value(serde_json::json!({
            "type": "Settings",
            "snapshot": {
                "revision": 9,
                "touchpad": { "available": false, "config": {} },
                "display": { "configurable": false, "outputs": [], "error": null },
                "preferences": {
                    "color_scheme": "dark",
                    "accent_color": { "red": 1, "green": 2, "blue": 3 },
                    "contrast": "normal",
                    "reduced_motion": false,
                    "font_name": "Sans 10",
                    "monospace_font_name": "Monospace 10",
                    "text_scale": 1.0,
                    "icon_theme": "hicolor",
                    "cursor_theme": "default",
                    "cursor_size": 24
                },
                "idle": {}
            }
        }))
        .unwrap();
        let Response::Settings { snapshot } = response else {
            panic!("settings response");
        };
        assert_eq!(snapshot.preferences.color_scheme, ColorScheme::Dark);
    }
}
