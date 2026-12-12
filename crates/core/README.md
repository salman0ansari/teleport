# teleport-core

Each `share` creates a fresh Iroh identity and an independent 256-bit random
read capability. A `tp1_` ticket contains the endpoint address, capability and
BLAKE3 manifest digest. It is **not** a password or a public link. Only share
it out-of-band with the intended recipients. It exposes network addresses;
do not log it. Expiry or dropping the share stops new requests, not copies
already downloaded.

## Wire and disk model

- Iroh negotiates QUIC with ALPN `teleport/1`. The endpoint key in the ticket
  identifies the sender. Relay-enabled mode uses Iroh's default relay map
  without public DNS publication; local mode disables relays and filters
  ticket addresses to private, loopback or link-local IPs. This is not
  network firewalling. The relay does not see plaintext application bytes.
- Each bidirectional stream carries exactly 40 request bytes: the capability
  followed by big-endian u32 entry and chunk indexes. Entry `0xffffffff`
  requests the JSON manifest. A response is the manifest or a single chunk,
  ending in FIN; invalid requests reset the stream. No filesystem paths are
  accepted in requests. This application protocol uses Iroh directly, not
  the standard iroh-blobs content-by-hash service.
- Preparing a share scans and hashes all selected regular files once. A file
  is never sent unless its requested bytes still match the selected chunk.
  No archive, symlinks, special files, permissions or timestamps are copied.
  Names must be portable UTF-8; case collisions and traversal are rejected.
- The receiver verifies the manifest, validates the entire tree, checks
  destination conflicts, and then fetches 1 MiB chunks on parallel streams.
  Verified chunks are persisted under the reserved destination directory
  `.teleport-partials/<manifest-hash>/`. Reusing the same destination and
  unchanged selection resumes even with a newly generated sender ticket.
  Cache entries are rehashed before use. Do not edit this directory.
- Final files are assembled from verified chunks and published via hard
  links without replacement. This needs a filesystem supporting hard links
  and temporary space of up to twice the selected bytes. Publication is
  atomic **per file**, not transactional across the whole tree. A crash
  during final assembly may require moving already published paths before
  resuming. Cache cleanup after success is best effort. Transfer progress
  counts verified bytes; wait for `receive` to return before reporting success.
- Bounds: 16 MiB manifest, 65,536 entries, depth 64, 4,096 bytes per relative
  path, 255 bytes per component, 1–16 workers, 32 simultaneous connections.
  File byte capacity depends on available manifest space. Rate limiting is
  aggregate payload pacing, not a wire-rate guarantee.

Run `cargo test -p teleport-core` to exercise independent local-only QUIC
endpoints, simultaneous receivers, restart recovery, integrity failures and
filesystem guards. The tests do not contact a public relay.

## Same-host benchmark

```sh
cargo run --locked --release -p teleport-core --example loopback_bench -- 256
```

The optional argument is a size in MiB. Allow three times that much free
space on the temporary filesystem. Choose an ordinary filesystem via
`TMPDIR` to avoid benchmarking an in-memory filesystem. The program creates
a deterministic, non-sparse fixture with distinct chunks, runs a real
local-only share and receive with four concurrent streams, then independently
hashes the resulting file and fails if any chunk was reused.

Preparation measures source scanning and endpoint startup. Receive measures
receiver startup, QUIC negotiation and transfer, verified chunk persistence,
file assembly, and cache cleanup. Combined time excludes fixture creation,
sender shutdown, and the separate final digest check. The sender and receiver
share a host, process and OS page cache. This measures neither LAN/WAN
throughput nor performance through a relay.
