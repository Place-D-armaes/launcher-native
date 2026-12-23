# Place D'armes Launcher

Desktop launcher built with Iced 0.14, Luminate, and `sonata_launcher_core`.

## Build and run

```sh
cargo run --locked -p placedarmes_launcher
```

The API defaults to `http://95.31.3.201`. Set `PLACEDARMES_API_BASE` to point at another compatible endpoint. `PLACEDARMES_HOME` overrides the launcher's data directory. Refresh credentials are stored through the operating system keyring; the launcher reports an unavailable keyring and does not fall back to a plaintext file. Password, access-token, and refresh-token requests require HTTPS; plain HTTP is accepted only for loopback when the explicit mock flag is set.

## Local API mock

Start the mock backend in one terminal:

```sh
cargo run --locked -p placedarmes_launcher --bin mock_backend
```

Start the launcher in another terminal:

```sh
SONATA_TEST_ALLOW_LOCAL_HTTP=1 \
PLACEDARMES_API_BASE=http://127.0.0.1:8765 \
cargo run --locked -p placedarmes_launcher
```

Use any username and password for normal login. Use username `2fa` and code `123456` to exercise the second-factor path. The mock uses a deliberately unverified manifest and a loopback file URL. A complete Minecraft install still needs network access to Prism metadata and the managed Java runtime catalog.

The mock game session also serves local skin and cape PNGs to exercise the launch-time texture prefetch and preview. Its server address is loopback, so the demo does not connect to a production game server.

## Manifest verification and transport

The API specification does not provide a public signing key, so the app explicitly selects `Unverified` and displays that manifest signatures are not checked. Do not treat this mode as an anti-cheat guarantee.

The supplied production API and build file URLs use plain HTTP. The app refuses to send credentials or tokens to that endpoint, and the core downloader rejects remote HTTP files; it permits HTTP only for loopback in the explicit local-test mode above. Production use therefore needs HTTPS API and file URLs before users can sign in or download a real build securely. The app does not weaken either transport policy.

## Checks

```sh
cargo fmt --check
cargo check --locked --all-targets
```
