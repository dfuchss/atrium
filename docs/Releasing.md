# Releasing

Releases are built by `.github/workflows/release.yml` when a tag `v<version>` is pushed; the tag must match the version in the workspace `Cargo.toml`, the only place the version is set (`tauri.conf.json` inherits it and must not set its own). The workflow calls the shared Tauri build workflow of [dfuchss/actions](https://github.com/dfuchss/actions/wiki/Tauri-Workflows): it builds the macOS zips (arm64, x86_64), the Linux AppImages and plain binaries (x86_64, aarch64) and the Windows executable (x86_64), writes `SHA256SUMS`, which the in-app updater requires, and publishes them as the latest GitHub release. It does not run the checks again: the tagged commit is on `main`, where they already passed.

## Changelog

Notes for the user-visible changes go under `## [Unreleased]` in [`CHANGELOG.md`](https://github.com/<<REPO>>/blob/main/CHANGELOG.md) as they happen. Each version has this structure; leave out what is empty:

```markdown
## 1.2.0

Two to four lines of highlights: what this version is about, for someone who reads nothing else.

> **Upgrade notes:** what you have to do or know when you update, e.g. a renamed setting.

### Added

#### All platforms

- Short bullet, without the platform name

#### macOS

#### Linux

#### Windows

### Changed

### Fixed

### Security
```

- The platform groups come in this order: *All platforms*, *macOS*, *Linux*, *Windows*. A bullet under a platform group does not repeat the platform ("On Windows, …").
- Breaking changes go into the *Upgrade notes* callout only, not again as a bullet.
- *Security* is used like the other sections, when a version has such changes.
- 0.1.0 and 0.2.0 were macOS only and have no platform groups.

## Release steps

1. Rename the Unreleased content to a `## X.Y.Z` section (write its highlights) and leave a fresh empty `## [Unreleased]` above it.
2. Set the version in the workspace `Cargo.toml`.
3. Commit and tag `vX.Y.Z`.

## Security updates

`.github/workflows/security-release.yml` checks every six hours whether Renovate merged security updates that are in no release yet, and then publishes one patch release for all of them: it writes the changelog section, sets the version, commits and tags. If `main` also holds other unreleased work, or its checks are not green, it opens an issue instead and the release is up to you. To start it at once, use Actions > security-release > Run workflow, or `gh workflow run security-release.yml` (`-f dry-run=true` only shows what would happen).

## Release notes

The release workflow builds the release notes from the version's `CHANGELOG.md` section, then `.github/release-install.md` (the download overview with links to the tag's files and the install steps per platform; `{{version}}` and `{{tag}}` are replaced), and fails if the section is missing or empty.

To preview a release, run the release workflow by hand (Actions > release > Run workflow, or `gh workflow run release.yml --ref <branch>`): this dry run builds everything for the version in `Cargo.toml` without publishing and keeps the files, `SHA256SUMS` and `release-notes.md` as the run's artifact `release-v<version>`.

## Wiki

The pages of this wiki live in `docs/` of the repository; `.github/workflows/docs.yml` (the shared docs workflow of dfuchss/actions) mirrors them into the wiki on every push to `main` that changes `docs/`. Edit them there, not in the wiki: the next run replaces the wiki's content. Links to the repository use a placeholder for its name, which the workflow fills in.
