# Releasing Amaru Light

Amaru Light publishes three kinds of builds. All images go to
`ghcr.io/amaru-oss/amaru-light` for `amd64` and `arm64`.

- **Nightly**: the image of `main`, built by the `nightly` workflow on every
  push to `main`, once a day and by hand.

The other two work the same way as
[Wanaku](https://github.com/wanaku-ai/wanaku):

- **Early access**: a rolling prerelease of the development version, built
  on demand from any branch by the `early-access` workflow.
- **Releases**: stable `X.Y.Z` versions, built by the `release` workflow
  when a version tag is pushed.

Early access and releases run `.github/workflows/publish.yml`, which:

1. checks that the version equals the version of both packages,
   `amaru-light` and `amaru-guard` (`scripts/check-version.sh`);
2. runs the tests, builds the package with `make package` and installs it
   with `scripts/test-package.sh` on Linux x86_64, Linux aarch64, macOS
   x86_64 and macOS aarch64;
3. builds the base image on linux/amd64 and linux/arm64, smoke-tests it with
   `scripts/test-image.sh`, pushes it and joins the two architectures in one
   manifest;
4. runs [JReleaser](https://jreleaser.org) (`jreleaser.yml`), which writes
   the changelog from the commits since the previous tag, writes
   `checksums_sha256.txt` and creates the GitHub release. The packages are
   not signed for now (`signing.active: NEVER` in `jreleaser.yml`).

| | Early access | Release |
| --- | --- | --- |
| Version | `X.Y.Z-dev` (any version Cargo.toml has) | `X.Y.Z` |
| Started by | running `early-access` by hand | pushing the tag `X.Y.Z` |
| GitHub release | the prerelease `early-access`, replaced on each run | `X.Y.Z` |
| Image tags | `<version>-early-access`, `early-access` | `X.Y.Z`, `X.Y`, `latest` |

`latest` always names the newest release, never a nightly or an
early-access build. Use `nightly` to follow `main`, and a version tag to pin
a release.

Both workflows have a **dryRun** input: it builds, tests and packages
everything and runs JReleaser with `--dry-run`, but pushes no image and
creates no release.

## Nightly builds

`.github/workflows/nightly.yml` runs on every push to `main`, daily at 03:00
UTC (to pick up updates of the base images) and by hand. It first runs the
checks of `ci.yml` (`make fmt-check`, `make clippy`, `make test`), then
`.github/workflows/image.yml` builds the image on both architectures and
smoke-tests it with `scripts/test-image.sh`. Each architecture is pushed
under a run-specific tag first; the final tags `nightly`, `nightly-YYYYMMDD`
and the commit SHA are a multi-architecture manifest over those images. It
publishes no packages and no GitHub release.

## Repository setup

No secrets are needed: the workflows use the job token. Check, in the
repository settings of `amaru-oss/amaru-light`:

- **Workflow permissions** (Settings → Actions → General): the workflows
  ask for `contents: write` (tags and releases), `issues: write` (JReleaser
  comments on the issues a release closes) and `packages: write` (the
  image). An organization policy that caps the token at read access blocks
  them.
- **Variables** (optional): `CONTAINER_REGISTRY` (default `ghcr.io`) and
  `CONTAINER_GROUP` (default the repository owner) move the image, in
  `image.yml` and `publish.yml`. The release notes name `ghcr.io/amaru-oss/amaru-light`; change
  `jreleaser/changelog.tpl` with them.

## Version convention

- `main` carries the next version with a `-dev` suffix, such as `0.2.0-dev`.
- A release removes the suffix, such as `0.2.0`.
- After the release, the branch moves to the next development version, such
  as `0.2.1-dev` on the release branch and `0.3.0-dev` on `main`.

A version change updates `Cargo.toml`, `guard/Cargo.toml` and `Cargo.lock`
together. `cargo set-version` from
[cargo-edit](https://github.com/killercup/cargo-edit) does all three:

```sh
cargo set-version --workspace 0.3.0-dev
```

Without cargo-edit, edit `version` in both `Cargo.toml` files and run
`cargo update --workspace`. The workflows build with `--locked`, so a stale
`Cargo.lock` fails them.

## Publish an early-access build

In the Actions tab, run **early-access** on the branch to build (usually
`main`) with **currentDevelopmentVersion** set to the version in its
`Cargo.toml`, for example `0.2.0-dev`. Or:

```sh
gh workflow run early-access.yml --ref main -f currentDevelopmentVersion=0.2.0-dev
```

The prerelease `early-access` and the image `:early-access` then point at
that commit.

## Cut a release

Releases come from release branches named `X.Y.x`, for example `0.2.x`.
`ci.yml` checks pushes to them.

1. For the first release of a minor version, create the branch and move
   `main` to the next minor version:

   ```sh
   git checkout main && git pull origin main
   git checkout -b 0.2.x && git push origin 0.2.x
   git checkout main
   cargo set-version --workspace 0.3.0-dev
   git commit -a -m "chore: version bump to 0.3.0-dev"
   git push origin main
   ```

2. On the release branch, set the release version:

   ```sh
   export RELEASE_BRANCH=0.2.x RELEASE_VERSION=0.2.0 NEXT_DEVELOPMENT_VERSION=0.2.1-dev
   git checkout "$RELEASE_BRANCH" && git pull origin "$RELEASE_BRANCH"
   cargo set-version --workspace "$RELEASE_VERSION"
   git commit -a -m "chore: version bump to $RELEASE_VERSION"
   git push origin "$RELEASE_BRANCH"
   ```

3. Push the tag. It is the bare version, without a `v`:

   ```sh
   git tag "$RELEASE_VERSION" && git push origin "$RELEASE_VERSION"
   ```

   The `release` workflow publishes the image `:$RELEASE_VERSION` (and
   moves `X.Y` and `latest`), then the GitHub release. It stops when the tag differs from `Cargo.toml`.

4. Move the release branch to the next patch version:

   ```sh
   cargo set-version --workspace "$NEXT_DEVELOPMENT_VERSION"
   git commit -a -m "chore: version bump to $NEXT_DEVELOPMENT_VERSION"
   git push origin "$RELEASE_BRANCH"
   ```

To try a release first, run **release** by hand with the version and
**dryRun** checked, on the release branch.
