# Teleport browser receiver

An **opt-in direct HTTPS sender** for one file, up to 64 MiB. The receiver
only needs a modern browser. This standalone binary does not accept `tp1_`
tickets, proxy Iroh traffic, use a relay, or add a web listener to the CLI.
The sending machine must be reachable by the browser and must have a valid
certificate and matching private key. No certificate bypass or plaintext
fallback is provided.

## Start a private share

Build from the repository root. This package has its own workspace and lock
file, and embeds the repository's Teleport logo at compile time.

```sh
cargo build --locked --release --manifest-path browser/Cargo.toml
browser/target/release/teleport-browser ./report.pdf \
  --cert /private/localhost-chain.pem --key /private/localhost-key.pem \
  --link-file /private/one-time-url.txt --expires 300
```

The default is **loopback only** (`127.0.0.1`, OS-assigned port,
`localhost` certificate). For another computer on a trusted network, choose
an address on the sender and a DNS name whose certificate the receiver's
browser already trusts. For example, add
`--allow-network --bind 192.168.1.20:8443 --host send.example.org` using
your actual address and dedicated hostname. Use a clean, dedicated origin
with no existing service workers. Do not place the sender behind a proxy
that terminates TLS or records authorization headers.

1. Supply PEM certificate chain and unencrypted PEM key as regular, non-link
   files. Restrict key permissions to the owner. The link file must be new
   and in an existing private directory. On Unix it is created with mode
   0600; elsewhere secure the directory ACL first.
2. Share the **entire URL** from that file privately. Never paste it into
   logs or public chats. Do not accept browser certificate warnings.
3. Confirm the displayed filename and size, then choose **Receive and
   verify**. Save is available only after the browser computes SHA-256
   and checks both digest and size against the private link.
4. Keep the sender running until verification completes. Stop it with Ctrl+C
   or wait for expiry (1–900 seconds). Remove the private URL file afterward.

## Trust and limits

- The sender snapshots one selected file into memory. It rejects directories,
  links, oversized inputs and an exact copy of the configured TLS key.
  File bytes and filename are not accessible via an unauthenticated GET.
- The URL fragment contains a random 256-bit bearer capability, digest, size
  and encoded filename. [Fragments stay out of HTTP request targets](https://developer.mozilla.org/en-US/docs/Web/URI/Reference/Fragment).
  The page removes the fragment from the active history entry, then submits
  the capability in the Authorization header only after a user click. The
  initial URL may still be visible to extensions, clipboard managers or the
  service used to send it. Anyone holding the URL can redeem it.
- TLS 1.3 terminates on the sender. The server validates the Host, Origin,
  same-origin fetch metadata and capability before atomically accepting
  **one** request. A failed download after redemption consumes the link.
  Neither the link nor request details are printed by the server.
- The checksum checks the bytes against the supplied link. It does not
  authenticate the person sending the link or make an unknown file safe.
  The trusted HTTPS origin supplies the verification code. The browser
  needs memory for the entire file because [Web Crypto digest does not
  stream input](https://developer.mozilla.org/en-US/docs/Web/API/SubtleCrypto/digest).
  There is no resume, directory or multi-receiver mode here.

## Why not the native transfer ticket?

Iroh 1.7 has a WASM browser endpoint, but its [browser address watcher](https://docs.rs/iroh/1.7.0/src/iroh/endpoint.rs.html#1363-1385)
reports relay URLs rather than raw IP sockets. The [browser relay client](https://docs.rs/iroh-relay/1.7.0/src/iroh_relay/client.rs.html#464-505)
uses browser WebSockets. A relay-capable WASM receiver would need a trusted
distribution origin, browser-compatible ticket and chunk handling, and a
browser-reachable relay. The native local-only ticket intentionally lacks
that relay. This receiver uses a separate trust model and is not a tested
WASM implementation.

## Test without a public endpoint

```sh
cd browser
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
python3 tests/browser_smoke.py target/debug/teleport-browser
```

The Linux smoke test requires Python Playwright, Chromium, OpenSSL and
NSS `certutil`. Pass `--chromium /path/to/chromium` for an existing binary.
The test creates a disposable CA in an isolated temporary browser home,
does not alter the actual user's trust store, keeps certificate validation
enabled, and uses only loopback HTTPS. It verifies a 1,048,601-byte binary
download, mobile-width layout, replay denial, digest mismatch, and file
guards. Only the synthetic fixture is used. A public network, real production
certificates, and other browser engines have not been tested.
