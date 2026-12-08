#!/usr/bin/env bash
# Builds an Android APK of Blotter with only the SDK, the NDK and a JDK
# (javac from JAVA_HOME, else the PATH): no Gradle.
#   packaging/android/build-apk.sh <output dir> [abi ...]
# ABIs: arm64-v8a (phones, tablets, TV boxes; the default) and x86_64 (the
# emulator). Needs ANDROID_HOME (default ~/Android/Sdk) with an NDK,
# build-tools and a platform, and the Rust targets for the ABIs.
# Signed with a throwaway key unless ANDROID_KEYSTORE (with
# ANDROID_KEYSTORE_PASS, and ANDROID_KEY_ALIAS and ANDROID_KEY_PASS if the
# keystore needs them) names a real one.
set -euo pipefail

OUT=${1:?usage: build-apk.sh <output dir> [abi ...]}
shift
ABIS=("${@:-arm64-v8a}")
SDK=${ANDROID_HOME:-$HOME/Android/Sdk}
NDK=${ANDROID_NDK_HOME:-$(ls -d "$SDK"/ndk/* | sort -V | tail -1)}
TOOLS=$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)
PLATFORM=$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)
API=26
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
if [[ "${GITHUB_REF_NAME:-}" == v* ]]; then VERSION=${GITHUB_REF_NAME#v}; fi
# 1.2.3 -> 10203; -suffixes ignored.
IFS=. read -r MAJ MIN PAT <<< "${VERSION%%[-+]*}"
CODE=$((MAJ * 10000 + MIN * 100 + PAT))

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

for abi in "${ABIS[@]}"; do
  case $abi in
    arm64-v8a) triple=aarch64-linux-android ;;
    x86_64) triple=x86_64-linux-android ;;
    *) echo "unknown ABI: $abi" >&2; exit 1 ;;
  esac
  env_triple=${triple//-/_}
  upper=${env_triple^^}
  export "CARGO_TARGET_${upper}_LINKER=$TC/$triple$API-clang"
  export "CC_${env_triple}=$TC/$triple$API-clang"
  export "AR_${env_triple}=$TC/llvm-ar"
  # Video (GStreamer) and MIDI are not built for Android yet.
  cargo rustc --release --locked -p blotter --lib --crate-type cdylib \
    --target "$triple" --no-default-features
  mkdir -p "$WORK/apk/lib/$abi"
  cp "target/$triple/release/libblotter.so" "$WORK/apk/lib/$abi/"
  "$TC/llvm-strip" "$WORK/apk/lib/$abi/libblotter.so"
done

sed -e "s/VERSION_CODE/$CODE/" -e "s/VERSION_NAME/$VERSION/" \
  packaging/android/AndroidManifest.xml > "$WORK/AndroidManifest.xml"
"$TOOLS/aapt2" link -o "$WORK/base.apk" --manifest "$WORK/AndroidManifest.xml" \
  -I "$PLATFORM/android.jar"
# The Java part (the second-display output), compiled to dex.
mkdir -p "$WORK/classes" "$WORK/dex"
"${JAVA_HOME:+$JAVA_HOME/bin/}javac" -source 11 -target 11 -nowarn -classpath "$PLATFORM/android.jar" -d "$WORK/classes" \
  $(find packaging/android/java -name '*.java')
"$TOOLS/d8" --min-api "$API" --lib "$PLATFORM/android.jar" --output "$WORK/dex" \
  $(find "$WORK/classes" -name '*.class')
(cd "$WORK/dex" && zip -q "$WORK/base.apk" classes.dex)
# Native libraries stay uncompressed and page-aligned, so Android maps
# them straight from the APK.
(cd "$WORK/apk" && zip -q -0 -r "$WORK/base.apk" lib)
"$TOOLS/zipalign" -f -P 16 4 "$WORK/base.apk" "$WORK/aligned.apk"

KEYSTORE=${ANDROID_KEYSTORE:-}
PASS=${ANDROID_KEYSTORE_PASS:-android}
ALIAS=${ANDROID_KEY_ALIAS:-}
KEYPASS=${ANDROID_KEY_PASS:-$PASS}
if [ -z "$KEYSTORE" ]; then
  KEYSTORE="$WORK/throwaway.keystore"
  ALIAS=blotter
  KEYPASS=$PASS
  keytool -genkeypair -keystore "$KEYSTORE" -storepass "$PASS" -alias "$ALIAS" \
    -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Blotter test build" > /dev/null 2>&1
fi
mkdir -p "$OUT"
APK="$OUT/blotter-$VERSION.apk"
"$TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass "pass:$PASS" \
  ${ALIAS:+--ks-key-alias "$ALIAS"} --key-pass "pass:$KEYPASS" \
  --out "$APK" "$WORK/aligned.apk"
echo "$APK"
