# Signed releases

A signed release lets the people (and programs) that install it check that the files came from
you, even if your GitHub account or CI was broken into. The signing key is an SSH key that stays
on your machine. CI never has it.

The order is always **draft, sign, publish**:

1. CI builds the files and puts them on a draft release.
2. `paws release sign` on your machine rebuilds them from the tagged commit, and signs the ones
   that come out byte for byte the same.
3. The release is published.

Signing has to come before publishing, because a repository with immutable releases takes no more
files once a release is public.

## Set up

Make a key for releases, with a passphrase:

```sh
ssh-keygen -t ed25519 -f ~/.ssh/release -C release
```

Add a section to `paws.toml`:

```toml
[release.signing]
build = "make release-files"       # rebuilds the files; gets the version as $VERSION
output = "dist/release"            # the folder it fills
required = ["app.zip"]             # refuse to sign unless these match
keys = ["ssh-ed25519 AAAA... release"]   # the line in ~/.ssh/release.pub
```

- `build` runs with `sh` in a clean checkout of the tag. It sees only `PATH`, `HOME`, `LANG`, the
  XDG data and cache folders, `CI=1` and `VERSION` (without the `v`), so no tokens.
- `output` must not be committed to the repository.
- `unsigned` (optional) names release files the build can't reproduce, for example
  `unsigned = ["extension.xpi", "updates.json"]` for an extension Mozilla signs and the file that
  holds its hash. A file can't be both `required` and `unsigned`. Versions up to
  v0.0.1-prerelease.65 reject this setting.
- The build has to be reproducible. Zip files usually need fixed file times and a fixed file
  order; a compiler needs the same version on both sides.
- paws versions without this feature reject a `paws.toml` that has this section. Update paws in
  CI before you add it.

Then have CI stop at a draft, with `--draft`:

```sh
paws semver --branch main --push --asset dist/release/app.zip --draft
# or, for a tag that already exists
paws release upload-assets --tag v1.2.3 --asset dist/release/app.zip --draft
```

## Sign and publish

Run this in your checkout of the project:

```sh
paws release sign --tag v1.2.3 --dry-run                          # only rebuild and compare
paws release sign --tag v1.2.3 --key ~/.ssh/release --publish     # sign, then publish
```

paws uses your `gh auth login` when neither `$GITHUB_TOKEN` nor `$GH_TOKEN` is set. It does this only
for commands you run yourself, never in CI or from `paws mcp serve`. Up to v0.0.1-prerelease.66, run
`export GITHUB_TOKEN=$(gh auth token)` first.

You see the commit, who signed it, and which files match, and nothing is signed until you type
`y`. Pressing Enter alone signs nothing. Without `--publish` the release stays a draft, and
`paws release publish --tag v1.2.3` publishes it. `$RELEASE_KEY` can hold the key's path instead of
`--key`.

`sign` stops without signing when:

- it runs in CI, or without a terminal (`--dry-run` works in both);
- the release is already published, or already signed;
- the tag's commit has no signature your machine trusts;
- a `required` file differs from the rebuild, or nothing matches;
- your key isn't one of `keys`;
- the draft changed while you were deciding.

It needs the tag's commit to be signed by a key you know:

- **GPG:** the public key is in your keyring. Commits squash-merged on GitHub are signed by
  GitHub's own key, which you have to import first. Trusting it means trusting whoever can merge.
- **SSH:** the signer is in your `gpg.ssh.allowedSignersFile`.

Files that don't match and aren't `required` are left out of the signature. `sign` names them, and
`verify` fails for that release unless they are listed in `unsigned`.

## Check a release

```sh
paws release verify --tag v1.2.3                          # keys from this folder's paws.toml
paws release verify --repository you/app --tag v1.2.3 --key release.pub
```

It downloads every file, on a draft or a published release, and fails if anything is unsigned,
changed or missing, or if the signature is for another repository or version. Get the public key
from somewhere other than the release itself.

Files listed in `unsigned`, or given as `--unsigned <name>`, may be unsigned. `verify` names them
without checking them, so **nothing vouches for what is in them**. If such a file was signed after
all, it is checked like the rest. With `--key`, paws.toml is not read, so only `--unsigned` counts.

A program can do the same check before it installs an update, with the
[`mbr-release-signing`](https://github.com/mbround18/mbround18-shared/blob/main/docs/guides/release-signing.md)
crate or its Node twin. The signed list is `release.json`, and its signature `release.json.sig`.
