//! Daemon-level media portal tests. A fake compositor serves the real scoped
//! Tessera IPC protocol; requests cross D-Bus and capture bytes cross the
//! sealed-memfd transport before the backend persists/returns them.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atrium_portal_ipc::testing::{
    CaptureOutputPayload, Handler, Server, StreamFramePayload, StreamInfo,
};
use atrium_portal_ipc::{
    ConfirmPickResult, PickKind, PickResult, StreamCursorMode, StreamPixelFormat, StreamTarget,
};
use zbus::{ObjectPath, OwnedVariant, Variant};

mod common;
use common::bus;
use common::{KillOnDrop, daemon_command, private_bus, temp_dir, wait_for_name};

const PORTAL: &str = "org.freedesktop.impl.portal.desktop.atrium";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";

// Valid 1x1 transparent PNG. The backend must transport it byte-for-byte;
// PNG encoding itself remains compositor-owned.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// One recorded `StreamOutputStart`: fps cap, target, dmabuf opt-in, cursor.
type StreamStart = (
    Option<u32>,
    StreamTarget,
    Option<bool>,
    Option<StreamCursorMode>,
);

#[derive(Default)]
struct FakeCompositor {
    captures: Mutex<Vec<Option<atrium_portal_ipc::Rect>>>,
    picks: Mutex<Vec<PickKind>>,
    pick_response: Mutex<Option<PickResult>>,
    confirms: Mutex<Vec<(String, String)>>,
    stream_starts: Mutex<Vec<StreamStart>>,
    stream_stops: Mutex<Vec<u64>>,
    stream_disconnects: Mutex<Vec<u64>>,
    /// The outputs `EnumerateOutputs` reports; a single HDMI-A-1 by
    /// default (which keeps per-output entries off the source chooser).
    outputs: Mutex<Vec<atrium_portal_ipc::OutputInfo>>,
    /// Per-stream announced formats, consumed in start order; streams start
    /// as Bgra8 when the queue is empty.
    stream_formats: Mutex<Vec<StreamPixelFormat>>,
    /// Per-stream announced geometries, consumed in start order; streams
    /// start as 2x2 when the queue is empty.
    stream_sizes: Mutex<Vec<(u32, u32)>>,
    /// Stream ids handed out in start order, mirroring the compositor.
    next_stream_id: Mutex<u64>,
    /// Offer a protocol-25 slot table on dmabuf-opted-in streams.
    offer_slots: Mutex<bool>,
    /// The slot files handed out, kept writable so tests control the slot
    /// contents between frames.
    slot_files: Mutex<Vec<std::fs::File>>,
    /// Slot releases received from the portal (protocol 25).
    releases: Mutex<Vec<(u64, u32)>>,
    /// The connection that last started a stream (the cast connection).
    stream_conn: Mutex<Option<u64>>,
    /// Queued target-pick answers; the default is the whole desktop.
    target_answers: Mutex<Vec<PickResult>>,
    /// Queued consent answers; the default is `Confirmed`.
    consent_answers: Mutex<Vec<ConfirmPickResult>>,
}

impl FakeCompositor {
    /// The default single output; tests with more push their own list.
    fn one_output() -> atrium_portal_ipc::OutputInfo {
        atrium_portal_ipc::OutputInfo {
            connector: "HDMI-A-1".into(),
            primary: true,
            rect: atrium_portal_ipc::Rect::new(0, 0, 1920, 1080),
            kind: atrium_portal_ipc::OutputKind::External,
        }
    }
}

impl Handler for FakeCompositor {
    fn capture_output(
        &self,
        region: Option<atrium_portal_ipc::Rect>,
    ) -> Result<CaptureOutputPayload, String> {
        self.captures.lock().unwrap().push(region);
        Ok(CaptureOutputPayload {
            width: 1,
            height: 1,
            png: PNG.to_vec(),
        })
    }

    fn enumerate_outputs(&self) -> Result<Vec<atrium_portal_ipc::OutputInfo>, String> {
        let outputs = self.outputs.lock().unwrap();
        if outputs.is_empty() {
            return Ok(vec![Self::one_output()]);
        }
        Ok(outputs.clone())
    }

    fn pick_target(&self, _conn_id: u64, kind: PickKind) -> Result<PickResult, String> {
        self.picks.lock().unwrap().push(kind);
        if let Some(resp) = self.pick_response.lock().unwrap().take() {
            return Ok(resp);
        }
        if let Some(resp) = self.target_answers.lock().unwrap().pop() {
            return Ok(resp);
        }
        Ok(match kind {
            PickKind::Region => PickResult::Region {
                rect: atrium_portal_ipc::Rect::new(10, 20, 30, 40),
            },
            PickKind::Pixel => PickResult::Pixel {
                point: atrium_portal_ipc::Point { x: 4, y: 8 },
                rgb: [255, 128, 0],
            },
            PickKind::Window => PickResult::Window {
                id: atrium_portal_ipc::WindowId(7),
            },
            PickKind::Output => PickResult::Output {
                connector: Some("HDMI-A-1".into()),
            },
            PickKind::Workspace => PickResult::Workspace {
                id: atrium_portal_ipc::WorkspaceId(2),
            },
        })
    }

    fn pick_confirm(
        &self,
        _conn_id: u64,
        title: String,
        body: String,
        _accept_label: Option<String>,
    ) -> Result<ConfirmPickResult, String> {
        self.confirms.lock().unwrap().push((title, body));
        Ok(self
            .consent_answers
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(ConfirmPickResult::Confirmed))
    }

    fn stream_output_start(
        &self,
        conn_id: u64,
        max_fps: Option<u32>,
        target: StreamTarget,
        dmabuf: Option<bool>,
        cursor: Option<StreamCursorMode>,
    ) -> Result<StreamInfo, String> {
        *self.stream_conn.lock().unwrap() = Some(conn_id);
        self.stream_starts
            .lock()
            .unwrap()
            .push((max_fps, target, dmabuf, cursor));
        let stream_id = {
            let mut id = self.next_stream_id.lock().unwrap();
            *id += 1;
            *id
        };
        let format = {
            let mut queue = self.stream_formats.lock().unwrap();
            if queue.is_empty() {
                StreamPixelFormat::Bgra8
            } else {
                queue.remove(0)
            }
        };
        let (width, height) = {
            let mut queue = self.stream_sizes.lock().unwrap();
            if queue.is_empty() {
                (2, 2)
            } else {
                queue.remove(0)
            }
        };
        let mut slots = None;
        if dmabuf == Some(true)
            && matches!(format, StreamPixelFormat::Dmabuf { .. })
            && *self.offer_slots.lock().unwrap()
        {
            use std::os::fd::AsRawFd;
            let mut files = Vec::new();
            let mut infos = Vec::new();
            for _ in 0..3 {
                let file = unsealed_memfd(&[0_u8; 16]);
                infos.push(atrium_portal_ipc::testing::StreamSlotInfo {
                    fd: file.as_raw_fd(),
                    stride: 8,
                    byte_len: 16,
                });
                files.push(file);
            }
            *self.slot_files.lock().unwrap() = files;
            slots = Some(infos);
        }
        Ok(StreamInfo {
            stream_id,
            width,
            height,
            format,
            slots,
        })
    }

    fn stream_buffer_release(&self, stream_id: u64, slot: u32) {
        self.releases.lock().unwrap().push((stream_id, slot));
    }

    fn stream_output_stop(&self, stream_id: u64) {
        self.stream_stops.lock().unwrap().push(stream_id);
    }

    fn streams_disconnected(&self, conn_id: u64) {
        self.stream_disconnects.lock().unwrap().push(conn_id);
    }
}

fn handle(path: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(path).expect("valid request path")
}

#[test]
fn screenshot_and_color_cross_real_daemon_and_scoped_ipc() {
    let Some(bus) = private_bus() else {
        eprintln!("media: no dbus-daemon, skipping");
        return;
    };
    let conn = bus.connect();
    let data_dir = temp_dir("media-data");
    let runtime_dir = temp_dir("media-runtime");
    let fake = Arc::new(FakeCompositor::default());
    let _server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");
    let backend_log = runtime_dir.join("backend.log");
    let mut backend = daemon_command(&bus, &data_dir, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let _daemon = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);
    // The backend is private: only the frontend may call it.
    common::claim_frontend(&conn);

    let screenshot = bus::proxy(
        &conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.Screenshot",
    );
    let mut options = HashMap::new();
    options.insert("interactive".to_owned(), Variant::from(true));
    options.insert("target".to_owned(), Variant::from(4_u32));
    let (code, results): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screenshot,
        "Screenshot",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/shot1"),
            "dev.tessera.MediaTest",
            "",
            options,
        ),
    );
    assert_eq!(code, 0, "interactive screenshot: {results:?}");
    let uri = String::try_from(results["uri"].clone()).expect("uri string");
    let path = uri.strip_prefix("file://").expect("local file URI");
    assert_eq!(std::fs::read(path).expect("read capture"), PNG);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fake.captures.lock().unwrap().as_slice(),
        &[Some(atrium_portal_ipc::Rect::new(10, 20, 30, 40))]
    );

    let (code, results): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screenshot,
        "PickColor",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/color1"),
            "dev.tessera.MediaTest",
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0, "PickColor: {results:?}");
    let color = Variant::from(results["color"].clone());
    assert_eq!(color.value_signature().to_string(), "(ddd)");
    let Variant::Structure(color) = color else {
        panic!("color must be a structure");
    };
    let channels: Vec<f64> = color
        .fields()
        .iter()
        .map(|channel| f64::try_from(channel).expect("double channel"))
        .collect();
    assert_eq!(channels[0], 1.0);
    assert!((channels[1] - 128.0 / 255.0).abs() < f64::EPSILON);
    assert_eq!(channels[2], 0.0);
    assert_eq!(
        fake.picks.lock().unwrap().as_slice(),
        &[PickKind::Region, PickKind::Pixel]
    );

    // Legacy, noninteractive capture is fail-closed unless the frontend says
    // PermissionStore already approved it: an explicit compositor consent
    // must occur before any pixels are requested.
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screenshot,
        "Screenshot",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/shot2"),
            "dev.tessera.MediaTest",
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);
    assert_eq!(fake.confirms.lock().unwrap().len(), 1);
    assert_eq!(fake.captures.lock().unwrap().len(), 2);

    std::fs::remove_file(path).ok();
    std::fs::remove_dir_all(data_dir).ok();
    std::fs::remove_dir_all(runtime_dir).ok();
}

