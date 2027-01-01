#!/bin/sh
# Comprobaciones locales antes de compilar los paquetes, sin firmar ni publicar.
set -eu
cd "$(dirname "$0")/.."

for script in scripts/*.sh; do
	sh -n "$script"
done
bun scripts/web-version.ts
bun fmt --check scripts/web-version*.ts
bun lint scripts/web-version*.ts
bun test scripts/web-version.test.ts
cargo clippy --workspace --all-targets --locked -- -D clippy::correctness -D unused-imports
cargo test --workspace --locked -- --test-threads=4
cargo test --locked -- --ignored --test-threads=1 repeated_publications_release_native_sessions day_long_recording_writes_full_index_in_blocks
