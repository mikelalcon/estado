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

1. Install **Android Studio** (SDK + NDK) and set:
   ```bash
   export ANDROID_HOME="$HOME/Library/Android/sdk"
   export NDK_HOME="$ANDROID_HOME/ndk/$(ls -1 "$ANDROID_HOME/ndk" | tail -1)"
   ```
2. Add the Rust Android targets:
   ```bash
   rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
   ```

### Initialize & Run on Android

```bash
cd clients/desktop
npm run tauri android init
npm run tauri android dev          # Run on connected phone or emulator
npm run tauri android build -- --apk  # Build release APK
```

### Pairing a Phone

1. Open the desktop app and click the QR icon next to **local** (or run `estado serve pair pixel` in a terminal).
2. Paste or scan the `estado://pair?...` URL in the Android app's **+ Server** dialog.
