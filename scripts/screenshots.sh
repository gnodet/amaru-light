#!/bin/sh
# Screenshots of the web page of a commit, into web/screenshots/. The
# page's code is untrusted and never touches the host: the committed web/
# folder is piped into a container volume, its dependencies install without
# install scripts and only from the npm registry, and the page is built and
# captured without network access and without any host folder. A last
# container, which runs no code of the page, copies out only the PNG files.
# This script and the Makefile run on the host: on a pull request's branch,
# check that the pull request does not change them.
# `make attach-screenshots PR=<number>` posts them.
#
# Usage: scripts/screenshots.sh [git revision]   (default HEAD: the
#        checked-out commit, without uncommitted changes)
#        scripts/screenshots.sh --pr <number>      (a pull request's head)
# Environment: RUNTIME (podman or docker; default podman if installed),
#              SCREENS (comma-separated screen names; default all).
set -eu
if [ -z "${RUNTIME:-}" ]; then
    if command -v podman >/dev/null 2>&1; then RUNTIME=podman; else RUNTIME=docker; fi
fi

fail() {
    printf 'screenshots: %s\n' "$1" >&2
    exit 1
}

if [ "${1:-}" = --pr ]; then
    pr=${2:-}
    case $pr in
        '' | *[!0-9]*) fail 'give the pull request number: --pr <number>' ;;
    esac
    # The pull request's head, fetched from the remote of the repository gh
    # works with, without checking it out.
    repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
    remote=$(git remote -v | awk -v r="$repo" '{
        url = tolower($2); sub(/\.git$/, "", url); want = tolower(r)
        if (substr(url, length(url) - length(want)) == "/" want || substr(url, length(url) - length(want)) == ":" want) { print $1; exit }
    }')
    [ -n "$remote" ] || fail "no git remote points at $repo"
    git fetch --quiet "$remote" "refs/pull/$pr/head"
    commit=$(git rev-parse FETCH_HEAD)
else
    target=${1:-HEAD}
    commit=$(git rev-parse --verify "$target^{commit}") || fail "unknown revision $target"
fi

# The image must match the exact @playwright/test version the page installs.
version=$(git show "$commit:web/package.json" | tr -d '\r' |
    sed -n 's/^[[:space:]]*"@playwright\/test":[[:space:]]*"\([0-9][0-9.]*\)",*[[:space:]]*$/\1/p' | head -n 1)
[ -n "$version" ] || fail 'web/package.json must pin an exact @playwright/test version'
image="mcr.microsoft.com/playwright:v$version-noble"

out="$PWD/web/screenshots"
rm -rf "$out"
mkdir -p "$out"

name="amaru-screenshots-$$"
volume="$name"
cleanup() {
    "$RUNTIME" rm -f "$name" >/dev/null 2>&1 || true
    "$RUNTIME" volume rm -f "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' HUP INT TERM
"$RUNTIME" volume create "$volume" >/dev/null

limits="--init --memory=4g --pids-limit=2048"

# 1. Unpack the committed web/ folder and install its dependencies, with
#    network access but without any package's scripts, without the pull
#    request's npm settings, and only from the npm registry.
# shellcheck disable=SC2086
git archive --format=tar "$commit:web" |
    "$RUNTIME" run --rm -i --name "$name" $limits -v "$volume:/work" -w /work "$image" \
        sh -c 'tar -xf - && rm -f .npmrc && node - <<"CHECK" &&
const lock = require("/work/package-lock.json")
const pkg = require("/work/package.json")
const bad = []
for (const [path, entry] of Object.entries(lock.packages ?? {})) {
  // Bundled packages come inside their parent, which the check covers.
  if (!path || entry.inBundle) continue
  if (!String(entry.resolved ?? "").startsWith("https://registry.npmjs.org/")) bad.push(path)
}
for (const field of ["dependencies", "devDependencies", "optionalDependencies", "overrides"]) {
  for (const [name, spec] of Object.entries(pkg[field] ?? {})) {
    if (typeof spec !== "string" || /[:/]/.test(spec)) bad.push(`${name}@${JSON.stringify(spec)}`)
  }
}
if (bad.length) {
  console.error(`screenshots: packages not from the npm registry: ${bad.join(", ")}`)
  process.exit(1)
}
CHECK
            npm ci --ignore-scripts --no-audit --no-fund --registry=https://registry.npmjs.org/'

# 2. Build the page and take the screenshots, without network access.
status=0
# shellcheck disable=SC2086
"$RUNTIME" run --rm --name "$name" $limits --network=none -v "$volume:/work" -w /work \
    -e SCREENS="${SCREENS:-}" "$image" \
    sh -c 'npx vite build --logLevel warn && npx playwright test' || status=$?

# 3. Copy out the screenshots: regular files with the names the spec
#    gives, nothing else. Only the image's own tools run here.
owner=''
if [ "$RUNTIME" = docker ] && ! docker info --format '{{.SecurityOptions}}' 2>/dev/null | grep -q rootless; then
    owner="$(id -u):$(id -g)"
fi
# shellcheck disable=SC2086
"$RUNTIME" run --rm --name "$name" $limits --network=none \
    -v "$volume:/work:ro" -v "$out:/out:Z" -e OWNER="$owner" "$image" \
    sh -c 'for f in /work/screenshots/*.png; do
            n=$(basename "$f")
            if [ -f "$f" ] && [ ! -L "$f" ] && [ "$(stat -c %s "$f")" -le 10000000 ] && printf "%s\n" "$n" | grep -Eqx "[a-z0-9-]+-(light|dark|mobile)\.png"; then
                cp "$f" "/out/$n"
            fi
        done
        if [ -n "$OWNER" ]; then chown -R "$OWNER" /out; fi'

[ "$status" -eq 0 ] || fail "the screenshots failed; the ones taken are in $out, but cannot be attached"
written=0
for f in "$out"/*.png; do
    [ -e "$f" ] && written=1
done
[ "$written" -eq 1 ] || fail "no screenshot was written to $out; check SCREENS"
# The commit the screenshots show; attach-screenshots checks it.
printf '%s\n' "$commit" >"$out/COMMIT"
printf 'screenshots: %s, of %s\n' "$out" "$commit"
