# Changesets

Run `pnpm changeset` in a feature or fix branch, select `lg-luma`, choose a patch, minor or major
bump, and describe the user-facing change. Commit the generated Markdown file with the PR.
Documentation-only and maintenance PRs that do not need a release can omit a changeset.

At release time, run `pnpm version:release` in a release PR. It consumes the pending changesets,
bumps `package.json`, updates `CHANGELOG.md` and synchronizes `appinfo.json`, the root `Cargo.toml`,
the `luma` entry in `Cargo.lock` and the versioned IPK examples in `README.md`. Do not run it in
ordinary feature PRs. After merging, publish with the CI `release` job. See
[the release guide](../development.md#releases) for details.
