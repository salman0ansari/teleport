# Verification

The implementation has been checked on Linux with the Rust toolchain in this repository.

- Local Iroh peers transferred a binary file, empty entries and nested folders. Two receivers can fetch from one share. Changing source content or the ticket, expired tickets, and symlinks are rejected.
- An interrupted transfer resumed using verified cached chunks after both peers restarted. Final files are checked against the manifest before they appear in the destination; existing filenames are never overwritten. Installation into the destination uses hard links on the same filesystem.
- The CLI smoke test checks real folder transfer, byte comparison, no clobber, private receive history and clean binary stdout.
- The native GPUI app was built and run on a Linux X11 test display. File drag/drop, ticket creation/copy and a desktop-to-CLI transfer were verified. Tests also cover the desktop transfer worker and cancellation.
- A disposable certificate-pinned local Iroh relay moved and verified a 2,097,275-byte fixture with direct paths disabled. This does not verify public relay transfer or NAT routes.
- Linux GPUI history was verified after desktop-to-CLI transfer. Nearby discovery is opt-in; live LAN multicast, native file-picker integration, and Windows/macOS packages remain unverified. Short human codes are not implemented. The separate direct HTTPS receiver was checked in Chromium using a disposable trusted CA: it verified the exact file, refused replay and rejected a checksum mismatch. Public HTTPS and other browser engines remain unverified.

```sh
cargo test --locked -p teleport-core -p teleport-cli -p teleport-state
cargo build --locked -p teleport-cli
python3 tests/cli_smoke.py target/debug/teleport
cargo test --locked -p teleport-desktop
```

Use the [core notes](../crates/core/README.md) for protocol and resource limits and the [desktop notes](../crates/desktop/README.md) for Linux prerequisites. Benchmark numbers are local measurements for a named transfer setup, not an internet-speed promise.
