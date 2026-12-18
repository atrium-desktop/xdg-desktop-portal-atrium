# xdg-desktop-portal-atrium

`xdg-desktop-portal-atrium` is the private
[xdg-desktop-portal](https://flatpak.github.io/xdg-desktop-portal/)
backend for the Tessera desktop. It translates freedesktop portal D-Bus
requests into Portal-owned services and, only for compositor resources, a
narrow projection of Tessera IPC (protocol 46, negotiating down to 24). It
publishes ScreenCast streams through PipeWire, routes the per-application
Secret portal to the sigil secret service, and delegates every interactive
prompt to the component that owns it: Arca renders the file chooser and the
compositor renders consent, application choice, source choice, and
notifications ([ADR-0026](docs/adr/0026-prompter-process-retirement.md)).

The repository builds a D-Bus-activated headless daemon from a deliberately
small workspace ([ADR-0025](docs/adr/0025-workspace-crate-topology.md)). Each
member exists for an isolation boundary or an independent consumer:

- `xdg-desktop-portal-atrium` assembles the backend interfaces and workers.
- `atrium-portal-ipc` implements the settings, capture, picking, streaming,
  wallpaper, and notification wire contract without depending on Tessera
  source crates.
- `atrium-portal-cast` owns the PipeWire producer stream. It is the
  repository's only native-library boundary, so interface work and unit tests
  do not require the system binding.
- `atrium-portal-apps` resolves freedesktop desktop entries, MIME
  associations, and `Exec` launches.
- `atrium-portal-request` owns the portal `Request` lifecycle.
- `atrium-portal-secret` projects the native Secret backend onto the
  sigil daemon's IPC socket (ADR-0020); storage, unlock, and lock state
  are sigil's responsibilities.
- `atrium-arca-contract` defines the versioned `arca --chooser-prompt` stdio
  contract ([ADR-0027](docs/adr/0027-arca-chooser-contract-crate.md)).

## Compatibility

Portal and Tessera releases have independent version sequences. The current
workspace speaks Tessera IPC protocol 46 and negotiates down to 24. The
protocol-24 wire schema is verified against Tessera `v0.0.11` and `v0.0.12`;
Tessera `v0.0.15` provides protocol 25, `v0.0.16`–`v0.0.21` speak protocol 29,
protocol 32 adds session-scoped virtual outputs and in-place stream
renegotiation, and protocol 46 adds workspace enumeration/streaming and
consent remember-choice opt-in. A newer portal negotiates down to whatever
surface the compositor supports. Wallpaper uses the
compositor's long-standing `SetWallpaper` op, available in every
supported release. This is a runtime compatibility contract, not a source
dependency; see the
[Compatibility Reference](docs/reference/compatibility.md).

## Build

Install Rust 1.89 or newer (see `rust-toolchain.toml` and the workspace's
`rust-version`), a C toolchain with `libclang` (`clang`/`libclang-dev`, which
the PipeWire `-sys` crate needs at build time), the PipeWire development
libraries (`libpipewire-0.3-dev`, `libspa-0.2-dev`), and `pkg-config`, then
run:

```bash
cargo build --locked --release --workspace
cargo nextest run --locked --workspace
```

CI runs the same workspace with `ATRIUM_PORTAL_REQUIRE_E2E=1` and
`ATRIUM_PORTAL_REQUIRE_PIPEWIRE_E2E=1`, which fail instead of skipping when
the end-to-end prerequisites (`dbus-daemon`, the real `xdg-desktop-portal`
frontend, PipeWire, WirePlumber) are missing.

Build and stage the production installation with:

```bash
cargo build --locked --release -p xdg-desktop-portal-atrium
DESTDIR="$PWD/stage" ./scripts/install.sh --prefix /usr --no-build
```

The install script places the private daemon under `libexecdir`, generates the
D-Bus activation file with that exact path, and installs the portal metadata
and routing configuration. A production installation needs
no other portal
backend: every routed interface is served natively, and Secret retrieval
additionally requires the sigil daemon. Vault auto-unlock and the vault
password lifecycle are provided by sigil's own PAM module. See
[How to Install for Production](docs/how-to/install-production.md).

The repository's source is MIT-licensed.

## Protocol Development

Build and test this repository without a Tessera checkout:

```bash
cargo check --locked --workspace
cargo nextest run --locked --workspace
```

When a compositor wire change is required, update the narrow
`atrium-portal-ipc` projection and its literal protocol fixtures, then test the
assembled daemon against the independently implemented test server. Follow
[Cross-Repository Protocol Development](docs/dev/cross-repository-development.md)
for release coordination.

## Documentation

- [Documentation index](docs/index.md)
- [Production installation](docs/how-to/install-production.md)
- [Portal support reference](docs/reference/portal-support.md)
- [Compatibility reference](docs/reference/compatibility.md)
- [Architecture decisions](docs/adr/index.md)
- [Contributor documentation](docs/dev/index.md)

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the build, test, and review
workflow. Report security issues through the process in
[SECURITY.md](SECURITY.md).
