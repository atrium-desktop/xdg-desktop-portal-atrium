# Contributing

Contributor documentation lives under `docs/dev/`; the
[documentation index](docs/index.md) links it. Report security issues through
[SECURITY.md](SECURITY.md) instead of a public issue.

## Build and Test

Install Rust 1.89 or newer (the workspace's declared `rust-version`), a C
toolchain with `libclang` (`clang`/`libclang-dev`: the PipeWire `-sys` crate
binds at build time), `pkg-config`, and the PipeWire and SPA development
files, then run from the repository root:

```bash
cargo build --locked --workspace
cargo nextest run --locked --workspace
```

`Cargo.lock` is committed and authoritative; always build with `--locked`.
The Portal source and build graph is independent from the Tessera repository:
do not add Tessera internal crates, Tessera Git dependencies, or sibling-path
patches. Coordinate compositor wire changes through the `atrium-portal-ipc`
projection as described in
[Cross-Repository Protocol Development](docs/dev/cross-repository-development.md).
The portal is headless ([ADR-0021](docs/adr/0021-headless-portal-and-optics-retirement.md)),
so there is no optics build or local optics override to configure.

## Git Hooks

Enable the repository hooks once per clone:

```bash
./scripts/setup-dev.sh
```

The `pre-commit` hook rejects staged changes to `Cargo.toml`, `Cargo.lock`,
`.cargo/`, or any crate manifest that introduce a Git or `../` path dependency
on `tessera`, `arca`, or `sigil`, or a registry dependency matching
`tessera[-_]*`. Portal builds must stay independent of companion source
repositories; use the Portal-owned wire and binary contracts instead. Do not
bypass the hooks.

## Commits and Pull Requests

- Keep changes minimal and scoped; update the documentation surface that
  corresponds to the code change in the same commit.
- Record user-visible changes in the `Unreleased` section of
  `CHANGELOG.md`.
- Record durable architectural decisions as ADRs under `docs/adr/`; do not
  edit accepted ADRs.
- State in the pull request description whether documentation was updated
  or why it was not.

## Continuous Integration

Every pull request runs, on Ubuntu 24.04:

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
ATRIUM_PORTAL_REQUIRE_E2E=1 \
ATRIUM_PORTAL_REQUIRE_PIPEWIRE_E2E=1 \
  cargo nextest run --profile ci --locked --workspace
cargo test --doc --locked --workspace
cargo deny --all-features check
./scripts/version-consistency.sh
cargo doc --locked --workspace --no-deps
cargo build --locked --release --workspace
```

The clippy gate additionally runs on the 1.89 MSRV toolchain, and CI stages
the installation script's package. The required
end-to-end mode fails instead of skipping when `dbus-daemon`, the real
`xdg-desktop-portal` frontend, PipeWire, WirePlumber, or the GStreamer
PipeWire consumer is unavailable, so run it locally before pushing when the
change touches the portal request path. The full gate list, including
package staging, is the [Release Checklist](docs/dev/release-checklist.md).
