# Changelog

All notable changes to this project are documented in this file.

> **Project rename.** The portal formerly known as
> **xdg-desktop-portal-aegis** was renamed to
> **xdg-desktop-portal-atrium**. The compositor it pairs with was renamed
> from **Aegis** to **Tessera**. Entries below use the new names; historical
> entries retain the original identifiers. The GitHub repository moved from
> `atrium-desktop/xdg-desktop-portal-aegis` to
> `atrium-desktop/xdg-desktop-portal-atrium`. Environment variables use the
> `ATRIUM_PORTAL_*` prefix (previously `AEGIS_PORTAL_*`). The D-Bus backend
> name is now `org.freedesktop.impl.portal.desktop.atrium`. On-disk vault
> paths (`aegis/secrets/`, `aegis-key-v1:`) are unchanged for compatibility.

## [Unreleased]

## [0.0.43] - 2026-12-18

### Fixed

- **ScreenCast backend `restore_data` (`(suv)`) contract**: `SelectSources`
  and `Start` now exchange persisted restore tokens with `xdg-desktop-portal`
  using the freedesktop `org.freedesktop.impl.portal.ScreenCast` v4+
  `restore_data` tuple `("ATRIUM", 1, token)` instead of raw `restore_token`
  strings. Foreign vendors, unknown versions, and malformed payloads fail
  closed to interactive selection; restoring with `persist_mode` 0 skips
  dialogs without re-issuing a grant, and restored grants are capped to
  `mode.min(persist_mode)`.

## [0.0.42] - 2026-12-18

### Added

- **Tessera IPC protocol 46 projection** (`GetWorkspaces`,
  `StreamTarget::Workspace`, and `PickConfirm.remember_label` /
  `ConfirmedAndRemember`), negotiating down to protocol 24.
- **`org.atrium.Portal.ScreenCastPermissions`** at
  `/org/atrium/Portal/ScreenCastPermissions` (`List`, `Revoke`, `RevokeAll`)
  for auditing and revoking persisted ScreenCast restore grants without
  exposing raw `restore_token` secrets, immediately tearing down live
  sessions backed by revoked tokens.

### Fixed

- **ScreenCast persistence semantics**: `persist_mode` 1 is now strictly
  in-memory per bus-owner lifetime and `persist_mode` 2 persists revokable
  monitor/workspace grants on disk (never windows).
- **Secret locked response code & `EINTR` handling**: a locked sigil vault
  when interactive unlock is unavailable now surfaces as portal error (`2`),
  while user-dismissed unlock remains cancelled (`1`); `write_secret` now
  retries `poll(2)` on `EINTR` within its deadline.
- **Inhibit, Notification, and IPC hardening**: exported `InhibitRequestIface`
  before acquiring the logind lock fd (preventing fd leaks and enabling
  `early_closes`), made `Notification` global cap enforcement atomic, fixed
  `strip_markup` handling of bare `&` characters, logged
  `ScreenCastPermissions` close-dispatch errors, and wrapped IPC codec
  buffers in `Zeroizing`.

### Changed

- Consolidated bounded worker fanout into `atrium_portal_request::worker::ActivePool`,
  deduplicated compositor scoped-lease handshakes and atomic file writes,
  eliminated idle polling in child reaper threads, removed the `open_uri` →
  `app_chooser` sibling-interface import, and replaced `unsafe` `gettid` in
  `Driver` with `OnceLock<ThreadId>`.
- Converged all reference, developer, security, and crate documentation to
  protocol 46 and current runtime contracts, added
  `crates/atrium-portal-cast/README.md`, and extended
  `scripts/version-consistency.sh`.

## [0.0.41] - 2026-12-11

### Fixed

- **Settings IPC links now claim the built-in `atrium-portal` scope.**
  Both the initial `prime_store` query and the settings watcher's event and
  refresh connections now authenticate with `LOCAL_PORTAL_SCOPE`, matching
  Tessera's fail-closed IPC observation contract (Tessera ADR-0304). The
  in-tree IPC test server enforces the same scope requirement on
  `GetSettings` and `Subscribe`.
- **Updated locked `serde` and `serde_json` crates** off yanked `serde 1.0.229`
  and vulnerable `serde_json 1.0.151` (RUSTSEC-2026-0650, RUSTSEC-2026-0659)
  so `cargo deny check` passes cleanly.

## [0.0.40] - 2026-11-28

### Security

- **`Request.Close` now applies caller admission.** The shared `Request`
  object — used by Screenshot, ScreenCast, FileChooser, Access, Account,
  AppChooser, OpenURI, Background, Wallpaper, Print, and Secret — was the one
  served method without the frontend check that every other interface and the
  `Inhibit`/`Session` close objects already applied. `Close` cancels the
  request it names, and request handles are derived from the client's own
  token (`/…/request/<sender>/<token>`), so they are guessable: any same-user
  process could dismiss another application's consent dialog, abandon its
  FileChooser, or short-circuit a pending `RetrieveSecret`. The refusal is
  now an `AccessDenied` from admission, as it is everywhere else.
- **A `Background` autostart argument can no longer inject a desktop-entry
  key.** `commandline` arguments were rejected only for NUL, so an argument
  containing a newline was copied verbatim into the generated
  `Exec=` line and the rest of it started a fresh key — `Exec=`, `Hidden=`,
  anything — in `$XDG_CONFIG_HOME/autostart/<app_id>.desktop`, a file every
  autostart implementation executes at login. That turned a sandboxed
  application's background request into unsandboxed code execution at the
  next login. Control characters are now refused, as `app_id` and the
  notification ids already were.

### Fixed

