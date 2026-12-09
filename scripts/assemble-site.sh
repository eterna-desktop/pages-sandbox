#!/usr/bin/env bash
# Copy a verified build's closures into <site>/cache as zstd nars and pin nix-cache-info.
#
#   assemble-site.sh <build-dir> <site> [<nix-secret-key-file>]
#
# With a key file every narinfo is signed (the publish job). Without one the tree is unsigned
# (the dry run). Needs eterna-catalog and nix on PATH.
set -euo pipefail
build=$(cd "${1:?build dir}" && pwd)
site=${2:?site dir}
key=${3:-}
mkdir -p "$site"
site=$(cd "$site" && pwd)
mapfile -t paths < <(eterna-catalog paths "$build")
dest="file://$site/cache?compression=zstd"
[ -z "$key" ] || dest="$dest&secret-key=$key"
nix --extra-experimental-features nix-command copy --no-check-sigs \
  --from "file://$build/closures" --to "$dest" "${paths[@]}"
printf 'StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 40\n' > "$site/cache/nix-cache-info"
rmdir "$site/cache/build-trace-v2" "$site/cache/log" 2>/dev/null || true
