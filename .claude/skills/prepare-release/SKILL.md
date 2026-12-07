---
name: prepare-release
description: Prepare an Amaru Light release or early-access build — check what changed since the last tag, flag migrations, settings, result-contract, prompt and API changes that affect existing installations, bump the version in both crates and Cargo.lock, run the gates and package/image checks, and draft release notes — following docs/releasing.md (X.Y.x branches, bare X.Y.Z tags, JReleaser). Use when asked to cut a release, prepare release notes, or check a branch is releasable. Never pushes tags or runs release workflows without explicit approval.
---

# Prepare a release

## Purpose

Make a release that installs, upgrades an existing database and settings
file without surprises, and says what changed for the operator.

## Context and prerequisites

- `docs/releasing.md` — channels (nightly, early access, release), the
  version convention (`X.Y.Z-dev` on branches, `X.Y.Z` releases), release
  branches `X.Y.x`, bare tags, `cargo set-version --workspace`.
- `scripts/check-version.sh`, `scripts/package.sh`,
  `scripts/test-package.sh`, `scripts/test-image.sh`, `jreleaser.yml`,
  `jreleaser/changelog.tpl` (the changelog is written from commit
  subjects, so Conventional Commits matter).
- `.github/workflows/early-access.yml`, `release.yml`, `publish.yml`.

## Procedure

1. **Range** — `git log --oneline <last-tag>..HEAD` (or since the first
   commit if no tag). Group by `feat`, `fix`, `docs`, `ci`, `chore`.
2. **Upgrade impact** — check the range for:
   - migrations added to `src/db/migrate.rs` (irreversible; note them);
   - settings keys added, renamed or removed (`src/settings.rs`; unknown
     keys fail at startup, so renamed keys break old files);
   - result contract changes (`src/contract.rs`) and new prompt
     placeholders (`prompts/`) that installation overrides lack;
   - API shape changes for anyone scripting `/api/...`;
   - container and packaging changes (`Containerfile`, `packaging/`).
3. **Version** — on the release branch, `cargo set-version --workspace
   X.Y.Z` (both crates and `Cargo.lock`); check with
   `scripts/check-version.sh release X.Y.Z`.
4. **Gates** — `make check`, `make web-check`, `make package` +
   `scripts/test-package.sh dist/...`, `make image-check`
   ([validation.md](../_reference/validation.md)).
5. **Notes** — a draft: highlights, upgrade notes from step 2 (what an
   operator must do), fixes, known limitations. Keep commit-generated
   changelog intact; add upgrade notes where `docs/releasing.md` says
   they go, or in the GitHub release body.
6. **Dry run** — offer the workflow's `dryRun` input before the real run.
7. **Stop for approval** before pushing the version commit, the tag, or
   running a release workflow; these publish images and releases.

## Architectural constraints

- Never move `latest` or tags by hand; the workflows do it.
- Never edit a shipped migration to make an upgrade work; add one.
- Tags are bare versions (`0.2.0`), never `v0.2.0`.

## Validation

- `check-version.sh` passes; packages install with `test-package.sh`;
  the image smoke test passes.
- Every upgrade-impact item from step 2 is in the notes or marked none.

## Deliverables

Version bump commit (not pushed until approved), upgrade-impact list,
release notes draft, gate results.

## References

- `docs/releasing.md`, `docs/development.md` "Continuous integration"
- Skills: document-feature, create-database-change, add-setting
