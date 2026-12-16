# Deployment Behind a Trusted Reverse Proxy

Pharus's API and embedded UI are read-only and loopback-bound by default. They
intentionally have **no built-in TLS, authentication, authorization, CORS,
access logging, or rate limiting**. Do not bind `[api] bind` or
`[metrics] bind` to a public interface. Instead, keep Pharus on loopback and
put it behind a trusted reverse proxy that terminates TLS, authenticates users,
and applies network/rate controls.

This guide describes that trust boundary; it is not a requirement to expose the
API publicly. Local use of `http://127.0.0.1:8080/ui/` needs no proxy.

## Pharus configuration

Enable only what you need and keep both listeners on loopback:

```toml
[index]
enabled = true
path = "pharus-index.sqlite3"

[api]
enabled = true
bind = "127.0.0.1:8080"
serve_images = true    # needed for images/raw in the UI
serve_ui = true        # serves the embedded UI under /ui
max_connections = 16
request_timeout_ms = 2000

[metrics]
enabled = true
bind = "127.0.0.1:9100"   # scrape locally; do not put this on the public proxy
```

The proxy must publish the API and UI on one same-origin hostname (for example
`https://pharus.example.com/`), because the embedded UI uses relative same-origin
requests (`/health`, `/frames`, `/ui/assets/...`, images) and a strict
same-origin CSP. Do not rewrite `/ui` paths or strip `/frames` routes.

The proxy should:

- terminate TLS with a valid certificate and redirect HTTP to HTTPS;
- require authentication for **all** routes, including `/ui`, assets, images,
  and JSON endpoints (`GET /config` exposes effective settings, paths, and
  camera URIs, including any embedded RTSP credentials);
- preserve the `Range` and `Content-Range` headers for
  `/frames/{id}/image` and `/frames/{id}/raw` byte-range requests;
- apply request/connection rate limits and reasonable header/body limits
  (the API is GET-only and has no request bodies);
- set timeouts at least as long as `api.request_timeout_ms` (for example
  30 seconds) so large images are not cut off prematurely;
- avoid caching authenticated responses in shared caches (or use private,
  revalidated caching only if you understand the privacy impact).

Pharus does not read or trust `X-Forwarded-For`, `X-Forwarded-Proto`, or
`X-Forwarded-Host`. It does not write access logs; use the proxy for access
logging, TLS, authentication, and rate limiting. `client_max_body_size` / body
limits can be tiny because Pharus has no mutation or upload endpoints.

## Example: nginx with TLS and basic auth

Generate credentials with `htpasswd -c /etc/nginx/pharus.htpasswd admin` (or
use an SSO/OIDC auth module/proxy). Bind Pharus to `127.0.0.1:8080`.

```nginx
server {
    listen 80;
    server_name pharus.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    server_name pharus.example.com;

    ssl_certificate     /etc/letsencrypt/live/pharus.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/pharus.example.com/privkey.pem;

    auth_basic           "Pharus";
    auth_basic_user_file /etc/nginx/pharus.htpasswd;

    client_max_body_size 16k;

    location / {
        limit_req zone=pharus_per_ip burst=20 nodelay;

        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header Connection "";
        proxy_read_timeout 30s;
        proxy_send_timeout 30s;

        # Let image byte-range requests/responses pass through unchanged.
        proxy_set_header Range $http_range;
        proxy_set_header If-Range $http_if_range;

        # Authenticated responses should not be shared by intermediate caches.
        add_header Cache-Control "private, no-store" always;
    }
}
```

Define the rate-limit zone in the `http {}` block, for example:

```nginx
limit_req_zone $binary_remote_addr zone=pharus_per_ip:10m rate=30r/s;
```

Only expose `/` through this server. Leave `[metrics] bind = "127.0.0.1:9100"`
scraped by Prometheus on the same host (or a separate authenticated internal
listener); do not add a public `/metrics` location.

## Example: Caddy with TLS and basic auth

Caddy obtains/renews TLS certificates automatically. Generate a bcrypt hash with
`caddy hash-password` and bind Pharus to `127.0.0.1:8080`.

```caddyfile
pharus.example.com {
    basic_auth {
        admin $2a$14$replace_with_a_caddy_hash_password_output
    }

    reverse_proxy 127.0.0.1:8080 {
        header_up Host {host}
        transport http {
            read_timeout 30s
            write_timeout 30s
        }
    }
}
```

Caddy forwards `Range` headers by default and keeps the UI and API on the same
origin. For single sign-on, use an authentication proxy or OIDC module in front
of the same reverse-proxy boundary instead of basic auth.

## Security checklist

- [ ] Pharus `api.bind` and `metrics.bind` remain loopback (`127.0.0.1`).
- [ ] Firewall allows public access only to the reverse proxy's TLS port.
- [ ] TLS is valid and HTTP redirects to HTTPS.
- [ ] Every route, including `/ui`, assets, images, `/frames`, `/health`, and
      `/cameras`/`/labels`, requires authentication at the proxy.
- [ ] Metrics `:9100` is not exposed on the public listener.
- [ ] Proxy rate limits, access logs, and timeouts are configured.
- [ ] `Range` requests to image/raw endpoints are forwarded, not stripped.
- [ ] `output.root` filesystem permissions restrict saved frames/sidecars to
      the Pharus service account and authorized administrators.
- [ ] `api.serve_images` and `api.serve_ui` are enabled only when needed.

The read-only API remains opt-in and uses the E1 SQLite index. It has no
mutation endpoints, sidecar serving, streaming/WebRTC endpoints, or built-in
user management; see [ADR 0012](adr/0012-http-query-api.md),
[ADR 0013](adr/0013-api-images-metrics-cursors.md),
[ADR 0014](adr/0014-web-ui.md), and
[ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md).