- **A failed `NameOwnerChanged` subscription no longer leaves a zombie
  backend holding the bus name.** If the match rule could not be installed,
  the watcher thread returned while the process kept serving under
  `org.freedesktop.impl.portal.desktop.atrium`. D-Bus activation cannot
  replace a process that still owns its name, so from the first frontend
  restart onwards every call on every interface was refused (admission matches
  the frontend's unique name), and mode-2 restore tokens, orphaned ScreenCast
  sessions and logind inhibitions were never reclaimed again. The process now
  exits so activation starts a fresh backend, and the re-subscribe loop backs
  off instead of spinning.
- **A transient bus error no longer blanks admission.** Seeding the caller
  guard treated every failure as "the frontend is absent", so one unanswered
  `GetNameOwner` refused every caller until the next ownership change — which,
  if the frontend never restarted, never came. Only `NameHasNoOwner` clears
  the guard now; an unknown answer keeps the last observed owner, and a unique
  bus name is never reused, so a stale entry cannot admit anyone else.
- **`Print` no longer waits on `lp` without a bound.** `lp` is a CUPS client,
  so an unreachable or wedged scheduler blocks on *its* connect timeouts, not
  ours. Each such call parked a print worker and kept its spool file alive, so
  32 broken configurations exhausted `MAX_ACTIVE_PRINT_REQUESTS` for the
  lifetime of the daemon. The submission is now bounded, killed and reaped,
  and reported as a failure rather than claiming the job was queued.
- **Notification delivery is bounded before the thread is spawned.** Each
  `AddNotification` spawns a thread that holds a compositor connection for the
  IPC timeout, and the id caps that were checked inside that thread let a
  burst spawn an unbounded number of them. Deliveries in flight are capped at
  eight now, checked before the spawn.

### Changed

- **`scripts/install.sh` honors an absolute `--datadir`.** The D-Bus service
  file was written to `$prefix/$datadir` while every other file used the
  resolved directory, so `--datadir /usr/share` staged it under
  `stage/usr/usr/share` and the backend was silently not activatable. The
  script also refuses to install a service file with an unsubstituted `@…@`
  placeholder, sets the package's file and directory modes independently of
  the caller's `umask`, installs `LICENSE`, accepts `--opt=value`, and honors
  `CARGO_TARGET_DIR` (failing loudly when `--no-build` has no artifact to
  install).
- **The toolchain is pinned to `1.89.0`** in `rust-toolchain.toml` instead of
  floating on `stable`, matching the workspace `rust-version` and the MSRV CI
  job, so release artifacts are reproducible across upstream stable bumps.
- **`cargo deny` now fails on yanked crates and on wildcard requirements**
  (`advisories.yanked = "deny"`, `bans.wildcards` back at its default), and
  `pin-project-lite` was updated off the yanked `0.2.17`.

### Development

- The install script's package staging is asserted in CI the way it is
  released: the portal metadata, the file modes, the LICENSE, an absolute
  `--datadir`, and the absence of template placeholders. The previous
  `test -z "$(find stage -path '*pam*' …)"` check could never fail and is
  gone.
- `scripts/setup-dev.sh` sets an absolute `core.hooksPath`, and the
  pre-commit hook now catches a companion Git source, a `../` path
  dependency, and a Tessera crate from the registry, rather than only the two
  literal spellings it used to know.
- The public-frontend prerequisite probe names the real cause when a
  `dbus-daemon` is built for systemd-only activation, instead of reporting an
  anonymous timeout.
- The release checklist and `CONTRIBUTING.md` run `cargo nextest`, match CI's
  `--profile ci` / `--all-features` flags, and no longer point at the
  removed optics toolchain, the retired `docs/dev/documentation/` tree, or
  `cargo test` for workspace tests.

## [0.0.39] - 2026-11-27

### Changed

- **Companion runtime floor: arca `v0.2.18` and sigil `v1.4.3`.** The
  FileChooser and Secret contracts are aligned as a clean break
  ([ADR-0030](docs/adr/0030-companion-contract-hardening-and-clean-break-alignment.md)).
  An older arca speaks the retired v6 envelope, so every FileChooser
  request fails with code 2. An older sigil answers a locked vault with
  code 1 instead of prompting for unlock, and does not verify that the
  caller is the portal. Upgrade them together with the portal.
- **arca is spoken to exclusively over contract v1.** The flat
  `{"version":1,"request":…}` / `{"version":1,"response":…}` envelopes are
  the only accepted shape; a legacy v6 multi-prompt reply is rejected.
  arca now owns `save_files` path synthesis and returns one final path per
  suggested name, and the backend enforces that exact count.
- **sigil's socket honors `SIGIL_SOCKET_PATH`.** The variable takes
  precedence over `$XDG_RUNTIME_DIR/sigil/native.sock`, matching the sigil
  daemon's own resolution; with neither set, retrieval fails closed. Both
  must be absolute: a relative override is refused and a relative runtime
  dir is ignored.
- **A desynchronized vault answers `RetrieveSecret` with code 2.** sigil's
  `STATUS_DESYNCED` is decoded and logged with `sigil recover` guidance
  instead of surfacing as an unexpected response.
- **sigil responses are decoded strictly.** Each status must carry exactly
  its own payload shape. Padded empty-body statuses, an empty secret, an
  access-denied or error status without its message, and trailing bytes
  after a message all fail closed.
- **The arca child receives `SIGTERM` before `SIGKILL`.** Termination
  allows a 250 ms grace window, then escalates and reaps the child.

### Fixed

- **A failed ScreenCast no longer stalls every other ScreenCast request.**
  The cast's PipeWire context loaded libpipewire's realtime module, which
  asks RTKit or the frontend's Realtime portal for a priority with a
  blocking D-Bus call on its own thread. Tearing the context down joins that
  thread, so an unanswered call held the screencast worker — and every
  queued `SelectSources`, `Start`, and session close behind it — for up to
  the D-Bus timeout, and a cast that failed (for example on a mismatched
  geometry restart) kept its compositor stream open for as long. The cast
  context now sets `module.rt = false`; it republishes already-rendered
  frames and gains nothing from realtime scheduling.
- **A slow ScreenCast teardown no longer delays other sessions.** Closing a
  session joined its cast thread on the screencast dispatcher, and that
  teardown's compositor calls are bounded only by their 15-second timeout
  each. Teardown now runs on its own thread; the dispatcher only detaches
  the session, and `Closed` is still emitted once the cast has stopped,
  including when a second close arrives while the first is in progress.
- **A chooser that leaves a process holding its pipes no longer wedges
  FileChooser.** After arca exits, its pipes get a two-second grace to reach
  EOF; a lingering descendant fails the request with code 2 instead of
  blocking the worker indefinitely.
- **`Request.Close` now cancels a `RetrieveSecret` waiting on sigil.** The
  sigil response is read in 50 ms slices that check for cancellation, so a
  closed request answers 1 within one slice and closes the socket — sigil
  sees EOF and abandons its unlock prompt — instead of holding a worker for
  up to the 300-second liveness floor.
- **A FileChooser request near the size cap is refused up front.** The
  backend measured the bare request against the 1 MiB cap while arca
  measures the complete stdin line, so a request within the envelope's
  overhead of the cap passed validation and then failed inside arca. The
  backend now measures the exact bytes it writes and answers such a request
  with `InvalidArgs` before spawning arca.
- **A FileChooser child that never reads its request no longer blocks
  `Request.Close`.** The request is written on its own thread, so a child
  stalled before reading `stdin` cannot wedge the cancellation poll.
- **A malformed arca reply with non-ASCII output no longer panics the
  FileChooser worker.** The stdout preview in the error message is cut on a
  character boundary.

### Removed

- **`atrium_arca_contract::FileChooserRequest::finish_paths`.** Path
  synthesis for `save_files` belongs to arca; consumers of the contract crate
  must not re-derive final paths.
- **The unused `serde` and `serde_json` dependencies of
  `atrium-portal-secret`.**

### Development

- Every workspace crate inherits `[workspace.lints]`, so
  `undocumented_unsafe_blocks` and `missing_debug_implementations` now
  cover `atrium-portal-ipc`, `atrium-portal-request`, and
  `atrium-portal-secret` as well.
- Test temporary directories come from `tempfile`, created atomically with
  private permissions, and are removed when the test process exits
  (`ATRIUM_PORTAL_E2E_KEEP` keeps them). They previously leaked on every run.
- The isolated PipeWire stack no longer touches the machine's hardware or the
  user's session state. Its WirePlumber runs an `atrium-portal-test` profile
  with audio, Bluetooth, and video-capture monitors disabled, and both daemons
  get private config and state directories. Parallel test stacks probing the
  real sound card could wedge the kernel driver and leave unkillable
  WirePlumber processes until reboot; the `audio_stack_is_wedged` skip that
  papered over this is gone.
- The private test bus runs with a sandboxed home and runtime directory, so a
  service it activates for the public-frontend tests never writes the user's
  permission store or mounts over `$XDG_RUNTIME_DIR/doc`.
- The public-frontend prerequisite probe reports the real reason. It treated
  the bus's immediate `ServiceUnknown` reply for a made-up name as "no
  activation helper", so those tests could never run anywhere. It now
  activates `PermissionStore` and `Documents` themselves with a bounded wait.
- The PipeWire media tests pass again; ten had failed since `v0.0.38`.
  Their fixtures dropped the D-Bus connection that owns the ScreenCast
  session, so the daemon correctly reclaimed it, and they kept the portal
  frontend name while running an in-process PipeWire consumer, which
  PipeWire's `module-portal` then treated as the portal itself. Fixtures now
  keep the connection for the test's lifetime and release the frontend name
  once the cast has started.

## [0.0.38] - 2026-10-31

### Security

- **`app_id` can no longer be forged by calling the backend directly.** Every
  backend method takes `app_id` as a plain string and nothing in the protocol
  proves it, so an unprivileged caller could name any application. That is
  cosmetic for some interfaces and severe for others: `app_id` is rendered into
  compositor consent text, keys `Background`'s autostart file, binds ScreenCast
  restore tokens, and — the sharp end — is the *subject* the Secret portal
  derives a per-application master secret for. Any same-user process able to
  reach the service could have asked for another application's master secret by
  typing its name and read every credential it stored.

  The backend is now a private service: every served method requires the
  message sender to be the unique bus name owned by the portal frontend
  (`org.freedesktop.portal.Desktop`), which resolves the sandboxed
  application's identity itself. The check is an in-memory comparison against a
  cache maintained from `NameOwnerChanged`, so it can neither block the
  connection's runtime nor re-enter it, and it fails closed when the frontend is
  absent. `SECURITY.md` records the boundary, and
  `tests/admission.rs` asserts both the refusal for an ordinary peer and the
  acceptance for the name's owner.
- **The standing constraint that follows:** properties cannot apply admission
  (zbus refuses a property accessor that takes a message header), so a property
  may only ever carry a protocol constant or a non-secret policy flag. The
  currently exposed properties are pinned by a test.

### Fixed

- **`Inhibit` no longer panics and hangs its caller.** The logind round trip
  was made through `atrium_portal_request::block_on` inside the served method.
  zbus 6 runs interface methods as tasks on the connection's own runtime, so
  that call waited for the very thread it was on: `zruntime` panicked the
  dispatch task, the client hung until its own timeout, and — because the panic
  fired before logind was asked — the inhibition silently never happened. Every
  idle/suspend inhibit request was affected, i.e. the common "keep the screen
  awake" path. The client seam is now asynchronous and the logind call is
  awaited on a connection configured with a 10-second `method_timeout`, so the
  connection keeps serving and an unanswering logind fails truthfully instead
  of hanging indefinitely. The `Request` object is also exported *before* the
  lock is taken, so the `Close` that releases the inhibition always exists;
  a `Close` arriving inside that window is recorded and releases the inhibition
  the call is about to store.
- **`RetrieveSecret` can no longer stall the whole daemon.** The sigil round
  trip ran inside the served method with no socket timeout. sigil prompts for a
  password when the vault is locked, so a locked vault pinned the connection's
  runtime for as long as the user took — and a wedged sigil pinned it forever.
  Every other interface (Settings, ScreenCast, FileChooser, …) stopped
  answering for the duration. Retrieval now runs on a supervised worker behind
  the same `dispatch` shape every other blocking interface uses, and the sigil
  socket has a bounded read/write timeout that reports a typed error instead of
  waiting. Writing into the caller-supplied descriptor is bounded on readiness
  (5-second poll) so an undrained pipe cannot block the task thread.
  `Request.Close` is honoured both before the request reaches sigil and after
  it answers, so a caller that gave up gets response code 1 rather than a
  secret it no longer wants.
- **Mode-2 ScreenCast restore tokens are strictly bound to their creator.** In
  addition to matching `app_id`, memory-resident restore tokens are validated
  against the caller's unique bus name (`owner`), preventing another connection
  from redeeming an in-memory token grant. Mode-2 tokens vanish when the owner
  leaves the bus.
- **`Session.Close` no longer blocks the connection runtime.** It was the one
  interface method using a blocking `send` on a bounded queue instead of
  `try_send`. A full screencast queue therefore stalled every interface sharing
  the connection until the worker drained a job. A full queue is now handed to
  a single process-wide deferred-close pump, so `Close` answers immediately and
  teardown still cannot be dropped.
- **A panicking connection-driver job no longer kills the driver thread.** The
  thread is the connection's only pump, so losing it stranded every interface
  at once. Jobs are now isolated, and `Driver::call` bounds its wait instead of
  hanging forever on a wedged driver.
- **The minimum-supported-Rust clippy gate passes again.** Two `SAFETY`
  comments in `atrium-portal-cast` sat *inside* their `unsafe` blocks, which
  clippy 0.1.89 (the MSRV toolchain) does not recognise; CI's `msrv` job failed
  on them while stable passed.
- **Temporary file creation in `Background` and `mimeapps` is hardened.**
  `write_autostart_entry` and `set_default_app` previously used predictable
  PID-based temporary names with `std::fs::write`, which follows existing files
  and symlinks. Both now use unique 64-bit random suffixes with exclusive
  creation (`create_new(true)`, `O_CREAT | O_EXCL`), ensuring a pre-planted file
  or symlink is refused rather than written through.
- **Launched applications are reaped.** `atrium-portal-apps` documented that
  "`SIGCHLD` is ignored process-wide", but no such handling existed anywhere in
  the tree: every `OpenURI`/`OpenFile` launch dropped its `Child`, so a resident
  daemon accumulated one zombie per open request for the life of the session. A
  single reaper thread now collects them.

### Security

- **The ScreenCast restore store is read without following symlinks.** The
  writer already used an `O_NOFOLLOW`-verified directory, but the reader used
  `std::fs::metadata`/`read`, which follow. Since a restore token skips every
  consent dialog, another process of the same user could substitute a token
  file the daemon never wrote and obtain capture without a prompt. Reads now
  use the same discipline as writes (`O_NOFOLLOW`, regular-file and owner
  checks, bounded length) and treat anything else as "nothing stored".
- **Bounded the compositor-announced dmabuf slot count.** The slot count sized
  a `Vec` before a single descriptor was read, so `u32::MAX` in a 40-byte reply
  asked for tens of gigabytes. It is now validated against a bound first. (The
  sigil payload length was already bounded before this change.)
- **`percent_decode` no longer panics on a multi-byte character.** It sliced a
  `&str` at `index + 1..index + 3`, which is not a char boundary when the byte
  after `%` begins a multi-byte character. Current callers reject such URIs
  before reaching it, so this was latent rather than reachable; it is fixed at
  the byte level so a future reordering cannot expose it.

- **ScreenCast sessions and logind inhibitions are reclaimed when their owner
  leaves the bus.** A client that crashes never sends `Session.Close`, so its
  session kept a compositor capture — and one of the 16 live-cast slots — until
  the portal restarted, and its `Inhibit` kept a logind lock for the session.
  The `NameOwnerChanged` watcher now reclaims both. Session teardown is
  idempotent, so the GC and a racing `CloseSession` cannot leave an exported
  object behind or skip the `Closed` signal.
- **The bus-name watcher no longer dies on a lag.** One burst of bus traffic
  used to end the watcher for the life of the process, silently disabling every
  reclamation above; it now re-subscribes.
- **A wedged cast can no longer grow the deferred-close queue without bound.**
  The pump's channel is bounded, and its enqueue is non-blocking — it runs on
  the connection's runtime, so a blocking send there would reintroduce the stall
  the pump exists to prevent.
- **The Wallpaper reader refuses non-regular files.** `File::open` on a FIFO
  blocks until a writer appears, so a caller could park all 32 wallpaper task
  threads by naming a FIFO and never writing to it, permanently refusing every
  later wallpaper request. The read is now `O_NONBLOCK|O_NOFOLLOW` and requires
  a regular file.

### Documentation

- **`docs/reference/portal-support.md`** records how the Secret and Inhibit
  interfaces stay off the connection's runtime.

## [0.0.37] - 2026-10-31

### Changed

- **Migrated to zbus 6 ([ADR-0029](docs/adr/0029-zbus-6-migration.md)).**
  `cargo deny check` reported three unmaintained advisories
  (RUSTSEC-2026-0370/0371/0372) against `zvariant`, `zvariant_derive`, and
  `zbus_names`. Their remedy is the zbus 6 upgrade: those crates were absorbed
  into `zbus` and receive no further fixes as standalone packages. The workspace
  now depends on one D-Bus family instead of four, and `cargo deny` reports
  `advisories ok` with no ignore list.
  - zbus 6 removed the blocking API, so the daemon gains
    `atrium_portal_request::driver`: one thread per connection stays in
    `block_on` for the process lifetime, and synchronous interface methods hand
    work to it. A per-call `block_on` would deadlock, because an interface
    method runs *inside* the connection it would wait for.
  - `Value` became `Variant` and `OwnedValue` became `OwnedVariant`; the
    deprecated `zbus::zvariant` alias is not used.
  - Integration tests use a client-side facade (`tests/common/bus.rs`), which
    is the correct shape for callers rather than servers.
- **MSRV is now Rust 1.89**, which zbus 6 requires. CI, the install guide, the
  release checklist, and the compatibility reference move together.

## [0.0.36] - 2026-10-31

### Fixed

- **A panicking interface worker no longer disables its interface
  ([ADR-0028](docs/adr/0028-supervised-workers-and-test-isolation.md)).** Each
  of the daemon's eleven workers now runs under `atrium_portal_request::Supervisor`:
  a panic costs the in-flight request only, and the next request is served by a
  restarted worker over the same queue. Previously the worker's channel
  disconnected on panic and every later request on that interface answered
  "worker is gone" until the process restarted — which, for a D-Bus-activated
  resident daemon, meant until the session ended.
- **No request path panics on a compositor protocol violation.** The five
  `unreachable!()` arms in the stream-message decoder and the settings-watch
  loop's `unreachable!()` now report the mismatch as an error. A `type` tag and
  the enum variant it decodes into are two discriminants, and a resident daemon
  must not abort when they disagree.
- **Autostart entry creation derives its directory without `expect`.** The path
  builder and the directory now come from the same expression, so the invariant
  is structural rather than asserted in a request path.
- **The FileChooser response arm no longer carries a panic path.** It matched
  `Selected` and then re-destructured the response with `unreachable!()`; the
  arm now destructures once. With this, no request path in the workspace
  contains `unwrap()`, `panic!()`, or `unreachable!()`.

## [0.0.35] - 2026-10-31

### Fixed

- **The test suite no longer leaks processes.** Both `PrivateBus` helpers
  armed only a `Drop`-based kill, so a test killed for exceeding its timeout
  left its `dbus-daemon` running; a full run accumulated four orphans per
  invocation, and a long-lived leak eventually left `wireplumber` stuck in
  uninterruptible ALSA I/O, which degraded every later PipeWire test into a
  timeout. The bus is now armed with `PR_SET_PDEATHSIG` in the child, the
  isolated PipeWire/WirePlumber/GStreamer stack is armed the same way, and a
  machine whose audio stack is already wedged reports a skip with the reason
  instead of waiting out the timeout.
- **The public-frontend tests skip truthfully.** They waited 10 s for
  `org.freedesktop.portal.Desktop` and failed when it never appeared; the real
  cause is that a private `dbus-daemon` has no service-activation helper, so
  the frontend blocks on `StartServiceByName` for `PermissionStore` and
  `Documents` and then aborts with "No document portal". A millisecond-scale
  probe of the bus now decides this up front.

## [0.0.34] - 2026-10-31

### Changed

- **Every interactive prompt now reaches the component that owns it ([ADR-0026](docs/adr/0026-prompter-process-retirement.md)).**
  The legacy `atrium-portal-prompter` process is retired, not merely unbuilt:
  consent (Account, Access, Background, Wallpaper preview) is compositor
  `PickConfirm` chrome, application choice (AppChooser, OpenURI) is `PickApp`,
  ScreenCast source/target selection is `PickTarget`, and notifications are
  `Command::Notify` on the compositor's own queue. The wire projection gains
  `PickApp`/`AppPicked`, `Do`/`Command` (`Notify`, `DismissNotification`), and
  their test-server handlers. On a conforming install these prompts previously
  resolved to a missing-binary error, because the crate ADR-0021 kept for
  compatibility declared no `[[bin]]`.

### Removed

- **`org.freedesktop.impl.portal.DynamicLauncher` ([ADR-0026](docs/adr/0026-prompter-process-retirement.md)).**
  Its backend surface is an editable launcher form, and no companion component
  owns a form surface. The interface is no longer advertised or routed; the
  frontend now reports a truthful capability gap instead of failing a dialog
  that could not be rendered.
- **`atrium-portal-prompter` ([ADR-0026](docs/adr/0026-prompter-process-retirement.md), [ADR-0027](docs/adr/0027-arca-chooser-contract-crate.md)).**
  Replaced by `atrium-arca-contract`, which defines only the `arca
  --chooser-prompt` FileChooser stdio contract with its own
  `ARCA_CONTRACT_VERSION` (restarting at 1). `ATRIUM_PORTAL_PROMPTER` is gone;
  `ATRIUM_FILE_CHOOSER_PROMPTER` overrides the arca executable.

### Fixed

- **Consent, application choice, source choice, and notifications work again.**
  All of them previously failed with "atrium-portal-prompter was not found".
- **`OpenURI` now answers to its specification name.** zbus derived the D-Bus
  member from the Rust identifier and exported `OpenUri`, while the interface
  defines `OpenURI`; the frontend's call therefore resolved to
  `UnknownMethod`. The member name is now pinned explicitly. This predates the
  prompt work and was found by the new end-to-end test.
- **Prompts degrade on compositors that predate them.** `PickConfirm`
  (protocol 16) and `PickApp` (protocol 14) are gated on the version the
  handshake actually negotiated, so a protocol-24 peer is never sent an op it
  cannot parse; the interface answers the portal's failure code instead of
  failing obscurely. The independent test server models the same refusal.

### Changed (structure)

- **Workspace crate topology ([ADR-0025](docs/adr/0025-workspace-crate-topology.md)).**
  A crate now exists only for an isolation boundary or an independent consumer:
  - `atrium-portal-cast` takes the PipeWire producer stream, becoming the
    repository's only native-library and `unsafe` boundary; the daemon no
    longer links `libpipewire`.
  - `atrium-portal-apps` takes freedesktop Desktop Entry, MIME Apps, and `Exec`
    resolution out of the daemon, giving it a unit-test and fuzz surface with
    no daemon process.
  - `atrium-portal-runtime` is renamed `atrium-portal-request`: it owns the
    portal `Request` lifecycle and nothing else.
  - ScreenCast's session registry and restore-token store move into
    `src/screencast/`, because deleting ScreenCast must delete them.
  - `src/files.rs` is dissolved into `fsx::atomic`, `uri`, and the Screenshot
    cache.
- **Workspace lint policy.** Every member inherits one `[workspace.lints]`
  table, and crates with no `unsafe` carry `#![forbid(unsafe_code)]`. The new
  `undocumented_unsafe_blocks` deny makes every `unsafe` block justify itself.

## [0.0.33] - 2026-10-30

### Added

- **Protocol-32 projection ([ADR-0024](docs/adr/0024-protocol-32-projection.md)).**
  The `atrium-portal-ipc` projection is re-baselined to Tessera IPC protocol 32
  (negotiating down to 24) and gains session-scoped virtual extend outputs:
  `CreateVirtualOutput` / `ResizeVirtualOutput` / `DestroyVirtualOutput`, the
  in-place `StreamOutputRenegotiate`, and `OutputInfo::kind`
  (`internal`/`external`/`virtual`, omitted for external). Literal fixtures were
  produced from the compositor's own schema types, and the independent test
  server answers all four operations behind the real dispatch's gate order.

## [0.0.32] - 2026-09-06

### Added

- **sigil-wire-v2 binary protocol and zero-allocation hardening ([ADR-0023](docs/adr/0023-sigil-wire-v2-binary-protocol-and-zero-allocation-hardening.md)).**
  Upgraded native IPC communication with the `sigil` vault daemon from JSON over
  a length-prefixed stream to the zero-allocation `sigil-wire-v2` binary framing format,
  removing transient dynamic heap allocations from the secret retrieval dispatch path.

## [0.0.31] - 2026-09-05

### Added

- **Stateless deterministic secret pipeline and memory hardening ([ADR-0022](docs/adr/0022-stateless-deterministic-secret-pipeline-and-memory-hardening.md)).**
  Application secret memory buffers are wrapped in `zeroize::Zeroizing` to ensure
  deterministic zeroization upon pipe transfer completion or drop.
- **Resilient FileChooser option decoding.** Extended `files`, `current_file`, and
  `current_name` option parsers to accept both byte arrays (`ay`) and UTF-8 strings (`s`).
- **PATH-based `arca` binary discovery.** The FileChooser prompter runner now searches
  the runtime `$PATH` in addition to sibling and standard system directories.

## [0.0.30] - 2026-09-05

### Added

- **Tessera desktop portal configuration (`tessera-portals.conf`).** Added canonical
  `tessera-portals.conf` routing configuration to match `XDG_CURRENT_DESKTOP=tessera`
  exported by the Tessera compositor, while retaining `atrium-portals.conf` compatibility.
- Declared `UseIn=tessera;atrium;` in `contrib/xdg-desktop-portal/portals/atrium.portal`
  so `xdg-desktop-portal` frontend discovers and admits the Atrium portal backend
  under standard Tessera sessions.
- Updated `scripts/install.sh` to install `tessera-portals.conf` alongside `atrium.portal`
  and `atrium-portals.conf`.

## [0.0.29] - 2026-09-05

### Changed

- Version bump for companion ecosystem alignment (optics v0.0.34, headless contract stability).

## [0.0.28] - 2026-09-04

### Changed

- **Headless portal architecture and Optics retirement (ADR-0021).** The portal
  is now a 100% headless daemon. All user-facing prompt surfaces are delegated to
  companion runtime components (FileChooser to Arca, Secret to Sigil, target
  picking and confirmation to Tessera). The in-tree Optics UI implementation,
  `.cargo/optics-local.toml`, and all optics dependencies (`flux`, `lens`,
  `iris`) are retired from the workspace.
- **Removed the Meson packaging layer.** The workspace is pure Rust, so
  `scripts/install.sh` now builds with Cargo and installs the two private
  executables, the generated D-Bus service file, and the portal metadata,
  honoring `DESTDIR` for staged packaging. The vestigial configure-time
  `libpipewire`/`libspa` dependency checks are gone (nothing links them;
  PipeWire remains a target-session runtime requirement). Meson remains a
  CI dependency only for building the optics C libraries.
- **Secret vault delegation to sigil (ADR-0020).** The portal delegates
  secret storage, unlock, and lock-state authority to the sigil daemon and
  owns only the `org.freedesktop.impl.portal.Secret` projection onto its
  native IPC socket. The embedded vault, the `pam_atrium` PAM module, the
  session-lock watcher, and the PAM token derivation are removed; sigil
  owns `pam_sigil` and its logind lock listener. Deployments must run the
  sigil daemon for the Secret portal to serve secrets.
- The FileChooser prompt binary is now located as `arca`
  (`arca --chooser-prompt`), following the Lantern → Arca rename.
- Removed the Meson `pam` build option and the `pam` mode of
  `scripts/meson-cargo-build.sh`.
- Fixed the rename-commit drift in the test fixtures
  (`default=tessera` → `default=atrium`, matching `UseIn=atrium`), which
  had broken every public-frontend end-to-end test and every portal
  routing metadata test.

### Removed

- The optics dependencies (`flux`, `flux-sys`, `lens`, `lens-sys`, `iris`,
  `iris-sys`), `image`, and `mime_guess` workspace dependencies, along with
  `.cargo/optics-local.toml` and `scripts/optics-release-ref.sh`.
- The obsolete vault-related workspace dependencies (`argon2`,
  `chacha20poly1305`, `hkdf`, `sha2`) and the unused dev-dependencies of
  the backend crate.

## [0.0.27] - 2026-08-30

### Changed

- Promoted Optics dependencies to `v0.0.32` and aligned UI components with the updated Optics/Lens box model and layout APIs.

## [0.0.26] - 2026-08-29

### Changed

- Promoted the Optics dependency set from `v0.0.28` to `v0.0.29` and
  adopted its shared typed Flux/Lens/Iris FFI seams. The prompter no longer
  re-types device or image handles across independently generated bindings.
- CI now runs unit and integration tests through nextest, retaining a
  separate documentation-test pass.

## [0.0.25] - 2026-08-25

### Changed

- Promoted Optics dependencies from `v0.0.27` to `v0.0.28`: the layered
  backdrop material compositor and table scroll row hit-test repair in lens.

### Added

- **GTK bookmarks and sidebar places in the file chooser.** The file chooser now loads and parses bookmarks from `$XDG_CONFIG_HOME/gtk-3.0/bookmarks`, categorizes sidebar places into standard and pinned sections, and renders compact sidebar rows.

## [0.0.24] - 2026-08-24

### Changed

- **The secret vault master key is now retained across session locks and suspend.** Master keys are bound to the user login session and protected with `mlock` and `MADV_DONTDUMP` in memory, preventing credential wipes and cookie database resets in sandboxed applications (e.g. Chromium / Flatpak Chrome) during screen locks.
- **PAM token watching is now event-driven via Linux inotify.** Replaced the 500ms polling loop with inotify watching `/run/user/<uid>`, eliminating latency and race conditions when sandboxed applications launch immediately upon startup.
- **Simplified vault commitment structures.** Removed dead legacy item structures in `aegis-portal-secret`, keeping the Poly1305 commitment validation pure while retaining 100% backward compatibility with on-disk collections.

## [0.0.23] - 2026-08-24

### Changed

- Promoted the Optics dependency set from `v0.0.26` to `v0.0.27`, matching the installed C libraries. v0.0.27 is binary-compatible (patch release on the `0.0` soname); it repairs the glyph-atlas page-0 image leak on `atlas_clear` (a 16 MiB dedicated `VkDeviceMemory` per clear, the leak that grew the prompter's RSS over long sessions with CJK input) and two lens ghost-snapshot defects (a ghost-only fade stalling once the base tree was clean; snapshot command counts corrupting the heap under OOM truncation).

- **The secret vault's lock state now follows the desktop's session lock boundary instead of a 15-minute idle timer** ([ADR-0019](docs/adr/0019-vault-lock-follows-the-session-lock-boundary.md)). The backend subscribes to logind's `Session.Lock`/`Session.Unlock` signals (and `PrepareForSleep`) and zeroizes the vault master key when the session locks or the system suspends, re-unlocking when it returns. The old watcher measured "no app read a secret", not "the user left": it locked mid-session while the user worked and held the key in RAM through a real screen lock, and on a keyfile-mode vault its unlock prompt could never succeed (there is no password to type).
- Keyfile-mode vaults re-unlock from `vault.key` when the session returns — silently, with the same fail-closed validation as startup — so a locked keyfile vault no longer produces a dead-end password prompt for waiting `RetrieveSecret` callers; the request is served from the keyfile.
- Password-mode vaults stay locked when the session returns and are re-opened by a PAM token or the masked prompt; the PAM-token watcher now runs for the daemon's lifetime (it previously exited permanently when the vault happened to be unlocked at startup, so tokens planted after a later lock were never consumed).
- A lock now dismisses unlock requests queued behind the prompt instead of answering them from a vault the user never re-authorized after the lock.

## [0.0.22] - 2026-08-23

### Fixed

- **Screencast frames carried a zeroed timestamp/sequence header on the Ubuntu 24.04 baseline.** Two independent defects, both reproduced against the documented PipeWire 1.0.5 / WirePlumber 0.4.17 baseline and both invisible on current PipeWire:
  - PipeWire 1.0.x zeroes the `type` field of every `struct spa_meta` in a pool buffer's meta array once the buffer has been through a consumer-return round trip. The portal's publish path resolved `SPA_META_Header`/`SPA_META_VideoDamage` through the live array, so the first frame carried a correct PTS/sequence and every reused buffer shipped a zeroed header — consumers (OBS, encoders) read sequence 0 and PTS 0 forever. The portal now snapshots each buffer's meta array in `add_buffer` (data pointer + size per type) and resolves metas through that snapshot, attaching Header/VideoDamage to a reused buffer exactly as to a fresh one.
  - The copy path's free-buffer pool reused buffers last-returned-first (a `Vec` tail pop). That rewrites the very buffer the consumer just gave back, collapsing the negotiated pool to an effective depth of one: a continuous stream visibly dropped every other frame on PipeWire 1.0.x, where the consumer observes a buffer only after the next write has already replaced its contents. The pool now dequeues oldest-first (`VecDeque`), restoring the full negotiated depth as a real pipeline.
  - The multi-frame cadence test's own consumer offered `SPA_PARAM_Meta` pods in an order PipeWire 1.0.x's ParamMeta merge drops the Header offer from the negotiated layout entirely; the test consumer now offers Header first (verified: the layout then carries `[Busy, Header, VideoDamage]` where the previous order yielded `[Busy, VideoDamage]`).

## [0.0.21] - 2026-08-23

### Fixed

- The prompter child's stderr is now teed — forwarded live to the daemon's stderr as before, with its tail retained for failure reporting — so a prompter the dynamic loader refuses (exit 127, the signature of an optics soname bump landing without a prompter relink) answers the portal request with the loader's own line naming the missing library instead of a bare "exited with exit status: 127 and no response".
- The notification daemon's death no longer wedges notifications permanently: the live-id map is cleared when the exited daemon is reaped, so a crashed daemon cannot fill the 256-id cap with ids whose cards died with it.
- A `Request.Close` racing the backend's reply can no longer leave a stale cancellation marker in the request tracker (which would both leak one string per race and misreport a later request reusing the handle as cancelled): markers are only recorded while the request is still being served.

### Changed

- The Optics dependency set moved from the v0.0.19 tag to v0.0.26, matching the installed C libraries; the prompter now links `lib{flux,iris,lens}.so.0.0` (the major.minor compatibility boundary introduced by optics v0.0.25) instead of the retired `lib*.so.0` sonames. v0.0.26 is binary-compatible (patch release on the `0.0` soname); it brings the canvas hot-path lock elision and the continuous Wayland scroll channel.

## [0.0.20] - 2026-08-20

### Added

- Prompt dialogs now follow the compositor's desktop preferences: the prompter request (contract v6) carries an appearance snapshot — colour scheme, accent colour, high contrast, reduced motion — projected from the backend's settings store, fixing dialogs that previously guessed the scheme through a GNOME-only gsettings query and never saw the compositor's accent or contrast (ADR-0018).
- Notification cards re-skin live when desktop preferences change: the notification stream grows to v2 with a `set_appearance` command the settings watcher pushes to the running daemon.
- Content-adaptive window sizing for the permission-style dialogs: confirm, secret, and launcher-editor windows are measured from their actual text through the same headless lens context that renders them, bounded by new design tokens, and pinned to their content size as a compositor minimum; the chooser and file-chooser windows gain explicit minima.
- Finder-style material layering in the FileChooser: the places rail and preview plate render as translucent bands with hairlines and popover/card radii over the opaque browsing plane, and the overwrite modal dims with the design system's scrim.
- High-contrast restyling: text, strokes, fields, hover washes, and the modal scrim deepen when the compositor requests contrast; the accent and selection wash follow a published accent colour; reduced motion reaches lens.

### Changed

- Process contract version 5 → 6 and notification stream version 1 → 2; backend and prompter must deploy together (the version checks fail closed on mismatch, as before).
- The style module's `dark: bool` atoms are retired in favour of palette-driven `*_for(&Palette)` forms; dialog state carries a resolved `ThemeInput` instead of a scheme bool.

### Fixed

- The notification daemon panicked (`Rc::try_unwrap` unreachable) on every graceful window close: the run wrapper's own `start`/`stop`/`frame_builder` closures — each holding a state clone — outlived the iris run instead of being dropped before the unwrap. Sequential window batches (every card group after the first) hit it on close; one-shot dialogs never noticed because the process exits first.

## [0.0.19] - 2026-08-20

### Added

- The FileChooser now previews the file under the listing cursor in a pane beside the directory listing: PNG, JPEG, GIF (first frame), WebP, and BMP decode off-thread under strict size caps, downsample to the pane, and render as a GPU texture through the device iris owns (ADR-0017). Non-previewable targets keep the full browsing width, and a preselected `current_file` now also takes the listing cursor so the preview shows on the first frame.
- `scripts/version-consistency.sh`: a CI gate that fails when `Cargo.toml`/`meson.build`/`CHANGELOG.md` versions, the README/compatibility IPC protocol numbers, or the smoke-test payload contract versions drift from their sources of truth in code.

### Changed

- The shared request-dispatch tail (register, enqueue with backpressure refusal, await, finish) moved into `aegis_portal_runtime::dispatch`, replacing twelve copies of the same block across the portal interfaces.
- `ScreenCast` capability reporting is served from a process-wide cache of the negotiated compositor protocol, so D-Bus property reads no longer open a compositor socket; the capability half of `SelectSources` validation now runs on the worker against the live protocol.
- `apps.rs` split into `apps/{desktop,mimeapps,exec}.rs` by spec area (desktop-entry scanning, association lists, `Exec` expansion).
- Workspace dependency table now pins every multi-crate dependency (`async-channel`, `argon2`, `chacha20poly1305`, `hkdf`, `rand`, `sha2`), matching the audit policy `deny.toml` documents.

### Fixed

- Documentation drift: `portal-ui-testing.md` smoke payloads used contract version 4 against version 5, `README.md` and the compatibility table reported protocol 25 against the implemented 29, `CHANGELOG.md` lost its 0.0.15 section and every post-0.0.9 link reference, `meson.build` was eight releases behind, and `cast-frame-path.md` was orphaned from the reference index.
- A hung prompter child is now verified to be reaped when the caller cancels (unit coverage for the prompter supervision: crash, invalid JSON, oversized response, cancellation).

## [0.0.18] - 2026-08-18

### Fixed

- Replaced unconditional 4ms PipeWire screencast keepalive polling with demand-driven execution, eliminating idle 250Hz CPU/power drain on static desktops.
- Added explicit vault locking API (`lock()`), query status (`is_unlocked()`), and 15-minute inactivity auto-lock watcher to `SecretService` for zeroizing master keys in memory.
- Fixed D-Bus mutex guard scope in native Secret portal delivery to eliminate deadlock hazards during fast-path unlocks.

## [0.0.17] - 2026-08-17

### Added

- Multi-modifier cross-negotiation test verifying that PipeWire correctly matches and fixates GPU hardware DRM modifiers with standard multi-option client modifier offers without falling back to SHM.
- Multi-frame continuous streaming and cadence test asserting reliable packet delivery, monotonic PTS timestamp tracking, and sequential buffer recycling across consecutive frames.
- Support for offering preferred modifier format pods alongside fallback plain SHM pods in the test harness, matching production PipeWire consumer behavior.

## [0.0.16] - 2026-08-17

### Fixed

- Populated the alternatives list in the `VideoModifier` `ChoiceEnum` pod for
  PipeWire stream format negotiation. PipeWire's `spa_pod_filter` requires
  non-empty alternatives to match consumer-offered DRM modifiers, resolving
  DmaBuf zero-copy negotiation failures that previously caused consumers like OBS
  to fall back to CPU shared-memory readback.

## [0.0.15] - 2026-08-17

### Fixed

- ScreenCast frame delivery pacing and stream stutter in consumers like OBS:
  - Negotiate and attach `SPA_META_Header` with monotonic `CLOCK_MONOTONIC`
    presentation timestamps (`pts`) and sequence numbers to every PipeWire
    buffer, ensuring consumer sync and preventing frame jitter.
  - Lower the PipeWire stream keepalive timer from 16.6ms to 4ms, ensuring
    consumer-returned buffers are reclaimed with sub-frame latency and
    preventing circular wait deadlocks under `StreamFlags::DRIVER` mode.

## [0.0.14] - 2026-08-17

### Added

- Added [Cast Frame Path](docs/reference/cast-frame-path.md) reference documentation describing the runtime pixel path behind a running cast (ownership split, session lifecycle, transport selection, and per-frame metadata).

## [0.0.13] - 2026-08-16

### Fixed

- Every compositor-mediated portal function being refused. Both binaries
  cleared their dumpable flag at startup, which makes `/proc/<pid>/exe`
  unreadable even to same-uid processes; the compositor's peer-identity
  check for built-in IPC scope claims (ADR-0128) then failed closed,
  refusing the `aegis-portal` scope and breaking ScreenCast consent (OBS
  recording), Screenshot, Wallpaper, and idle Inhibit. Core-dump
  protection now caps `RLIMIT_CORE` at zero instead, and every
  secret-holding buffer (`LockedBytes`, the vault master key,
  `SecretBuffer`, the serialization `PageLock`) is additionally marked
  `MADV_DONTDUMP` so key material stays out of any dump image, including
  a piped core handler. The processes stay dumpable, as the compositor's
  identity verification requires.

## [0.0.12] - 2026-08-16

### Added

- Flatpak-OBS-grade ScreenCast source selection, window capture,
  persistence, and geometry renegotiation on the protocol-29 surface
  (see [ADR-0016](docs/adr/0016-screencast-runtime-protocol-29.md)):
  - A new `choose_source` prompter kind (process contract 5) renders the
    capture source chooser: the whole desktop, one entry per connector on
    multi-output compositors, and a "Window…" entry when the client
    accepts window sources. A single-option list skips the dialog, so the
    common single-monitor flow keeps its one compositor consent prompt.
    Every fresh selection is still gated by a compositor `PickConfirm`
    naming the concrete target.
  - `AvailableSourceTypes`/`AvailableCursorModes` now follow the
    negotiated compositor protocol: 1/1 before protocol 29, 3/3 at 29+.
    Window sources and the Embedded cursor mode are accepted only where
    the compositor speaks them.
  - Window capture goes through the compositor's interactive toplevel
    pick and streams `StreamTarget::Window`; the Start result reports
    `source_type` window.
  - `persist_mode` 1 and 2 are honored for monitor selections with the
    chooser's remember tick: mode 1 persists opaque 128-bit restore
    tokens in `$XDG_DATA_HOME/aegis-portal/screencast-restore.json`
    (0700/0600, atomic), mode 2 keeps them in memory until the caller's
    bus name vanishes. A valid token restores the stored selection with
    no UI; window selections never yield tokens and report
    `persist_mode 0`.
  - A compositor `StreamGeometryChanged` event (output mode change,
    hotplug on a whole-desktop stream, window resize) now restarts the
    compositor stream with the same target, cursor mode, and dmabuf
    opt-in and re-offers the PipeWire format at the new geometry, so the
    consumer re-fixates instead of freezing. A mismatched restart fails
    the stream cleanly.
  - The compositor's per-frame damage rects are attached to published
    PipeWire buffers as `SPA_META_VideoDamage` metadata when the consumer
    requests it (the OBS direction); over-capacity damage collapses to a
    full-frame region.
  - The client's cursor mode now crosses to the compositor stream start
    on protocol 29.

- The `aegis-portal-ipc` projection is re-baselined to protocol 29
  (negotiating down to 24), projecting the compositor's new
  output-addressing surface (see
  [ADR-0015](docs/adr/0015-protocol-29-projection.md)):
  - `EnumerateOutputs`, reporting each output's connector, primary flag,
    and logical rectangle.
  - A connector-addressed `StreamTarget::Output` for per-output streams;
    the bare whole-desktop shape is unchanged, so older compositors keep
    working. Against a pre-29 peer the client fails a connector-named
    target closed instead of silently streaming the whole desktop.
  - A `cursor` mode on `StreamOutputStart` (`hidden`/`embedded`), sent
    only to protocol-29 peers.
  - The `StreamGeometryChanged` stream event, surfaced on the client's
    stream lane; after it the compositor sends no further frames until
    the stream is restarted. The cast loop's restart handling is part of
    the runtime surface above.
  - Output picking (`PickKind::Output`, with an optional connector in
    `PickResult::Output`).

### Fixed

- A pending compositor slot frame leaked its dmabuf slot when the next
  frame arrived before any PipeWire process cycle published it: the
  latest-frame overwrite silently dropped the old payload, and with no
  publish, no consumer return, and no teardown, nothing ever released the
  slot — permanently shrinking the compositor's slot ring and degrading
  the zero-copy stream to frame drops. Storing a frame now goes through
  one helper that releases a superseded, never-published slot before
  overwriting it, so the invariant cannot be bypassed; a regression test
  drives two slot frames without an intervening process cycle and
  observes the release at the compositor.

- ScreenCast recordings froze on one frame for seconds at a time whenever
  the PipeWire consumer held every pool buffer at once (an encoder's
  reorder lookahead, or any slow reader). Buffer reclaim — and with it the
  compositor's dmabuf slot releases — only ran inside the DRIVER stream's
  `process` callback, cycles only ran when a compositor frame arrived, and
  the compositor stops sending frames while all its capture slots are
  consumer-owned: a circular wait that wedged the stream until some
  external event renegotiated it. A keepalive timer now triggers cycles at
  the stream's frame cadence while Streaming, so reclaim and slot releases
  always run, and a frame the starved pool could not take stays pending
  and is retried on a later cycle instead of being dropped. The
  shared-memory pool offer also grew from two buffers to four to absorb
  encoder lookahead holds.

- Download prompts (FileChooser `SaveFile`) never delivered a result, so
  no download ever started: every prompter response failed the backend's
  strict parse with "trailing characters at line 2 column 1". libiris
  printed its first-frame diagnostic to standard output, and C stdio's
  full buffering on pipes flushed those bytes at process exit, after the
  JSON response — corrupting the backend↔prompter wire for every prompt
  kind, not just file choosers. Optics now sends all iris diagnostics to
  standard error (Wayland, Cocoa, and Win32 backends alike), and the
  prompter additionally claims standard output privately at startup —
  fd 1 is duplicated for the protocol response and re-aliased to standard
  error — so no library write can corrupt the wire again
  ([ADR-0014](docs/adr/0014-prompter-privatizes-standard-output.md)).

## [0.0.11] - 2026-08-15

### Fixed

- ScreenCast streams stalled to one frame every few seconds on a static
  desktop (frozen picture in OBS and other PipeWire consumers): the
  compositor only ever produced stream frames as a by-product of
  damage-driven presentation. Live streams now pace the compositor's main
  loop at the negotiated cadence (aegis v0.0.25; see its ADR-0052), so
  frames flow at the requested rate whether or not anything on screen
  changes. No portal-side transport change was needed; the cast bridge
  already republishes every compositor frame.

## [0.0.10] - 2026-08-13

### Added

- Nine new native portal interfaces, completing full-stack ownership of
  the routing table (see
  [ADR-0007](docs/adr/0007-full-stack-interface-ownership.md)):
  - `org.freedesktop.impl.portal.Access` v1, the generic consent dialog,
    rendered by the one-shot prompter with the frontend's labels.
  - `org.freedesktop.impl.portal.AppChooser` v4, a Portal-owned chooser
    over in-process freedesktop desktop-entry, `mimeapps.list`, and
    `globs2` resolution, with a "Remember this choice" checkbox that
    records the default application. Live `UpdateChoices` is acknowledged
    but not rendered by the one-shot dialog.
  - `org.freedesktop.impl.portal.OpenURI` v3, launching the resolved
    default application directly or through the chooser when asked;
    `file://` targets take their content type from the shared-mime-info
    glob databases, other schemes resolve as `x-scheme-handler/*`.
  - `org.freedesktop.impl.portal.Background` v1, consent-prompted on every
    request, writing login autostart entries under
    `$XDG_CONFIG_HOME/autostart/`.
  - `org.freedesktop.impl.portal.DynamicLauncher` v1, a Portal-owned
    install-confirmation dialog with name editing; install tokens are
    never issued.
  - `org.freedesktop.impl.portal.Inhibit` v3, taking logind idle and
    suspend locks in `block` mode; logout and user-switch inhibition are
    tracked no-ops, and monitor sessions report the Running state.
  - `org.freedesktop.impl.portal.Notification` v2, rendered by the
    prompter's new daemon mode: a versioned newline-delimited JSON stream
    drives a single window stacking notification cards, with priority-based
    auto-dismiss and action buttons.
  - `org.freedesktop.impl.portal.Wallpaper` v1, staging local images for
    the compositor's path-based `SetWallpaper` IPC operation, with a
    textual confirmation for preview requests.
  - `org.freedesktop.impl.portal.Print`, echoing settings from
    `PreparePrint` and submitting documents to the default printer through
    the system `lp` client.
- Password-mode vault lifecycle (see
  [ADR-0009](docs/adr/0009-vault-kdf-persistence-and-password-lifecycle.md)):
  the `vault.kdf` sidecar persists the exact Argon2id parameters and salt,
  authoritative when present, so an argon2-crate default change can no
  longer silently invalidate password-mode vaults. A legacy
  `vault.salt`-only vault migrates on its first successful unlock and keeps
  `vault.salt` as the downgrade mirror.
  `SecretService::create_password_vault` and
  `SecretService::change_password` create and re-key password-mode vaults,
  and the prompter-free `rekey_password_vault_in` entry serves the PAM
  password hook.
- The `pam_aegis.so` `password` hook re-keys the user's password-mode
  vault on login password changes (see
  [ADR-0010](docs/adr/0010-pam-confirmed-planting-and-libpam-abi.md)), so
  the vault password tracks the login password. Admin-initiated resets
  skip the vault, which then falls back to the Portal's unlock prompt.
- CONTRIBUTING.md and SECURITY.md: the contributor workflow and CI gates,
  vulnerability reporting, and the threat model.
- CI: a coverage artifact (`cargo llvm-cov`, lcov), pushes to the `dev`
  branch, and a pinned `cargo-deny` release replacing the unpinned action.

### Changed

- The prompter process contract is version 4, adding the confirmation
  dialog's deny label, the application chooser, and the launcher editor
  prompt kinds.
- The routing configuration names no other backend: every interface routes
  to `aegis` and the default is `aegis` alone. Interfaces without a
  backend in this stack (Camera, RemoteDesktop, GlobalShortcuts,
  InputCapture, USB, Location, Documents) stay unadvertised and fail
  cleanly at the frontend.
- The PAM module plants the vault-unlock token only once the login is
  confirmed: `authenticate` stashes the authtok in PAM module data, and
  the first committing `setcred` or `open_session` hook writes the token
  file, the later hook retrying when the runtime directory does not exist
  yet. Stacks that only authenticate — some screen lockers — no longer
  plant a token and fall back to the Portal's unlock prompt (see
  [ADR-0010](docs/adr/0010-pam-confirmed-planting-and-libpam-abi.md)).
- `aegis-pam` is relicensed from GPL-3.0-only to MIT: the GPL obligation
  came solely from the removed `pamsm` dependency, and libpam itself is
  BSD-licensed. A binary package containing `pam_aegis.so` no longer
  carries a GPL requirement.
- The daemon survives a panicking worker: every non-test mutex and rwlock
  acquisition in the daemon and the secret crate goes through
  `aegis_portal_runtime::sync`, which recovers the inner state from a
  poisoned lock with one warning instead of letting a re-panicked
  `.lock().unwrap()` cascade-kill the D-Bus-activated daemon.
- The `aegis-portal-ipc` projection is re-baselined to protocol 25
  (negotiating down to 24): the dmabuf slot stream is the newest
  projected feature, and upstream protocols 26 (`CaptureWindow`) and 27
  (`LaunchApp`, `Focus.reveal`) are deliberately not projected (see
  [ADR-0011](docs/adr/0011-wallpaper-wire-reconciliation.md)). The
  verified Aegis mapping is corrected: `v0.0.11`–`v0.0.14` speak
  protocol 24, `v0.0.15` speaks 25, and `v0.0.16`–`v0.0.21` speak 27.
- Wallpaper's `set-on` option is still validated (unknown values answer
  response 2) but no longer forwarded: the compositor has a single
  wallpaper concept and the wire op carries no placement.

