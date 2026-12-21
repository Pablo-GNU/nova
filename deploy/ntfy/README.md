# ntfy for iOS background notifications

This configuration runs ntfy on the core host using host networking and listens on all interfaces, including localhost, the LAN and Tailscale. **Firewall TCP port 2586** to allow only the trusted LAN and tailnet; block public and other untrusted interfaces. Never expose this plain HTTP endpoint to an untrusted network: credentials and message content are not encrypted by HTTP (Tailscale encrypts traffic between devices). `server.yml` sets `base-url` to `http://100.64.0.1:2586`, the host's Tailscale address. Core on the same host uses `http://127.0.0.1:2586` as `NOVA_NTFY_URL`.

From `deploy/ntfy`, start the service and create separate non-admin accounts (the commands prompt for passwords):

```sh
docker compose up -d
docker compose exec ntfy ntfy user add nova-core
docker compose exec ntfy ntfy user add nova-phone
docker compose exec ntfy ntfy access nova-core nova-private write-only
docker compose exec ntfy ntfy access nova-phone nova-private read-only
docker compose exec ntfy ntfy token add --label=nova-core nova-core
```

Use a long, private topic name instead of `nova-private` in both access commands and the core configuration. Copy the generated token into the core service's protected environment file as `NOVA_NTFY_TOKEN`; set `NOVA_NTFY_TOPIC` to the topic and `NOVA_NTFY_URL` as above. Restart core after changing its environment. Do not share the token or commit it. The default access policy denies all other users; secure the host and Docker volumes as they contain credentials and cached notification content.

Install the official ntfy iOS app. Add a subscription to the private topic, choose **Use another server**, and enter exactly `http://100.64.0.1:2586`. The iOS upstream push subscription must match ntfy's configured `base-url` exactly. LAN access is available as a secondary route, but do not use a different LAN URL for this iOS subscription. Authenticate as `nova-phone` with its password and allow iOS notifications. Configure Tailscale to connect when away from home. The configured `base-url` uses Tailscale so upstream wake-ups can locate the server away from home; verify reachability on the phone. The upstream relay to `https://ntfy.sh` enables iOS push wake-ups: ntfy sends the message ID to the upstream service while content remains on this server and is fetched by the phone. Review ntfy's upstream privacy model before use.

The notification click target is `nova://notifications`; tapping it opens Nova's Notificaciones panel. Install a Nova build with the custom URL scheme registered. Delivery depends on the server, Tailscale and iOS, and is not guaranteed. At configuration or restart, pending items created more than 10 minutes ago are marked sent without publishing. Core retries failures with capped backoff, but a crash or a lost HTTP response can cause a missed or duplicate delivery.