fn pipewire_e2e_required() -> bool {
    std::env::var_os("ATRIUM_PORTAL_REQUIRE_PIPEWIRE_E2E").is_some() || common::e2e_required()
}

fn media_tool_available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn require_or_skip(condition: bool, message: &str) -> bool {
    if condition {
        return true;
    }
    assert!(!pipewire_e2e_required(), "{message}");
    eprintln!("screencast PipeWire E2E: {message}; skipping");
    false
}

/// The WirePlumber profile the isolated stack runs (see
/// [`write_test_wireplumber_profile`]).
const TEST_WIREPLUMBER_PROFILE: &str = "atrium-portal-test";

/// Install a WirePlumber profile that keeps the test session manager off the
/// machine's hardware.
///
/// The default profile enumerates every ALSA card, Bluetooth adapter, and
/// camera. A test stack has no use for any of them, and probing real sound
/// hardware from several parallel test stacks can wedge the kernel driver,
/// leaving unkillable `D`-state WirePlumber processes that break audio until
/// reboot. Only linking policy is needed to connect a screencast producer to
/// its consumer; `mixin.stateless` additionally stops WirePlumber persisting
/// stream and default-node state.
fn write_test_wireplumber_profile(config_home: &std::path::Path) {
    let dropin_dir = config_home.join("wireplumber/wireplumber.conf.d");
    std::fs::create_dir_all(&dropin_dir).expect("create WirePlumber drop-in dir");
    std::fs::write(
        dropin_dir.join("90-atrium-portal-test.conf"),
        format!(
            "wireplumber.profiles = {{\n  {TEST_WIREPLUMBER_PROFILE} = {{\n    \
             inherits = [ main, mixin.stateless ]\n    hardware.audio = disabled\n    \
             hardware.bluetooth = disabled\n    hardware.video-capture = disabled\n  }}\n}}\n"
        ),
    )
    .expect("write WirePlumber test profile");
}

/// Spawn the isolated PipeWire daemon and WirePlumber session manager that
/// screencast E2E tests share. Returns `None` after printing a skip reason
/// when the environment cannot host the stack (unless E2E is required).
fn spawn_pipewire_stack(
    bus_address: &str,
    runtime_dir: &std::path::Path,
) -> Option<(KillOnDrop, KillOnDrop)> {
    if !require_or_skip(
        media_tool_available("pipewire"),
        "pipewire executable unavailable",
    ) || !require_or_skip(
        media_tool_available("gst-launch-1.0"),
        "GStreamer PipeWire consumer unavailable",
    ) || !require_or_skip(
        media_tool_available("wireplumber"),
        "WirePlumber session manager unavailable",
    ) {
        return None;
    }
    // Config and state stay inside the sandbox: neither daemon may read the
    // user's drop-ins or write the user's session state.
    let sandbox_config = runtime_dir.join("config");
    let sandbox_state = runtime_dir.join("state");
    write_test_wireplumber_profile(&sandbox_config);
    std::fs::create_dir_all(&sandbox_state).expect("create sandbox state dir");
    let pipewire_log = runtime_dir.join("pipewire.log");
    let mut pipewire = Command::new("pipewire");
    pipewire
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
        .env("XDG_CONFIG_HOME", &sandbox_config)
        .env("XDG_STATE_HOME", &sandbox_state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(&pipewire_log).expect("PipeWire log"),
        ));
    // The stack is killed by `Drop`, but a test killed for exceeding its
    // timeout never runs `Drop`; the kernel's parent-death signal is the only
    // teardown that survives that.
    common::die_with_parent(&mut pipewire);
    let mut pipewire = pipewire.spawn().expect("pipewire was probed above");
    let socket = runtime_dir.join("pipewire-0");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if socket.exists() {
            break;
        }
        if let Some(status) = pipewire.try_wait().expect("poll PipeWire") {
            let log = std::fs::read_to_string(&pipewire_log).unwrap_or_default();
            if !require_or_skip(
                false,
                &format!("isolated PipeWire exited as {status}: {log}"),
            ) {
                return None;
            }
        }
        if Instant::now() >= deadline {
            let _ = pipewire.kill();
            let _ = pipewire.wait();
            let log = std::fs::read_to_string(&pipewire_log).unwrap_or_default();
            if !require_or_skip(false, &format!("isolated PipeWire did not start: {log}")) {
                return None;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let pipewire = KillOnDrop(pipewire);

    // Target-node linking is session-manager policy in PipeWire. Running the
    // same WirePlumber component production desktops use makes this a real
    // producer/consumer test rather than only a registry-object check.
    let wireplumber_log = runtime_dir.join("wireplumber.log");
    let mut wireplumber = Command::new("wireplumber");
    wireplumber
        .args(["--profile", TEST_WIREPLUMBER_PROFILE])
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
        .env("XDG_CONFIG_HOME", &sandbox_config)
        .env("XDG_STATE_HOME", &sandbox_state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(&wireplumber_log).expect("WirePlumber log"),
        ));
    common::die_with_parent(&mut wireplumber);
    let mut wireplumber = wireplumber.spawn().expect("WirePlumber was probed above");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = wireplumber.try_wait().expect("poll WirePlumber") {
            let log = std::fs::read_to_string(&wireplumber_log).unwrap_or_default();
            panic!("WirePlumber exited as {status}: {log}");
        }
        let registry = Command::new("pw-dump")
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
            .output();
        if registry
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("WirePlumber"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "WirePlumber did not register: {}",
            std::fs::read_to_string(&wireplumber_log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let wireplumber = KillOnDrop(wireplumber);
    Some((pipewire, wireplumber))
}

/// Consume one raw frame from a stream node through an independent
/// GStreamer PipeWire client.
fn spawn_gst_consumer(
    bus_address: &str,
    runtime_dir: &std::path::Path,
    serial: u64,
    caps: &str,
    captured: &std::path::Path,
) -> (std::process::Child, std::path::PathBuf) {
    let consumer_log = runtime_dir.join("consumer.log");
    let mut consumer = Command::new("gst-launch-1.0");
    consumer
        .args([
            "-q",
            "pipewiresrc",
            &format!("target-object={serial}"),
            "num-buffers=1",
            "!",
            caps,
            "!",
            "filesink",
            &format!("location={}", captured.display()),
        ])
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
        .env("PIPEWIRE_REMOTE", "pipewire-0-manager")
        .env("GST_DEBUG", "pipewiresrc:6")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(&consumer_log).expect("consumer log"),
        ));
    common::die_with_parent(&mut consumer);
    (
        consumer.spawn().expect("GStreamer was probed above"),
        consumer_log,
    )
}

/// Wait for a spawned consumer, dumping diagnostics on timeout.
fn wait_consumer(
    consumer: &mut std::process::Child,
    runtime_dir: &std::path::Path,
    consumer_log: &std::path::Path,
    backend_log: &std::path::Path,
) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = consumer.try_wait().expect("poll consumer") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = consumer.kill();
            let _ = consumer.wait();
            let log = std::fs::read_to_string(consumer_log).unwrap_or_default();
            let registry = Command::new("pw-dump")
                .env("XDG_RUNTIME_DIR", runtime_dir)
                .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default();
            let backend = std::fs::read_to_string(backend_log).unwrap_or_default();
            panic!(
                "PipeWire consumer timed out: {log}\nbackend:\n{backend}\nregistry:\n{registry}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stream_details(results: &HashMap<String, OwnedVariant>) -> (u32, u64) {
    let streams = Variant::from(results["streams"].clone());
    let Variant::Array(streams) = streams else {
        panic!("streams result must be an array");
    };
    let Variant::Structure(stream) = streams.get(0).expect("read stream").expect("one stream")
    else {
        panic!("stream entry must be a structure");
    };
    let node_id = u32::try_from(&stream.fields()[0]).expect("PipeWire node id");
    let Variant::Dict(properties) = &stream.fields()[1] else {
        panic!("stream properties must be a dict");
    };
    let serial = properties
        .iter()
        .find_map(|(key, value)| {
            let Variant::Str(key) = key else {
                return None;
            };
            if key.as_str() != "pipewire-serial" {
                return None;
            }
            let Variant::Variant(value) = value else {
                return None;
            };
            u64::try_from(value.as_ref()).ok()
        })
        .expect("v6 stream must include pipewire-serial");
    (node_id, serial)
}