### Fixed

- The Wallpaper portal never worked against a real compositor: the
  protocol-26 sealed-memfd `SetWallpaper` op was projected ahead of the
  compositor and shipped in no Aegis release, so every wallpaper request
  failed closed. The daemon now stages the image at
  `$XDG_RUNTIME_DIR/aegis-portal/wallpaper/current.<ext>` (directory 0700,
  file 0600, atomic replace, kept after a successful swap) and hands the
  staged path to the compositor's actual `SetWallpaper` op — spoken since
  protocol 17 — so wallpaper application works against every supported
  Aegis release (see
  [ADR-0011](docs/adr/0011-wallpaper-wire-reconciliation.md)).

### Removed

- The `xdg-desktop-portal-gtk` fallback dependency. Production
  installations no longer install or require another portal backend.
- The `pamsm` dependency. Its `pam_module!` macro types libpam's flags
  argument as a Rust enum lacking the chauthtok phase values (and combined
  flag values), so every password-hook call materialized an invalid enum
  discriminant — undefined behavior exactly where the phase must be read;
  the six PAM entry points are implemented against libpam's stable C ABI
  instead.

### Security

- A failed login no longer plants the PAM token file: the authtok stays in
  PAM module data behind a zeroizing cleanup until credentials are
  committed or a session opens, and `pam_end` scrubs it otherwise.
