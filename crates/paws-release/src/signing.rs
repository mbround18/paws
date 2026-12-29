//! `paws release sign` and `paws release verify`: signing a release with a
//! key that never leaves the developer's machine.
//!
//! The order is draft, sign, publish. CI stages the files on a draft; `sign`
//! rebuilds them here from the tagged commit and signs the ones that came out
//! byte for byte the same; only then is the draft published. It has to be a
//! draft because an immutable release takes no more files once it is public.
//!
//! The file format and the check belong to `mbr-release-signing`, which is
//! also what installed programs use. Making the signature is left to
//! `ssh-keygen`, so paws never reads the private key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use mbr_release_signing::{LIST, NAMESPACE, OpenError, Release, SIGNATURE, open_release, sha256};
use paws_core::{PawsConfig, SigningConfig};
use tokio::process::Command;

use crate::{
    AssetUploadMode, GitHubReleaseClient, PublishTarget, ReleaseManifest, asset_content_type,
    check_manifest, github_asset_name, manifest_from_assets, select_release_to_publish,
};

/// The variables a rebuild may see. Everything else, tokens above all, stays
/// out of reach of the project's build command.
const BUILD_ENV: [&str; 5] = ["PATH", "HOME", "LANG", "XDG_DATA_HOME", "XDG_CACHE_HOME"];

/// The version a tag stands for: the tag without a leading `v`.
pub fn tag_version(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

/// A commit whose signature this machine trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedCommit {
    pub id: String,
    pub signer: String,
}

/// git, on the repository `dir` is in. A hook's `GIT_DIR` would override that
/// and is dropped.
fn git_in(dir: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(dir);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command
}

/// Runs git in `dir` and returns its trimmed stdout.
async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::from(git_in(dir))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .context("failed to run git")?;
    anyhow::ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether git's verdict on a commit signature (`%G?`) means the signer is
/// known here. `fingerprint` is `%GF`.
///
/// `U` is "good, but of unknown validity". For `OpenPGP` that still takes a key
/// from this machine's keyring. For SSH it means the key is *not* in the
/// allowed signers file, so anyone at all could have made the signature.
fn signature_is_trusted(verdict: &str, fingerprint: &str) -> bool {
    match verdict {
        "G" => true,
        "U" => !fingerprint.is_empty() && !fingerprint.starts_with("SHA256:"),
        _ => false,
    }
}

/// Fetches `tag` from `origin` and returns its commit, or an error if this
/// machine doesn't trust the commit's signature. The local tag is not used
/// and not changed: it could be out of date.
pub async fn fetch_trusted_commit(repo: &Path, tag: &str) -> Result<TrustedCommit> {
    let reference = format!("refs/tags/{tag}");
    // Also keeps a `:` or `*` from turning the name into a wider refspec.
    git(repo, &["check-ref-format", &reference])
        .await
        .map_err(|_invalid| anyhow::anyhow!("{tag:?} is not a valid tag name"))?;
    git(
        repo,
        &["fetch", "--quiet", "--no-tags", "origin", &reference],
    )
    .await
    .with_context(|| format!("could not fetch {tag} from origin"))?;
    let id = git(repo, &["rev-parse", "--verify", "FETCH_HEAD^{commit}"]).await?;
    let shown = git(
        repo,
        &[
            "-c",
            "log.showSignature=false",
            "log",
            "-1",
            "--format=%G?%n%GF%n%GS",
            &id,
        ],
    )
    .await?;
    let mut lines = shown.lines();
    let verdict = lines.next().unwrap_or_default();
    let fingerprint = lines.next().unwrap_or_default();
    let signer = lines.next().unwrap_or_default();
    anyhow::ensure!(
        signature_is_trusted(verdict, fingerprint),
        "commit {id} has no signature this machine trusts (git says {verdict:?}), so {tag} was \
         not signed"
    );
    Ok(TrustedCommit {
        id,
        signer: signer.to_string(),
    })
}

/// A clean checkout of one commit in a temporary folder. Dropping it removes
/// the folder and git's record of it.
#[derive(Debug)]
pub struct CleanCheckout {
    repo: PathBuf,
    folder: tempfile::TempDir,
}

