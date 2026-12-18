# atrium-portal-cast

The PipeWire producer stream for one `ScreenCast` session.

This crate is the workspace's only native-library boundary
([ADR-0025](../../docs/adr/0025-workspace-crate-topology.md)): it binds the
system `libpipewire` through the `pipewire` crate so interface work and unit
tests in the rest of the workspace do not need the PipeWire development
packages installed.

## Responsibility

Each cast runs on its own thread: a scoped compositor IPC connection receives
the output/window/virtual/workspace frame stream and a PipeWire `Output` stream
republishes every new frame as raw video at the compositor's cadence. The
PipeWire main loop also drives the IPC socket, stop socket, and lease-renewal
timer.

The crate knows nothing about portal D-Bus, sessions, restore tokens, or job
queues — those live in `crates/xdg-desktop-portal-atrium/src/screencast/`.

## Scope

This crate is a `publish = false` workspace member and is not a stable public
interface.