- The vault master key is heap-pinned and `mlock`ed on a best-effort
  basis (an `mlock` failure never fails an unlock; the key is zeroized and
  `munlock`ed on drop), and both binaries clear their dumpable flag
  (`PR_SET_DUMPABLE`) at startup so process memory stays out of core
  dumps.
- On accounts with a password-mode vault, the PAM unlock token now carries
  the Argon2id-derived vault master key (`aegis-key-v1:<hex>`) instead of
  the raw login password, narrowing the at-rest tmpfs secret from the
  reusable login password to the vault key (see
  [ADR-0012](docs/adr/0012-derived-key-pam-tokens.md)). Keyfile-mode
  vaults plant no token at all; legacy raw-password tokens stay accepted,
  and malformed key material fails closed rather than falling through to
  the password path.
- The vault re-key is two-phase and self-healing (see
  [ADR-0013](docs/adr/0013-two-phase-vault-rekey.md)): the new parameters
  are staged as `vault.kdf.next`/`vault.salt.next`, the ciphertext is
  swapped, and the pending pair is adopted; unlock tries every KDF
  candidate in order and reconciles, so an interrupted re-key can no
  longer leave the vault undecryptable.
- Secret memory hygiene: the daemon pins PAM-token bytes, the
  unlock-prompt password, and re-key working copies in mlock'd
  `LockedBytes`; the prompter accumulates typed passwords in a fixed
  256-byte mlock'd `SecretBuffer` that never reallocates, ending the
  realloc smear of partial passwords; and the secret response is mlock'd
  during serialization and after the daemon reads it.


