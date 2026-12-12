<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/header-dark.svg">
    <img alt="Teleport" src="assets/brand/header-light.svg" width="460">
  </picture>
</p>

<h3 align="center">Files in. Files out. No account.</h3>
<p align="center">Send files and folders directly between computers with an encrypted transfer ticket.</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-34206c?style=flat&labelColor=222238">
  <img alt="Iroh and QUIC" src="https://img.shields.io/badge/Transport-Iroh%20%2F%20QUIC-3971b2?style=flat">
  <img alt="Native desktop" src="https://img.shields.io/badge/Desktop-GPUI-7558a8?style=flat">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#cli">CLI</a> ·
  <a href="#desktop">Desktop</a> ·
  <a href="browser/README.md">Browser receiver</a> ·
  <a href="#trust-and-performance">Trust and performance</a> ·
  <a href="docs/verification.md">Verification</a>
</p>

## Quick start

Install the CLI with `cargo install --path crates/cli --locked`, or build it with `cargo build --locked -p teleport-cli` and run `target/debug/teleport`. On the sender:

```sh
teleport send ./photos
```

Share the printed ticket privately. On the receiver:

```sh
teleport get '<ticket>' --output ./inbox
```

Keep the sender open until the transfer is done. Files are verified before they appear at their final destination, and existing paths are not overwritten.

## CLI

| Task | Command |
| --- | --- |
| Send files or a folder | `teleport send ./notes.pdf ./photos` |
| Stay on the local network | Add `--local` on both ends |
| Show a transfer QR | `teleport send ./notes.pdf --qr` |
| Cap speed and ticket lifetime | `teleport send ./archive --limit 50MB --expires 10m` |
| Browse opt-in LAN announcements | `teleport devices`; use `--announce` when sending |
| See received transfer counts and sizes | `teleport history` |
| Resume in the same destination | `teleport resume '<ticket>' --output ./inbox` |
| Pipe one file without logging into stdout | `teleport get '<ticket>' --stdout > received.bin` |

Standard input is spooled to disk before sharing (`teleport send - --name notes.txt`). Standard output is supported only for a single fully verified file and needs temporary disk space.

## Desktop

The native GPUI application shares the CLI transfer engine and private receive history. Nearby discovery and visibility are opt-in. Use a desktop session with the system libraries required by GPUI, then run `cargo run --locked -p teleport-desktop`.

## Trust and performance

The transfer ticket is a capability; anyone who obtains it may be able to receive the selected content until it expires. Send it only to the intended receiver. QUIC encrypts the connection, including traffic that takes a relay. Treat BLAKE3 verification as integrity checking, not a replacement for protecting your ticket.

The optional [browser receiver](browser/README.md) serves one file over direct, trusted HTTPS using a one-use link. It does not accept native Iroh tickets, use a relay, resume, or send folders. Short PAKE codes are not implemented. LAN discovery requires a multicast-capable private interface; a discovery result never includes the ticket. The history log stores completed receive counts and byte totals, not filenames or capabilities.

Do not read speed claims from examples as benchmarks. LAN speed depends on disks, CPU and network, especially when encryption, parallel chunks, or relay fallback is involved.
