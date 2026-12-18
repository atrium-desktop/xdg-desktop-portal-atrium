# atrium-portal-ipc

`atrium-portal-ipc` is the Portal-owned client for the subset of Tessera IPC
protocol version 46 (negotiating down to 24) needed for compositor-owned
resources: settings, output and workspace enumeration, screenshots, target
picking, consent and app picking, notifications, output/window/virtual/workspace
streaming, and wallpaper application.

The crate implements the wire contract independently. It does not depend on
the Tessera source tree or on compositor-internal Rust crates. Its test server
drives daemon integration tests without making the production dependency
graph trust the server implementation.