## [0.0.9] - 2026-08-12

### Added

- Full IME support in the prompter's app-owned text fields (the location
  path, save-name, and secret surfaces). They now render the in-progress
  composition (preedit) inline — accent text underlined, caret inside at
  the composition's own cursor — apply the IME's
  `delete_surrounding_text` requests, and report the caret rectangle every
  focused frame through `lens_set_caret_rect`, so the input method's
  candidate window anchors at the caret instead of falling back to a
  default screen position. The secret field masks the composition too, so
  a preedit never echoes the password.

### Changed

- Rebuild the FileChooser's text fields and directory listing on new
  optics host-control APIs instead of app-owned implementations. The
  location and save-name fields are plain lens text fields; after a
  programmatic rewrite (Tab completion, a pre-filled name) the caret is
  moved through `lens_textfield_set_caret` (optics ADR-0064), with the
  setter applied in the field's own id scope at build time. The listing
  is now a virtualized `lens_table` (optics ADR-0066) with a keyboard
  cursor, per-cell folder/file icons, host-owned selection, and a
  per-directory scroll position (back/forward restores it); IME preedit
  and candidate-window anchoring on those fields now come from the
  toolkit itself. The dialog's headless interaction tests drive the real
  build path on a `Ui::headless` with synthetic input. These APIs ship
  in the tagged optics v0.0.14 release.
