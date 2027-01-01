set default-list := true
set dotenv-load

ANDROID_HOME := env("ANDROID_HOME", env("ANDROID_SDK_ROOT", ""))

export ANDROID_NDK_ROOT := env("ANDROID_NDK_ROOT", ANDROID_HOME / "ndk/30.0.16248370")

default:
    @just --list

# Run the app on the desktop
[positional-arguments]
run *args:
    cargo run --bin rustidian -- "$@"

# Run the release build on the desktop
[positional-arguments]
run-release *args:
    cargo run --release --bin rustidian -- "$@"

# Run the Rustidian server (HTTP/SSE/Collab/MCP)
[positional-arguments]
run-server *args: web-build
    cargo run -p rustidian-server -- "$@"

# Run the release Rustidian server
[positional-arguments]
run-server-release *args: web-build
    cargo run --release -p rustidian-server -- "$@"

# Run the Rustidian CLI client
[positional-arguments]
run-cli *args:
    cargo run -p rustidian-cli -- "$@"

# Build the desktop binary and drawing plugin
build:
    cargo build --release --bin rustidian --bin rustidian-drawing-plugin

# Build the server binary
build-server:
    cargo build --release -p rustidian-server

# Build the CLI binary
build-cli:
    cargo build --release -p rustidian-cli

# Build all desktop, server, and CLI release binaries
build-all:
    cargo build --release --workspace --exclude rustidian-android --exclude rustidian-web

# Install the Android build tool and target
android-setup:
    cargo install cargo-apk
    rustup target add aarch64-linux-android

# Build the Android APK
android-build:
    cargo apk build -p rustidian-android

# Build, install and launch on a connected Android device or emulator
android-run:
    cargo apk build -p rustidian-android
    adb install -r target/debug/apk/rustidian.apk
    adb shell am force-stop io.github.masihmoafi.rustidian
    adb shell am start -n io.github.masihmoafi.rustidian/android.app.NativeActivity
    adb logcat --pid="$(adb shell 'until pidof io.github.masihmoafi.rustidian; do sleep 0.2; done')"

# Build and install the APK on a connected Android device or emulator
android-install: android-build
    adb install -r target/debug/apk/rustidian.apk
    adb shell am force-stop io.github.masihmoafi.rustidian
    adb shell am start -n io.github.masihmoafi.rustidian/android.app.NativeActivity

# Install the web build tool and target
web-setup:
    cargo install --locked trunk
    rustup target add wasm32-unknown-unknown

# Build the web app into dist/
web-build:
    trunk build web/index.html --release --cargo-profile wasm-release

# Build and serve the web app at http://127.0.0.1:8080, rebuilding on change
web-run:
    trunk serve web/index.html --release --cargo-profile wasm-release

# Run formatting, clippy, parity, and packaging lint checks
lint:
    cargo fmt --all -- --check
    python3 scripts/lint-menu-spacing.py
    python3 scripts/check_surface_parity.py
    cargo clippy --locked --workspace --all-targets -- -D warnings
    CC_aarch64_linux_android="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang" \
    AR_aarch64_linux_android="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar" \
    cargo clippy --locked --target aarch64-linux-android -p rustidian-android -- -D warnings
    cargo clippy --locked --target wasm32-unknown-unknown -p rustidian-web --lib -- -D warnings
    python3 scripts/lint-packaging.py

# Format Rust sources
fmt:
    cargo fmt --all

# List direct dependencies with newer versions
outdated:
    cargo outdated --workspace --root-deps-only

# Find unused dependencies
machete:
    cargo machete

# Run workspace tests, optionally filtered by name
[positional-arguments]
test *args:
    cargo test --workspace "$@"
