#!/usr/bin/env bash
# Fetch the live site of the active profile into <dest>, or leave <dest> empty when nothing is
# published yet.
#
#   PROFILE=dev|release CHANNEL=<c> GH_TOKEN=... live-site.sh <dest> [--catalog-only]
#
# dev:     the newest unexpired `site-dev` artifact of this repository (decision 42).
# release: the `gh-pages` branch (run from a checkout of this repository).
set -euo pipefail

dest=${1:?usage: live-site.sh <dest> [--catalog-only]}
only=${2:-}
profile=${PROFILE:?PROFILE is not set}
channel=${CHANNEL:?CHANNEL is not set}
mkdir -p "$dest"

case $profile in
  dev)
    id=$(gh api "repos/${GITHUB_REPOSITORY}/actions/artifacts?name=site-dev&per_page=10" \
      --jq '[.artifacts[] | select(.expired == false)][0].id // empty')
    if [ -z "$id" ]; then echo "no live dev site yet" >&2; exit 0; fi
    tmp=$(mktemp -d)
    gh api "repos/${GITHUB_REPOSITORY}/actions/artifacts/${id}/zip" > "$tmp/site.zip"
    if [ "$only" = --catalog-only ]; then
      unzip -q "$tmp/site.zip" "catalog/${channel}.json" "catalog/${channel}.json.sig" -d "$dest" || true
    else
      unzip -q "$tmp/site.zip" -d "$dest"
    fi
    rm -rf "$tmp"
    ;;
  release)
    if ! git fetch --quiet --depth 1 origin gh-pages 2>/dev/null; then
      echo "no live release site yet" >&2; exit 0
    fi
    if [ "$only" = --catalog-only ]; then
      mkdir -p "$dest/catalog"
      git show "FETCH_HEAD:catalog/${channel}.json" > "$dest/catalog/${channel}.json" 2>/dev/null || true
    else
      git archive FETCH_HEAD | tar -x -C "$dest"
    fi
    ;;
  *) echo "PROFILE must be dev or release" >&2; exit 2 ;;
esac
