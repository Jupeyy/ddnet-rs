# Community backend server

Shared account state for community servers. Currently provides sharded, in-memory
online status and subscriptions. Community-server integration is pending.

```sh
cargo run -p community-backend-server -- \
  --id 1 --backend-ids 1,2 --listen 127.0.0.1:3010 \
  --password backend-secret --register-password registry-secret \
  --register-servers '127.0.0.1:3003#<public-key-hash>'
```

Use the endpoint logged by the [registry](../community-register-server/README.md).
Run each backend with a unique ID and the same `--backend-ids` list as the registry.
Live membership changes are not supported. See `--help` for all options.
