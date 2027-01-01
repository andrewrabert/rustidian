#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if ! command -v cargo-apk >/dev/null 2>&1; then
    echo "cargo-apk is required. Install it with: cargo install cargo-apk" >&2
    exit 1
fi

SDK_ROOT="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
if [[ -z "$SDK_ROOT" ]]; then
    echo "Set ANDROID_SDK_ROOT or ANDROID_HOME to your Android SDK directory." >&2
    exit 1
fi

if [[ -z "${ANDROID_NDK_ROOT:-}" ]] && [[ -d "$SDK_ROOT/ndk" ]]; then
    LATEST_NDK="$(ls -1 "$SDK_ROOT/ndk" | sort -V | tail -n 1)"
    if [[ -n "$LATEST_NDK" ]]; then
        export ANDROID_NDK_ROOT="$SDK_ROOT/ndk/$LATEST_NDK"
    fi
fi

cd "$ROOT"
cargo apk build -p rustidian-android "$@"

APK_PATH="$ROOT/target/debug/apk/rustidian.apk"
if [[ -f "$APK_PATH" ]]; then
    echo "Built Android APK: $APK_PATH"
fi