- Put the prompter dialogs on one design-token grid (`ui::style::metrics`):
  a 4 px spacing scale, paired control heights (text fields 36, buttons
  and toolbar buttons 32, listing and sidebar rows 32 minimum), a single
  corner radius, and type roles (body 14, dialog title 17, small 12.5 for
  hints, typeahead, and inline errors — the latter now in a danger color
  instead of muted gray). The location toolbar is pinned to the field
  height so swapping breadcrumbs for the path field no longer shifts the
  dialog; breadcrumb names truncate to a measured pixel budget rather
  than a character count; and keyboard navigation keeps the focused row
  inside the viewport with ensure-visible scrolling instead of a fixed
  pixel lead.

### Fixed

- ScreenCast no longer delivers a scrambled picture to consumers that
  cannot import the compositor's dmabuf modifier (reported with Flatpak
  OBS). The shared-memory fallback memory-mapped the slot descriptors and
  copied them linearly, which returns tile-swizzled bytes for the
  device-native tiled modifiers the compositor exports. Fixating the
  modifier-less format now restarts the compositor stream on the SHM
  readback transport underneath the live PipeWire connection, and the
  copy path never memory-maps a non-`DRM_FORMAT_MOD_LINEAR` descriptor;
  see [ADR-0006](docs/adr/0006-shm-consumers-switch-to-readback-transport.md).