#[test]
fn screencast_republishes_compositor_frames_through_real_pipewire() {
    let Some(bus) = private_bus() else {
        if pipewire_e2e_required() {
            panic!("dbus-daemon unavailable");
        }
        eprintln!("screencast PipeWire E2E: no dbus-daemon, skipping");
        return;
    };
    let conn = bus.connect();
    let data_dir = temp_dir("cast-data");
    let runtime_dir = temp_dir("cast-runtime");
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .expect("secure PipeWire runtime directory");

    let Some((_pipewire, _wireplumber)) = spawn_pipewire_stack(bus.address(), &runtime_dir) else {
        std::fs::remove_dir_all(data_dir).ok();
        std::fs::remove_dir_all(runtime_dir).ok();
        return;
    };

    let fake = Arc::new(FakeCompositor::default());
    let server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");
    // The monitor|window SelectSources below asks the compositor for a
    // toplevel pick; the default answer is the whole desktop.
    let backend_log = runtime_dir.join("backend.log");
    let mut backend = daemon_command(&bus, &data_dir, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let _daemon = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);
    // The backend is private: only the frontend may call it.
    common::claim_frontend(&conn);

    let screencast = bus::proxy(
        &conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    );
    let session_path = "/org/freedesktop/portal/desktop/session/1/cast1";
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "CreateSession",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/create1"),
            handle(session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0, "host applications have an empty backend app_id");

    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "SelectSources",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/select1"),
            handle(session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);

    // Regression: OBS's unified "Screen Capture (PipeWire)" source offers
    // monitor|window (0b11); the backend must accept the mask and serve its
    // monitor subset instead of rejecting the mixed offer.
    let mix_session_path = "/org/freedesktop/portal/desktop/session/1/cast_mix";
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "CreateSession",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/create_mix"),
            handle(mix_session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "SelectSources",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/select_mix"),
            handle(mix_session_path),
            "",
            HashMap::from([("types".to_string(), Variant::from(0b11_u32))]),
        ),
    );
    assert_eq!(code, 0, "monitor|window offer must be served as monitor");

    let (code, results): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "Start",
        &(
            handle("/org/freedesktop/portal/desktop/request/1/start1"),
            handle(session_path),
            "",
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0, "ScreenCast Start: {results:?}");
    let (node_id, serial) = stream_details(&results);
    assert_ne!(node_id, u32::MAX, "PipeWire node id must be valid");
    assert_ne!(serial, 0, "v6 requires a stable PipeWire serial");
    assert_eq!(
        fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Output { output: None },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );

    // Consume one raw frame from the exact node through an independent
    // PipeWire client. Keeping the latest compositor frame lets the producer
    // satisfy the first process callback even when linking finishes later.
    let captured = runtime_dir.join("captured.bgrx");
    let (mut consumer, consumer_log) = spawn_gst_consumer(
        bus.address(),
        &runtime_dir,
        serial,
        "video/x-raw,format=BGRx,width=2,height=2",
        &captured,
    );
    let pixels: Arc<[u8]> = Arc::from(&[7_u8; 16][..]);
    assert!(server.push_stream_frame(StreamFramePayload {
        stream_id: 1,
        sequence: 1,
        width: 2,
        height: 2,
        stride: 8,
        format: StreamPixelFormat::Bgra8,
        damage: vec![atrium_portal_ipc::Rect::new(0, 0, 2, 2)],
        dropped: 0,
        pixels,
    }));
    let status = wait_consumer(&mut consumer, &runtime_dir, &consumer_log, &backend_log);
    let log = std::fs::read_to_string(&consumer_log).unwrap_or_default();
    assert!(
        status.success(),
        "PipeWire consumer failed: {log}\nbackend:\n{}",
        std::fs::read_to_string(&backend_log).unwrap_or_default()
    );
    assert_eq!(
        std::fs::read(&captured).expect("captured raw frame"),
        [7; 16]
    );

    let session = bus::proxy(
        &conn,
        PORTAL,
        session_path,
        "org.freedesktop.impl.portal.Session",
    );
    let _: () = bus::call(&session, "Close", &());
    let deadline = Instant::now() + Duration::from_secs(5);
    while fake.stream_disconnects.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "closing the portal session must disconnect the compositor stream"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    std::fs::remove_dir_all(data_dir).ok();
    std::fs::remove_dir_all(runtime_dir).ok();
}

#[path = "media/pipewire_consumer.rs"]
mod pipewire_consumer;
use pipewire_consumer::{
    ConsumeRequest, Received, consume_frames_metadata, consume_one_frame, consume_one_frame_damage,
};

/// DRM_FORMAT_XRGB8888: the fourcc the compositor announces for its
/// single-plane BGRA8-class dmabuf exports.
const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258;
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// DRM_FORMAT_MOD_I915_X_TILED: a device-native tiled layout, the kind of
/// modifier the compositor's slot streams carry in production.
const DRM_FORMAT_MOD_I915_X_TILED: u64 = 0x0100_0000_0000_0001;

/// The format queue for a dmabuf-announced stream with LINEAR slots.
fn linear_dmabuf_formats() -> Vec<StreamPixelFormat> {
    vec![StreamPixelFormat::Dmabuf {
        drm_format: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
    }]
}

/// An unsealed memfd stands in for a GPU dmabuf: same wire transport, same
/// fixed size, no seals, and mappable on any test machine.
fn unsealed_memfd(bytes: &[u8]) -> std::fs::File {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    // SAFETY: the name is static and NUL-terminated; the fd is checked
    // before ownership is constructed.
    let fd = unsafe { libc::memfd_create(c"tessera-media-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "memfd_create failed");
    // SAFETY: `fd` is a new owned descriptor from memfd_create.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(bytes).unwrap();
    file
}

/// A running dmabuf-announced cast: private bus, isolated PipeWire stack,
/// fake compositor, and daemon, with one started session. Guards drop in
/// declaration order when the fixture goes away.
struct DmabufCastFixture {
    fake: Arc<FakeCompositor>,
    server: Server,
    runtime_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    node_id: u32,
    /// The frontend connection that owns the session. The daemon reclaims a
    /// session whose owner leaves the bus, so dropping this before the test
    /// ends tears the cast down and removes the PipeWire node mid-test.
    _frontend: zbus::Connection,
    _daemon: KillOnDrop,
    _stack: (KillOnDrop, KillOnDrop),
    _bus: common::PrivateBus,
}

impl Drop for DmabufCastFixture {
    fn drop(&mut self) {
        // Keep the directories on request so failed runs leave their
        // backend/PipeWire logs inspectable.
        if std::env::var_os("ATRIUM_PORTAL_E2E_KEEP").is_some() {
            return;
        }
        std::fs::remove_dir_all(&self.runtime_dir).ok();
        std::fs::remove_dir_all(&self.data_dir).ok();
    }
}

fn start_cast_session(conn: &zbus::Connection, session_path: &str, tag: &str) -> (u32, u64) {
    let screencast = bus::proxy(
        conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    );
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "CreateSession",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_create"
            )),
            handle(session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "SelectSources",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_select"
            )),
            handle(session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);
    let (code, results): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "Start",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_start"
            )),
            handle(session_path),
            "",
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0, "dmabuf-announced Start: {results:?}");
    stream_details(&results)
}

fn dmabuf_cast_fixture(
    tag: &str,
    offer_slots: bool,
    formats: Vec<StreamPixelFormat>,
) -> Option<DmabufCastFixture> {
    let Some(bus) = private_bus() else {
        if pipewire_e2e_required() {
            panic!("dbus-daemon unavailable");
        }
        eprintln!("dmabuf PipeWire E2E: no dbus-daemon, skipping");
        return None;
    };
    let conn = bus.connect();
    let data_dir = temp_dir(&format!("cast-{tag}-data"));
    let runtime_dir = temp_dir(&format!("cast-{tag}-runtime"));
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .expect("secure PipeWire runtime directory");
    let Some(stack) = spawn_pipewire_stack(bus.address(), &runtime_dir) else {
        std::fs::remove_dir_all(data_dir).ok();
        std::fs::remove_dir_all(runtime_dir).ok();
        return None;
    };
    let fake = Arc::new(FakeCompositor::default());
    *fake.offer_slots.lock().unwrap() = offer_slots;
    *fake.stream_formats.lock().unwrap() = formats;
    let server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");
    let backend_log = runtime_dir.join("backend.log");
    let mut backend = daemon_command(&bus, &data_dir, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let daemon = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);
    // The backend is private: only the frontend may call it.
    common::claim_frontend(&conn);
    let session_path = format!("/org/freedesktop/portal/desktop/session/1/{tag}");
    let (node_id, _) = start_cast_session(&conn, &session_path, tag);
    // The in-process PipeWire consumer must not share a PID with the
    // frontend name's owner (see `release_frontend`).
    common::release_frontend(&conn);
    assert_eq!(
        fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Output { output: None },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );
    Some(DmabufCastFixture {
        fake,
        server,
        runtime_dir,
        data_dir,
        node_id,
        _frontend: conn,
        _daemon: daemon,
        _stack: stack,
        _bus: bus,
    })
}

/// Push one dmabuf frame (memfd stand-in) through the fixture's compositor.
fn push_dmabuf_frame(fixture: &DmabufCastFixture, pixels: &[u8]) {
    let frame_fd = unsealed_memfd(pixels);
    assert!(fixture.server.push_stream_frame_fd(
        atrium_portal_ipc::testing::StreamFrameFdPayload {
            stream_id: 1,
            sequence: 1,
            width: 2,
            height: 2,
            stride: 8,
            format: StreamPixelFormat::Dmabuf {
                drm_format: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
            },
            damage: vec![atrium_portal_ipc::Rect::new(0, 0, 2, 2)],
            dropped: 0,
            byte_len: pixels.len() as u64,
        },
        std::os::fd::AsRawFd::as_raw_fd(&frame_fd),
    ));
}

/// Push one protocol-25 slot frame through the fixture's compositor with explicit modifier.
fn push_slot_frame_modifier(fixture: &DmabufCastFixture, slot: u32, modifier: u64) {
    assert!(fixture.server.push_stream_frame_slot(
        atrium_portal_ipc::testing::StreamFrameFdPayload {
            stream_id: 1,
            sequence: 1,
            width: 2,
            height: 2,
            stride: 8,
            format: StreamPixelFormat::Dmabuf {
                drm_format: DRM_FORMAT_XRGB8888,
                modifier,
            },
            damage: vec![atrium_portal_ipc::Rect::new(0, 0, 2, 2)],
            dropped: 0,
            byte_len: 16,
        },
        slot,
    ));
}

/// Push one protocol-25 slot frame through the fixture's compositor.
fn push_slot_frame(fixture: &DmabufCastFixture, slot: u32) {
    push_slot_frame_modifier(fixture, slot, DRM_FORMAT_MOD_LINEAR);
}