impl CleanCheckout {
    pub async fn of(repo: &Path, commit: &TrustedCommit) -> Result<Self> {
        let checkout = Self {
            repo: repo.to_path_buf(),
            folder: tempfile::Builder::new()
                .prefix("paws-sign-")
                .tempdir()
                .context("failed to create a temporary folder")?,
        };
        let source = checkout.source();
        let source = source
            .to_str()
            .context("the temporary folder is not UTF-8")?;
        git(
            repo,
            &["worktree", "add", "--quiet", "--detach", source, &commit.id],
        )
        .await?;
        Ok(checkout)
    }

    fn source(&self) -> PathBuf {
        self.folder.path().join("source")
    }

    /// The tagged commit's own `[release.signing]`, so an old tag is rebuilt
    /// the way it was built.
    pub fn signing_config(&self) -> Result<SigningConfig> {
        let config = signing_config(&self.source())?;
        let output = Path::new(&config.output);
        anyhow::ensure!(
            output
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "[release.signing] output must be a folder inside the repository, got {:?}",
            config.output
        );
        Ok(config)
    }

    /// Runs the project's build and returns every file in its output folder,
    /// as asset name to `sha256:` digest.
    pub async fn rebuild(
        &self,
        config: &SigningConfig,
        version: &str,
    ) -> Result<BTreeMap<String, String>> {
        let output = self.source().join(&config.output);
        anyhow::ensure!(
            !output.exists(),
            "{} is committed to the repository, so its files would not prove a rebuild",
            config.output
        );
        let kept = BUILD_ENV
            .iter()
            .filter_map(|name| std::env::var_os(name).map(|value| (*name, value)));
        let status = Command::new("sh")
            .args(["-c", &config.build])
            .current_dir(self.source())
            .env_clear()
            .envs(kept)
            .env("CI", "1")
            .env("VERSION", version)
            .stdin(Stdio::null())
            .status()
            .await
            .context("failed to start the [release.signing] build command")?;
        anyhow::ensure!(status.success(), "the rebuild failed ({status})");

        let mut files = BTreeMap::new();
        let entries = std::fs::read_dir(&output)
            .with_context(|| format!("the rebuild left no {} folder", config.output))?;
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let data = std::fs::read(entry.path())?;
                let name = github_asset_name(&entry.file_name().to_string_lossy());
                files.insert(name, sha256(&data));
            }
        }
        Ok(files)
    }

    /// Writes the list and has `ssh-keygen` sign it, asking for the key's
    /// passphrase itself if there is one. The result is then checked the way
    /// installed programs will, so a key they don't trust fails here.
    pub async fn sign(
        &self,
        key: &Path,
        config: &SigningConfig,
        list: &ReleaseList<'_>,
    ) -> Result<SignedList> {
        let list_path = self.folder.path().join(LIST);
        std::fs::write(&list_path, list.to_json()?)?;
        let status = Command::new("ssh-keygen")
            .args(["-Y", "sign", "-n", NAMESPACE, "-f"])
            .arg(key)
            .arg(&list_path)
            .status()
            .await
            .context("failed to run ssh-keygen")?;
        anyhow::ensure!(
            status.success(),
            "ssh-keygen did not sign the list ({status})"
        );
        let signature_path = self.folder.path().join(SIGNATURE);
        open_release(
            &std::fs::read(&list_path)?,
            &std::fs::read_to_string(&signature_path)?,
            list.repo,
            &config.keys,
        )
        .context(
            "the new signature does not pass the check installed programs make; is this key one \
             of the [release.signing] keys?",
        )?;
        Ok(SignedList {
            list: list_path,
            signature: signature_path,
        })
    }
}

