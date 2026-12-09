#!/usr/bin/env bash
# Resolve the profile and channel for a workflow run and export them for later steps.
#   profile.sh [requested-profile]
# PROFILE (a repository variable) decides. A requested profile that differs from it is an error.
set -euo pipefail
profile=${PROFILE:-}
req=${1:-}
case $profile in dev) channel=dev ;; release) channel=stable ;; *) echo "repository variable PROFILE must be dev or release" >&2; exit 1 ;; esac
if [ -n "$req" ] && [ "$req" != "$profile" ]; then
  echo "requested profile $req does not match this repository's PROFILE ($profile)" >&2; exit 1
fi
{ echo "PROFILE=$profile"; echo "CHANNEL=$channel"; } >> "$GITHUB_ENV"
echo "profile $profile, channel $channel"
