# How to Install for Production

## Install Dependencies

Install Rust 1.89 or newer (the workspace's declared `rust-version`),
`pkg-config`, a C toolchain with `libclang` (`clang`/`libclang-dev`: the
PipeWire `-sys` crate binds at build time), the PipeWire development packages
(`libpipewire-0.3-dev`, `libspa-0.2-dev`), and `xdg-desktop-portal`.

Runtime components, none of which is a build dependency:

| Component | Needed for | Without it |
|---|---|---|
| **arca** `v0.2.18`+ | the `FileChooser` dialog (`arca --chooser-prompt`, contract v1) | `FileChooser` answers failure code 2 and logs that arca was not found or spoke another contract version |
| **Tessera** (protocol ≥ 24) | every compositor-owned function (settings, capture, prompts, ScreenCast, notifications, wallpaper) | the affected interfaces answer failure code 2 |
| **sigil** `v1.4.3`+ | the `Secret` portal | `Secret` requests fail; an older sigil does not prompt for unlock |
| **WirePlumber** | `ScreenCast` streams | `ScreenCast.Start` fails |
| `xdg-email` | the `Email` portal hand-off | `Email` fails |
| logind | `Inhibit` | `Inhibit` fails |
| CUPS `lp` | `Print` | `Print` fails |

`arca` is located via `$ATRIUM_FILE_CHOOSER_PROMPTER`, a sibling of the daemon,
`PATH`, then `/usr/local/bin` and `/usr/bin`. Install it in `PATH` for a
standard deployment. Upgrade arca and sigil together with the portal; see the
[Compatibility Reference](../reference/compatibility.md) for the version
floor.

Install a Tessera runtime that implements the protocol version in the
[Compatibility Reference](../reference/compatibility.md). The Portal build
does not require a Tessera source checkout, Cargo package, or path override.

## Build and Install

Run from the repository root:

```bash
./scripts/install.sh --prefix /usr
```

Set `DESTDIR` for a staged distribution package (build once, then install
from the existing `target/release` artifacts):

```bash
cargo build --locked --release -p xdg-desktop-portal-atrium
DESTDIR="$PWD/stage" ./scripts/install.sh --prefix /usr --no-build
```

`--libexecdir` and `--datadir` accept either a path under the prefix or an
absolute path; either way the generated D-Bus `Exec` line records the final
location. The script refuses to install if the template still contains an
unsubstituted placeholder, and it sets the package's file and directory modes
independently of your `umask`. `CARGO_TARGET_DIR` is honored by `--no-build`.

The install script places the private daemon under the configured
`libexecdir`, generates the matching D-Bus service, and installs
`atrium.portal` plus `tessera-portals.conf` (with `atrium-portals.conf` compatibility)
under the configured data directory.

## Enable Secret Storage and Vault Unlock

Secret retrieval delegates to the sigil daemon (ADR-0020). Install and
enable the sigil service, which owns the at-rest vault, unlock prompting,
and the logind session-lock binding; its PAM module (`pam_sigil`) provides
login-time auto-unlock and vault password propagation. Configure and
secure that module per the sigil installation guide.

## Restart the Portal Frontend and the Backend

Restart the user portal after installing or upgrading:

```bash
systemctl --user restart xdg-desktop-portal.service
```

The backend is a separate D-Bus-activated process, and it holds
`org.freedesktop.impl.portal.desktop.atrium` for its whole lifetime (there is
no idle exit). Restarting the frontend alone therefore leaves the **old**
backend binary serving every portal call until logout. Stop it too, then let
activation start the new one:

```bash
systemctl --user stop xdg-desktop-portal.service
systemctl --user stop xdg-desktop-portal-atrium.service 2>/dev/null || true
pkill -u "$USER" -f '/libexec/xdg-desktop-portal-atrium' 2>/dev/null || true
systemctl --user start xdg-desktop-portal.service
```

The `pkill` is the fallback for a deployment activated directly by the bus
rather than by a unit. Log out and back in when the session does not use the
systemd user service. Confirm that `XDG_CURRENT_DESKTOP` contains `tessera`
before starting the session portal.

## Validate the Installation

Confirm the installed files and activate the backend:

```bash
busctl --user introspect \
  org.freedesktop.impl.portal.desktop.atrium \
  /org/freedesktop/portal/desktop
```

The output must list exactly the native interfaces in the
[Portal Support Reference](../reference/portal-support.md). Check recent
activation errors with:

```bash
journalctl --user \
  -u xdg-desktop-portal.service \
  --since today
```

ScreenCast additionally requires a running PipeWire server and WirePlumber.
Verify both before diagnosing the backend:

```bash
pw-dump
wpctl status
```

## Migrate From the GTK Fallback

Releases before [ADR-0007](../adr/0007-full-stack-interface-ownership.md)
delegated uncovered interfaces to `xdg-desktop-portal-gtk` through an
`tessera;gtk` route. Migrate such a deployment before starting the new
backend:

1. Remove the `xdg-desktop-portal-gtk` package. Every interface the routing
   configuration names is now served natively, so the fallback serves
   nothing.
2. Delete any portals configuration that still routes to `gtk`. Check for
   `portals.conf` or `*-portals.conf` files naming `tessera;gtk` under
   `/usr/share/xdg-desktop-portal/`, `/etc/xdg/xdg-desktop-portal/`, and
   `~/.config/xdg-desktop-portal/`. The new package installs
   `tessera-portals.conf` (and `atrium-portals.conf`) with `atrium`-only routes; remove hand-written
   overrides rather than editing the packaged file.
3. Install the new package as in [Build and Install](#build-and-install).
4. Restart the frontend and the backend as in
   [Restart the Portal Frontend and the Backend](#restart-the-portal-frontend-and-the-backend).
5. Re-validate the interface list as in
   [Validate the Installation](#validate-the-installation). The output must
   list the native interfaces only; interfaces that used to fall back
   (Inhibit, AppChooser, Notification, Wallpaper, Access, OpenURI, Background,
   Print) are now served by the Atrium backend itself (`DynamicLauncher` was
   retired by [ADR-0026](../adr/0026-prompter-process-retirement.md)).

## Back Up or Migrate Secrets

The vault is owned by the sigil daemon; back up and migrate it with the
sigil tooling while the sigil service is stopped. Never restore vault
files without their matching key material — see the sigil documentation
for the authoritative procedures.
