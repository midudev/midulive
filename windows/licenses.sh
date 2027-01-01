#!/bin/sh
set -eu
cd "$(dirname "$0")"
template=$(mktemp -d)
trap 'rm -f "$template/windows.hbs"; rmdir "$template"' EXIT
{
  echo '# Midulive for Windows · Third-party licenses'
  echo
  echo 'Generated from windows/Cargo.lock by windows/licenses.sh.'
  echo
  sed -n '/^## Rust crates/,$p' ../scripts/licenses.hbs
} > "$template/windows.hbs"
cargo about generate --locked --target x86_64-pc-windows-msvc -c ../about.toml -o THIRD_PARTY_LICENSES.md "$template/windows.hbs"
sed -e 's/[[:space:]]*$//' -e '${/^$/d;u007d' THIRD_PARTY_LICENSES.md > "$template/trimmed"
mv "$template/trimmed" THIRD_PARTY_LICENSES.md
