# Gitterdone Desktop

A minimal [Tauri](https://tauri.app/) shell around the live Gitterdone web app. It
is a single window that loads **https://app.gitterdone.org**, so it always shows the
latest deployed version — there is nothing to rebuild when the web app updates.

Tauri uses the operating system's own webview instead of bundling Chromium, so the
app is a few MB (vs. Electron's ~150 MB) and far lighter on memory and startup. It
was ported from Electron — see [`MIGRATION.md`](MIGRATION.md) for the mapping,
the known gaps, and the required CI secrets.

This repo is **completely separate** from the web app's repo and Vercel project.
It contains no application code and no copy of the site — only the desktop wrapper.

## Download (always latest)

These permanent links always serve the newest published build — safe to put on a
landing page once and never update:

- **Windows:** https://github.com/Buena-Agency/gitterdone-desktop/releases/latest/download/Gitterdone.exe
- **macOS (universal):** https://github.com/Buena-Agency/gitterdone-desktop/releases/latest/download/Gitterdone.dmg

> The builds are not yet code-signed. On first launch: **Windows** → SmartScreen
> "More info → Run anyway"; **macOS** → right-click the app → Open.

## Run it (development)

```bash
npm install
npm start          # tauri dev
```

Needs the [Rust toolchain](https://rustup.rs) installed.

## Build a double-clickable macOS app

```bash
npm run build            # current architecture
npm run build:universal  # universal (Apple Silicon + Intel) .dmg/.app
```

The packaged `.app` and `.dmg` land in `src-tauri/target/.../release/bundle/`.

## Application origin

The packaged bridge permits only `https://app.gitterdone.org`. A `GITTERDONE_URL`
override pointing elsewhere is rejected before creating windows. Supporting a
development origin requires an explicit, reviewed capability and native policy
change; an environment variable cannot grant another site native permissions.

## Validation

`npm test` runs synthetic bridge and configuration tests without opening a webview
or contacting the live app. The Check workflow additionally runs locked Cargo
check, Clippy and Rust unit tests on macOS and Windows. Both native jobs must pass
before this migration is considered compile-verified. Installer signing, real
update installation and platform interaction still require separate validation.

## Screen and microphone recording

- **Windows:** the shell sets `window.gdCanRecord`, so the web app offers screen
  recording. WebView2 shows its own screen picker and microphone prompt.
- **macOS:** `src-tauri/Info.plist` and `src-tauri/Entitlements.plist` let the signed
  app ask for the microphone. Screen recording is not advertised: it has not been
  proven in WKWebView under Tauri.

## Mac push notifications and passkeys

Gitterdone sends to Macs through Apple, so notifications arrive while the app is quit,
and signs in with the site's passkeys (Touch ID). Both need a Developer ID provisioning profile in the app. Set up once, in the Apple Developer account (team 87P39MB3U6):

1. Identifiers: the App ID `pro.gitterdone.desktop`, with Push Notifications and Associated Domains on.
2. Profiles: a **Developer ID** profile for that App ID and the certificate that signs the app.
3. This repository's secret `MACOS_PROVISIONING_PROFILE_BASE64`: that file, base64-encoded.

The release workflow checks the profile (`scripts/check-provisioning-profile.mjs`) and stops if macOS would
refuse to open an app signed with it. Without the secret it builds an app that shows notifications only
while it runs and has no passkeys. Passkeys also need the site's `/.well-known/apple-app-site-association`
to list `87P39MB3U6.pro.gitterdone.desktop` under `webcredentials` (Buena-Agency/Gitterdone), and macOS 13.3 or later. Before tagging a release that changes signing, run the workflow by hand and open the app
it builds. Renew the profile before it expires, or when the certificate changes.

## How it works

- `src-tauri/src/lib.rs` — creates the windows and loads the live URL. External
  links open in the user's real browser; failed/blank loads self-heal.
- `src-tauri/scripts/*-bridge.js` — injected `initialization_script`s that expose
  the `window.gd*` bridge to the web app (the Tauri equivalent of a preload).
- `ui/splash.html` — the branded loading splash.
- `src-tauri/tauri.conf.json` + `src-tauri/capabilities/` — app + packaging config
  and the permissions that let the remote page call the shell.
