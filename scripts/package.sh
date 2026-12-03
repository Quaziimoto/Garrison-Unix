#!/bin/sh
# Build a release archive for this machine's architecture:
#   scripts/package.sh            -> dist/garrix-<arch>-linux.tar.gz and dist/SHA256SUMS
# Used by .github/workflows/release.yml; also handy to test install.sh locally.
set -eu
cd "$(dirname "$0")/.."
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  aarch64|arm64) arch=aarch64 ;;
  *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
cargo build --release --locked -p garrix
name="garrix-$arch-linux.tar.gz"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/garrix" dist
cp target/release/garrix "$stage/garrix/"
cp -r deploy "$stage/garrix/deploy"
cp garrix.example.toml README.md LICENSE install.sh "$stage/garrix/"
tar -czf "dist/$name" -C "$stage" garrix
(cd dist && sha256sum "$name" > "$name.sha256")
echo "dist/$name"