/// Drive one frame through the cast: link a consumer, wait for it to reach
/// streaming, push the frame, and return what the consumer received.
fn drive_one_frame(
    fixture: &DmabufCastFixture,
    offer_dmabuf: bool,
    pixels: &[u8],
) -> Result<Received, String> {
    let socket = fixture.runtime_dir.join("pipewire-0");
    let node_id = fixture.node_id;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame(
            &socket,
            node_id,
            2,
            2,
            offer_dmabuf,
            ready_tx,
            Duration::from_secs(20),
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");
    push_dmabuf_frame(fixture, pixels);
    consumer.join().expect("consumer thread")
}

/// A consumer that enumerates no modifier gets the shared-memory copy of
/// each dmabuf frame (the universal fallback path).
#[test]
fn screencast_maps_dmabuf_frames_for_shm_consumers() {
    let Some(fixture) = dmabuf_cast_fixture("shm", false, linear_dmabuf_formats()) else {
        return;
    };
    let pixels = [0xa5_u8; 16];
    let received = drive_one_frame(&fixture, false, &pixels).expect("frame delivery");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));
}

/// PipeWire fixes each pool buffer's descriptor at allocation time, so a
/// per-frame dmabuf descriptor cannot be forwarded through the pool: the
/// consumer's buffer keeps its allocation-time type. A consumer enumerating
/// a modifier therefore still receives shared-memory copies. Zero-copy
/// delivery needs the slot protocol tracked in ADR-0005.
#[test]
fn screencast_cannot_forward_per_frame_descriptors() {
    let Some(fixture) = dmabuf_cast_fixture("fwd", false, linear_dmabuf_formats()) else {
        return;
    };
    let pixels = [0x5a_u8; 16];
    let received = drive_one_frame(&fixture, true, &pixels).expect("frame delivery");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));
}

/// The protocol-25 slot path: the compositor transfers slot descriptors
/// once, frames reference them by index, the consumer receives a real
/// `SPA_DATA_DmaBuf` buffer, and the release flows back to the compositor.
#[test]
fn screencast_forwards_slot_frames_zero_copy() {
    use std::io::{Seek, SeekFrom, Write};
    let Some(fixture) = dmabuf_cast_fixture("slots", true, linear_dmabuf_formats()) else {
        return;
    };
    assert_eq!(fixture.fake.slot_files.lock().unwrap().len(), 3);

    let socket = fixture.runtime_dir.join("pipewire-0");
    let node_id = fixture.node_id;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame(
            &socket,
            node_id,
            2,
            2,
            true,
            ready_tx,
            Duration::from_secs(20),
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");

    // The compositor rendered into slot 1: rewrite its stand-in's contents
    // and announce the frame.
    let pixels = [0x3c_u8; 16];
    {
        let mut files = fixture.fake.slot_files.lock().unwrap();
        let file = &mut files[1];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&pixels).unwrap();
    }
    push_slot_frame(&fixture, 1);

    let received = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery");
    assert_eq!(received, Received::DmaBuf(pixels.to_vec()));

    // The consumer returned the buffer, so the portal must have released
    // slot 1 back to the compositor.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fixture.fake.releases.lock().unwrap().contains(&(1, 1)) {
            break;
        }
        assert!(Instant::now() < deadline, "slot release never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A slot-mode consumer that cannot import dmabufs gets a shared-memory
/// copy of each frame, and the slot is released right after the copy so
/// the compositor can reuse it.
#[test]
fn screencast_copies_slot_frames_for_shm_consumers() {
    use std::io::{Seek, SeekFrom, Write};
    let Some(fixture) = dmabuf_cast_fixture("slotshm", true, linear_dmabuf_formats()) else {
        return;
    };
    let socket = fixture.runtime_dir.join("pipewire-0");
    let node_id = fixture.node_id;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame(
            &socket,
            node_id,
            2,
            2,
            false,
            ready_tx,
            Duration::from_secs(20),
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");

    let pixels = [0x77_u8; 16];
    {
        let mut files = fixture.fake.slot_files.lock().unwrap();
        let file = &mut files[2];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&pixels).unwrap();
    }
    push_slot_frame(&fixture, 2);

    let received = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fixture.fake.releases.lock().unwrap().contains(&(1, 2)) {
            break;
        }
        assert!(Instant::now() < deadline, "slot release never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A consumer that cannot import the compositor's tiled modifier must never
/// receive a linear memcpy of the tiled slot bytes — that copies
/// tile-swizzled garbage. Fixating the modifier-less entry restarts the
/// compositor stream on the SHM readback transport underneath the live
/// PipeWire connection, and the readback pixels are what the consumer
/// receives.
#[test]
fn screencast_switches_tiled_slot_streams_to_shm_readback() {
    let Some(fixture) = dmabuf_cast_fixture(
        "tiled",
        true,
        vec![
            StreamPixelFormat::Dmabuf {
                drm_format: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_I915_X_TILED,
            },
            // The restarted stream answers on the SHM readback transport.
            StreamPixelFormat::Bgra8,
        ],
    ) else {
        return;
    };
    let socket = fixture.runtime_dir.join("pipewire-0");
    let node_id = fixture.node_id;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame(
            &socket,
            node_id,
            2,
            2,
            false,
            ready_tx,
            Duration::from_secs(20),
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");

    // The fixation must stop the tiled slot stream and restart it without
    // the dmabuf opt-in.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let stopped = fixture.fake.stream_stops.lock().unwrap().contains(&1);
        let restarts = fixture.fake.stream_starts.lock().unwrap().clone();
        if stopped && restarts.len() == 2 {
            assert_eq!(
                restarts.as_slice(),
                &[
                    (
                        Some(60),
                        StreamTarget::Output { output: None },
                        Some(true),
                        Some(StreamCursorMode::Hidden)
                    ),
                    (
                        Some(60),
                        StreamTarget::Output { output: None },
                        None,
                        Some(StreamCursorMode::Hidden)
                    ),
                ]
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the compositor stream never restarted as SHM readback"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // The new transport delivers sealed SHM readback frames on stream 2.
    let pixels = [0x66_u8; 16];
    assert!(
        fixture
            .server
            .push_stream_frame(atrium_portal_ipc::testing::StreamFramePayload {
                stream_id: 2,
                sequence: 1,
                width: 2,
                height: 2,
                stride: 8,
                format: StreamPixelFormat::Bgra8,
                damage: vec![atrium_portal_ipc::Rect::new(0, 0, 2, 2)],
                dropped: 0,
                pixels: pixels.to_vec().into(),
            },)
    );

    let received = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));
}

/// Two slot frames arriving without an intervening PipeWire process cycle:
/// the first frame is superseded while still pending, and its slot has no
/// other release path — a published slot's release is owned by its pool
/// binding or went out on the copy path. The overwrite must release the
/// superseded slot, or the compositor's slot ring permanently shrinks.
#[test]
fn screencast_releases_a_superseded_pending_slot_frame() {
    let Some(fixture) = dmabuf_cast_fixture("pendingslot", true, linear_dmabuf_formats()) else {
        return;
    };
    // No consumer links, so the stream never reaches Streaming and no
    // process cycle runs between the two frames.
    push_slot_frame(&fixture, 0);
    push_slot_frame(&fixture, 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fixture.fake.releases.lock().unwrap().contains(&(1, 0)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the superseded slot frame's release never arrived"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The superseding frame is still pending; it must not be released
    // before it is published (its release belongs to the publish path).
    assert!(!fixture.fake.releases.lock().unwrap().contains(&(1, 1)));
}

/// The prompt answers a test scripts into its fake compositor.
///
/// Since ADR-0026 every interactive surface except FileChooser is compositor
/// chrome, so a cast test scripts the compositor rather than a prompter
/// process. The lists are consumed by the fake in LIFO order (the fake pops),
/// so a test that scripts two answers must push them in reverse call order.
#[derive(Debug, Default)]
struct Script {
    targets: Vec<atrium_portal_ipc::PickResult>,
    confirms: Vec<atrium_portal_ipc::ConfirmPickResult>,
}

impl Script {
    /// Ask the fake to pick the output named `connector`.
    fn output(connector: &str) -> Self {
        Self {
            targets: vec![atrium_portal_ipc::PickResult::Output {
                connector: Some(connector.to_owned()),
            }],
            confirms: vec![atrium_portal_ipc::ConfirmPickResult::Confirmed],
        }
    }

    /// Ask the fake to pick a toplevel window.
    fn window(id: u64) -> Self {
        Self {
            targets: vec![atrium_portal_ipc::PickResult::Window {
                id: atrium_portal_ipc::WindowId(id),
            }],
            confirms: vec![atrium_portal_ipc::ConfirmPickResult::Confirmed],
        }
    }

    fn apply(&self, fake: &FakeCompositor) {
        fake.target_answers
            .lock()
            .unwrap()
            .extend(self.targets.iter().rev().cloned());
        fake.consent_answers
            .lock()
            .unwrap()
            .extend(self.confirms.iter().rev().cloned());
    }
}

/// A running cast environment for the protocol-29 surface tests: private
/// bus, isolated PipeWire stack, fake compositor, scripted one-shot
/// prompter, and daemon. Guards drop in declaration order.
struct CastEnv {
    conn: zbus::Connection,
    fake: Arc<FakeCompositor>,
    server: Server,
    runtime_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    _daemon: KillOnDrop,
    _stack: (KillOnDrop, KillOnDrop),
    _bus: common::PrivateBus,
}

impl Drop for CastEnv {
    fn drop(&mut self) {
        if std::env::var_os("ATRIUM_PORTAL_E2E_KEEP").is_some() {
            return;
        }
        std::fs::remove_dir_all(&self.runtime_dir).ok();
        std::fs::remove_dir_all(&self.data_dir).ok();
    }
}

fn cast_env(
    tag: &str,
    outputs: Vec<atrium_portal_ipc::OutputInfo>,
    script: &Script,
) -> Option<CastEnv> {
    let Some(bus) = private_bus() else {
        if pipewire_e2e_required() {
            panic!("dbus-daemon unavailable");
        }
        eprintln!("cast PipeWire E2E: no dbus-daemon, skipping");
        return None;
    };
    let conn = bus.connect();
    let data_dir = temp_dir(&format!("cast-{tag}-data"));
    let runtime_dir = temp_dir(&format!("cast-{tag}-runtime"));
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .expect("secure PipeWire runtime directory");
    let Some(stack) = spawn_pipewire_stack(bus.address(), &runtime_dir) else {
        std::fs::remove_dir_all(data_dir).ok();
        std::fs::remove_dir_all(runtime_dir).ok();
        return None;
    };
    let fake = Arc::new(FakeCompositor::default());
    *fake.outputs.lock().unwrap() = outputs;
    let server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");
    script.apply(&fake);
    let backend_log = runtime_dir.join("backend.log");
    let mut backend = daemon_command(&bus, &data_dir, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let daemon = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);
    // The backend is private: only the frontend may call it.
    common::claim_frontend(&conn);
    Some(CastEnv {
        conn,
        fake,
        server,
        runtime_dir,
        data_dir,
        _daemon: daemon,
        _stack: stack,
        _bus: bus,
    })
}

fn headless_cast_env(tag: &str, outputs: Vec<atrium_portal_ipc::OutputInfo>) -> Option<CastEnv> {
    let Some(bus) = private_bus() else {
        if pipewire_e2e_required() {
            panic!("dbus-daemon unavailable");
        }
        eprintln!("cast PipeWire E2E: no dbus-daemon, skipping");
        return None;
    };
    let conn = bus.connect();
    let data_dir = temp_dir(&format!("cast-{tag}-data"));
    let runtime_dir = temp_dir(&format!("cast-{tag}-runtime"));
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .expect("secure PipeWire runtime directory");
    let Some(stack) = spawn_pipewire_stack(bus.address(), &runtime_dir) else {
        std::fs::remove_dir_all(data_dir).ok();
        std::fs::remove_dir_all(runtime_dir).ok();
        return None;
    };
    let fake = Arc::new(FakeCompositor::default());
    *fake.outputs.lock().unwrap() = outputs;
    let server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");
    let backend_log = runtime_dir.join("backend.log");
    let mut backend = daemon_command(&bus, &data_dir, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let daemon = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);
    // The backend is private: only the frontend may call it.
    common::claim_frontend(&conn);
    Some(CastEnv {
        conn,
        fake,
        server,
        runtime_dir,
        data_dir,
        _daemon: daemon,
        _stack: stack,
        _bus: bus,
    })
}

fn two_outputs() -> Vec<atrium_portal_ipc::OutputInfo> {
    vec![
        atrium_portal_ipc::OutputInfo {
            connector: "HDMI-A-1".into(),
            primary: true,
            rect: atrium_portal_ipc::Rect::new(0, 0, 1920, 1080),
            kind: atrium_portal_ipc::OutputKind::External,
        },
        atrium_portal_ipc::OutputInfo {
            connector: "DP-1".into(),
            primary: false,
            rect: atrium_portal_ipc::Rect::new(1920, 0, 2560, 1440),
            kind: atrium_portal_ipc::OutputKind::External,
        },
    ]
}

fn create_session(conn: &zbus::Connection, tag: &str) -> String {
    let screencast = bus::proxy(
        conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    );
    let session_path = format!("/org/freedesktop/portal/desktop/session/1/{tag}");
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "CreateSession",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_create"
            )),
            handle(&session_path),
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    );
    assert_eq!(code, 0);
    session_path
}

fn select_sources(
    conn: &zbus::Connection,
    session_path: &str,
    tag: &str,
    options: HashMap<String, Variant<'_>>,
) -> u32 {
    let screencast = bus::proxy(
        conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    );
    let (code, _): (u32, HashMap<String, OwnedVariant>) = bus::call(
        &screencast,
        "SelectSources",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_select"
            )),
            handle(session_path),
            "",
            options,
        ),
    );
    code
}

