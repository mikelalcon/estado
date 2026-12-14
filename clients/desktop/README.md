# estado Desktop & Mobile Client (Tauri 2)

Native desktop (macOS, Linux, Windows) and mobile-ready (Android) client for `estado`, built with **Tauri 2 + React + TypeScript + Tailwind CSS**, sharing the Rust `estado-client` crate for pinned-TLS HTTPS and SSE live updates.

## Desktop Development

```bash
cd clients/desktop
npm install
npm run tauri dev
```

Build a release bundle (`.app`/`.dmg` on macOS, `.AppImage`/`.deb` on Linux):

```bash
npm run tauri build
```

## Keyboard Shortcuts

- `⌘K` / `Ctrl+K` — Quick switch across server Inboxes, projects, tasks, open questions, and decisions
- `j` / `k` (or `↑` / `↓`) + `Enter` — Navigate tasks and open the Task Detail Drawer
- `y` / `n` / `a` / `1–9` — Accept pick, reject pick, ask again, or choose an option while a Question Drawer is open
- `m` — Focus the message composer
- `h` — Toggle hiding completed/cancelled tasks
- `r` — Refresh all servers
- `Esc` — Close open drawer or modal

## Android Build (Tauri 2 Mobile)

The Rust backend already gates desktop-only dependencies (`tray-icon`, `estado-server`) behind `#[cfg(not(mobile))]`, stores saved servers in Android's `app_data_dir()`, and the React UI automatically switches to a slide-over server drawer + bottom navigation tabs below `768px` / `1024px`.

### Prerequisites

1. Install Android CLI tools (`brew install --cask android-commandlinetools`) and NDK (`sdkmanager "ndk;27.2.12479018"`), then set:
   ```bash
   export ANDROID_HOME="$(brew --prefix)/share/android-commandlinetools"
   export NDK_HOME="$ANDROID_HOME/ndk/$(ls -1 "$ANDROID_HOME/ndk" | tail -1)"
   ```
2. Add the Rust Android target (`aarch64-linux-android` for modern 64-bit phones):
   ```bash
   rustup target add aarch64-linux-android
   ```

### Initialize, Build & Install on Android

```bash
cd clients/desktop
npm run tauri -- android init --ci
cp android-overrides/AndroidManifest.xml src-tauri/gen/android/app/src/main/
cp android-overrides/MainActivity.kt src-tauri/gen/android/app/src/main/java/dev/estado/desktop/
npm run tauri -- android build --apk --debug --target aarch64
adb install -r src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
```

Copying `android-overrides/` enables native voice dictation, edge-to-edge system-bar insets, the Wi-Fi multicast lock for LAN mDNS auto-discovery, and the Android 16/17+ `ACCESS_LOCAL_NETWORK` runtime prompt.

### Pairing a Phone

1. Open the desktop app and click the QR icon next to **local** (or run `estado serve pair phone` in a terminal).
2. On Android, allow **Local network** if prompted (Android 16/17+), then tap **+ Server** → **Scan QR code** (uses native CameraX via `tauri-plugin-barcode-scanner`), or paste the `estado://pair?...` URL manually.
3. The app prefers your local LAN IP first (with automatic mDNS rediscovery on DHCP changes) and falls back to Tailscale when you're away from home.
