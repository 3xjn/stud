#!/usr/bin/env sh
set -eu

REPO="3xjn/stud"
INSTALL_DIR="${STUD_INSTALL_DIR:-$HOME/.local/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin) OS_SLUG="macos" ;;
  Linux)  OS_SLUG="linux" ;;
  *)
    echo "Unsupported OS: $OS (on Windows, install via: rokit add $REPO)" >&2
    exit 1
    ;;
esac

case "$ARCH" in
  x86_64|amd64)  ARCH_SLUG="x86_64" ;;
  arm64|aarch64) ARCH_SLUG="aarch64" ;;
  *)
    echo "Unsupported architecture: $ARCH" >&2
    exit 1
    ;;
esac

TAG="${STUD_VERSION:-}"
if [ -z "$TAG" ]; then
  TAG="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
fi
if [ -z "$TAG" ]; then
  echo "Could not resolve latest release tag for $REPO" >&2
  exit 1
fi

VER="${TAG#v}"
ARCHIVE="stud-${VER}-${OS_SLUG}-${ARCH_SLUG}.zip"
URL="https://github.com/$REPO/releases/download/$TAG/$ARCHIVE"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading $URL..."
curl -fsSL "$URL" -o "$TMP/$ARCHIVE"
unzip -q -o "$TMP/$ARCHIVE" -d "$TMP"
mkdir -p "$INSTALL_DIR"
install -m 755 "$TMP/stud" "$INSTALL_DIR/stud"

echo "Installed stud $VER to $INSTALL_DIR/stud"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "Add $INSTALL_DIR to your PATH to run 'stud' directly." ;;
esac