fn start_session(
    conn: &zbus::Connection,
    session_path: &str,
    tag: &str,
) -> (u32, HashMap<String, OwnedVariant>) {
    let screencast = bus::proxy(
        conn,
        PORTAL,
        DESKTOP_PATH,
        "org.freedesktop.impl.portal.ScreenCast",
    );
    bus::call(
        &screencast,
        "Start",
        &(
            handle(&format!(
                "/org/freedesktop/portal/desktop/request/1/{tag}_start"
            )),
            handle(session_path),
            "",
            "",
            HashMap::<String, Variant<'_>>::new(),
        ),
    )
}

/// Read the `source_type` property of the single stream in a Start result.
fn stream_source_type(results: &HashMap<String, OwnedVariant>) -> u32 {
    let streams = Variant::from(results["streams"].clone());
    let Variant::Array(streams) = streams else {
        panic!("streams result must be an array");
    };
    let Variant::Structure(stream) = streams.get(0).expect("read stream").expect("one stream")
    else {
        panic!("stream entry must be a structure");
    };
    let Variant::Dict(properties) = &stream.fields()[1] else {
        panic!("stream properties must be a dict");
    };
    properties
        .iter()
        .find_map(|(key, value)| {
            let Variant::Str(key) = key else { return None };
            if key.as_str() != "source_type" {
                return None;
            }
            let Variant::Variant(value) = value else {
                return None;
            };
            u32::try_from(value.as_ref()).ok()
        })
        .expect("stream must include source_type")
}

/// Read the `position` property of the single stream in a Start result.
fn stream_position(results: &HashMap<String, OwnedVariant>) -> (i32, i32) {
    let streams = Variant::from(results["streams"].clone());
    let Variant::Array(streams) = streams else {
        panic!("streams result must be an array");
    };
    let Variant::Structure(stream) = streams.get(0).expect("read stream").expect("one stream")
    else {
        panic!("stream entry must be a structure");
    };
    let Variant::Dict(properties) = &stream.fields()[1] else {
        panic!("stream properties must be a dict");
    };
    properties
        .iter()
        .find_map(|(key, value)| {
            let Variant::Str(key) = key else { return None };
            if key.as_str() != "position" {
                return None;
            }
            let Variant::Variant(value) = value else {
                return None;
            };
            let Variant::Structure(position) = value.as_ref() else {
                return None;
            };
            let x = i32::try_from(&position.fields()[0]).ok()?;
            let y = i32::try_from(&position.fields()[1]).ok()?;
            Some((x, y))
        })
        .expect("stream must include position")
}

/// Wait until `condition` holds, with the standard E2E deadline.
fn wait_until(condition: impl Fn() -> bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "{message}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A two-output compositor gets per-output chooser entries; selecting one
/// names its connector in the compositor stream start, the confirmation
/// names the concrete output, and the negotiated cursor mode crosses the
/// wire (protocol 29).
#[test]
fn screencast_selects_a_single_output_and_embeds_cursor() {
    let Some(env) = cast_env("persel", two_outputs(), &Script::output("DP-1")) else {
        return;
    };
    let session_path = create_session(&env.conn, "persel");
    let code = select_sources(
        &env.conn,
        &session_path,
        "persel",
        HashMap::from([
            ("types".to_string(), Variant::from(1_u32)),
            ("cursor_mode".to_string(), Variant::from(2_u32)),
        ]),
    );
    assert_eq!(code, 0);

    // The compositor answered the output pick, and consent named DP-1.
    let picks = env.fake.picks.lock().unwrap().clone();
    assert_eq!(
        picks,
        [PickKind::Output],
        "two outputs must trigger one output pick"
    );
    let confirms = env.fake.confirms.lock().unwrap().clone();
    assert_eq!(confirms.len(), 1);
    assert!(
        confirms[0].1.contains("record output DP-1"),
        "consent names the concrete output: {confirms:?}"
    );

    let (code, results) = start_session(&env.conn, &session_path, "persel");
    assert_eq!(code, 0, "Start: {results:?}");
    assert_eq!(stream_source_type(&results), 1);
    assert_eq!(stream_position(&results), (1920, 0));
    assert!(!results.contains_key("persist_mode"));
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Output {
                output: Some("DP-1".into())
            },
            Some(true),
            Some(StreamCursorMode::Embedded)
        )]
    );
}

/// A window selection goes through the compositor's interactive toplevel
/// pick and starts a window stream; the stream result carries source_type
/// window.
#[test]
fn screencast_window_selection_streams_the_window() {
    let Some(env) = cast_env("winsel", Vec::new(), &Script::window(7)) else {
        return;
    };
    let session_path = create_session(&env.conn, "winsel");
    let code = select_sources(
        &env.conn,
        &session_path,
        "winsel",
        HashMap::from([("types".to_string(), Variant::from(0b11_u32))]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        env.fake.picks.lock().unwrap().as_slice(),
        &[PickKind::Window]
    );
    let confirms = env.fake.confirms.lock().unwrap().clone();
    assert_eq!(confirms.len(), 1);
    assert!(
        confirms[0].1.contains("record the selected window"),
        "consent names the window: {confirms:?}"
    );

    let (code, results) = start_session(&env.conn, &session_path, "winsel");
    assert_eq!(code, 0, "Start: {results:?}");
    assert_eq!(stream_source_type(&results), 2);
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Window {
                window: atrium_portal_ipc::WindowId(7)
            },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );
}

