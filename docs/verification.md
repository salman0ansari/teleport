# Verification

The implementation has been checked on Linux with the Rust toolchain in this repository.

- Local Iroh peers transferred a binary file, empty entries and nested folders. Two receivers can fetch from one share. Changing source content or the ticket, expired tickets, and symlinks are rejected.
- An interrupted transfer resumed using verified cached chunks after both peers restarted. Final files are checked against the manifest before they appear in the destination; existing filenames are never overwritten. Installation into the destination uses hard links on the same filesystem.
- The CLI smoke test checks real folder transfer, byte comparison, no clobber, private receive history and clean binary stdout.
- The native GPUI app was built and run on a Linux X11 test display. File drag/drop, ticket creation/copy and a desktop-to-CLI transfer were verified. Tests also cover the desktop transfer worker and cancellation.
- Live LAN multicast discovery, public relay transfer, native file-picker integration, and Windows/macOS packages have not been verified here. Browser receiving and short human codes are not implemented.

```sh
cargo test --locked -p teleport-core -p teleport-cli -p teleport-state
cargo build --locked -p teleport-cli
python3 tests/cli_smoke.py target/debug/teleport
cargo test --locked -p teleport-desktop
```

Use the [core notes](../crates/core/README.md) for protocol and resource limits and the [desktop notes](../crates/desktop/README.md) for Linux prerequisites. Benchmark numbers are local measurements for a named transfer setup, not an internet-speed promise.
