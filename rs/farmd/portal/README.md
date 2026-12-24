# farmd Worker Registration Portal (`farm.example.com`)

Self-service worker onboarding portal and interactive CLI pairing installers for the `farmd` job farm (`farmd-portal`).

## Files

| File | Purpose |
|---|---|
| `server.py` | Dependency-minimal Python HTTP server (`127.0.0.1:8420`) serving the registration UI, `POST /api/register`, `/downloads/*` (including optional `/downloads/farmd.exe`) with `X-Content-Sha256`, and optional read-only dashboards (`/validate/`, `/bench/`). |
| `fleet.py` | Fleet data for `/api/fleet/*`, read with `farmd fleet --state DIR` and kept for ten seconds. |
| `auth.py` | Fail-closed Cloudflare Access RS256 JWT + JWKS verification (and optional shared-secret proxy mode / `--dev-user` test mode) + explicit allowlist. |
| `validation.py` | Strict worker-name slug check, single-line OpenSSH `ssh-ed25519` wire-format validation, and atomic/idempotent `authorized_keys` writer. |
| `ui.html` | Dark-mode registration page (no external CDN assets). |
| `fleet.html` | Fleet dashboard at `/farm`: totals, paged worker list, load charts, and job statistics by category (no external assets). |
| `install-worker.sh` | Linux interactive CLI pairing installer (masked token prompt, `[Y/n]` login-autostart prompt, polite idle-priority systemd units, live smoke test). |
| `install-worker.ps1` | Windows PowerShell interactive CLI pairing installer (masked `SecureString` prompt, `[Y/n]` logon-autostart Scheduled Task + WSL2 idle units, live smoke test). |
| `deploy/Caddyfile.farm` | Caddy site block for `farm.example.com`. |
| `deploy/farmd-portal.service` | Hardened systemd unit for `farm-server.example.com`. |
| `deploy/allowlist.example` | Starter allowlist (`alice`, `bob`). |
| `test_portal.py` | Offline pytest suite covering auth fail-closed, SSH key injection negative controls, end-to-end registration, Linux installer, and PowerShell checks. |

## Operator Setup (Cloudflare Access + `farm-server.example.com`)

1. In Cloudflare Zero Trust -> **Access -> Applications -> Add an application -> Self-hosted**, set Application domain to `farm.example.com`.
2. Add an **Allow** policy naming the opted-in users (`alice` and `bob` email addresses) and copy the Application **Audience (AUD) Tag** and your **Team Domain** (`<team>.cloudflareaccess.com`).
3. Create `/etc/farmd-portal/allowlist.txt` from `deploy/allowlist.example` (mode `0640`) and `/etc/farmd-portal/portal.env` (mode `0600`) with `CF_ACCESS_TEAM_DOMAIN`, `CF_ACCESS_AUDIENCE`, `FARMD_SERVER_KEY`, `SSH_HOST_FINGERPRINT` (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`), `SSH_KNOWN_HOSTS_LINE`, and `FARMD_RELEASE_KEY` (the public half printed by `farmd release keygen`). Connection codes carry the release key to each new machine. Without it, those machines never update themselves.
4. Stage the static x86-64 Linux `farmd` binary at `/var/lib/farmd-portal/downloads/farmd` and the Windows client at `/var/lib/farmd-portal/downloads/farmd.exe`, with the signed `releases.json` beside them (the page takes the versions it shows from that list, and shows none for a file whose hash the list does not have), install `deploy/Caddyfile.farm` into Caddy, and enable `deploy/farmd-portal.service` (`systemctl enable --now farmd-portal`).
5. Verify `https://farm.example.com` prompts for Cloudflare Access login, allows `alice` and `bob`, and returns `403` for any unauthenticated or non-allowlisted request.

## Local Tests

The suite needs PyJWT and `cryptography` installed, and no validation step
runs it yet, so run it by hand from the repository root:

```bash
pytest -q rs/farmd/portal/test_portal.py
```