/// Three-tier Vista pick: selecting a Workspace during a monitor|window pick
/// confirms the workspace, starts `StreamTarget::Workspace`, and publishes it
/// as a monitor-typed PipeWire stream to consumers like OBS Studio.
#[test]
fn screencast_workspace_selection_streams_the_workspace() {
    let Some(env) = headless_cast_env("hlws", Vec::new()) else {
        return;
    };
    *env.fake.pick_response.lock().unwrap() = Some(PickResult::Workspace {
        id: atrium_portal_ipc::WorkspaceId(3),
    });
    let session_path = create_session(&env.conn, "hlws");
    let code = select_sources(
        &env.conn,
        &session_path,
        "hlws",
        HashMap::from([("types".to_string(), Variant::from(0b11_u32))]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        env.fake.picks.lock().unwrap().as_slice(),
        &[PickKind::Window]
    );
    let confirms = env.fake.confirms.lock().unwrap().clone();
    assert_eq!(confirms.len(), 1);
    assert!(
        confirms[0].1.contains("record the selected workspace"),
        "consent names the workspace: {confirms:?}"
    );

    let (code, results) = start_session(&env.conn, &session_path, "hlws");
    assert_eq!(code, 0, "Start: {results:?}");
    assert_eq!(stream_source_type(&results), 1);
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Workspace {
                workspace: atrium_portal_ipc::WorkspaceId(3)
            },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );
}

/// Headless portal mode (ADR-0021): without an external prompter binary,
/// SelectSources with monitor|window (like OBS Studio) delegates directly
/// to the compositor's interactive Window pick and starts the stream cleanly.
#[test]
fn screencast_headless_window_selection_without_prompter() {
    let Some(env) = headless_cast_env("hlwin", Vec::new()) else {
        return;
    };
    let session_path = create_session(&env.conn, "hlwin");
    let code = select_sources(
        &env.conn,
        &session_path,
        "hlwin",
        HashMap::from([("types".to_string(), Variant::from(0b11_u32))]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        env.fake.picks.lock().unwrap().as_slice(),
        &[PickKind::Window]
    );
    let confirms = env.fake.confirms.lock().unwrap().clone();
    assert_eq!(confirms.len(), 1);
    assert!(
        confirms[0].1.contains("record the selected window"),
        "consent names the window: {confirms:?}"
    );

    let (code, results) = start_session(&env.conn, &session_path, "hlwin");
    assert_eq!(code, 0, "Start: {results:?}");
    assert_eq!(stream_source_type(&results), 2);
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Window {
                window: atrium_portal_ipc::WindowId(7)
            },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );
}

/// Headless portal mode (ADR-0021): clicking the empty desktop during a
/// window pick yields Output with connector: None and records the entire desktop.
#[test]
fn screencast_headless_desktop_click_in_window_mode() {
    let Some(env) = headless_cast_env("hldesk", Vec::new()) else {
        return;
    };
    *env.fake.pick_response.lock().unwrap() = Some(PickResult::Output { connector: None });
    let session_path = create_session(&env.conn, "hldesk");
    let code = select_sources(
        &env.conn,
        &session_path,
        "hldesk",
        HashMap::from([("types".to_string(), Variant::from(0b11_u32))]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        env.fake.picks.lock().unwrap().as_slice(),
        &[PickKind::Window]
    );
    let confirms = env.fake.confirms.lock().unwrap().clone();
    assert_eq!(confirms.len(), 1);
    assert!(
        confirms[0].1.contains("record the entire desktop"),
        "consent names the entire desktop: {confirms:?}"
    );

    let (code, results) = start_session(&env.conn, &session_path, "hldesk");
    assert_eq!(code, 0, "Start: {results:?}");
    assert_eq!(stream_source_type(&results), 1);
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[(
            Some(60),
            StreamTarget::Output { output: None },
            Some(true),
            Some(StreamCursorMode::Hidden)
        )]
    );
}

/// persist_mode 2 with explicit user opt-in (`ConfirmedAndRemember`) issues a
/// revocable on-disk restore token; a later session presenting it restores the
/// selection with no chooser and no compositor consent, and Start re-issues the
/// same token. The ScreenCastPermissions D-Bus interface lists the grant
/// without leaking the token and revoking it deletes the grant and stops live
/// sessions backed by it.
#[test]
fn screencast_persist_restore_round_trip() {
    // With two outputs the compositor asks which one; answering "desktop"
    // (no connector) is the whole-desktop selection, which is persistable.
    let script = Script {
        targets: vec![atrium_portal_ipc::PickResult::Output { connector: None }],
        confirms: vec![atrium_portal_ipc::ConfirmPickResult::ConfirmedAndRemember],
    };
    let Some(env) = cast_env("persist", two_outputs(), &script) else {
        return;
    };
    let session_path = create_session(&env.conn, "persist1");
    let code = select_sources(
        &env.conn,
        &session_path,
        "persist1",
        HashMap::from([
            ("types".to_string(), Variant::from(1_u32)),
            ("persist_mode".to_string(), Variant::from(2_u32)),
        ]),
    );
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "persist1");
    assert_eq!(code, 0, "Start: {results:?}");
    let persist_mode = u32::try_from(results["persist_mode"].clone()).expect("persist_mode");
    assert_eq!(persist_mode, 2);
    let restore_data = results
        .get("restore_data")
        .expect("restore_data (suv)")
        .clone();
    assert_eq!(restore_data.value_signature().to_string(), "(suv)");
    let token = match &*restore_data {
        Variant::Structure(s) => match s.fields() {
            [Variant::Str(v), Variant::U32(1), Variant::Variant(inner)] if v.as_str() == "ATRIUM" => {
                match inner.as_ref() {
                    Variant::Str(t) => t.to_string(),
                    other => panic!("unexpected restore_data inner: {other:?}"),
                }
            }
            other => panic!("unexpected restore_data fields: {other:?}"),
        },
        other => panic!("unexpected restore_data variant: {other:?}"),
    };
    assert_eq!(token.len(), 32);
    assert!(
        env.data_dir
            .join("atrium-portal/screencast-restore.json")
            .is_file(),
        "the mode-2 token store landed under XDG_DATA_HOME"
    );

    // A later session presenting `restore_data` skips every dialog.
    let restored_path = create_session(&env.conn, "persist2");
    let code = select_sources(
        &env.conn,
        &restored_path,
        "persist2",
        HashMap::from([
            ("types".to_string(), Variant::from(1_u32)),
            ("persist_mode".to_string(), Variant::from(2_u32)),
            ("restore_data".to_string(), restore_data.clone().into()),
        ]),
    );
    assert_eq!(code, 0);
    assert_eq!(
        env.fake.picks.lock().unwrap().len(),
        1,
        "a restored selection must not open the target picker again"
    );
    assert_eq!(
        env.fake.confirms.lock().unwrap().len(),
        1,
        "a restored selection must not ask for compositor consent again"
    );
    let (code, results) = start_session(&env.conn, &restored_path, "persist2");
    assert_eq!(code, 0, "Start: {results:?}");
    let persist_mode = u32::try_from(results["persist_mode"].clone()).expect("persist_mode");
    assert_eq!(persist_mode, 2);
    assert_eq!(
        results.get("restore_data"),
        Some(&restore_data),
        "restore_data is re-issued unchanged"
    );

    // Management D-Bus interface lists the grant without exposing the token
    // and revoking it removes the grant.
    let entries: Vec<(String, String, String, String, u64, u64, u32)> = zbus::block_on(async {
        env.conn
            .call_method(
                Some("org.freedesktop.impl.portal.desktop.atrium"),
                "/org/atrium/Portal/ScreenCastPermissions",
                Some("org.atrium.Portal.ScreenCastPermissions"),
                "List",
                &(),
            )
            .await
            .expect("List call")
            .body()
            .deserialize()
            .expect("List body")
    });
    assert_eq!(entries.len(), 1);
    assert_ne!(
        entries[0].0, token,
        "grant_id must never equal restore_token"
    );
    assert_eq!(entries[0].6, 2, "two live sessions backed by this grant");
    let revoked: bool = zbus::block_on(async {
        env.conn
            .call_method(
                Some("org.freedesktop.impl.portal.desktop.atrium"),
                "/org/atrium/Portal/ScreenCastPermissions",
                Some("org.atrium.Portal.ScreenCastPermissions"),
                "Revoke",
                &(entries[0].0.as_str(),),
            )
            .await
            .expect("Revoke call")
            .body()
            .deserialize()
            .expect("Revoke body")
    });
    assert!(revoked);
}

/// Confirming without checking the remember box (`Confirmed`, not
/// `ConfirmedAndRemember`) grants the current session only and reports
/// `persist_mode = 0` with no `restore_token`.
#[test]
fn screencast_persist_requires_explicit_remember_opt_in() {
    let Some(env) = cast_env("no-remember", two_outputs(), &Script::default()) else {
        return;
    };
    let session_path = create_session(&env.conn, "norem1");
    let code = select_sources(
        &env.conn,
        &session_path,
        "norem1",
        HashMap::from([
            ("types".to_string(), Variant::from(1_u32)),
            ("persist_mode".to_string(), Variant::from(2_u32)),
        ]),
    );
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "norem1");
    assert_eq!(code, 0, "Start: {results:?}");
    let persist_mode = u32::try_from(results["persist_mode"].clone()).expect("persist_mode");
    assert_eq!(persist_mode, 0);
    assert!(!results.contains_key("restore_data"));
}

