#!/usr/bin/env bash
# Builds a signed APK (ARM64 + x86_64) on Windows with the portable tools (Git Bash).
#   packaging/android/build-local.sh      -> dist/Stitchup-android-v<version>.apk
#   packaging/android/build-local.sh --sign-only   signs the APK of the last build again
# Expects ../tools (Rust, Node, MinGW) and ../tools_android (JDK, SDK, NDK) beside the repository.
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
root="$(cd "$repo/.." && pwd)"
w() { cygpath -m "$1"; }
export RUSTUP_HOME="$(w "$root/tools/rust/rustup")" CARGO_HOME="$(w "$root/tools/rust/cargo")"
export JAVA_HOME="$(w "$(ls -d "$root"/tools_android/jdk/jdk-17* | head -1)")"
export ANDROID_HOME="$(w "$root/tools_android/android-sdk")"
export NDK_HOME="$(w "$(ls -d "$root"/tools_android/android-sdk/ndk/* | tail -1)")"
export ANDROID_USER_HOME="$(w "$root/tools_android/android-user-home")" GRADLE_USER_HOME="$(w "$root/tools_android/gradle-user-home")"
export TMP="$(w "$root/temp")"; export TEMP="$TMP"
bt="$(ls -d "$ANDROID_HOME"/build-tools/* | tail -1)"
# Build scripts run on this PC and need an (empty) libgcc_eh with w64devkit.
shim="$repo/source/app/src-tauri/target/mingw-shim"; mkdir -p "$shim"
[ -f "$shim/libgcc_eh.a" ] || "$root/tools/mingw64/bin/ar.exe" rcs "$shim/libgcc_eh.a"
export LIBRARY_PATH="$(w "$shim")"
export PATH="$root/tools/rust/cargo/bin:$root/tools/mingw64/bin:$root/tools/node:$(cygpath "$JAVA_HOME")/bin:$PATH"
# No folder names of this PC in the program. RUSTFLAGS replaces Tauri's own flags, so its libraries are repeated.
export RUSTFLAGS="--remap-path-prefix=$(cygpath -w "$root")=ws --remap-path-prefix=$(cygpath -w "$CARGO_HOME")=cargo --remap-path-prefix=$(cygpath -w "$repo")=app -Clink-arg=-landroid -Clink-arg=-llog -Clink-arg=-lOpenSLES"

cd "$repo/source/app"
[ -d node_modules ] || npm ci
[ -d src-tauri/gen/android ] || npx tauri android init --ci --skip-targets-install
cp "$repo/packaging/android/MainActivity.kt" src-tauri/gen/android/app/src/main/java/com/stitchup/editor/MainActivity.kt
[ "${1:-}" = --sign-only ] || npx tauri android build --ci --apk --target aarch64 --target x86_64

apk="$(find src-tauri/gen/android/app/build/outputs/apk -name '*release*.apk' | head -1)"
v="$(sed -n 's/^  "version": "\(.*\)",/\1/p' src-tauri/tauri.conf.json)"
key="$repo/private/android/local.p12"
if [ ! -f "$key" ]; then
  mkdir -p "$(dirname "$key")"
  /usr/bin/head -c 16 /dev/urandom | /usr/bin/od -An -tx1 | /usr/bin/tr -d ' \n' > "$key.pass"
  [ "$(/usr/bin/wc -c < "$key.pass")" = 32 ] || { echo "ERROR: no key password made" >&2; exit 1; }
  keytool -genkeypair -keystore "$(w "$key")" -storetype PKCS12 -alias stitchup -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass "$(cat "$key.pass")" -dname "CN=Stitchup"
fi
mkdir -p "$repo/dist"
"$bt/zipalign.exe" -f -P 16 4 "$apk" "$TEMP/stitchup-aligned.apk"
java -jar "$bt/lib/apksigner.jar" sign --ks "$(w "$key")" --ks-type PKCS12 --ks-pass "file:$(w "$key.pass")" \
  --out "$(w "$repo/dist/Stitchup-android-v$v.apk")" "$TEMP/stitchup-aligned.apk"
rm -f "$TEMP/stitchup-aligned.apk"
java -jar "$bt/lib/apksigner.jar" verify --print-certs "$(w "$repo/dist/Stitchup-android-v$v.apk")" | head -2
ls -l "$repo/dist/Stitchup-android-v$v.apk"
