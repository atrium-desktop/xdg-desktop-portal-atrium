# Tessera IPC Wire Protocol

The Portal-owned `atrium-portal-ipc` crate projects Tessera IPC for
compositor-owned portal resources only: settings, capture, picking,
streams, and wallpaper. This page summarizes the wire contract for lookup;
the field-level truth is `crates/atrium-portal-ipc/src/schema.rs`, pinned
by literal JSON fixtures and exercised against the independent test server
in `crates/atrium-portal-ipc/src/testing.rs`. Decision history lives in
[ADR-0004](../adr/0004-portal-ownership-and-runtime-ipc-boundary.md),
[ADR-0005](../adr/0005-screencast-dmabuf-slot-protocol.md),
[ADR-0006](../adr/0006-shm-consumers-switch-to-readback-transport.md),
[ADR-0007](../adr/0007-full-stack-interface-ownership.md),
[ADR-0011](../adr/0011-wallpaper-wire-reconciliation.md),
[ADR-0015](../adr/0015-protocol-29-projection.md), and
[ADR-0024](../adr/0024-protocol-32-projection.md); release mapping
lives in the [Compatibility Reference](compatibility.md).

## Protocol Versions

| Version | Adds | Released Tessera implementing it |
|---------|------|--------------------------------|
| 24 | Base op set below (`Hello`, `GetSettings`/`Subscribe`, `RenewLease`, `CaptureOutput`, `PickTarget`, `PickConfirm`, `PickApp`, `Do`/`Notify`, `StreamOutputStart`/`Stop`, `SetWallpaper`) | `v0.0.11`–`v0.0.14` |
| 25 | Zero-copy dmabuf slot streams (`StreamBufferRelease`) | `v0.0.15` |
| 29 | Output enumeration, connector-addressed stream targets, stream cursor mode, `StreamGeometryChanged`, output picking | `v0.0.16`–`v0.0.21` |
| 32 | Session-scoped virtual extend outputs (`CreateVirtualOutput`, `ResizeVirtualOutput`, `DestroyVirtualOutput`), in-place stream renegotiation (`StreamOutputRenegotiate`), `OutputInfo::kind` | `v0.0.78`+ |
| 46 | Workspace enumeration (`GetWorkspaces`), offscreen workspace stream targets (`StreamTarget::Workspace`), consent remember-choice opt-in (`PickConfirm.remember_label` / `ConfirmedAndRemember`) | Tessera protocol 46+ |

The handshake asks for protocol 46 (`PROTOCOL_VERSION`) and accepts a
downgrade to 24 (`MIN_PROTOCOL_VERSION`); version-gated features key off
the negotiated version. Intermediate upstream protocol versions without
Portal-relevant additions are deliberately not projected.
The connection scope is `atrium-portal`.

## Operations

| Operation | Since | Purpose |
|-----------|-------|---------|
| `Hello` | 24 | Version negotiation, capabilities, scope, optional lease request |
| `GetSettings` / `Subscribe` | 24 | Desktop-preferences snapshot; `SettingsChanged` events |
| `RenewLease` | 24 | Renew the connection lease (`LeaseGrant`) |
| `CaptureOutput` | 24 | Full-output or region capture; PNG payload returned as one sealed memfd |
| `EnumerateOutputs` | 29 | List outputs (connector, primary flag, logical rectangle, and at 32 `OutputInfo::kind`) |
| `GetWorkspaces` | 46 | Snapshot live outputs and workspaces for offscreen workspace streaming |
| `PickTarget` | 24 | Region, pixel, or window picking; output picking (with a connector in the result) at 29 |
| `PickConfirm` | 24 | Capture/consent confirmation; optional `remember_label` checkbox at 46 (`ConfirmedAndRemember`) |
| `PickApp` | 24 (since 14 upstream) | Application picker for `AppChooser` and `OpenURI` |
| `Do` (`Command::Notify` / `Command::DismissNotification`) | 24 | Push notifications into the compositor queue (`Notification` portal) |
| `StreamOutputStart` / `StreamOutputStop` | 24 | Output, window, virtual-output (32), or workspace (46) frame stream; `dmabuf` opts into the protocol-25 slot stream; at 29 the output target takes an optional connector and optional `cursor` mode (`hidden`/`embedded`) |
| `StreamBufferRelease` | 25 | Return a dmabuf slot after the PipeWire consumer released it |
| `CreateVirtualOutput` / `ResizeVirtualOutput` / `DestroyVirtualOutput` | 32 | Manage session-scoped virtual extend outputs for `ScreenCast` |
| `StreamOutputRenegotiate` | 32 | Request in-place stream geometry/format renegotiation |
| `SetWallpaper` | 17 (before the floor) | Apply the wallpaper image at a path the compositor decodes itself; answered by `WallpaperSet` (the authoritative decode-and-swap receipt) or `Error` |

Stream events are `StreamFrame` (at 25, carrying a slot index instead of a
blob), `StreamEnded`, and — at 29 — `StreamGeometryChanged`, after which
the compositor produces no further frames for the stream until the client
restarts it (`StreamOutputStop` + `StreamOutputStart`).

## Transport Invariants

- `CaptureOutput`'s PNG payload travels on the blob channel as one sealed
  memfd. `SetWallpaper` carries no payload: it names a bounded
  (≤4096 bytes), absolute, lexically normalized path, and the client
  mirrors the compositor's rule so a request it would reject never
  crosses the socket. Compositor-side the op is gated on the `control`
  capability, a live lease, an explicit `SetWallpaper` op in the
  connection's scope, and an unlocked session.
- The copy path never memory-maps a non-`DRM_FORMAT_MOD_LINEAR`
  descriptor; frames that would need it are dropped rather than delivered
  scrambled (ADR-0006).
- At protocol 24 a dmabuf frame's descriptor follows its header and is
  mmap-copied once; at protocol 25 the compositor transfers the fixed slot
  table once, in slot order, after `StreamOutputStarted`, and frames then
  reference slots by index with no blob attached.
- Unknown fields inside known responses are ignored; unknown response
  variants and protocol-version mismatches fail closed.

## Source of Truth

- `crates/atrium-portal-ipc/src/schema.rs` — wire types and the
  version-gating constants; its unit tests pin literal v24/v25/v29/v32/v46
  fixtures.
  The wallpaper fixtures were derived by serializing the compositor's own
  schema types and are pinned in both directions
  (`{"type":"SetWallpaper","path":...}` ↔ `{"type":"WallpaperSet"}`).
- `crates/atrium-portal-ipc/tests/` — stream-frame and wallpaper
  conformance tests against the independent server, whose wallpaper
  dispatch mirrors the real gates (control, live lease, explicit scope
  op, valid path, active session).
- `crates/atrium-portal-ipc/src/testing.rs` — the minimal independent test
  server; tests never import the compositor's implementation.
