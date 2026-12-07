#!/bin/sh
# Print the image tags that a channel publishes for a version, one per line.
#   release:      X.Y.Z, X.Y and latest (latest names the newest release)
#   early-access: <version>-early-access and the rolling early-access tag
#
# Usage: scripts/image-tags.sh early-access|release VERSION
set -eu
channel=${1:?Usage: scripts/image-tags.sh early-access|release VERSION}
version=${2:?Usage: scripts/image-tags.sh early-access|release VERSION}
case "$channel" in
    release) printf '%s\n' "$version" "${version%.*}" latest ;;
    early-access) printf '%s\n' "$version-early-access" early-access ;;
    *) printf 'image-tags: unknown channel %s\n' "$channel" >&2; exit 1 ;;
esac
