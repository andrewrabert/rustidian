set default-list := true
set dotenv-load

ANDROID_HOME := env("ANDROID_HOME", env("ANDROID_SDK_ROOT", ""))

export ANDROID_NDK_ROOT := env("ANDROID_NDK_ROOT", ANDROID_HOME / "ndk/30.0.16248370")

default:
    @just --list

# Run the app on the desktop
run:
    cargo run

# Run the release build on the desktop
run-release:
    cargo run --release

# Build the desktop binary
build:
    cargo build --release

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

# Run formatting, clippy, and packaging lint checks
lint:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets -- -D warnings
    CC_aarch64_linux_android="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang" \
    AR_aarch64_linux_android="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar" \
    cargo clippy --locked --target aarch64-linux-android -p rustidian-android -- -D warnings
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

# Run tests, optionally filtered by name
[positional-arguments]
test *args:
    cargo test "$@"
