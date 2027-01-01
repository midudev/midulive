#!/bin/sh
set -eu
cd "$(dirname "$0")"
template=$(mktemp -d)
trap 'rm -f "$template/linux.hbs"; rmdir "$template"' EXIT
{
  echo '# Midulive for Linux · Third-party licenses'
  echo
  echo 'Generated from linux/Cargo.lock by linux/licenses.sh.'
  echo
  sed -n '/^## Rust crates/,$p' ../scripts/licenses.hbs
} > "$template/linux.hbs"
cargo about generate --locked --target x86_64-unknown-linux-gnu -c ../about.toml -o THIRD_PARTY_LICENSES.md "$template/linux.hbs"
sed -e 's/[[:space:]]*$//' -e '${/^$/d;}' THIRD_PARTY_LICENSES.md > "$template/trimmed"
mv "$template/trimmed" THIRD_PARTY_LICENSES.md
