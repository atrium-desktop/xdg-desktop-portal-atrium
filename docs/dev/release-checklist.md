# Release Checklist

## Version Alignment

1. Bump `workspace.package.version` in `Cargo.toml`, the exact
   `workspace.dependencies` pins, and the `CHANGELOG.md` release heading
   (add the matching `[0.0.N]: …/tag/v0.0.N` link-ref definition and move the
   `[Unreleased]` compare base to the new tag).
2. Run `scripts/version-consistency.sh` — it fails until every versioned
   surface below agrees:
   - `Cargo.toml` workspace version ↔ the newest
     `CHANGELOG.md` release heading and link refs,
   - `README.md` and `docs/reference/compatibility.md` protocol numbers ↔
     `atrium-portal-ipc`'s `PROTOCOL_VERSION`/`MIN_PROTOCOL_VERSION`,
   - `docs/dev/portal-ui-testing.md` payload versions ↔
     `atrium-arca-contract`'s `ARCA_CONTRACT_VERSION`.

## Canonical Dependency State

1. Resolve the workspace with `--locked` from a clean checkout.
2. Confirm that `Cargo.lock` and `cargo tree --workspace` contain no Tessera Git
   source or internal Tessera crate.
3. Run the independent IPC fixtures and daemon-level media tests.
4. Confirm that the runtime protocol mapping matches the
   [Compatibility Reference](../reference/compatibility.md).

## Verification

Run every gate from the repository root:

```bash
cargo fmt --all -- --check
cargo +1.89.0 check --locked --workspace --all-targets
cargo +1.89.0 clippy --locked --workspace --all-targets -- -D warnings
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

The required end-to-end mode fails instead of skipping when `dbus-daemon`,
the real `xdg-desktop-portal` frontend, PipeWire, WirePlumber, or the
GStreamer PipeWire consumer is unavailable.

## Package Staging

Build and inspect the package:

```bash
cargo build --locked --release -p xdg-desktop-portal-atrium
DESTDIR="$PWD/stage" ./scripts/install.sh --prefix /usr --no-build
```

Confirm before publishing artifacts:

- the private daemon is `0755` and every installed data file is `0644`;
- the D-Bus service `Exec=` names the installed binary at its final path;
- `atrium.portal` lists exactly the served interfaces;
- no `@…@` template placeholder survives in the staged tree;
- a staged copy with an absolute `--datadir` lands at that path rather than
  under the prefix.

`.github/workflows/ci.yml`'s package-staging step asserts all of the above;
run it locally with the same commands rather than re-deriving them.

## Process Hygiene

1. Run `cargo nextest run --workspace` twice and confirm the `dbus-daemon`
   count is unchanged afterwards (see
   [Test Process Hygiene](test-process-hygiene.md)). A leak only shows up under
   a full parallel run, so a single green run is not evidence.
2. Confirm no `pipewire` or `wireplumber` process remains from the runs. The
   test stack never opens audio hardware, so a leftover one is a leak, not a
   driver wedge.
3. Confirm every skipped test names a reason and that no skip is masking a
   required dependency in the target environment.

## Release Metadata

1. Move the `CHANGELOG.md` Unreleased entries into the release version and
   date.
2. Update the workspace version.
3. Update the compatibility table when the verified Tessera runtime set or IPC
   protocol changes.
4. Tag only the reviewed canonical-lockfile commit.
