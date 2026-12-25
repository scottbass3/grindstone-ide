#!/usr/bin/env bash
# Downloads the native TypeScript 7 language server from the npm registry.
set -euo pipefail

version=7.1.2
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=linux-x64 ;;
  Linux-aarch64) target=linux-arm64 ;;
  Darwin-arm64) target=darwin-arm64 ;;
  Darwin-x86_64) target=darwin-x64 ;;
  *) echo "Unsupported platform." >&2; exit 1 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

registry="https://registry.npmjs.org/@typescript/typescript-$target"
expected=$(curl -fsSL "$registry/$version" | grep -o '"integrity":"sha512-[^"]*"' | head -1 | cut -d'"' -f4)
curl -fsSL "$registry/-/typescript-$target-$version.tgz" -o "$tmp/ts.tgz"
actual="sha512-$(openssl dgst -sha512 -binary "$tmp/ts.tgz" | base64 | tr -d '\n')"
if [[ -z $expected || $expected != "$actual" ]]; then
  echo "Checksum mismatch." >&2
  exit 1
fi

mkdir -p "$here/typescript"
tar -xzf "$tmp/ts.tgz" -C "$here/typescript" --strip-components=1
echo "Installed in $here/typescript"