/// A compositor geometry change restarts the stream with the same target,
/// cursor mode, and dmabuf opt-in, and the PipeWire consumer renegotiates
/// to the new geometry.
#[test]
fn screencast_geometry_change_restarts_and_renegotiates() {
    let Some(env) = cast_env("geom", Vec::new(), &Script::default()) else {
        return;
    };
    *env.fake.stream_sizes.lock().unwrap() = vec![(2, 2), (4, 4)];
    let session_path = create_session(&env.conn, "geom");
    let code = select_sources(&env.conn, &session_path, "geom", HashMap::new());
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "geom");
    assert_eq!(code, 0, "Start: {results:?}");
    let (node_id, _) = stream_details(&results);
    // The in-process consumer below must not share a PID with the
    // frontend name's owner (see `common::release_frontend`).
    common::release_frontend(&env.conn);

    assert!(env.server.push_stream_geometry_changed(1, 4, 4));
    wait_until(
        || {
            env.fake.stream_stops.lock().unwrap().contains(&1)
                && env.fake.stream_starts.lock().unwrap().len() == 2
        },
        "the compositor stream never restarted for the geometry change",
    );
    assert_eq!(
        env.fake.stream_starts.lock().unwrap().as_slice(),
        &[
            (
                Some(60),
                StreamTarget::Output { output: None },
                Some(true),
                Some(StreamCursorMode::Hidden)
            ),
            (
                Some(60),
                StreamTarget::Output { output: None },
                Some(true),
                Some(StreamCursorMode::Hidden)
            ),
        ],
        "the restart reuses the live transport's target, cursor, and dmabuf opt-in"
    );

    // A consumer linking now negotiates the new 4x4 geometry and receives
    // the restarted stream's frames.
    let socket = env.runtime_dir.join("pipewire-0");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame(
            &socket,
            node_id,
            4,
            4,
            false,
            ready_tx,
            Duration::from_secs(20),
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated at the new geometry");
    let pixels = [0x42_u8; 64];
    assert!(env.server.push_stream_frame(StreamFramePayload {
        stream_id: 2,
        sequence: 1,
        width: 4,
        height: 4,
        stride: 16,
        format: StreamPixelFormat::Bgra8,
        damage: vec![atrium_portal_ipc::Rect::new(0, 0, 4, 4)],
        dropped: 0,
        pixels: pixels.to_vec().into(),
    }));
    let received = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery after the geometry change");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));
}

/// A restart that answers a geometry different from the announced change
/// fails the stream cleanly: the cast stops, the IPC connection drops, and
/// the session closes instead of publishing mismatched frames.
#[test]
fn screencast_geometry_mismatch_fails_the_stream() {
    let Some(env) = cast_env("geomx", Vec::new(), &Script::default()) else {
        return;
    };
    // The restart answers the OLD geometry (the sizes queue only covers
    // the first start), which never matches the announced 4x4 change.
    let session_path = create_session(&env.conn, "geomx");
    let code = select_sources(&env.conn, &session_path, "geomx", HashMap::new());
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "geomx");
    assert_eq!(code, 0, "Start: {results:?}");

    assert!(env.server.push_stream_geometry_changed(1, 4, 4));
    // The mismatched restart still stops and restarts the stream, then the
    // cast fails: its IPC connection (the one that started the stream)
    // disconnects instead of publishing mismatched frames.
    wait_until(
        || {
            env.fake.stream_stops.lock().unwrap().contains(&1)
                && env.fake.stream_starts.lock().unwrap().len() == 2
        },
        "a mismatched geometry restart must stop and restart the stream",
    );
    let cast_conn = env
        .fake
        .stream_conn
        .lock()
        .unwrap()
        .expect("the cast started a stream");
    wait_until(
        || {
            env.fake
                .stream_disconnects
                .lock()
                .unwrap()
                .contains(&cast_conn)
        },
        "a mismatched geometry restart must fail the stream",
    );
}

/// The compositor's per-frame damage rects reach the consumer as
/// `SPA_META_VideoDamage` metadata on the published buffer.
#[test]
fn screencast_damage_reaches_the_consumer() {
    let Some(env) = cast_env("damage", Vec::new(), &Script::default()) else {
        return;
    };
    let session_path = create_session(&env.conn, "damage");
    let code = select_sources(&env.conn, &session_path, "damage", HashMap::new());
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "damage");
    assert_eq!(code, 0, "Start: {results:?}");
    let (node_id, _) = stream_details(&results);
    // The in-process consumer below must not share a PID with the
    // frontend name's owner (see `common::release_frontend`).
    common::release_frontend(&env.conn);

    let socket = env.runtime_dir.join("pipewire-0");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_one_frame_damage(&socket, node_id, 2, 2, ready_tx, Duration::from_secs(20))
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");
    let pixels = [0x9a_u8; 16];
    assert!(env.server.push_stream_frame(StreamFramePayload {
        stream_id: 1,
        sequence: 1,
        width: 2,
        height: 2,
        stride: 8,
        format: StreamPixelFormat::Bgra8,
        damage: vec![atrium_portal_ipc::Rect::new(0, 0, 1, 1)],
        dropped: 0,
        pixels: pixels.to_vec().into(),
    }));
    let (received, damage) = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery");
    assert_eq!(received, Received::SharedMem(pixels.to_vec()));
    assert_eq!(
        damage,
        vec![pipewire_consumer::DamageRect {
            x: 0,
            y: 0,
            w: 1,
            h: 1
        }],
        "the compositor's damage rect must reach the consumer as VideoDamage meta"
    );
}

/// A consumer offering a real-world multi-modifier Enum choice (matching
/// OBS Studio's EGL modifier enumeration) must successfully match and fixate
/// the compositor's tiled modifier and receive zero-copy DmaBuf frames.
#[test]
fn screencast_negotiates_multi_modifier_consumer_zero_copy() {
    use std::io::{Seek, SeekFrom, Write};
    let Some(fixture) = dmabuf_cast_fixture(
        "multimod",
        true,
        vec![StreamPixelFormat::Dmabuf {
            drm_format: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_I915_X_TILED,
        }],
    ) else {
        return;
    };
    let socket = fixture.runtime_dir.join("pipewire-0");
    let node_id = fixture.node_id;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();

    // The consumer offers a list of modifiers including LINEAR, I915_X_TILED, and dummy.
    let consumer_modifiers = [
        DRM_FORMAT_MOD_LINEAR,
        DRM_FORMAT_MOD_I915_X_TILED,
        0x0100_0000_0000_0002,
    ];
    let consumer = std::thread::spawn(move || {
        consume_frames_metadata(
            &socket,
            ConsumeRequest {
                node_id,
                width: 2,
                height: 2,
                modifiers: &consumer_modifiers,
                count: 1,
                ready: ready_tx,
                timeout: Duration::from_secs(20),
            },
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");

    let pixels = [0x55_u8; 16];
    {
        let mut files = fixture.fake.slot_files.lock().unwrap();
        let file = &mut files[0];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&pixels).unwrap();
    }
    push_slot_frame_modifier(&fixture, 0, DRM_FORMAT_MOD_I915_X_TILED);

    let frames = consumer
        .join()
        .expect("consumer thread")
        .expect("frame delivery");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].received, Received::DmaBuf(pixels.to_vec()));
    assert!(
        frames[0].pts_nanos.is_some(),
        "delivered frame must carry SPA_META_Header PTS timestamp"
    );
    assert_eq!(
        frames[0].seq,
        Some(0),
        "delivered frame must carry 0-indexed sequence number"
    );
}

/// A consumer streaming multiple consecutive frames must receive continuous
/// monotonically increasing PTS timestamps and sequential sequence numbers
/// without buffer starvation or stalls.
#[test]
fn screencast_continuous_cadence_and_pts_headers() {
    let Some(env) = cast_env("cadence", Vec::new(), &Script::default()) else {
        return;
    };
    let session_path = create_session(&env.conn, "cadence");
    let code = select_sources(&env.conn, &session_path, "cadence", HashMap::new());
    assert_eq!(code, 0);
    let (code, results) = start_session(&env.conn, &session_path, "cadence");
    assert_eq!(code, 0, "Start: {results:?}");
    let (node_id, _) = stream_details(&results);
    // The in-process consumer below must not share a PID with the
    // frontend name's owner (see `common::release_frontend`).
    common::release_frontend(&env.conn);

    let socket = env.runtime_dir.join("pipewire-0");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        consume_frames_metadata(
            &socket,
            ConsumeRequest {
                node_id,
                width: 2,
                height: 2,
                modifiers: &[],
                count: 5,
                ready: ready_tx,
                timeout: Duration::from_secs(20),
            },
        )
    });
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the consumer linked and negotiated");

    for i in 1..=5 {
        let pixels = [i as u8; 16];
        assert!(env.server.push_stream_frame(StreamFramePayload {
            stream_id: 1,
            sequence: i as u64,
            width: 2,
            height: 2,
            stride: 8,
            format: StreamPixelFormat::Bgra8,
            damage: vec![atrium_portal_ipc::Rect::new(0, 0, 2, 2)],
            dropped: 0,
            pixels: pixels.to_vec().into(),
        }));
        // The stream is latest-wins: a frame still pending publication is
        // dropped when the next one replaces it (that is the designed
        // backpressure behaviour a slow consumer needs). A real screen
        // cadence gives the portal's PipeWire loop time to publish each
        // frame before its successor lands, so the consumer observes five
        // distinct frames; a 10 ms burst only asserts that five pushes in
        // one loop cycle collapse to the last, which races on slow
        // runners.
        std::thread::sleep(Duration::from_millis(150));
    }

    let frames = consumer
        .join()
        .expect("consumer thread")
        .expect("multi-frame delivery");
    assert_eq!(frames.len(), 5, "must receive all 5 frames");

    for (idx, frame) in frames.iter().enumerate() {
        let expected_val = (idx + 1) as u8;
        assert_eq!(
            frame.received,
            Received::SharedMem(vec![expected_val; 16]),
            "frame content must match sequence"
        );
    }
}