impl Drop for CleanCheckout {
    fn drop(&mut self) {
        // Best effort: the folder itself goes with `folder`, and git prunes
        // the record of a missing worktree on its own eventually.
        let _ = git_in(&self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(self.source())
            .stderr(Stdio::null())
            .status();
    }
}

/// The `[release.signing]` section of the `paws.toml` in `dir`.
pub fn signing_config(dir: &Path) -> Result<SigningConfig> {
    let config = PawsConfig::load(dir)?.release.signing.context(
        "paws.toml has no [release.signing] section; see docs/guides/signed-releases.md",
    )?;
    anyhow::ensure!(
        !config.keys.is_empty(),
        "[release.signing] names no keys, so no signature could ever be trusted"
    );
    if let Some(name) = config
        .required
        .iter()
        .find(|name| names_asset(&config.unsigned, &github_asset_name(name)))
    {
        anyhow::bail!("[release.signing] lists {name} as both required and unsigned");
    }
    Ok(config)
}

/// Whether `names` has the asset GitHub calls `asset`.
pub fn names_asset(names: &[String], asset: &str) -> bool {
    names.iter().any(|name| github_asset_name(name) == asset)
}

/// A release that passed [`GitHubReleaseClient::verify_signed_release`].
#[derive(Debug, Clone)]
pub struct VerifiedRelease {
    /// The signed list. Every file on it was checked.
    pub release: Release,
    /// Files nothing vouches for, all of them expected.
    pub unsigned: Vec<String>,
}

/// What goes into `release.json`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReleaseList<'a> {
    /// "owner/repo", spelled the way GitHub does.
    pub repo: &'a str,
    pub version: &'a str,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub files: &'a BTreeMap<String, String>,
}

impl<'a> ReleaseList<'a> {
    /// A list dated today (UTC).
    pub fn today(repo: &'a str, version: &'a str, files: &'a BTreeMap<String, String>) -> Self {
        Self {
            repo,
            version,
            date: chrono::Utc::now().format("%Y-%m-%d").to_string(),
            files,
        }
    }

    fn to_json(&self) -> Result<String> {
        Ok(format!("{}\n", serde_json::to_string_pretty(self)?))
    }
}

/// The two files [`CleanCheckout::sign`] wrote. They live in the checkout's
/// folder and go when it does.
#[derive(Debug, Clone)]
pub struct SignedList {
    list: PathBuf,
    signature: PathBuf,
}

/// The draft's files, split by whether the rebuild produced the same bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// Same as the source: asset name to digest, ready to be signed.
    pub same: BTreeMap<String, String>,
    /// Different from the source, or not built by it.
    pub different: Vec<String>,
}

/// Compares the draft with the rebuild by SHA-256. What gets signed is the
/// digest of the bytes built here, so a wrong digest from GitHub can only
/// leave a file out, never get one signed.
pub fn compare(
    draft: &ReleaseManifest,
    rebuilt: &BTreeMap<String, String>,
    required: &[String],
) -> Result<Comparison> {
    let mut same = BTreeMap::new();
    let mut different = Vec::new();
    for (name, digest) in draft.assets.iter().filter(|(name, _)| *name != LIST) {
        if rebuilt.get(name) == Some(digest) {
            same.insert(name.clone(), digest.clone());
        } else {
            different.push(name.clone());
        }
    }
    let unmatched: Vec<&str> = required
        .iter()
        .filter(|name| !same.contains_key(&github_asset_name(name)))
        .map(String::as_str)
        .collect();
    anyhow::ensure!(
        unmatched.is_empty(),
        "not what the source builds, or missing from the draft: {}. Do not sign or use this \
         release until you know why.",
        unmatched.join(", ")
    );
    anyhow::ensure!(
        !same.is_empty(),
        "no file on the draft matches the rebuild, so there is nothing to sign"
    );
    Ok(Comparison { same, different })
}

/// Every way a signed release fails to be what it says, one line each.
/// `actual` holds the digests of the downloaded files, without the list and
/// its signature.
fn signed_release_problems(
    release: &Release,
    version: &str,
    actual: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut problems = Vec::new();
    if release.version != version {
        // An old, validly signed list attached to a newer tag.
        problems.push(format!(
            "it was signed as version {}, not {version}",
            release.version
        ));
    }
    for (name, digest) in actual {
        match release.files.get(name) {
            None => problems.push(format!("{name} is not signed")),
            Some(signed) if signed != digest => {
                problems.push(format!("{name} is not the file that was signed"));
            }
            Some(_) => {}
        }
    }
    for name in release.files.keys() {
        if !actual.contains_key(name) {
            problems.push(format!("{name} was signed but is missing"));
        }
    }
    problems
}

