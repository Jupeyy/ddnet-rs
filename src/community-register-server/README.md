# Community register server

QUIC registration for community and backend servers; HTTP discovery at `/info`
and `/backend-info`. Keep-alive: 10s, transport idle timeout: 15s, reconnect delay: 5s.

```sh
RUST_LOG=info cargo run -p community-register-server -- \
  --register-password registry-secret --backend-ids 1,2
```

Defaults: HTTP/TCP and QUIC/UDP on `127.0.0.1:3003`.
Pass the logged `ADDRESS#PUBLIC_KEY_HASH` to servers via `--register-servers`.
Use `--private-key-file <Ed25519 PKCS#8 PEM>` for a stable pin across restarts.
See `--help` for all options.
