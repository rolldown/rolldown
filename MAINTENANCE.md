# Release Rolldown

## Release lines

| Branch | Releases                                             | npm dist-tag | Latest on GitHub |
| ------ | ---------------------------------------------------- | ------------ | ---------------- |
| `main` | New minors and majors, patches for the current minor | `latest`     | Yes              |
| `vX.Y` | Patches for `X.Y`                                    | `previous`   | No               |

Maintenance branches are created from the last release tag of a minor:

```sh
git push origin v1.1.5:refs/heads/v1.1
```

Each maintenance branch also needs its own Vite branch for the Vite and dev server tests, because Vite's `rolldown-canary` follows `main` and can fail on an older line. These branches are named after their Vite minor, for example `v1.2` uses `rolldown-canary-8.3`:

1. In vitejs/vite, create `rolldown-canary-A.B`, where `A.B` is the latest Vite minor that ships rolldown `X.Y`. Base it on that Vite release line, plus any test fixes it needs.
2. On `vX.Y`, set `viteBranch` in `scripts/src/setup-vite/checkout.ts` to that branch and `viteBase` to Vite's `vA.B`. The tests rebase it onto the latest `vA.B`. Until Vite has a `vA.B` branch, they use it as-is.
3. On `main`, add `vX.Y` and that branch to `maintenanceViteBranches` in `.github/workflows/vite-ecosystem-ci-trigger.yml`.

A maintenance branch can only release stable versions within `X.Y` that are lower than the current npm `latest`. Prepare Release, Publish to NPM and Release Crates all check this with `scripts/misc/release-line.mjs`.

## Publishing

1. Run the [Prepare Release](https://github.com/rolldown/rolldown/actions/workflows/prepare-release.yml) workflow from `main` with the version to release, e.g. `1.1.6`. A version lower than npm `latest` is prepared on its `vX.Y` branch, any other on `main`.
2. Review the generated `release: vX.Y.Z` pull request and squash-merge it without changing the title.
3. Approve the `release` environment deployment in the [Publish to NPM](https://github.com/rolldown/rolldown/actions/workflows/publish-to-npm.yml) run.

Merging the release pull request triggers:

- [Publish to NPM](https://github.com/rolldown/rolldown/actions/workflows/publish-to-npm.yml), which publishes the npm packages and creates the `vX.Y.Z` tag and GitHub release.
- [Release Crates](https://github.com/rolldown/rolldown/actions/workflows/release-crates.yml), which publishes the crates to crates.io.

The changelog covers the commits since the last tag reachable from the target branch.

## Backporting

1. Merge the fix into `main`.
2. Create a branch from `vX.Y` and apply the fix with `git cherry-pick -x <commit>`.
3. Open a pull request against `vX.Y` with the original title. Add the `ci: windows` label if the change affects platform-specific code, then rerun all jobs of the pull request's latest `CI` run. Adding the label alone does not start a run.
4. Squash-merge the pull request.

`/ecosystem-ci run` on a pull request against `vX.Y` builds Vite from the branch listed for `vX.Y` in `maintenanceViteBranches`.

## perf-kit

`@rolldown/perf-kit` is versioned independently and only released from `main`. Its tags are `@rolldown/perf-kit@x.y.z` and its changelog is `packages/perf-kit/CHANGELOG.md`.

1. Run the [Prepare perf-kit Release](https://github.com/rolldown/rolldown/actions/workflows/prepare-perf-kit-release.yml) workflow from `main` with the version to release.
2. Review the generated `release: @rolldown/perf-kit@x.y.z` pull request and squash-merge it without changing the title.
3. Approve the `release` environment deployment in the [Publish perf-kit](https://github.com/rolldown/rolldown/actions/workflows/publish-perf-kit.yml) run.

## workerd

`@rolldown/workerd` is versioned independently (`0.x`) and only released from `main`, whenever a build is worth testing. Its tags are `@rolldown/workerd@x.y.z`. It has no changelog file. The release notes are only a link that compares it with the previous `@rolldown/workerd@` tag.

1. Run the [Prepare workerd Release](https://github.com/rolldown/rolldown/actions/workflows/prepare-workerd-release.yml) workflow from `main` with the version to release.
2. Squash-merge the generated `release: @rolldown/workerd@x.y.z` pull request without changing the title.
3. Approve the `release` environment deployment in the [Publish workerd](https://github.com/rolldown/rolldown/actions/workflows/publish-workerd.yml) run. It asks after the build has passed the workerd and Chrome tests.

To test a commit without a release, use its [pkg.pr.new](#canary) preview, which includes this package.

## Canary

Current Canary/preview distribution is handled by `publish-to-pkg.pr.new.yml` (not by an npm canary workflow).

1. Visit https://github.com/rolldown/rolldown/actions/workflows/publish-to-pkg.pr.new.yml
2. Trigger "Run workflow" manually, or:
   - push to `main` with changes under `crates/**`, `packages/**`, lockfiles, `rust-toolchain.toml`, or the workflow file itself, or
   - add the `trigger: preview` label to a PR.
3. Wait for the `Pkg Preview` job to finish and check the published preview at:
   - https://pkg.pr.new/~/rolldown/rolldown
4. For npm canary tag status (view only), check:
   - https://npmx.dev/package/rolldown/v/canary

## pkg.pr.new

https://pkg.pr.new/~/rolldown/rolldown