- The `SPA_PARAM_BUFFERS` offer now advertises the layout delivery
  actually uses: the slot's stride and size for zero-copy dmabuf,
  tightly packed dimensions for the shared-memory copy path.

## [0.0.8] - 2026-08-11

### Added

- Rework the FileChooser dialog after GTK's file chooser. A places
  sidebar (Home, the configured XDG user dirs, and the filesystem root)
  offers one-click jumps; the breadcrumb bar renders as clickable chips
  with the current folder highlighted; back/forward buttons walk the
  navigation history; a create-folder action makes a directory and enters
  it. Ctrl+L, the pencil button, or typing `/`/`~` opens a type-a-path
  location field with Tab completion that accepts `~`, relative, and
  absolute paths — directories navigate, an existing file selects it, and
  in save mode the tail seeds the name field. The listing is fully
  keyboard-driven: arrows/Home/End move a cursor with selection
  following, Ctrl+Space toggles in multiple mode, typing selects by name,
  Enter activates (or accepts), Backspace and Alt+Up walk up, and saving
  over an existing file asks for overwrite confirmation first. The
  location and save-name fields are app-owned editing surfaces (the
  secret prompt's pattern) so the caret stays at the end across
  programmatic edits, with Left/Right/Home/End, Delete, and Ctrl+V
  editing.

### Changed

- Rename the prompter process contract's `selection` prompt kind to
  `file_chooser`, aligning the private wire name with the public
  `FileChooser` portal interface: `SelectionRequest`, `SelectionResponse`,
  and `SelectionMode` are now `FileChooserRequest`, `FileChooserResponse`,
  and `FileChooserMode`. The contract version rises from 2 to 3; a
  mismatched backend/prompter pair keeps refusing to interpret each
  other's fields.

### Fixed

- Keep the FileChooser footer visible: the root layout column now fills
  the window so the flexible listing absorbs any deficit — previously a
  long places list or directory listing pushed the Cancel/accept buttons
  below the window's bottom edge.
- Accept the compositor's dmabuf stream descriptors. They are anonymous
  inodes — never regular files — and their allocation may exceed the
  announced stride*height plane bytes, so the dmabuf receive path now
  validates only the size floor instead of demanding a regular file of
  exactly the announced length. The sealed-memfd path keeps its
  exact-length regular-file contract. This was the visible
  `capture descriptor length/type mismatch` ScreenCast failure.
- Buffer stream frames that race ahead of `StreamOutputStarted`. The
  compositor publishes the stream lane before it queues the reply, so an
  already-produced frame can legitimately precede it; the client now
  demultiplexes events from responses during stream start/stop and drains
  buffered frames from `next_stream_message` in arrival order instead of
  failing the start with an `unknown variant` parse error.

## [0.0.7] - 2026-08-10

### Changed

- Re-implement the prompter dialogs on the optics (iris/lens) stack
  instead of GTK4, styled after the aegis design language and following
  the system light/dark preference. FileChooser, Account confirmation,
  and Secret password requests keep the same versioned stdin/stdout
  process contract; prompts now map as independent windows because iris
  cannot yet import an exported `wayland:` parent handle. The build no
  longer requires GTK 4 development files; it requires the flux, lens,
  and iris C libraries from the tagged `ming2k/optics` release.

## [0.0.6] - 2026-08-10

### Added

- Zero-copy ScreenCast over the protocol-25 dmabuf slot transport. The
  compositor transfers a fixed set of dmabuf slot descriptors once at
  stream start; frames reference slots by index; the Portal binds each
  PipeWire pool buffer to a slot descriptor at registration and releases
  slots back to the compositor when the consumer returns them. Consumers
  that cannot import the stream's DRM modifier keep the shared-memory
  copy path. The handshake negotiates down to protocol 24 against older
  compositors, which keeps the previous transports working.

### Changed

- Raise the ScreenCast frame-rate ceiling from 30 to 60 fps and offer
  PipeWire consumers a 1–360 fps range (default 60) instead of a fixed
  30/1, so capture matches the compositor's actual cadence on 60 Hz
  outputs and each consumer paces against its own clock.
- Accept dmabuf-announced compositor streams instead of failing `Start`,
  and deliver their frames through a single mmap-and-copy into the PipeWire
  pool. Sealed-memfd frames take the same path, which removes the previous
  per-frame `Vec` allocation and copy. Per-frame dmabuf descriptors cannot
  be forwarded through PipeWire's fixed buffer pools; true zero-copy
  delivery is specified as the protocol-25 slot protocol in
  [ADR-0005](docs/adr/0005-screencast-dmabuf-slot-protocol.md).
- Log compositor-reported stream frame drops (`dropped` counter deltas)
  and Portal-side delivery drops for capture diagnostics.

## [0.0.5] - 2026-08-07

### Fixed

- Accept ScreenCast `SelectSources` source-type masks that offer window
  alongside monitor and serve the monitor subset, instead of rejecting the
  mixed offer. OBS's unified "Screen Capture (PipeWire)" source always sends
  `types = monitor|window` and aborted with a backend error, which made
  screen recording impossible.
- Fix ScreenCast frame pacing and stutter for PipeWire consumers such as
  Flatpak OBS. The stream now advertises the fixed `30/1` framerate it
  produces, pushes each compositor frame exactly once via
  `pw_stream_trigger_process`, and avoids re-copying stale frames into later
  process cycles.

## [0.0.4] - 2026-08-04

### Changed

- Remove all Aegis Git crates and sibling-checkout Cargo patches from the
  source and build graph. The Portal now owns a narrow, independent Aegis IPC
  protocol-24 client for compositor settings, capture, picking, and streams.
- Move Account consent and Secret vault password input from compositor IPC to
  the supervised, one-shot GTK4 Portal prompter used by FileChooser.
- Remove dormant native implementations for interfaces that are routed to the
  complete GTK backend.

### Added

- Add literal protocol fixtures and an independent minimal IPC server for
  media integration tests, so client and server tests do not share the
  implementation under test.

## [0.0.3] - 2026-08-04

### Fixed

- Resolve the exact Aegis `v0.0.11` IPC crates from the canonical
  `aegis-shell/aegis` repository so clean distribution builds do not depend
  on the retired `ming2k/aegis` remote.

## [0.0.2] - 2026-08-03

### Changed

- Moved FileChooser UI and filesystem enumeration out of Aegis compositor
  chrome into a one-shot GTK4 `aegis-portal-prompter` child. The backend now
  owns the complete v3 option/result mapping and kills the child on
  `Request.Close`; filesystem paths never cross compositor IPC.
- Added lossless Unix-path transport, typed glob/MIME filters,
  `current_filter`, `choices`, `modal`, Wayland parent handles, and complete
  `current_file`/`SaveFiles` handling to the FileChooser process contract.
- Advertise only the eight complete native backend interfaces and delegate
  Inhibit, AppChooser, Notification, DynamicLauncher, and Wallpaper to the
  GTK backend at the interface-routing boundary.
- Align Screenshot with version 3, ScreenCast with version 6 stable PipeWire
  serials, and Lockdown with all seven read-write properties.
- Derive stable Secret values per application instead of returning one
  shared value. This rotates values returned by the pre-production `v0.0.1`
  implementation; the encrypted vault remains intact.

### Security

- Remove the incomplete `org.freedesktop.secrets` compatibility service.
  A complete distribution keyring service must provide that separate API.
- Make vault/key persistence atomic and durable, reject symlinks, unsafe
  owners or modes, oversized files, corrupt vaults, and orphan ciphertext,
  and refuse partial daemon startup when Secret initialization fails.
- Harden PAM token delivery against environment-controlled runtime paths,
  symlink replacement, partial writes, unsafe directory modes, and
  thread-unsafe passwd lookup; zeroize credential buffers.
- Reject symlinked screenshot cache directories without changing the link
  target's permissions.
- Require explicit compositor consent for screen sharing, Account data, and
  legacy screenshots whose frontend permission was not already checked.

### Fixed

- Correct PipeWire buffer data-type masks and producer routing so a real
  WirePlumber/GStreamer consumer can negotiate and receive compositor frames.
- Prevent head-of-line blocking across Screenshot, ScreenCast, Account, and
  FileChooser requests; bound worker queues, UI/mailer/unlock tasks, total
  sessions, live casts, and user-controlled request payloads, and make
  session close cleanup race-safe.
- Parse Email attachment URIs without lossy Unix-path conversion and reap
  every spawned mailer child.
- Make real frontend tests use the backend-discovery override supported by
  both `xdg-desktop-portal` 1.18 and current releases.

### Added

- Add real public-frontend tests for Secret, Email attachment FD translation,
  and FileChooser, plus sealed-memfd screenshot and real PipeWire frame
  delivery tests.
- Add a Meson production installer with configurable `libexecdir`, portal
  metadata/routing installation, staged packaging, and optional PAM output.
- Gate the declared Rust 1.88 MSRV and both PAM-disabled and PAM-enabled
  package variants in CI.
- Add production installation, interface support, migration, and release
  documentation.

## [0.0.1] - 2026-08-02

### Added

- Established the independent `xdg-desktop-portal-aegis` workspace with the
  backend composition crate, shared request runtime, encrypted Secret
  component, optional PAM helper, activation metadata, CI, and supply-chain
  policy.
- Declared compatibility with Aegis `v0.0.9` through exact tagged Cargo
  dependencies.

[Unreleased]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.43...HEAD
[0.0.43]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.42...v0.0.43
[0.0.42]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.41...v0.0.42
[0.0.41]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.40...v0.0.41
[0.0.40]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.39...v0.0.40
[0.0.39]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.38...v0.0.39
[0.0.38]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.37...v0.0.38
[0.0.37]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.36...v0.0.37
[0.0.36]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.35...v0.0.36
[0.0.35]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.34...v0.0.35
[0.0.34]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.33...v0.0.34
[0.0.33]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.32...v0.0.33
[0.0.32]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.31...v0.0.32
[0.0.31]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.30...v0.0.31
[0.0.30]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.29...v0.0.30
[0.0.29]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.28...v0.0.29
[0.0.28]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/compare/v0.0.27...v0.0.28
[0.0.27]: https://github.com/atrium-desktop/xdg-desktop-portal-atrium/releases/tag/v0.0.27
[0.0.26]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.26
[0.0.25]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.25
[0.0.24]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.24
[0.0.23]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.23
[0.0.22]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.22
[0.0.21]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.21
[0.0.20]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.20
[0.0.19]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.19
[0.0.18]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.18
[0.0.11]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.11
[0.0.12]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.12
[0.0.13]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.13
[0.0.14]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.14
[0.0.15]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.15
[0.0.16]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.16
[0.0.17]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.17
[0.0.18]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.18
[0.0.9]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.9
[0.0.8]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.8
[0.0.7]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.7
[0.0.6]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.6
[0.0.5]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.5
[0.0.4]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.4
[0.0.3]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.3
[0.0.2]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.2
[0.0.1]: https://github.com/aegis-shell/xdg-desktop-portal-aegis/releases/tag/v0.0.1