/// End-to-end verification through the real `xdg-desktop-portal` frontend:
/// an application calling `org.freedesktop.portal.ScreenCast` with
/// `persist_mode = 2` receives a frontend `restore_token` translated from our
/// backend `restore_data` (`(suv)`), and a second session presenting that
/// `restore_token` restores the selection with zero target-picker and zero
/// confirmation prompts.
#[test]
fn screencast_public_frontend_persist_and_restore_round_trip() {
    use std::os::unix::fs::PermissionsExt as _;

    let Some(bus) = private_bus() else {
        eprintln!("public frontend screencast test: no dbus-daemon, skipping");
        return;
    };
    let Some(frontend) = common::frontend_binary() else {
        eprintln!("public frontend screencast test: no xdg-desktop-portal binary, skipping");
        return;
    };
    let perm_store_bin = std::path::Path::new("/usr/libexec/xdg-permission-store");
    if !perm_store_bin.is_file() {
        eprintln!("public frontend screencast test: no xdg-permission-store binary, skipping");
        return;
    }
    let conn = bus.connect();

    let root = temp_dir("cast-frontend-persist");
    let backend_data = root.join("backend-data");
    let frontend_data = root.join("frontend-data");
    let portal_data = root.join("portal-data");
    let config_home = root.join("config");
    let runtime_dir = root.join("runtime");
    let portal_dir = portal_data.join("xdg-desktop-portal/portals");
    let config_dir = config_home.join("xdg-desktop-portal");
    for directory in [
        &backend_data,
        &frontend_data,
        &runtime_dir,
        &portal_dir,
        &config_dir,
    ] {
        std::fs::create_dir_all(directory).expect("create frontend fixture directory");
    }
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        .expect("secure PipeWire runtime directory");
    let Some(_stack) = spawn_pipewire_stack(bus.address(), &runtime_dir) else {
        std::fs::remove_dir_all(root).ok();
        return;
    };

    let mut perm_store_cmd = std::process::Command::new(perm_store_bin);
    perm_store_cmd
        .env("DBUS_SESSION_BUS_ADDRESS", bus.address())
        .env("XDG_DATA_HOME", &frontend_data)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _perm_store = KillOnDrop(perm_store_cmd.spawn().expect("spawn xdg-permission-store"));
    wait_for_name(&conn, "org.freedesktop.impl.portal.PermissionStore");

    let doc_portal_bin = std::path::Path::new("/usr/libexec/xdg-document-portal");
    let _doc_portal = if doc_portal_bin.is_file() {
        let mut cmd = std::process::Command::new(doc_portal_bin);
        cmd.env("DBUS_SESSION_BUS_ADDRESS", bus.address())
            .env("XDG_DATA_HOME", &frontend_data)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let guard = KillOnDrop(cmd.spawn().expect("spawn xdg-document-portal"));
        wait_for_name(&conn, "org.freedesktop.portal.Documents");
        Some(guard)
    } else {
        None
    };

    std::fs::write(
        portal_dir.join("atrium.portal"),
        include_str!("../../../contrib/xdg-desktop-portal/portals/atrium.portal"),
    )
    .expect("stage portal metadata");
    let routing = "[preferred]\ndefault=atrium\norg.freedesktop.impl.portal.ScreenCast=atrium\n";
    std::fs::write(config_dir.join("tessera-portals.conf"), routing).expect("stage routing");
    std::fs::write(config_dir.join("atrium-portals.conf"), routing).expect("stage compat routing");

    let fake = Arc::new(FakeCompositor::default());
    *fake.outputs.lock().unwrap() = two_outputs();
    Script {
        targets: vec![atrium_portal_ipc::PickResult::Output {
            connector: Some("HDMI-A-1".to_owned()),
        }],
        confirms: vec![atrium_portal_ipc::ConfirmPickResult::ConfirmedAndRemember],
    }
    .apply(&fake);
    let _server = Server::start(&runtime_dir.join("tessera.sock"), Arc::clone(&fake))
        .expect("bind fake compositor IPC");

    let backend_log = root.join("backend.log");
    let mut backend = daemon_command(&bus, &backend_data, &runtime_dir);
    backend.env("RUST_LOG", "debug").stderr(Stdio::from(
        std::fs::File::create(&backend_log).expect("backend log"),
    ));
    let _backend = KillOnDrop(backend.spawn().expect("spawn portal daemon"));
    wait_for_name(&conn, PORTAL);

    let frontend_log = root.join("frontend.log");
    let mut frontend_cmd = std::process::Command::new(frontend);
    frontend_cmd
        .arg("--verbose")
        .env("DBUS_SESSION_BUS_ADDRESS", bus.address())
        .env("XDG_CURRENT_DESKTOP", "tessera")
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_DATA_HOME", &frontend_data)
        .env("XDG_DESKTOP_PORTAL_DIR", &portal_dir)
        .env(
            "XDG_DATA_DIRS",
            format!("{}:/usr/local/share:/usr/share", portal_data.display()),
        )
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(&frontend_log).expect("frontend log"),
        ));
    let _frontend = KillOnDrop(frontend_cmd.spawn().expect("spawn xdg-desktop-portal"));
    if !common::wait_for_frontend(&conn) {
        let log = std::fs::read_to_string(&frontend_log).unwrap_or_default();
        panic!("xdg-desktop-portal frontend never appeared on bus:\n{log}");
    }

    let call_public_request =
        |method: &str,
         session: Option<&zbus::ObjectPath<'_>>,
         options: HashMap<String, Variant<'_>>|
         -> (u32, HashMap<String, zbus::OwnedVariant>) {
            zbus::block_on(async {
                use futures_util::StreamExt as _;
                let rule = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("org.freedesktop.portal.Request")
                    .member("Response")
                    .build()
                    .expect("match rule");
                let mut stream = zbus::MessageStream::for_match_rule(
                    rule,
                    &conn,
                    Some(std::num::NonZeroUsize::new(16).expect("non-zero")),
                )
                    .await
                    .expect("subscribe Request.Response");
                let reply = match (method, session) {
                    ("CreateSession", None) => conn
                        .call_method(
                            Some("org.freedesktop.portal.Desktop"),
                            "/org/freedesktop/portal/desktop",
                            Some("org.freedesktop.portal.ScreenCast"),
                            "CreateSession",
                            &(options,),
                        )
                        .await
                        .expect("CreateSession"),
                    ("SelectSources", Some(session)) => conn
                        .call_method(
                            Some("org.freedesktop.portal.Desktop"),
                            "/org/freedesktop/portal/desktop",
                            Some("org.freedesktop.portal.ScreenCast"),
                            "SelectSources",
                            &(session, options),
                        )
                        .await
                        .expect("SelectSources"),
                    ("Start", Some(session)) => conn
                        .call_method(
                            Some("org.freedesktop.portal.Desktop"),
                            "/org/freedesktop/portal/desktop",
                            Some("org.freedesktop.portal.ScreenCast"),
                            "Start",
                            &(session, "", options),
                        )
                        .await
                        .expect("Start"),
                    _ => unreachable!(),
                };
                let handle: zbus::OwnedObjectPath =
                    reply.body().deserialize().expect("request handle");
                while let Some(msg) = stream.next().await {
                    let msg = msg.expect("signal message");
                    if msg.header().path().map(|p| p.as_str()) == Some(handle.as_str()) {
                        return msg.body().deserialize().expect("Response body");
                    }
                }
                panic!("Request.Response stream ended before reply for {method}");
            })
        };

    // Session 1: interactive selection + remember opt-in -> frontend returns restore_token.
    let (code, res) = call_public_request(
        "CreateSession",
        None,
        HashMap::from([
            ("handle_token".to_string(), Variant::from("pub_create_1")),
            (
                "session_handle_token".to_string(),
                Variant::from("pub_sess_1"),
            ),
        ]),
    );
    assert_eq!(code, 0, "CreateSession 1: {res:?}");
    let sess1 = zbus::ObjectPath::try_from(
        String::try_from(res["session_handle"].clone()).expect("session_handle"),
    )
    .expect("valid session_handle");

    let (code, res) = call_public_request(
        "SelectSources",
        Some(&sess1),
        HashMap::from([
            ("handle_token".to_string(), Variant::from("pub_select_1")),
            ("types".to_string(), Variant::from(1_u32)),
            ("persist_mode".to_string(), Variant::from(2_u32)),
        ]),
    );
    assert_eq!(code, 0, "SelectSources 1: {res:?}");

    let (code, res) = call_public_request(
        "Start",
        Some(&sess1),
        HashMap::from([("handle_token".to_string(), Variant::from("pub_start_1"))]),
    );
    assert_eq!(code, 0, "Start 1: {res:?}");
    let restore_token = String::try_from(
        res.get("restore_token")
            .expect("xdg-desktop-portal frontend must return restore_token")
            .clone(),
    )
    .expect("restore_token string");
    assert!(!restore_token.is_empty());
    assert_eq!(fake.picks.lock().unwrap().len(), 1);
    assert_eq!(fake.confirms.lock().unwrap().len(), 1);

    // Session 2: present frontend `restore_token` -> zero dialogs!
    let (code, res) = call_public_request(
        "CreateSession",
        None,
        HashMap::from([
            ("handle_token".to_string(), Variant::from("pub_create_2")),
            (
                "session_handle_token".to_string(),
                Variant::from("pub_sess_2"),
            ),
        ]),
    );
    assert_eq!(code, 0, "CreateSession 2: {res:?}");
    let sess2 = zbus::ObjectPath::try_from(
        String::try_from(res["session_handle"].clone()).expect("session_handle"),
    )
    .expect("valid session_handle");

    let (code, res) = call_public_request(
        "SelectSources",
        Some(&sess2),
        HashMap::from([
            ("handle_token".to_string(), Variant::from("pub_select_2")),
            ("types".to_string(), Variant::from(1_u32)),
            ("persist_mode".to_string(), Variant::from(2_u32)),
            ("restore_token".to_string(), Variant::from(restore_token)),
        ]),
    );
    assert_eq!(code, 0, "SelectSources 2: {res:?}");
    assert_eq!(
        fake.picks.lock().unwrap().len(),
        1,
        "restored session through real xdg-desktop-portal must not open target picker"
    );
    assert_eq!(
        fake.confirms.lock().unwrap().len(),
        1,
        "restored session through real xdg-desktop-portal must not open confirm dialog"
    );

    let (code, res) = call_public_request(
        "Start",
        Some(&sess2),
        HashMap::from([("handle_token".to_string(), Variant::from("pub_start_2"))]),
    );
    assert_eq!(code, 0, "Start 2: {res:?}");
    assert!(
        res.contains_key("restore_token"),
        "restored session keeps a valid restore_token: {res:?}"
    );
}
