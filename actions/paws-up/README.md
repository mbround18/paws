# paws up

Downloads a `paws` release binary for the runner it's running on, puts it on `PATH`, and runs
`paws init` to install the `dagger` CLI (most `paws` subcommands need it). Composite, not
Docker-based — deliberately, so `paws`'s own Dagger calls talk to the runner's real Docker daemon
directly, with no Docker-in-Docker nesting to work around.

## Usage

```yaml
- uses: mbround18/paws/actions/paws-up@main
  with:
    version: v0.0.1-prerelease.1 # or omit for the most recent release

- run: paws ci --toolchain rust
```

### Pinning in release pipelines

`@main` tracks this repo's `main` branch, and `version: latest` tracks the newest release, prereleases
included. **Pinning the action alone does not pin the binary**: `version` still defaults to `latest`,
and the action warns when it is pinned to a tag or SHA but left at `latest`. In any job that holds
publish credentials, pin the action and set `version: action-ref` so the binary follows the pin:

```yaml
- uses: mbround18/paws/actions/paws-up@<commit-sha> # <tag>
  with:
    version: action-ref
```

`action-ref` reads the ref the action was invoked at (`github.action_ref`):

- a `v*` tag (`@v0.0.1-prerelease.56`) installs that release;
- a full commit SHA installs the highest `v*` tag pointing at that commit (stable tags win over
  prereleases), and fails if no release tag points at it;
- a branch (`@main`) or a local `uses: ./actions/paws-up` fails, since neither names a release;
- if paws-up is wrapped in another composite action, the runner reports the outer action's ref
  ([actions/runner#2473](https://github.com/actions/runner/issues/2473)), so `action-ref` fails
  there; set an explicit `version: <tag>` instead.

An explicit `version: <tag>` next to the pinned action works too. A future major release will make
`action-ref` the default.

### Verifying the binary

Set `verify: "true"` to check the downloaded archive's build-provenance attestation before it is
unzipped:

```yaml
- uses: mbround18/paws/actions/paws-up@<commit-sha> # <tag>
  with:
    version: <tag>
    verify: "true"
```

This runs `gh attestation verify <zip> --repo mbround18/paws --signer-workflow
mbround18/paws/.github/workflows/release.yaml`, using `github-token`. The release workflow attests
every archive before it publishes the release. If the check fails, the step fails and nothing is
installed.

Releases from before attestations were added have none, so they fail this check. With
`verify: "true"`, `version: latest` does not fall back to an older release when the check fails:
it stops with an error. Pin `version` to an attested release. `verify` defaults to `"false"` for
now, and is ignored with `git-ref`.

## Inputs

| Input | Default | Description |
| --- | --- | --- |
| `version` | `latest` | A specific tag (e.g. `v0.0.1-prerelease.1`), `action-ref` for the release matching the ref this action is pinned to (see [Pinning](#pinning-in-release-pipelines)), or `latest` for the most recent GitHub Release. **Prereleases are included** when resolving `latest` — this action exists to dogfood `paws` fast, including prerelease iteration, not just pin to stable. A future major release will make `action-ref` the default. |
| `git-ref` | `""` | Build `paws` from source at this branch, tag or commit of `mbround18/paws` (`cargo install --locked --git`) instead of downloading a release — for trying an unreleased change. Takes precedence over `version`; needs `cargo` on the runner and takes a few minutes. |
| `github-token` | `${{ github.token }}` | Used for the release-list/download API calls, to avoid low anonymous rate limits. |
| `install-dagger` | `true` | Also run `paws init` to install the `dagger` CLI. Set to `"false"` to skip if the runner already has it. |
| `verify` | `false` | Set to `"true"` to check the archive's build-provenance attestation (`gh attestation verify`) before unzipping it. Fails closed on releases without one; see [Verifying the binary](#verifying-the-binary). |

## Outputs

| Output | Description |
| --- | --- |
| `version` | The resolved version that was actually installed (useful when `version: latest` was requested). |

## Platform resolution

OS and architecture come from `uname`; on Linux, gnu vs. musl libc is auto-detected (checking for
musl's loader at `/lib/ld-musl-*.so.1`) rather than assumed, since `uname` alone can't tell you
that. The resolved target must be one of `paws_release::known_targets()` in
`crates/paws-release/src/lib.rs` — see the root [`README.md`](../../README.md)'s command table
and [`docs/DEVELOPMENT.md`](../../docs/DEVELOPMENT.md#releases) for the current target matrix.

The binary is installed to `~/.local/bin` and that directory is added to `$GITHUB_PATH`, then
`paws --version` is run once as a sanity check before the step succeeds — a download that
"succeeded" but produced a binary that doesn't run should fail loudly here, not surface as a
confusing failure in whatever step tries to use `paws` next.
