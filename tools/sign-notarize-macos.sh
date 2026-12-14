#!/usr/bin/env bash
# Sign, package, notarize, staple, and verify a macOS OpenVector.app DMG.
# Supports both CI (ephemeral keychain from APPLE_DEVELOPER_ID_P12) and local
# Mac signing (existing keychain + DEVELOPER_ID + NOTARY_PROFILE).
set -euo pipefail
set +x

if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
  echo "Usage: bash tools/sign-notarize-macos.sh <OpenVector.app> <output.dmg> <arch> [verification-cli]" >&2
  exit 1
fi

SOURCE_APP="$1"
OUTPUT_DMG="$2"
ARCH="$3"
VERIFY_CLI="${4:-}"

if [ ! -d "$SOURCE_APP" ]; then
  echo "Expected macOS app bundle at $SOURCE_APP" >&2
  exit 1
fi

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)
OUTPUT_DIR=$(cd "$(dirname "$OUTPUT_DMG")" && pwd)
OUTPUT_DMG="$OUTPUT_DIR/$(basename "$OUTPUT_DMG")"

umask 077
WORKDIR=$(mktemp -d "${TMPDIR:-/tmp}/openvector-macos-sign.XXXXXX")
MOUNTPOINT=""
EPHEMERAL_KEYCHAIN=""
ORIG_KEYCHAINS=()

cleanup() {
  if [ -n "$MOUNTPOINT" ] && [ -d "$MOUNTPOINT" ]; then
    hdiutil detach "$MOUNTPOINT" -force >/dev/null 2>&1 || true
  fi
  if [ -n "$EPHEMERAL_KEYCHAIN" ]; then
    if [ "${#ORIG_KEYCHAINS[@]}" -gt 0 ]; then
      security list-keychains -d user -s "${ORIG_KEYCHAINS[@]}" >/dev/null 2>&1 || true
    fi
    security delete-keychain "$EPHEMERAL_KEYCHAIN" >/dev/null 2>&1 || true
  fi
  rm -rf "$WORKDIR"
}
trap cleanup EXIT

# Set up an ephemeral signing keychain when CI supplies a base64 .p12 certificate.
KEYCHAIN_ARGS=()
if [ -n "${APPLE_DEVELOPER_ID_P12:-}" ]; then
  : "${APPLE_DEVELOPER_ID_P12_PASSWORD:?APPLE_DEVELOPER_ID_P12_PASSWORD is required with APPLE_DEVELOPER_ID_P12}"
  EPHEMERAL_KEYCHAIN="$WORKDIR/signing.keychain-db"
  KEYCHAIN_PASS=$(openssl rand -hex 24)
  while IFS= read -r line; do
    cleaned=$(printf '%s' "$line" | sed -E 's/^[[:space:]]*"?//; s/"?[[:space:]]*$//')
    [ -n "$cleaned" ] && ORIG_KEYCHAINS+=("$cleaned")
  done < <(security list-keychains -d user)

  security create-keychain -p "$KEYCHAIN_PASS" "$EPHEMERAL_KEYCHAIN"
  security set-keychain-settings -lut 21600 "$EPHEMERAL_KEYCHAIN"
  security unlock-keychain -p "$KEYCHAIN_PASS" "$EPHEMERAL_KEYCHAIN"

  P12_PATH="$WORKDIR/certificate.p12"
  printf '%s' "$APPLE_DEVELOPER_ID_P12" | base64 --decode > "$P12_PATH"
  security import "$P12_PATH" -P "$APPLE_DEVELOPER_ID_P12_PASSWORD" -T /usr/bin/codesign -t cert -f pkcs12 -k "$EPHEMERAL_KEYCHAIN"
  rm -f "$P12_PATH"
  unset APPLE_DEVELOPER_ID_P12 APPLE_DEVELOPER_ID_P12_PASSWORD

  security list-keychains -d user -s "$EPHEMERAL_KEYCHAIN" ${ORIG_KEYCHAINS[@]+"${ORIG_KEYCHAINS[@]}"}
  security set-key-partition-list -S apple-tool:,apple:,codesign: -k "$KEYCHAIN_PASS" "$EPHEMERAL_KEYCHAIN" >/dev/null
  KEYCHAIN_ARGS=(--keychain "$EPHEMERAL_KEYCHAIN")
fi

DEVELOPER_ID="${APPLE_DEVELOPER_ID:-${DEVELOPER_ID:-}}"
if [ -z "$DEVELOPER_ID" ]; then
  FIND_ARGS=(-v -p codesigning)
  if [ -n "$EPHEMERAL_KEYCHAIN" ]; then
    FIND_ARGS+=("$EPHEMERAL_KEYCHAIN")
  fi
  DEVELOPER_ID=$(security find-identity "${FIND_ARGS[@]}" | sed -nE 's/.*"([^"]*Developer ID Application:[^"]*)".*/\1/p' | head -n 1)
fi
if [ -z "$DEVELOPER_ID" ]; then
  echo "No Developer ID Application signing identity found." >&2
  exit 1
