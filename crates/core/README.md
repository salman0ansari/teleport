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

### Reference run (not a throughput guarantee)

Three fresh 268,435,456-byte transfers on the same Linux 6.18.64 x86-64 VM
(AMD EPYC 9V74, nine logical CPUs available, ext4 temporary storage). Rust
1.100.1, release optimization with LTO disabled and 16 codegen units,
Iroh 1.7.0, four Tokio workers and four transfer streams.

| Run | Prepare | Receive | Combined | Receive rate |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 1.173 s | 1.631 s | 2.803 s | 156.98 MiB/s |
| 2 | 1.234 s | 1.242 s | 2.477 s | 206.12 MiB/s |
| 3 | 1.191 s | 1.399 s | 2.590 s | 182.99 MiB/s |

Each run reported zero reused bytes and the same independently verified
BLAKE3 digest:
`8935758ad83add3e47ff6f537847cb92eedbe0f56a670c6793c76897613a8a99`.
Intervals are rounded independently; rates use unrounded times.

## Relay fallback

By default the sender waits up to five seconds for Iroh's home relay before
issuing a ticket. The ticket is a snapshot: **a later relay connection does
not add an address to an already printed ticket**. If a ticket has no relay
hint, use a direct route or start a new share after connectivity recovers.

- `Share::advertises_relay()` reports whether the ticket contains at least
  one relay URL accepted by the configured relay map.
- `Share::relay_connected()` checks the sender's live home-relay status
  against those same URLs. It returns false for closed and local-only shares.
  A connected sender does not establish which path a particular receiver
  selected, or prove that both sides of a real NAT can reach the relay.
- The default receiver accepts only the built-in Iroh relay map. A ticket
  cannot add a third-party relay. Local mode disables relay transport.

### Reproducible private relay test

```sh
cargo test --locked -p teleport-core --features local-relay-test --lib relay_only_transfer
```

The fixture runs only in a feature-enabled test build. It binds a disposable
Iroh HTTPS relay to IPv4 loopback on an OS-assigned port, generates a fresh
certificate, and pins it as the sole trusted root for both test endpoints.
The fixture does not disable TLS verification. It uses no public relays or
DNS publishing. Both endpoints have direct IP transports removed. The test
checks the issued relay hint, rejects it under normal production policy,
checks that Iroh selected the relay and has no IP data path, and transfers
2,097,275 synthetic bytes through the authenticated chunk protocol. It verifies
the received bytes and closes the relay. This is **forced relay transport**,
not a test of real-world NAT traversal or seamless failover.

### Manual release gate: two independent NATs

Use only controlled devices, approved network connections, and disposable
synthetic data. Do not use real documents. Never include ticket strings,
endpoint IDs, IP addresses, or command lines containing tickets in logs.

1. Use the same release build on two machines behind different NATs. Start
   a new share with relay support enabled. Confirm the ticket advertises
   a route and the sender reports a matching connected relay. Record only
   the booleans, versions, and test time.
2. Transfer a synthetic file with a known BLAKE3 digest, then verify the
   received file independently. Observe the selected Iroh path type via
   `Connection::paths()` on a diagnostic build. A relay hint alone cannot
   distinguish a direct transfer from a relayed transfer.
3. Repeat with an approved test network where direct peer UDP is unavailable
   but the configured HTTPS relay is reachable. Require an actual selected
   relay path and an identical digest. Interrupt partway, resume into the
   same destination, and verify that previously checked chunks were reused.
4. With the same relay-dependent topology, confirm local-only mode does
   not fall back to a relay. Close shares, revoke temporary network settings,
   and remove only synthetic test artifacts. Record failures or unobserved
   path types as open release checks, not a successful WAN result.
