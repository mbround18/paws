# Caching Rust builds with sccache

`paws ci --toolchain rust` can wrap every `rustc` call in
[sccache](https://github.com/mozilla/sccache), storing compiled crates in an
S3-compatible bucket (AWS S3, MinIO, Cloudflare R2, ...). A fresh CI runner then
downloads the crates an earlier run already compiled instead of building them
again.

## Turning it on

Set these in the environment `paws ci` runs in:

| Variable | Required | Meaning |
| --- | --- | --- |
| `SCCACHE_BUCKET` | yes | Bucket name. |
| `AWS_ACCESS_KEY_ID` | yes | Access key for the bucket. |
| `AWS_SECRET_ACCESS_KEY` | yes | Its secret. |
| `AWS_SESSION_TOKEN` | no | For temporary credentials. |
| `SCCACHE_ENDPOINT` | no | Your server, e.g. `https://s3.example.com`. Leave unset for AWS. |
| `SCCACHE_REGION` | no | Defaults to `us-east-1`; use `auto` for R2. |
| `SCCACHE_S3_KEY_PREFIX` | no | Keeps this project's objects under a prefix, e.g. `github/my-repo/`. |
| `SCCACHE_S3_RW_MODE` | no | `READ_ONLY` to only read the cache (see below). Default `READ_WRITE`. |
| `SCCACHE_S3_USE_SSL` | no | `true` if `SCCACHE_ENDPOINT` has no `https://` but needs TLS. |
| `SCCACHE_S3_ENABLE_VIRTUAL_HOST_STYLE` | no | `true` for virtual-host addressing; path style is the default, which suits most self-hosted servers. |

When the bucket and both keys are present, `paws ci` prints `ci: sccache on`
and:

- installs sccache (a pinned release, checked against its published SHA-256)
  into the build image;
- sets `RUSTC_WRAPPER=sccache` and `CARGO_INCREMENTAL=0` (sccache cannot cache
  incremental builds);
- passes the `AWS_*` values only as Dagger secrets, so they never appear in the
  build log or an image layer;
- prints `sccache --show-stats` after the build step.

When any of the three is missing, it prints why and builds without sccache.
Nothing fails. Pass `--no-sccache` to build without it even when everything is
set.

If the bucket can't be reached, or rejects the key, sccache compiles locally and
the build carries on. A write the key isn't allowed to make is counted under
`Cache write errors` in the stats and never fails a compile.

## Keys per event on GitHub Actions

Give pull requests a key that can only read, and pushes to your default branch
a key that can write. A pull request then can't put objects in the cache that a
later build on `main` would trust. Forks get neither key, since GitHub withholds
secrets from them, so they build uncached.

```yaml
env:
  SCCACHE_BUCKET: ${{ vars.SCCACHE_BUCKET }}
  SCCACHE_ENDPOINT: ${{ vars.SCCACHE_ENDPOINT }}
  SCCACHE_S3_KEY_PREFIX: ${{ vars.SCCACHE_S3_KEY_PREFIX }}
  SCCACHE_S3_RW_MODE: ${{ github.event_name == 'pull_request' && 'READ_ONLY' || 'READ_WRITE' }}
  AWS_ACCESS_KEY_ID: ${{ (github.event_name == 'push' && github.ref == 'refs/heads/main') && secrets.SCCACHE_RW_ACCESS_KEY_ID || (github.event_name == 'pull_request' && secrets.SCCACHE_RO_ACCESS_KEY_ID) || '' }}
  AWS_SECRET_ACCESS_KEY: ${{ (github.event_name == 'push' && github.ref == 'refs/heads/main') && secrets.SCCACHE_RW_SECRET_ACCESS_KEY || (github.event_name == 'pull_request' && secrets.SCCACHE_RO_SECRET_ACCESS_KEY) || '' }}
```

The bucket policy is what enforces read-only. `SCCACHE_S3_RW_MODE=READ_ONLY` only
stops sccache from trying to write. A read-write key needs `s3:GetObject` and
`s3:PutObject` on the prefix, and `s3:ListBucket` on the bucket. Without
`ListBucket`, S3 answers a miss with 403 instead of 404. A read-only key leaves
out `PutObject`.

## Release builds

`paws release` never uses sccache, even when these variables are set. Its
builds also set `RUSTC_WRAPPER` to empty, which makes cargo ignore a
`build.rustc-wrapper` in your `.cargo/config.toml`. Shipped binaries are always
compiled from source rather than from cached objects.