fi

# Configure notarytool credentials: API key, Apple ID, or existing keychain profile.
NOTARY_ARGS=()
if [ -n "${APPLE_NOTARY_KEY_P8:-}" ]; then
  : "${APPLE_NOTARY_KEY_ID:?APPLE_NOTARY_KEY_ID is required with APPLE_NOTARY_KEY_P8}"
  : "${APPLE_NOTARY_ISSUER_ID:?APPLE_NOTARY_ISSUER_ID is required with APPLE_NOTARY_KEY_P8}"
  KEY_PATH="$WORKDIR/AuthKey.p8"
  printf '%s' "$APPLE_NOTARY_KEY_P8" | base64 --decode > "$KEY_PATH"
  unset APPLE_NOTARY_KEY_P8
  NOTARY_ARGS=(--key "$KEY_PATH" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID")
elif [ -n "${APPLE_ID:-}" ]; then
  : "${APPLE_APP_PASSWORD:?APPLE_APP_PASSWORD is required with APPLE_ID}"
  : "${APPLE_TEAM_ID:?APPLE_TEAM_ID is required with APPLE_ID}"
  NOTARY_ARGS=(--apple-id "$APPLE_ID" --password "$APPLE_APP_PASSWORD" --team-id "$APPLE_TEAM_ID")
elif [ -n "${NOTARY_PROFILE:-}" ]; then
  NOTARY_ARGS=(--keychain-profile "$NOTARY_PROFILE")
else
  echo "Configure APPLE_NOTARY_KEY_P8 (with KEY_ID and ISSUER_ID), APPLE_ID (with APP_PASSWORD and TEAM_ID), or NOTARY_PROFILE." >&2
  exit 1
fi

submit_notary() {
  local artifact="$1"
  local receipt="$2"
  xcrun notarytool submit "$artifact" "${NOTARY_ARGS[@]}" --wait --timeout 30m --output-format json > "$receipt"
  node -e '
    const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
    console.log("Notary status:", r.status, "id:", r.id || "none");
    if (r.status !== "Accepted") process.exit(1);
  ' "$receipt"
}

# Work on a fresh copy so the candidate app stays untouched.
APP="$WORKDIR/OpenVector.app"
ditto "$SOURCE_APP" "$APP"

codesign --force --options runtime --timestamp ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} --sign "$DEVELOPER_ID" "$APP"
codesign --verify --deep --strict "$APP"
codesign --display --verbose=4 "$APP"

APP_ZIP="$WORKDIR/OpenVector-$ARCH.zip"
APP_RECEIPT="$OUTPUT_DIR/app-$ARCH-notary.json"
ditto -c -k --keepParent "$APP" "$APP_ZIP"
submit_notary "$APP_ZIP" "$APP_RECEIPT"
xcrun stapler staple "$APP"
xcrun stapler validate "$APP"
spctl --assess --type execute --verbose=2 "$APP"

DMG_ROOT="$WORKDIR/dmg-root-$ARCH"
mkdir -p "$DMG_ROOT"
ditto "$APP" "$DMG_ROOT/OpenVector.app"
ln -s /Applications "$DMG_ROOT/Applications"

rm -f "$OUTPUT_DMG"
hdiutil create -volname OpenVector -srcfolder "$DMG_ROOT" -format UDZO "$OUTPUT_DMG"
codesign --force --timestamp ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} --sign "$DEVELOPER_ID" "$OUTPUT_DMG"

DMG_RECEIPT="$OUTPUT_DIR/dmg-$ARCH-notary.json"
submit_notary "$OUTPUT_DMG" "$DMG_RECEIPT"
xcrun stapler staple "$OUTPUT_DMG"
xcrun stapler validate "$OUTPUT_DMG"
codesign --verify --strict "$OUTPUT_DMG"
hdiutil verify "$OUTPUT_DMG"
spctl --assess --type open --context context:primary-signature --verbose=2 "$OUTPUT_DMG"

# Mount read-only at a task-owned mountpoint and verify the packaged app inside.
MOUNTPOINT="$WORKDIR/mnt-$ARCH"
mkdir -p "$MOUNTPOINT"
hdiutil attach "$OUTPUT_DMG" -readonly -nobrowse -mountpoint "$MOUNTPOINT" >/dev/null
diff -qr "$APP" "$MOUNTPOINT/OpenVector.app"
codesign --verify --deep --strict "$MOUNTPOINT/OpenVector.app"
spctl --assess --type execute --verbose=2 "$MOUNTPOINT/OpenVector.app"
if [ -n "$VERIFY_CLI" ]; then
  node "$REPO_ROOT/tools/check-desktop-package.mjs" "$MOUNTPOINT/OpenVector.app/Contents/MacOS/openvector-gui" "$VERIFY_CLI"
fi
hdiutil detach "$MOUNTPOINT" >/dev/null
MOUNTPOINT=""

echo "Signed and notarized $OUTPUT_DMG"