impl GitHubReleaseClient {
    /// "owner/repo" as GitHub spells it. The signed list names the
    /// repository and is compared exactly, so the caller's case won't do.
    pub async fn full_name(&self) -> Result<String> {
        let response = self
            .auth_headers(self.client.get(self.api_base()))
            .send()
            .await
            .context("failed to look up the repository")?;
        anyhow::ensure!(
            response.status().is_success(),
            "unexpected status looking up {}/{}: {}",
            self.owner,
            self.repo,
            response.status()
        );
        let body: serde_json::Value = response.json().await?;
        body.get("full_name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .context("repository response missing full_name")
    }

    /// The id and digests of the tag's draft, if it can still be signed.
    pub async fn draft_to_sign(&self, tag: &str) -> Result<ReleaseManifest> {
        let releases = self.release_refs_for_tag(tag).await?;
        let id = match select_release_to_publish(&releases, tag)? {
            PublishTarget::Draft(id) => id,
            PublishTarget::AlreadyPublished(_) => anyhow::bail!(
                "{tag} is already published; a release is signed while it is a draft. Cut a new \
                 tag and stage it with --draft"
            ),
        };
        let manifest = manifest_from_assets(id, &self.list_assets(id).await?)?;
        anyhow::ensure!(
            !manifest.assets.contains_key(SIGNATURE),
            "{tag} already has a {SIGNATURE}; publish it with `paws release publish --tag {tag}`, \
             or delete that file from the draft to sign it again"
        );
        Ok(manifest)
    }

    /// Adds the signed list to the draft `signed_from` describes, if nothing
    /// on it changed since. Returns what the draft must now hold, for
    /// [`publish_draft_release`](Self::publish_draft_release) to insist on.
    pub async fn attach_signature(
        &self,
        tag: &str,
        signed_from: &ReleaseManifest,
        signed: &SignedList,
    ) -> Result<ReleaseManifest> {
        check_manifest(signed_from, &self.draft_to_sign(tag).await?)?;

        let id = signed_from.release_id;
        let mut expected = signed_from.clone();
        // The signature goes last: it is what marks the draft as signed, so
        // an upload that fails halfway can simply be run again.
        for path in [&signed.list, &signed.signature] {
            self.upload_asset_with(id, path, asset_content_type(path), AssetUploadMode::Clobber)
                .await?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            expected
                .assets
                .insert(name.into_owned(), sha256(&std::fs::read(path)?));
        }
        check_manifest(
            &expected,
            &manifest_from_assets(id, &self.list_assets(id).await?)?,
        )?;
        Ok(expected)
    }

    /// Downloads every file of the tag's release, draft or not, and checks
    /// all of them against its signed list. Anything unsigned, changed or
    /// missing is an error naming each problem, except that the files named
    /// in `may_be_unsigned` are returned when the list doesn't have them. One
    /// the list does have is checked like any other.
    pub async fn verify_signed_release(
        &self,
        tag: &str,
        repo: &str,
        keys: &[String],
        may_be_unsigned: &[String],
    ) -> Result<VerifiedRelease> {
        let releases = self.release_refs_for_tag(tag).await?;
        let (PublishTarget::Draft(id) | PublishTarget::AlreadyPublished(id)) =
            select_release_to_publish(&releases, tag)?;
        let mut ids = BTreeMap::new();
        for asset in self.list_assets(id).await? {
            let name = asset.get("name").and_then(serde_json::Value::as_str);
            let asset_id = asset.get("id").and_then(serde_json::Value::as_u64);
            let (name, asset_id) = name.zip(asset_id).context("release asset without an id")?;
            ids.insert(name.to_string(), asset_id);
        }
        let (Some(list), Some(signature)) = (ids.remove(LIST), ids.remove(SIGNATURE)) else {
            anyhow::bail!("{repo}@{tag} is not signed: it has no {LIST} and {SIGNATURE}");
        };
        let list = self.download_asset(list, LIST).await?;
        let signature = self.download_asset(signature, SIGNATURE).await?;
        let release = open_release(&list, &String::from_utf8_lossy(&signature), repo, keys)
            .map_err(|error| match error {
                OpenError::NotSigned => {
                    anyhow::anyhow!("{repo}@{tag} is not signed by a key you trust")
                }
                other => anyhow::anyhow!("{repo}@{tag}: {other}"),
            })?;

        let mut actual = BTreeMap::new();
        let mut unsigned = Vec::new();
        for (name, asset_id) in ids {
            if !release.files.contains_key(&name) && names_asset(may_be_unsigned, &name) {
                unsigned.push(name);
                continue;
            }
            let data = self.download_asset(asset_id, &name).await?;
            actual.insert(name, sha256(&data));
        }
        let problems = signed_release_problems(&release, tag_version(tag), &actual);
        anyhow::ensure!(
            problems.is_empty(),
            "{repo}@{tag} does not match its signature: {}",
            problems.join("; ")
        );
        Ok(VerifiedRelease { release, unsigned })
    }

    /// An asset's bytes. Works on drafts, which have no public download URL.
    async fn download_asset(&self, id: u64, name: &str) -> Result<Vec<u8>> {
        let url = format!("{}/releases/assets/{id}", self.api_base());
        // Not `auth_headers`: its JSON Accept would return the metadata.
        let response = self
            .client
            .get(&url)
            .bearer_auth(&self.token)
            .header("User-Agent", "paws-release")
            .header("Accept", "application/octet-stream")
            .send()
            .await
            .with_context(|| format!("failed to download {name}"))?;
        anyhow::ensure!(
            response.status().is_success(),
            "unexpected status downloading {name}: {}",
            response.status()
        );
        Ok(response
            .bytes()
            .await
            .with_context(|| format!("failed to download {name}"))?
            .to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn files(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(name, data)| ((*name).to_string(), sha256(data.as_bytes())))
            .collect()
    }

    fn draft(entries: &[(&str, &str)]) -> ReleaseManifest {
        ReleaseManifest {
            release_id: 7,
            assets: files(entries),
        }
    }

    // --- whose commit is it ----------------------------------------------------

    #[test]
    fn an_ssh_key_missing_from_the_allowed_signers_is_not_trusted() {
        assert!(signature_is_trusted("G", "SHA256:abc"));
        assert!(signature_is_trusted(
            "U",
            "968479A1AFF927E37D1A566BB5690EEEBB952194"
        ));
        // git reports a stranger's valid SSH signature as "U" as well.
        assert!(!signature_is_trusted("U", "SHA256:abc"));
        assert!(!signature_is_trusted("U", ""));
        for verdict in ["N", "B", "X", "Y", "R", "E", ""] {
            assert!(!signature_is_trusted(verdict, "ABCD"), "{verdict:?}");
        }
    }

    /// Runs git with nothing of the developer's own config, and returns
    /// nothing but success.
    fn run_git(dir: &Path, args: &[&str]) {
        let output = git_in(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Makes a throwaway key without a passphrase; returns its path and its
    /// public line.
    fn make_key(dir: &Path, name: &str) -> (PathBuf, String) {
        let path = dir.join(name);
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", name, "-f"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
        (path, public.trim().to_string())
    }

    /// An `origin` with tag `v1.0.0` on a commit signed by `signer`, and a
    /// clone that trusts only `trusted`'s commits. Releases are to be signed
    /// by `trusted` too. Returns the clone.
    fn project(root: &Path, signer: &Path, trusted: &str) -> PathBuf {
        let origin = root.join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        run_git(&origin, &["init", "--quiet"]);
        std::fs::write(
            origin.join("paws.toml"),
            format!(
                "[release.signing]\nbuild = 'mkdir out && printf \"app $VERSION\" > out/app.txt \
                 && printf \"${{PAWS_TEST_SECRET-unset}}\" > out/env.txt'\noutput = \"out\"\n\
                 required = [\"app.txt\"]\nkeys = [\"{trusted}\"]\n"
            ),
        )
        .unwrap();
        run_git(&origin, &["add", "."]);
        let key = format!("user.signingkey={}", signer.display());
        run_git(
            &origin,
            &[
                "-c",
                "gpg.format=ssh",
                "-c",
                &key,
                "commit",
                "--quiet",
                "-S",
                "-m",
                "one",
            ],
        );
        run_git(&origin, &["tag", "v1.0.0"]);

        let allowed = root.join("allowed_signers");
        std::fs::write(&allowed, format!("test@example.com {trusted}\n")).unwrap();
        let setting = format!("gpg.ssh.allowedSignersFile={}", allowed.display());
        run_git(
            root,
            &["clone", "--quiet", "--config", &setting, "origin", "clone"],
        );
        root.join("clone")
    }

    #[tokio::test]
    async fn only_a_trusted_signer_gets_as_far_as_the_build() {
        let root = paws_core::test_support::scratch_dir("release", "sign-trust");
        let (mine, mine_public) = make_key(&root, "mine");
        let (stranger, _) = make_key(&root, "stranger");

        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        let clone = project(&good, &mine, &mine_public);
        let commit = fetch_trusted_commit(&clone, "v1.0.0").await.unwrap();
        assert_eq!(commit.signer, "test@example.com");

        let bad = root.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        let clone = project(&bad, &stranger, &mine_public);
        let error = fetch_trusted_commit(&clone, "v1.0.0").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no signature this machine trusts")
        );

        for tag in ["v1.0.0:refs/heads/main", "*", "", "a b"] {
            let error = fetch_trusted_commit(&clone, tag).await.unwrap_err();
            assert!(
                error.to_string().contains("not a valid tag"),
                "{tag}: {error}"
            );
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_rebuild_is_signed_and_cleaned_up() {
        let root = paws_core::test_support::scratch_dir("release", "sign-rebuild");
        let (mine, mine_public) = make_key(&root, "mine");
        let (other, _) = make_key(&root, "other");
        let clone = project(&root, &mine, &mine_public);
        // Uncommitted work must not reach the signed files.
        std::fs::write(clone.join("paws.toml"), "not even toml").unwrap();

        let commit = fetch_trusted_commit(&clone, "v1.0.0").await.unwrap();
        let checkout = CleanCheckout::of(&clone, &commit).await.unwrap();
        let folder = checkout.folder.path().to_path_buf();
        let config = checkout.signing_config().unwrap();
        let rebuilt = checkout.rebuild(&config, "1.0.0").await.unwrap();
        assert_eq!(
            rebuilt,
            files(&[("app.txt", "app 1.0.0"), ("env.txt", "unset")])
        );

        let list = ReleaseList::today("owner/repo", "1.0.0", &rebuilt);
        let error = checkout.sign(&other, &config, &list).await.unwrap_err();
        assert!(
            error.to_string().contains("[release.signing] keys"),
            "{error}"
        );
        std::fs::remove_file(folder.join(SIGNATURE)).unwrap();
        let signed = checkout.sign(&mine, &config, &list).await.unwrap();
        let release = open_release(
            &std::fs::read(&signed.list).unwrap(),
            &std::fs::read_to_string(&signed.signature).unwrap(),
            "owner/repo",
            &[&mine_public],
        )
        .unwrap();
        assert_eq!(
            (release.version.as_str(), release.files),
            ("1.0.0", rebuilt)
        );

        drop(checkout);
        assert!(!folder.exists());
        let worktrees = git(&clone, &["worktree", "list"]).await.unwrap();
        assert_eq!(worktrees.lines().count(), 1, "{worktrees}");
        std::fs::remove_dir_all(root).ok();
    }

    // --- what gets signed ------------------------------------------------------

    #[test]
    fn only_files_the_source_builds_are_signed() {
        let rebuilt = files(&[("app.zip", "app"), ("tool", "here"), ("extra", "x")]);
        // A `release.json` left by an upload that failed halfway is ignored.
        let staged = draft(&[
            ("app.zip", "app"),
            ("tool", "ci"),
            ("notes", "n"),
            (LIST, "{}"),
        ]);

        let found = compare(&staged, &rebuilt, &["app.zip".to_string()]).unwrap();
        assert_eq!(found.same, files(&[("app.zip", "app")]));
        assert_eq!(found.different, ["notes", "tool"]);

        let required = ["app.zip", "tool", "gone"].map(String::from);
        let error = compare(&staged, &rebuilt, &required)
            .unwrap_err()
            .to_string();
        assert!(error.contains("tool, gone"), "{error}");

        let error = compare(&draft(&[("app.zip", "other")]), &rebuilt, &[]).unwrap_err();
        assert!(error.to_string().contains("nothing to sign"), "{error}");
    }

    // --- against a pretend GitHub ----------------------------------------------

    /// Answers `count` requests from `routes` (the end of the path to the
    /// body), and returns each request's first line.
    async fn serve(
        listener: tokio::net::TcpListener,
        routes: Vec<(String, Vec<u8>)>,
        count: usize,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        for _ in 0..count {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let line = request.lines().next().unwrap_or_default().to_string();
            let path = line
                .split(['?', ' '])
                .nth(1)
                .unwrap_or_default()
                .to_string();
            let body = routes.iter().find(|(end, _)| path.ends_with(end.as_str()));
            let (status, body) = body.map_or(("404 Not Found", &[][..]), |(_, b)| ("200 OK", b));
            let head = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            socket.shutdown().await.ok();
            seen.push(line);
        }
        seen
    }

    /// Routes for a release of `tag` holding `assets`.
    fn release_routes(tag: &str, draft: bool, assets: Assets<'_>) -> Vec<(String, Vec<u8>)> {
        let listed: Vec<serde_json::Value> = assets
            .iter()
            .enumerate()
            .map(|(id, (name, data))| {
                serde_json::json!({
                    "id": id, "name": name, "state": "uploaded", "digest": sha256(data),
                })
            })
            .collect();
        let releases = serde_json::json!([{"id": 7, "tag_name": tag, "draft": draft}]);
        let mut routes = vec![
            ("/releases".to_string(), releases.to_string().into_bytes()),
            (
                "/releases/7/assets".to_string(),
                serde_json::Value::from(listed).to_string().into_bytes(),
            ),
        ];
        for (id, (_, data)) in assets.iter().enumerate() {
            routes.push((format!("/releases/assets/{id}"), data.to_vec()));
        }
        routes
    }

    type Assets<'a> = &'a [(&'a str, &'a [u8])];

    async fn listen() -> (tokio::net::TcpListener, GitHubReleaseClient) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = crate::client_for(listener.local_addr().unwrap());
        (listener, client)
    }

    /// Checks a release of `tag` holding `assets` plus a list signed for
    /// version 1.0.0 of `app` = "app".
    async fn verify(
        tag: &str,
        assets: Assets<'_>,
        signed: bool,
        may_be_unsigned: &[&str],
    ) -> Result<VerifiedRelease> {
        let root = tempfile::tempdir()?;
        let (key, public) = make_key(root.path(), "key");
        let list_path = root.path().join(LIST);
        let app = files(&[("app", "app")]);
        std::fs::write(
            &list_path,
            ReleaseList::today("owner/repo", "1.0.0", &app).to_json()?,
        )?;
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-Y", "sign", "-n", NAMESPACE, "-f"])
            .arg(&key)
            .arg(&list_path)
            .output()?;
        assert!(made.status.success());
        let list = std::fs::read(&list_path)?;
        let signature = std::fs::read(root.path().join(SIGNATURE))?;

        let mut all = assets.to_vec();
        if signed {
            all.extend([(LIST, list.as_slice()), (SIGNATURE, signature.as_slice())]);
        }
        let (listener, client) = listen().await;
        let server = tokio::spawn(serve(listener, release_routes(tag, true, &all), usize::MAX));
        let result = client
            .verify_signed_release(
                tag,
                "owner/repo",
                &[public],
                &may_be_unsigned
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
            )
            .await;
        server.abort();
        result
    }

    #[tokio::test]
    async fn verify_passes_only_when_every_file_is_the_signed_one() {
        let verified = verify("v1.0.0", &[("app", b"app")], true, &[])
            .await
            .unwrap();
        assert_eq!(verified.release.version, "1.0.0");
        assert_eq!(verified.unsigned, Vec::<String>::new());

        let cases: [(&str, Assets<'_>, bool, &str); 5] = [
            ("v1.0.0", &[("app", b"app")], false, "is not signed"),
            ("v1.0.0", &[("app", b"bad")], true, "app is not the file"),
            (
                "v1.0.0",
                &[("app", b"app"), ("new", b"x")],
                true,
                "new is not signed",
            ),
            ("v1.0.0", &[], true, "app was signed but is missing"),
            (
                "v2.0.0",
                &[("app", b"app")],
                true,
                "signed as version 1.0.0",
            ),
        ];
        for (tag, assets, signed, expected) in cases {
            let error = verify(tag, assets, signed, &[])
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }

    #[tokio::test]
    async fn only_the_named_files_may_be_unsigned() {
        // GitHub stores "my ext.xpi" as "my.ext.xpi". "gone" isn't there at all.
        let allowed = ["my ext.xpi", "gone"];
        let release: Assets<'_> = &[("app", b"app"), ("my.ext.xpi", b"x")];
        let verified = verify("v1.0.0", release, true, &allowed).await.unwrap();
        assert_eq!(verified.unsigned, ["my.ext.xpi"]);

        let cases: [(Assets<'_>, bool, &[&str], &str); 4] = [
            (
                &[("app", b"app"), ("my.ext.xpi", b"x"), ("new", b"x")],
                true,
                &allowed,
                "new is not signed",
            ),
            // Naming a file doesn't switch off the check of a signed one.
            (&[("app", b"bad")], true, &["app"], "app is not the file"),
            (&[], true, &["app"], "app was signed but is missing"),
            (&[("app", b"app")], false, &["app"], "is not signed"),
        ];
        for (assets, signed, allowed, expected) in cases {
            let error = verify("v1.0.0", assets, signed, allowed)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }

    #[test]
    fn a_file_is_not_both_required_and_unsigned() {
        let dir = tempfile::tempdir().unwrap();
        let load = |unsigned: &str| {
            let config = format!(
                "[release.signing]\nbuild = \"make\"\noutput = \"out\"\nkeys = [\"k\"]\n\
                 required = [\"my app\"]\nunsigned = [\"{unsigned}\"]\n"
            );
            std::fs::write(dir.path().join("paws.toml"), config).unwrap();
            signing_config(dir.path())
        };
        assert_eq!(load("ext.xpi").unwrap().unsigned, ["ext.xpi"]);
        let error = load("my.app").unwrap_err().to_string();
        assert!(error.contains("both required and unsigned"), "{error}");
    }

    #[tokio::test]
    async fn a_published_or_already_signed_release_is_not_signed_again() {
        for (is_draft, name, requests, expected) in [
            (false, "app", 1, "already published"),
            (true, SIGNATURE, 2, "already has a release.json.sig"),
        ] {
            let (listener, client) = listen().await;
            let routes = release_routes("v1.0.0", is_draft, &[(name, b"x")]);
            let server = tokio::spawn(serve(listener, routes, requests));
            let error = client.draft_to_sign("v1.0.0").await.unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_draft_that_changed_after_the_comparison_gets_no_signature() {
        let (listener, client) = listen().await;
        let routes = release_routes("v1.0.0", true, &[("app", b"swapped")]);
        let server = tokio::spawn(serve(listener, routes, 2));
        let nowhere = SignedList {
            list: PathBuf::from(LIST),
            signature: PathBuf::from(SIGNATURE),
        };
        client
            .attach_signature("v1.0.0", &draft(&[("app", "app")]), &nowhere)
            .await
            .unwrap_err();
        let requests = server.await.unwrap();
        assert!(
            requests.iter().all(|line| line.starts_with("GET ")),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn the_signature_is_the_last_file_on_the_draft() {
        let root = tempfile::tempdir().unwrap();
        let signed = SignedList {
            list: root.path().join(LIST),
            signature: root.path().join(SIGNATURE),
        };
        std::fs::write(&signed.list, "list").unwrap();
        std::fs::write(&signed.signature, "signature").unwrap();
        let before = draft(&[("app", "app")]);
        let listing = |entries: &[(&str, &str)]| -> serde_json::Value {
            files(entries)
                .iter()
                .map(|(name, digest)| serde_json::json!({"name": name, "digest": digest}))
                .collect()
        };
        let app = listing(&[("app", "app")]);
        let after = [("app", "app"), (LIST, "list"), (SIGNATURE, "signature")];

        let (listener, client) = listen().await;
        let server = tokio::spawn(crate::serve_fixture_responses(
            listener,
            vec![
                serde_json::json!([{"id": 7, "tag_name": "v1.0.0", "draft": true}]),
                app.clone(),
                // For each file: what is there already, then the upload.
                app.clone(),
                serde_json::json!({}),
                app,
                serde_json::json!({}),
                listing(&after),
            ],
        ));
        let manifest = client
            .attach_signature("v1.0.0", &before, &signed)
            .await
            .unwrap();
        assert_eq!(manifest, draft(&after));

        let uploads: Vec<String> = server
            .await
            .unwrap()
            .iter()
            .filter(|request| request.starts_with("POST "))
            .filter_map(|request| Some(request.split(['=', ' ']).nth(2)?.to_string()))
            .collect();
        assert_eq!(uploads, [LIST, SIGNATURE]);
    }
}
