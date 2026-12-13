//! Thin wrapper around the `dagger` CLI. Every pipeline crate calls through
//! here rather than shelling out directly, so the day the Rust SDK is ready
//! to trust with real work, only this crate has to change.

use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub mod build_secret;
pub use build_secret::BuildSecret;

/// Attempt count and backoff (3s/6s/12s between attempts, ~21s worst case)
/// shared by every retry loop in this crate — matches
/// [`remote_image_exists_with_retry`]'s already-tuned values.
const RETRY_ATTEMPTS: u32 = 4;

async fn retry_backoff(attempt: u32) {
    let backoff_secs = 3u64 * 2u64.pow(attempt - 1);
    tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
}

/// Whether `stderr` looks like a transient registry/network blip — the
/// same class of intermittent CloudFront/registry hiccup already handled
/// for [`remote_image_exists_with_retry`] — rather than a real build/test/
/// lint failure. Matching on these substrings keeps retrying narrow: a
/// genuine `cargo test` failure, `clippy` warning, or a truly missing
/// image never contains any of them, so a real failure still fails fast
/// instead of burning ~21s retrying something that was never going to
/// succeed.
fn is_transient_registry_error(stderr: &str) -> bool {
    const TRANSIENT_SIGNATURES: &[&str] = &[
        "failed to copy",
        "httpReadSeeker",
        "connection reset by peer",
        "i/o timeout",
        "tls handshake timeout",
        "unexpected eof",
        "context deadline exceeded",
        "dial tcp",
        "no such host",
        "too many requests",
        "toomanyrequests",
        "500 internal server error",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
    ];
    let lower = stderr.to_lowercase();
    TRANSIENT_SIGNATURES.iter().any(|sig| lower.contains(sig))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaggerCall {
    pub module: String,
    pub function: String,
    pub args: Vec<String>,
}

/// specs/005-close-remaining-cli: which remote build-cache mechanism (if
/// any) the `core()`/`core_streaming` functions wrap their `dagger` invocation with, so
/// layers survive across separate, ephemeral CI runs instead of rebuilding
/// from zero every time.
///
/// Selection is automatic (no CLI flag anywhere) with a fixed precedence:
/// `DaggerCloud` wins when both signatures are present. This does **not**
/// make `DaggerCloud` the "primary" provider in implementation priority —
/// it needs a paid Dagger Cloud account, while `GitHubActionsCache` needs
/// no external account at all and is what most GitHub Actions-only
/// consumers will actually depend on (research.md R7's explicit note).
/// Which wire protocol a `GitHubActionsCache` backend speaks. GitHub runs
/// two cache services in parallel: the legacy REST API (`V1`, JSON over
/// `$ACTIONS_CACHE_URL`) and the newer Twirp/protobuf-over-JSON results
/// service (`V2`, over `$ACTIONS_RESULTS_URL`). `actions/toolkit` itself
/// only switches to `V2` when the runner also exports
/// `$ACTIONS_CACHE_SERVICE_V2` (`packages/cache/src/internal/config.ts`,
/// `getCacheServiceVersion`) — GHES never sets it and stays on `V1`
/// forever. `V2` is the one confirmed working end to end on a real
/// github.com runner (a real save, then a real restore of that exact
/// archive — 2026-08-24); `V1`'s own real-runner calls also failed during
/// that same investigation, but every failure found (a wrong request URL,
/// an oversized `version` field, a response field-name mismatch) was a bug
/// in this client, not a github.com-side rejection of `V1` itself — so
/// treat `V1` as "not yet re-verified since those fixes," not as
/// confirmed-dead. Kept for GHES (where it's the only option) and any
/// environment that genuinely only exposes the legacy vars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheApiVersion {
    V1,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheBackend {
    /// `$DAGGER_CLOUD_TOKEN` is set — Dagger's own native remote cache.
    /// Needs no code here beyond detection: `Command::new("dagger")`
    /// inherits the full parent environment by default (no env-clearing
    /// calls anywhere in this crate), so the token already reaches the
    /// subprocess unmodified (research.md R6).
    DaggerCloud,
    /// Running inside a real GitHub Actions job with a Cache Service
    /// available (`version` says which). Wraps the local Dagger engine's
    /// persistent state (a named Docker volume mounted at
    /// `/var/lib/dagger` inside the `dagger-engine-v<version>` container —
    /// confirmed for real via `docker inspect` against a live engine, not
    /// assumed) with a restore-before/save-after pair around the pipeline
    /// call.
    GitHubActionsCache {
        base_url: String,
        token: String,
        version: CacheApiVersion,
    },
    /// Neither signature present — today's behavior, unchanged (FR-007).
    None,
}

impl CacheBackend {
    /// Detects which backend to use from the current process environment.
    /// `DAGGER_CLOUD_TOKEN` wins when both signatures are present (FR-005).
    ///
    /// Mirrors `actions/toolkit`'s own precedence
    /// (`getCacheServiceVersion`/`getCacheServiceURL` in
    /// `packages/cache/src/internal/config.ts`): `V2` only when both
    /// `$ACTIONS_RESULTS_URL` and a truthy `$ACTIONS_CACHE_SERVICE_V2` are
    /// present, else `V1` from `$ACTIONS_CACHE_URL` (falling back to
    /// `$ACTIONS_RESULTS_URL` if that's the only URL var set, same as
    /// upstream) when the runtime token is also present.
    pub fn detect() -> Self {
        if std::env::var("DAGGER_CLOUD_TOKEN").is_ok() {
            return Self::DaggerCloud;
        }
        // `006-paws-doesn-expose`: a workflow step that exposes these vars
        // (e.g. `paws-up`'s `actions/github-script` step) may legitimately
        // export an empty string rather than omitting the var entirely —
        // treat that the same as absent, not as a valid (but useless)
        // signature, to avoid a false-positive `GitHubActionsCache` with
        // an unusable empty `base_url`/`token`.
        let non_empty = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());

        let Some(token) = non_empty("ACTIONS_RUNTIME_TOKEN") else {
            return Self::None;
        };

        if let Some(results_url) = non_empty("ACTIONS_RESULTS_URL")
            && non_empty("ACTIONS_CACHE_SERVICE_V2").is_some()
        {
            return Self::GitHubActionsCache {
                base_url: results_url,
                token,
                version: CacheApiVersion::V2,
            };
        }
        if let Some(base_url) =
            non_empty("ACTIONS_CACHE_URL").or_else(|| non_empty("ACTIONS_RESULTS_URL"))
        {
            return Self::GitHubActionsCache {
                base_url,
                token,
                version: CacheApiVersion::V1,
            };
        }
        Self::None
    }

    /// FR-006: independently verifiable without inferring from build speed
    /// — exactly one line, naming the selected backend (or `none`).
    pub fn log_line(&self) -> String {
        match self {
            Self::DaggerCloud => "cache: using dagger-cloud".to_string(),
            Self::GitHubActionsCache { .. } => "cache: using github-actions".to_string(),
            Self::None => "cache: no backend detected (full rebuild)".to_string(),
        }
    }
}

/// Name prefix every `dagger`-CLI-managed engine container uses
/// (`dagger-engine-v<version>`) — confirmed for real via `docker ps`
/// against a live `dagger` v0.21.8 install, not assumed from
/// documentation.
const ENGINE_CONTAINER_NAME_PREFIX: &str = "dagger-engine-";

/// Path inside the engine container where its persistent state (`BuildKit`
/// cache, layer store) lives — confirmed for real via `docker inspect`
/// against a live engine container's `Mounts`, not assumed.
const ENGINE_STATE_PATH: &str = "/var/lib/dagger";

/// The GitHub Actions Cache Service v1 REST API's fixed API version query
/// param — bumping the Dagger CLI's own version changes what a cached
/// engine-state archive is compatible with, so it's folded into the cache
/// key rather than the API version.
const CACHE_API_VERSION: &str = "1.0";

async fn docker_output(args: &[&str]) -> Result<String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .await
        .with_context(|| format!("failed to spawn `docker {}`", args.join(" ")))?;
    if !output.status.success() {
        anyhow::bail!(
            "docker {}: failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Finds the currently-known `dagger-engine-v*` container's name, if the
/// engine has ever been started on this host. `None` means the engine
/// hasn't been created yet (e.g. the very first `dagger` invocation on a
/// fresh runner) — the caller is responsible for forcing engine creation
/// first if it needs the volume to exist (see [`ensure_engine_started`]).
async fn find_engine_container() -> Result<Option<String>> {
    let names = docker_output(&[
        "ps",
        "-a",
        "--filter",
        &format!("name={ENGINE_CONTAINER_NAME_PREFIX}"),
        "--format",
        "{{.Names}}",
    ])
    .await?;
    Ok(names.lines().next().map(str::to_string))
}

/// Forces the Dagger engine container (and its state volume) into
/// existence via the cheapest real pipeline call that still touches the
/// engine — `dagger version` alone does not start it (confirmed for real:
/// only an actual `core`/`call` invocation triggers the "starting engine /
/// create container" sequence).
async fn ensure_engine_started() -> Result<String> {
    if let Some(name) = find_engine_container().await? {
        return Ok(name);
    }
    core_once(
        &[
            "container".into(),
            "from".into(),
            "--address=alpine:3.20".into(),
            "platform".into(),
        ],
        &[],
    )
    .await
    .context("failed to start the Dagger engine for cache restore")?;
    find_engine_container()
        .await?
        .context("Dagger engine still not found after a warm-up call")
}

/// The named Docker volume backing `container`'s [`ENGINE_STATE_PATH`]
/// mount.
async fn find_engine_volume(container: &str) -> Result<String> {
    let volume = docker_output(&[
        "inspect",
        container,
        "--format",
        &format!(
            "{{{{ range .Mounts }}}}{{{{ if eq .Destination \"{ENGINE_STATE_PATH}\" }}}}{{{{ .Name }}}}{{{{ end }}}}{{{{ end }}}}"
        ),
    ])
    .await?;
    anyhow::ensure!(
        !volume.is_empty(),
        "no volume mounted at {ENGINE_STATE_PATH} on {container} — Dagger's own storage layout may have changed"
    );
    Ok(volume)
}

/// SHA-256 hex digest (64 chars) — the same shape `actions/toolkit`'s own
/// `getCacheVersion()` produces (a hash of the compression tool/OS/paths
/// being cached). A 16-char FNV-1a hash satisfied the receiver's stated
/// `"must be between 1 and 64 characters"` bound but still got rejected
/// with the identical error on every retry (confirmed live, request body
/// included in the error each time) — the real, undocumented constraint is
/// evidently narrower than the message states, most likely "looks like a
/// real hash", so match the exact shape a real client sends rather than
/// something merely within the documented bound. `key` has no such
/// constraint (up to 512 chars) and stays the full descriptive string;
/// only `version` needs this.
fn short_cache_version(key: &str) -> String {
    sha256_hex(key.as_bytes())
}

/// How the engine-state archive is keyed in the Actions cache.
///
/// Entries there can't be overwritten, so a single fixed key freezes the
/// cache at whatever the first run saved: everything built afterwards is
/// rebuilt from scratch, every run, forever. Each run therefore saves under
/// its own key and restores by the prefix they all share, which is what
/// `actions/cache`'s own `restore-keys` do — the newest matching entry wins,
/// so the cache moves forward with the repo.
///
/// Both keys share one `version` (the hash the cache API pairs with a key),
/// derived from the prefix rather than the full key — a prefix match only
/// ever returns entries whose version matches the request's.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EngineCacheKey {
    /// Shared by every run on this `dagger` version; what restores match on.
    prefix: String,
    /// This run's own key, which the save writes.
    save: String,
}

impl EngineCacheKey {
    fn version(&self) -> String {
        short_cache_version(&self.prefix)
    }
}

/// Builds the key pair from the `dagger` version (a cache built by one
/// engine version isn't guaranteed compatible with another) and something
/// unique to this run. On a runner that's the run id and attempt, so a
/// re-run saves its own entry rather than colliding with the original's;
/// elsewhere it's a timestamp.
fn engine_cache_key_parts(dagger_version: &str, run_marker: &str) -> EngineCacheKey {
    let prefix = format!("paws-dagger-engine-state-v2-{dagger_version}");
    EngineCacheKey {
        save: format!("{prefix}-{run_marker}"),
        prefix,
    }
}

/// `$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT` on a runner, a timestamp anywhere
/// else — either way, unique to this run and stable within it, so two
/// `paws` invocations in one job resolve the same save key (and the second
/// then finds the first's entry already there rather than colliding).
fn run_marker() -> String {
    let id = std::env::var("GITHUB_RUN_ID").unwrap_or_default();
    if !id.is_empty() {
        let attempt = std::env::var("GITHUB_RUN_ATTEMPT").unwrap_or_else(|_| "1".to_string());
        return format!("{id}-{attempt}");
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or_else(|_| "0".to_string(), |since| since.as_secs().to_string())
}

async fn engine_cache_key() -> Result<EngineCacheKey> {
    let output = Command::new("dagger")
        .arg("version")
        .output()
        .await
        .context("failed to spawn `dagger version` for the cache key")?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(engine_cache_key_parts(&version, &run_marker()))
}

/// Minimal client for the GitHub Actions Cache Service **v1 REST API**
/// (`$ACTIONS_CACHE_URL`) — the same API `actions/cache@vN` itself calls.
/// Deliberately not the newer Twirp/protobuf results service
/// (`$ACTIONS_RESULTS_URL`, see [`CacheBackend::detect`]'s doc comment).
struct ActionsCacheClient {
    base_url: String,
    token: String,
    client: reqwest::Client,
}

impl ActionsCacheClient {
    fn new(base_url: &str, token: String) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        Self {
            base_url,
            token,
            client: reqwest::Client::new(),
        }
    }

    fn auth_headers(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        builder.bearer_auth(&self.token).header(
            "Accept",
            format!("application/json;api-version={CACHE_API_VERSION}"),
        )
    }

    /// `GET _apis/artifactcache/cache?keys=<keys>&version=<hash>` — `None`
    /// on a cache miss (204/404), else the signed archive download URL.
    /// `keys` is the API's own comma-separated list: the first is preferred
    /// and the rest match as prefixes, newest entry first.
    async fn find_entry(&self, keys: &[&str], version: &str) -> Result<Option<String>> {
        let keys = keys.join(",");
        let url = format!(
            "{}/_apis/artifactcache/cache?keys={keys}&version={version}",
            self.base_url
        );
        let response = self
            .auth_headers(self.client.get(&url))
            .send()
            .await
            .context("failed to query the Actions cache for an existing entry")?;

        if response.status() == reqwest::StatusCode::NO_CONTENT
            || response.status() == reqwest::StatusCode::NOT_FOUND
        {
            return Ok(None);
        }
        if !response.status().is_success() {
            anyhow::bail!(
                "unexpected status querying the Actions cache: {}",
                response.status()
            );
        }
        let body: serde_json::Value = response
            .json()
            .await
            .context("failed to parse the Actions cache lookup response")?;
        Ok(body
            .get("archiveLocation")
            .and_then(|v| v.as_str())
            .map(String::from))
    }

    async fn download(&self, archive_location: &str, dest: &std::path::Path) -> Result<()> {
        let bytes = self
            .client
            .get(archive_location)
            .send()
            .await
            .context("failed to download the cached engine-state archive")?
            .bytes()
            .await
            .context("failed to read the cached engine-state archive body")?;
        tokio::fs::write(dest, &bytes)
            .await
            .context("failed to write the downloaded cache archive to disk")?;
        Ok(())
    }

    /// `POST _apis/artifactcache/caches` — reserves a cache entry, returns
    /// its id. The whole archive is uploaded as one chunk (a valid, if
    /// non-optimal, use of the API — chunked multi-part upload for very
    /// large archives is a documented follow-up, not a correctness gap for
    /// this first cut).
    async fn reserve(&self, key: &str, version: &str, size: u64) -> Result<u64> {
        let url = format!("{}/_apis/artifactcache/caches", self.base_url);
        let body = serde_json::json!({ "key": key, "version": version, "cacheSize": size });
        let response = self
            .auth_headers(self.client.post(&url))
            .json(&body)
            .send()
            .await
            .context("failed to reserve an Actions cache entry")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "failed to reserve an Actions cache entry: {}",
                response.status()
            );
        }
        let parsed: serde_json::Value = response
            .json()
            .await
            .context("failed to parse the Actions cache reservation response")?;
        parsed
            .get("cacheId")
            .and_then(serde_json::Value::as_u64)
            .context("Actions cache reservation response missing cacheId")
    }

    async fn upload(&self, cache_id: u64, data: &[u8]) -> Result<()> {
        let url = format!("{}/_apis/artifactcache/caches/{cache_id}", self.base_url);
        let response = self
            .auth_headers(self.client.patch(&url))
            .header("Content-Type", "application/octet-stream")
            .header(
                "Content-Range",
                format!("bytes 0-{}/*", data.len().saturating_sub(1)),
            )
            .body(data.to_vec())
            .send()
            .await
            .context("failed to upload the engine-state archive to the Actions cache")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "failed to upload to the Actions cache: {}",
                response.status()
            );
        }
        Ok(())
    }

    async fn commit(&self, cache_id: u64, size: u64) -> Result<()> {
        let url = format!("{}/_apis/artifactcache/caches/{cache_id}", self.base_url);
        let response = self
            .auth_headers(self.client.post(&url))
            .json(&serde_json::json!({ "size": size }))
            .send()
            .await
            .context("failed to commit the Actions cache entry")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "failed to commit the Actions cache entry: {}",
                response.status()
            );
        }
        Ok(())
    }
}

/// Client for the GitHub Actions Cache Service **v2** (`$ACTIONS_RESULTS_URL`)
/// — a Twirp RPC service (`github.actions.results.api.v1.CacheService`) that
/// `actions/toolkit` itself talks to over its JSON transport (not raw
/// protobuf — Twirp supports both; JSON avoids needing a protobuf codegen
/// step here, and the server accepts either the proto field name or the
/// lowerCamelCase form on requests per the proto3 JSON spec, so plain
/// `snake_case` request bodies work). Reserve/upload/commit becomes
/// create-entry (returns a signed Azure Blob SAS URL) / upload-to-blob /
/// finalize-entry; the blob upload itself is a single `PUT` with
/// `x-ms-blob-type: BlockBlob` (Azure's simple-PUT path, valid up to 5000
/// MiB — comfortably above a Dagger engine-state archive) rather than the
/// chunked block-list upload `actions/toolkit` uses for very large caches.
struct ActionsCacheClientV2 {
    base_url: String,
    token: String,
    client: reqwest::Client,
}

/// Looks up a JSON string field trying both its lowerCamelCase name (the
/// proto3 JSON default, and what protobuf-ts's own generated response
/// parser expects) and its `snake_case` proto field name — confirmed live
/// that the real receiver's response bodies don't reliably match the
/// former alone (`CreateCacheEntry`'s `signedUploadUrl` came back missing
/// even on a genuine `ok: true` response; the reservation itself had
/// succeeded server-side, evidenced by a later `409 already_exists` for
/// the same key/version).
fn json_str<'a>(value: &'a serde_json::Value, camel: &str, snake: &str) -> Option<&'a str> {
    value
        .get(camel)
        .or_else(|| value.get(snake))
        .and_then(|v| v.as_str())
}

impl ActionsCacheClientV2 {
    fn new(base_url: &str, token: String) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        Self {
            base_url,
            token,
            client: reqwest::Client::new(),
        }
    }

    /// `POST /twirp/github.actions.results.api.v1.CacheService/<method>`
    /// with a JSON body, per Twirp's JSON transport. `metadata` (repository
    /// id + scope) is deliberately omitted from every request body, exactly
    /// like `actions/toolkit`'s own client — the receiver derives it from
    /// the bearer token's own claims.
    async fn call(&self, method: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        // `$ACTIONS_RESULTS_URL` carries a run-scoped path (e.g. a GUID
        // segment), not just a bare origin. `actions/toolkit`'s own client
        // builds this URL as `new URL('/twirp/.../<method>', baseUrl)` — a
        // *path-absolute* relative reference, which per the URL spec
        // replaces the base's entire path (and query), keeping only its
        // origin. A naive `format!("{base_url}/twirp/...")` string
        // concatenation instead appends onto that existing path, producing
        // a materially different (and wrong — confirmed live, every call
        // came back `400 Bad Request`) URL. Replicate the origin-only join.
        let mut url = reqwest::Url::parse(&self.base_url)
            .with_context(|| format!("invalid Actions Results URL: {}", self.base_url))?;
        url.set_path(&format!(
            "/twirp/github.actions.results.api.v1.CacheService/{method}"
        ));
        url.set_query(None);
        let response = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("failed to call Cache Service v2 {method}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .with_context(|| format!("failed to read Cache Service v2 {method} response body"))?;
        if !status.is_success() {
            // The receiver's error body is a Twirp-standard
            // `{"code": "...", "msg": "...", "meta": {...}}` — surface the
            // raw body (not just `msg`) so `meta` (e.g. `already_exists`'s
            // conflicting key/version) is visible too, since restore/save
            // callers only log this, never parse it.
            anyhow::bail!("Cache Service v2 {method} failed: {status}: {text}");
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse Cache Service v2 {method} response"))
    }

    /// `GetCacheEntryDownloadURL` — `Ok(None)` on a cache miss (`ok: false`
    /// in the response, not an HTTP error — Twirp still returns 200 for a
    /// clean miss), else the signed Azure Blob download URL.
    async fn find_entry(
        &self,
        key: &str,
        restore_keys: &[&str],
        version: &str,
    ) -> Result<Option<String>> {
        let body =
            serde_json::json!({ "key": key, "restore_keys": restore_keys, "version": version });
        let response = self.call("GetCacheEntryDownloadURL", body).await?;
        if !response
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(None);
        }
        Ok(json_str(&response, "signedDownloadUrl", "signed_download_url").map(String::from))
    }

    async fn download(&self, signed_url: &str, dest: &std::path::Path) -> Result<()> {
        let bytes = self
            .client
            .get(signed_url)
            .send()
            .await
            .context("failed to download the cached engine-state archive")?
            .bytes()
            .await
            .context("failed to read the cached engine-state archive body")?;
        tokio::fs::write(dest, &bytes)
            .await
            .context("failed to write the downloaded cache archive to disk")?;
        Ok(())
    }

    /// `CreateCacheEntry` — reserves the entry and returns the signed Azure
    /// Blob upload URL the archive bytes get `PUT` to directly.
    async fn create_entry(&self, key: &str, version: &str) -> Result<String> {
        let body = serde_json::json!({ "key": key, "version": version });
        let response = self.call("CreateCacheEntry", body).await?;
        if !response
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            let message = response
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("response was not ok");
            anyhow::bail!("failed to reserve a Cache Service v2 entry: {message}");
        }
        json_str(&response, "signedUploadUrl", "signed_upload_url")
            .map(String::from)
            .context("Cache Service v2 CreateCacheEntry response missing signedUploadUrl")
    }

    /// Single-shot `PUT` of the whole archive to the signed Azure Blob URL
    /// — `x-ms-blob-type: BlockBlob` is Azure's "create/overwrite this blob
    /// in one request" mode (vs. `PutBlock`/`PutBlockList`'s chunked path).
    async fn upload(&self, signed_upload_url: &str, data: &[u8]) -> Result<()> {
        let response = self
            .client
            .put(signed_upload_url)
            .header("x-ms-blob-type", "BlockBlob")
            .header("Content-Type", "application/octet-stream")
            .body(data.to_vec())
            .send()
            .await
            .context("failed to upload the engine-state archive to Azure Blob storage")?;
        if !response.status().is_success() {
            anyhow::bail!(
                "failed to upload to Azure Blob storage: {}",
                response.status()
            );
        }
        Ok(())
    }

    /// `FinalizeCacheEntryUpload` — makes the just-uploaded blob visible to
    /// future `GetCacheEntryDownloadURL` lookups.
    async fn finalize(&self, key: &str, version: &str, size: u64) -> Result<()> {
        let body =
            serde_json::json!({ "key": key, "version": version, "size_bytes": size.to_string() });
        let response = self.call("FinalizeCacheEntryUpload", body).await?;
        if !response
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            let message = response
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("response was not ok");
            anyhow::bail!("failed to finalize a Cache Service v2 entry: {message}");
        }
        Ok(())
    }
}

/// Dispatches to whichever [`CacheApiVersion`] the detected backend uses —
/// the volume archiving (stop engine / tar via a throwaway alpine
/// container / restart engine) is identical either way; only the network
/// calls that get bytes in and out of GitHub's cache storage differ.
enum CacheTransport {
    V1(ActionsCacheClient),
    V2(ActionsCacheClientV2),
}

impl CacheTransport {
    fn new(base_url: &str, token: String, version: CacheApiVersion) -> Self {
        match version {
            CacheApiVersion::V1 => Self::V1(ActionsCacheClient::new(base_url, token)),
            CacheApiVersion::V2 => Self::V2(ActionsCacheClientV2::new(base_url, token)),
        }
    }

    /// `Ok(true)` and `dest` populated on a cache hit, `Ok(false)` on a
    /// clean miss. Prefers this run's own entry (a re-run picking up where
    /// it left off), then falls back to the newest entry sharing the
    /// prefix — every earlier run's.
    async fn find_and_download(
        &self,
        key: &EngineCacheKey,
        dest: &std::path::Path,
    ) -> Result<bool> {
        let version = key.version();
        match self {
            Self::V1(c) => {
                let Some(location) = c.find_entry(&[&key.save, &key.prefix], &version).await?
                else {
                    return Ok(false);
                };
                c.download(&location, dest).await?;
            }
            Self::V2(c) => {
                let Some(url) = c.find_entry(&key.save, &[&key.prefix], &version).await? else {
                    return Ok(false);
                };
                c.download(&url, dest).await?;
            }
        }
        Ok(true)
    }

    /// Claims `key` before anything expensive happens. Archiving the engine
    /// volume takes minutes on a real build, and two jobs of one workflow run
    /// resolve the same save key — without claiming first, the second packs
    /// several GB only to have the upload refused with 409. `Ok(None)` means
    /// another job already claimed it.
    async fn reserve(&self, key: &EngineCacheKey) -> Result<Option<ReservedUpload>> {
        let version = key.version();
        let reserved = match self {
            Self::V1(c) => match c.reserve(&key.save, &version, 0).await {
                Ok(cache_id) => ReservedUpload::V1 { cache_id },
                Err(err) if is_already_reserved(&err) => return Ok(None),
                Err(err) => return Err(err),
            },
            Self::V2(c) => match c.create_entry(&key.save, &version).await {
                Ok(upload_url) => ReservedUpload::V2 { upload_url },
                Err(err) if is_already_reserved(&err) => return Ok(None),
                Err(err) => return Err(err),
            },
        };
        Ok(Some(reserved))
    }

    async fn upload(
        &self,
        key: &EngineCacheKey,
        reserved: &ReservedUpload,
        data: &[u8],
    ) -> Result<()> {
        let version = key.version();
        match (self, reserved) {
            (Self::V1(c), ReservedUpload::V1 { cache_id }) => {
                c.upload(*cache_id, data).await?;
                c.commit(*cache_id, data.len() as u64).await?;
                Ok(())
            }
            (Self::V2(c), ReservedUpload::V2 { upload_url }) => {
                c.upload(upload_url, data).await?;
                c.finalize(&key.save, &version, data.len() as u64).await?;
                Ok(())
            }
            _ => anyhow::bail!("cache reservation does not match the cache API in use"),
        }
    }
}

/// A claimed cache key, carrying whatever the API needs to finish the upload.
enum ReservedUpload {
    V1 { cache_id: u64 },
    V2 { upload_url: String },
}

/// Whether a reservation failed because someone else already holds the key.
/// Both cache API generations report it the same way in the body they return.
fn is_already_reserved(err: &anyhow::Error) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("already_exists") || text.contains("409")
}

/// When a run is allowed to write the engine state back to the cache.
///
/// Saving is not cheap: the engine volume of a real build runs to several GB,
/// and every save stops the engine, archives that volume and uploads it. Doing
/// it on every run of every job costs more than the builds it saves, and on
/// GitHub it also blows through the 10 GB per-repository cache budget, so
/// entries start evicting each other and the next restore misses anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheSavePolicy {
    /// Save only on a push (a branch or a tag), which is where a refreshed
    /// cache benefits everyone afterwards. Pull-request runs restore and
    /// build, but do not pay to save. The default.
    OnPush,
    /// Always save, whatever the event. Needed by a pipeline that verifies
    /// caching itself.
    Always,
    /// Never save. Restores still happen.
    Never,
}

impl CacheSavePolicy {
    /// Reads `$PAWS_CACHE_SAVE`: `always` / `1`, `never` / `0`, or `auto`
    /// (anything else, including unset) for [`CacheSavePolicy::OnPush`].
    pub fn detect() -> Self {
        match std::env::var("PAWS_CACHE_SAVE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "always" | "1" | "true" | "yes" => Self::Always,
            "never" | "0" | "false" | "no" => Self::Never,
            _ => Self::OnPush,
        }
    }

    /// Whether this run may save, given the CI event that started it.
    fn allows(self, event_name: &str) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::OnPush => matches!(event_name, "push" | "workflow_dispatch" | "schedule" | ""),
        }
    }

    fn skip_reason(self, event_name: &str) -> String {
        match self {
            Self::Never => "PAWS_CACHE_SAVE=never".to_string(),
            _ => format!(
                "this is a {event_name} run and PAWS_CACHE_SAVE is auto, so the engine state \
                 is only saved on a push; set PAWS_CACHE_SAVE=always to override"
            ),
        }
    }
}

/// Restores the Dagger engine's persistent state from the Actions cache,
/// if a cached entry exists, **before** the caller's real pipeline runs.
/// Safe no-op on a cache miss. Stops the engine container while restoring
/// (`BuildKit` needs exclusive access to its own on-disk state) — the next
/// real `dagger core`/`dagger call` invocation auto-restarts it, the same
/// `docker start dagger-engine-v...` sequence `dagger` already performs on
/// every invocation when the container exists but isn't running.
async fn restore_github_actions_cache(client: &CacheTransport) -> Result<()> {
    let key = engine_cache_key().await?;
    let archive_path = std::env::temp_dir().join("paws-dagger-cache-restore.tar.zst");
    if !client.find_and_download(&key, &archive_path).await? {
        eprintln!(
            "cache: no existing github-actions cache entry under {}, starting cold",
            key.prefix
        );
        return Ok(());
    }

    let container = ensure_engine_started().await?;
    let volume = find_engine_volume(&container).await?;

    docker_output(&["stop", &container]).await?;
    let extract = docker_output(&[
        "run",
        "--rm",
        "-v",
        &format!("{volume}:/data"),
        "-v",
        &format!("{}:/backup.tar.zst", archive_path.display()),
        "alpine:3.20",
        "sh",
        "-c",
        // Restore is backward-compatible with older gzip archives under the same key prefix:
        // try zstd first, then fall back to gzip if the payload isn't zstd.
        "sh -c \"apk add --no-cache zstd gzip >/dev/null && ((zstd -t /backup.tar.zst >/dev/null 2>&1 && zstd -d /backup.tar.zst -c) || gzip -dc /backup.tar.zst) | tar x -C /data\"",
    ])
    .await;
    let _ = tokio::fs::remove_file(&archive_path).await;
    extract.context("failed to extract the cached engine state into the Dagger volume")?;

    eprintln!(
        "cache: restored the newest github-actions cache entry under {}",
        key.prefix
    );
    Ok(())
}

/// Saves the Dagger engine's persistent state to the Actions cache
/// **after** the caller's real pipeline has run. Stops the engine
/// container for a consistent snapshot, tars the volume via a throwaway
/// helper container, uploads it, then restarts the engine so it's left
/// running for whatever runs next.
async fn save_github_actions_cache(client: &CacheTransport) -> Result<()> {
    let Some(container) = find_engine_container().await? else {
        // The pipeline that just ran never actually started the engine
        // (e.g. it failed before any real dagger call) — nothing to save.
        return Ok(());
    };
    let volume = find_engine_volume(&container).await?;
    let key = engine_cache_key().await?;

    let policy = CacheSavePolicy::detect();
    let event_name = std::env::var("GITHUB_EVENT_NAME").unwrap_or_default();
    if !policy.allows(&event_name) {
        eprintln!(
            "cache: not saving the engine state: {}",
            policy.skip_reason(&event_name)
        );
        return Ok(());
    }

    // Claim the key before archiving anything. Every invocation in one run resolves the
    // same save key, and entries are immutable, so without this the second job spends
    // minutes packing several GB and is then refused with 409.
    let Some(reserved) = client.reserve(&key).await? else {
        eprintln!(
            "cache: github-actions cache entry {} is already claimed by this run; skipping save",
            key.save
        );
        return Ok(());
    };

    let archive_path = std::env::temp_dir().join("paws-dagger-cache-save.tar.zst");
    // A bind mount onto a host path that doesn't exist yet gets created as
    // a *directory* by Docker (it can't infer file-vs-dir from a `-v` flag
    // alone) — confirmed for real on a live GitHub-hosted runner (006's own
    // FR-004 validation), where this produced `tar: can't open
    // '/backup.tar.gz': Is a directory` on every save. Pre-creating the
    // file avoids that; [`restore_github_actions_cache`] doesn't need the
    // same fix because `client.download` already writes a real file there
    // first.
    tokio::fs::File::create(&archive_path)
        .await
        .context("failed to create the temp archive file for the Actions cache save")?;
    docker_output(&["stop", &container]).await?;
    let tar_result = docker_output(&[
        "run",
        "--rm",
        "-v",
        &format!("{volume}:/data"),
        "-v",
        &format!("{}:/backup.tar.zst", archive_path.display()),
        "alpine:3.20",
        "sh",
        "-c",
        // Install zstd and stream the tar through it to produce /backup.tar.zst.
        // `-f`: the archive file is pre-created above, and zstd 1.5.7+ refuses
        // to overwrite an existing output when its input is stdin ("already
        // exists; stdin is an input - not proceeding"), which broke every
        // save once alpine:3.20 shipped that version.
        "sh -c \"apk add --no-cache zstd >/dev/null && tar -C /data -cf - . | zstd -3 -f -o /backup.tar.zst\"",
    ])
    .await;
    // Restart the engine regardless of whether the tar succeeded — leaving
    // it stopped would break the *next* pipeline call for a reason
    // unrelated to that call at all.
    let _ = docker_output(&["start", &container]).await;
    tar_result.context("failed to archive the Dagger volume for the Actions cache")?;

    // Check archive size before reading it into memory and attempting upload.
    // If the archive exceeds PAWS_CACHE_MAX_BYTES (configurable via env),
    // skip the upload to avoid 413/oversized uploads and excessive memory use.
    let metadata = tokio::fs::metadata(&archive_path)
        .await
        .context("failed to stat the archived engine state")?;
    let size = metadata.len();
    // Default threshold: 100 MiB. Can be overridden with PAWS_CACHE_MAX_BYTES.
    // For GitHub Actions specifically, PAWS_CACHE_MAX_BYTES_GITHUB may override
    // the generic PAWS_CACHE_MAX_BYTES to allow provider-specific tuning.
    let default_threshold: u64 = 100 * 1024 * 1024;
    let github_override = std::env::var("PAWS_CACHE_MAX_BYTES_GITHUB").ok();
    let threshold = github_override
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| {
            std::env::var("PAWS_CACHE_MAX_BYTES")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        })
        .unwrap_or(default_threshold);
    eprintln!(
        "cache: using upload threshold {threshold} bytes (PAWS_CACHE_MAX_BYTES_GITHUB / PAWS_CACHE_MAX_BYTES)"
    );

    if size > threshold {
        eprintln!(
            "cache: save skipped — archive {size} bytes exceeds PAWS_CACHE_MAX_BYTES={threshold} bytes"
        );
        // Optionally copy the large archive to the workspace for inspection if requested
        if std::env::var("PAWS_UPLOAD_ARTIFACT")
            .is_ok_and(|v| v == "1" || v.to_lowercase() == "true")
        {
            copy_archive_for_artifact(&archive_path).await.ok();
        }
        let _ = tokio::fs::remove_file(&archive_path).await;
        return Ok(());
    }

    // Optionally copy the archive to the workspace for artifact upload before uploading to cache
    if std::env::var("PAWS_UPLOAD_ARTIFACT").is_ok_and(|v| v == "1" || v.to_lowercase() == "true") {
        copy_archive_for_artifact(&archive_path).await.ok();
    }

    let data = tokio::fs::read(&archive_path)
        .await
        .context("failed to read the archived engine state back from disk")?;
    let _ = tokio::fs::remove_file(&archive_path).await;

    client.upload(&key, &reserved, &data).await?;
    eprintln!(
        "cache: saved github-actions cache entry {save} ({len} bytes)",
        save = key.save,
        len = data.len()
    );
    Ok(())
}

/// Copy the given archive into $GITHUB_WORKSPACE/paws-artifacts with a
/// timestamped filename, returning the destination path on success.
async fn copy_archive_for_artifact(archive_path: &std::path::Path) -> Result<std::path::PathBuf> {
    let workspace = std::env::var("GITHUB_WORKSPACE")?;
    let artifacts_dir = std::path::Path::new(&workspace).join("paws-artifacts");
    tokio::fs::create_dir_all(&artifacts_dir).await?;
    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let filename = std::env::var("PAWS_ARTIFACT_FILENAME")
        .unwrap_or_else(|_| format!("artifact-engine_state-{}.{}", timestamp, "tar.zst"));
    let dest = artifacts_dir.join(filename);
    tokio::fs::copy(archive_path, &dest).await?;
    eprintln!(
        "cache: copied archive to {} for artifact upload",
        dest.display()
    );
    Ok(dest)
}

/// Dagger's default garbage-collection policy keeps this share of the
/// engine's disk free. Below it, the engine prunes everything it can after
/// every session — cache volumes (`--cache`, the cargo registry, a
/// `target/` directory) included — so a "warm" cache never survives to the
/// next run. Confirmed for real against a v0.21.8 engine on an 85%-full
/// disk: `dagql pruned result … Query.cacheVolume(key: "…-target")` right
/// after each `paws ci`, and a 641-crate rebuild on the next one.
pub const ENGINE_GC_MIN_FREE_PERCENT: u64 = 20;

/// One line of warning when the engine's disk is below
/// [`ENGINE_GC_MIN_FREE_PERCENT`] free, `None` when it is fine or cannot be
/// measured (no docker, no engine container yet, a remote runner). Never
/// fails a run: a slow build is the symptom, not a reason to stop.
pub async fn engine_disk_pressure_warning() -> Option<String> {
    let container = find_engine_container().await.ok().flatten()?;
    let df = docker_output(&["exec", &container, "df", "-Pk", ENGINE_STATE_PATH])
        .await
        .ok()?;
    disk_pressure_warning_from_df(&df)
}

/// The warning for a `df -Pk <path>` output, or `None` when free space is
/// at or above the GC floor.
pub fn disk_pressure_warning_from_df(df: &str) -> Option<String> {
    let fields: Vec<&str> = df.lines().nth(1)?.split_whitespace().collect();
    let total_kb: u64 = fields.get(1)?.parse().ok()?;
    let free_kb: u64 = fields.get(3)?.parse().ok()?;
    if total_kb == 0 {
        return None;
    }
    let free_percent = free_kb * 100 / total_kb;
    if free_percent >= ENGINE_GC_MIN_FREE_PERCENT {
        return None;
    }
    Some(format!(
        "cache: the Dagger engine's disk has {free_percent}% free ({} of {}); Dagger's default GC keeps {ENGINE_GC_MIN_FREE_PERCENT}% free and prunes cache volumes after every run, so --cache volumes will not persist between runs. Free disk, or lower the engine's gc minFreeSpace (~/.config/dagger/engine.json, see https://docs.dagger.io/configuration/engine) and restart the engine",
        gib(free_kb),
        gib(total_kb)
    ))
}

fn gib(kb: u64) -> String {
    format!("{} GiB", kb / (1024 * 1024))
}

/// Detects the active `CacheBackend` and, if it's `GitHubActionsCache`,
/// restores the engine's persistent state from the cache before any real
/// build work happens. Call this **once**, at the start of a `paws
/// docker`/`paws ci` invocation — not around every individual
/// `core`/`core_streaming` call within it. A single `paws` invocation can
/// call `core` many times (e.g. `paws audit` running several scanners in
/// sequence), and stopping/restoring the shared engine container around
/// each one individually would be both wasteful and unsafe for whatever
/// else might be relying on that engine staying up mid-invocation.
///
/// Always emits the FR-006 "which backend was selected" log line, even
/// when the backend is `None` or `DaggerCloud` (which needs no local
/// restore step of its own — Dagger Cloud caching is transparent to the
/// engine itself once `DAGGER_CLOUD_TOKEN` is set).
///
/// Returns the detected backend so the caller can pass it to
/// [`save_cache_backend`] once the invocation's real pipeline work is
/// done.
pub async fn restore_cache_backend() -> CacheBackend {
    let backend = CacheBackend::detect();
    eprintln!("{}", backend.log_line());
    if let Some(warning) = engine_disk_pressure_warning().await {
        eprintln!("{warning}");
    }
    if let CacheBackend::GitHubActionsCache {
        base_url,
        token,
        version,
    } = &backend
    {
        if claim_restore(&restore_marker_path()) {
            let client = CacheTransport::new(base_url, token.clone(), *version);
            if let Err(err) = restore_github_actions_cache(&client).await {
                eprintln!("cache: restore failed, continuing with a cold build: {err:#}");
            }
        } else {
            eprintln!(
                "cache: engine state was already restored earlier in this job; using the running engine as is"
            );
        }
    }
    backend
}

/// Where [`restore_cache_backend`] records that this job has had its restore.
/// `$RUNNER_TEMP` is private to each job on GitHub Actions runners; elsewhere
/// this falls back to the OS temp dir.
fn restore_marker_path() -> std::path::PathBuf {
    std::env::var_os("RUNNER_TEMP")
        .filter(|dir| !dir.is_empty())
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join("paws-dagger-cache-restored")
}

/// Claims the one restore a job gets: `true` the first time (recording it in
/// `marker`), `false` on every later call, whether that first restore was a
/// hit or a miss. A second restore would extract the cached archive over an
/// engine that already holds this job's newer state; the stale metadata then
/// hands out snapshot IDs that already exist on disk, and the next build
/// fails with `failed to rename ... snapshots/<n>: file exists`. If the marker
/// can't be written at all, the restore goes ahead as before.
fn claim_restore(marker: &std::path::Path) -> bool {
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
    {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::AlreadyExists,
    }
}

/// Saves the engine's persistent state back to `backend`'s cache, if
/// applicable. Call this **once**, after all of the invocation's real
/// `core`/`core_streaming` calls have finished — success or failure;
/// caching whatever state exists is still useful even after a failed
/// build. No-op for `CacheBackend::DaggerCloud`/`CacheBackend::None`.
pub async fn save_cache_backend(backend: &CacheBackend) {
    if let CacheBackend::GitHubActionsCache {
        base_url,
        token,
        version,
    } = backend
    {
        let client = CacheTransport::new(base_url, token.clone(), *version);
        if let Err(err) = save_github_actions_cache(&client).await {
            eprintln!("cache: save failed (build result is unaffected): {err:#}");
        }
    }
}

/// Checks once (e.g. at `paws` startup) that the `dagger` CLI is reachable,
/// producing an actionable error naming the missing binary and a remediation
/// hint rather than letting every subcommand surface a raw OS-level
/// "No such file or directory" (FR-010).
pub async fn ensure_available() -> Result<()> {
    match Command::new("dagger").arg("version").output().await {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => anyhow::bail!(
            "`dagger version` exited with a failure: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "`dagger` CLI not found on PATH. Install it from \
                 https://docs.dagger.io/install and re-run `paws`."
            )
        }
        Err(err) => Err(err).context("failed to check for the `dagger` CLI on PATH"),
    }
}

/// The `dagger` release `paws init` installs when `paws.toml` has no
/// `[tools] dagger` pin. Bumped by Renovate (the `dagger/dagger`
/// customManager in `renovate.json`), so it moves on a reviewed commit, never
/// on whatever an upstream install script serves that day (security review
/// S-11).
pub const DEFAULT_DAGGER_VERSION: &str = "v0.21.12";

/// Where `dagger` release archives and their `checksums.txt` are published.
const DAGGER_RELEASES_URL: &str = "https://github.com/dagger/dagger/releases/download";

/// Installs the `dagger` CLI at [`DEFAULT_DAGGER_VERSION`]. See
/// [`install_cli_with_version`].
pub async fn install_cli() -> Result<std::path::PathBuf> {
    install_cli_with_version(None).await
}

/// Installs the `dagger` CLI into `$HOME/.local/bin` (the directory
/// `actions/paws-up` installs `paws` into) and returns that directory.
///
/// `version` is a `[tools] dagger = "..."` pin from `paws.toml`; `None` (or
/// blank) means [`DEFAULT_DAGGER_VERSION`]. Either way the release archive for
/// this host is downloaded directly from dagger's GitHub release and checked
/// against the SHA-256 in that release's `checksums.txt` before anything is
/// extracted; a mismatch or a missing entry fails closed and installs nothing.
/// No script is fetched or piped to `sh`.
///
/// Extraction shells to `tar` (present on every Linux and macOS host dagger
/// ships for), which is not a container spawn, so this sits outside
/// ADR-0001's "route container execution through Dagger" scope: it installs
/// the tool that scope is about. In a GitHub Actions run (`$GITHUB_PATH` set)
/// the directory is also appended there, so later steps resolve `dagger`
/// without touching `PATH` themselves.
pub async fn install_cli_with_version(version: Option<&str>) -> Result<std::path::PathBuf> {
    let home =
        std::env::var("HOME").context("HOME is not set - can't determine an install directory")?;
    let install_dir = std::path::PathBuf::from(home).join(".local").join("bin");
    tokio::fs::create_dir_all(&install_dir)
        .await
        .context("failed to create the dagger install directory")?;

    let version = dagger_version(version);
    let asset = dagger_asset_name(&version, std::env::consts::OS, std::env::consts::ARCH)?;
    let client = reqwest::Client::new();
    let checksums = String::from_utf8(
        download(
            &client,
            &format!("{DAGGER_RELEASES_URL}/{version}/checksums.txt"),
        )
        .await?,
    )
    .context("dagger's checksums.txt is not UTF-8")?;
    let archive = download(&client, &format!("{DAGGER_RELEASES_URL}/{version}/{asset}")).await?;

    install_verified_archive(&archive, &checksums, &asset, &install_dir).await?;

    if let Ok(github_path) = std::env::var("GITHUB_PATH") {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&github_path)
            .await
            .context("failed to open $GITHUB_PATH for appending")?;
        file.write_all(format!("{}\n", install_dir.display()).as_bytes())
            .await
            .context("failed to append the dagger install directory to $GITHUB_PATH")?;
    }

    Ok(install_dir)
}

/// The release tag to install: a `[tools] dagger` pin with or without its
/// leading `v` (`"0.18.10"` and `"v0.18.10"` both work, as they did with the
/// install script), or [`DEFAULT_DAGGER_VERSION`] when unpinned.
fn dagger_version(pinned: Option<&str>) -> String {
    match pinned.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v.starts_with('v') => v.to_string(),
        Some(v) => format!("v{v}"),
        None => DEFAULT_DAGGER_VERSION.to_string(),
    }
}

/// The release archive name for `os`/`arch` (Rust's `std::env::consts`
/// spelling), e.g. `dagger_v0.21.12_linux_amd64.tar.gz`. Windows ships a
/// `.zip` that this installer doesn't handle; it was never supported by the
/// `sh` install script this replaced either.
fn dagger_asset_name(version: &str, os: &str, arch: &str) -> Result<String> {
    let os = match os {
        "linux" => "linux",
        "macos" => "darwin",
        other => anyhow::bail!(
            "`paws init` can't install dagger on {other}; see https://docs.dagger.io/install"
        ),
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" if os == "linux" => "armv7",
        other => anyhow::bail!(
            "dagger publishes no {os} build for {other}; see https://docs.dagger.io/install"
        ),
    };
    Ok(format!("dagger_{version}_{os}_{arch}.tar.gz"))
}

/// GETs `url` and returns the body, failing on any non-2xx status.
async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to download {url}"))?
        .error_for_status()
        .with_context(|| format!("failed to download {url}"))?;
    Ok(response
        .bytes()
        .await
        .with_context(|| format!("failed to read {url}"))?
        .to_vec())
}

/// The lowercase hex SHA-256 `checksums.txt` lists for `asset`. The file is
/// `sha256sum` output (`<hex>  <name>`, with an optional `*` binary marker).
/// The name must match exactly; a missing entry, a malformed digest, or two
/// entries that disagree is an error, never a skipped check.
fn expected_sha256(checksums: &str, asset: &str) -> Result<String> {
    let mut found: Option<String> = None;
    for line in checksums.lines() {
        let mut fields = line.split_whitespace();
        let (Some(digest), Some(name), None) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        if name.strip_prefix('*').unwrap_or(name) != asset {
            continue;
        }
        anyhow::ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "checksums.txt has a malformed SHA-256 for {asset}"
        );
        let digest = digest.to_ascii_lowercase();
        if let Some(previous) = &found {
            anyhow::ensure!(
                *previous == digest,
                "checksums.txt lists conflicting SHA-256s for {asset}"
            );
        }
        found = Some(digest);
    }
    found.with_context(|| format!("checksums.txt has no entry for {asset}; refusing to install"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Checks `archive` against `checksums` before extracting anything, then
/// extracts the `dagger` binary into a staging directory inside
/// `install_dir` and renames it into place, so a failure at any step leaves
/// an existing `dagger` untouched.
async fn install_verified_archive(
    archive: &[u8],
    checksums: &str,
    asset: &str,
    install_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let expected = expected_sha256(checksums, asset)?;
    let actual = sha256_hex(archive);
    anyhow::ensure!(
        actual == expected,
        "SHA-256 mismatch for {asset}: checksums.txt lists {expected}, the download is {actual}; refusing to install"
    );

    let staging = install_dir.join(format!(".paws-dagger-install-{}", std::process::id()));
    let result = extract_dagger(archive, &staging, install_dir).await;
    let _ = tokio::fs::remove_dir_all(&staging).await;
    result
}

async fn extract_dagger(
    archive: &[u8],
    staging: &std::path::Path,
    install_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    tokio::fs::create_dir_all(staging)
        .await
        .context("failed to create the dagger staging directory")?;
    let archive_path = staging.join("dagger.tar.gz");
    tokio::fs::write(&archive_path, archive)
        .await
        .context("failed to write the dagger archive")?;
    let output = Command::new("tar")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(staging)
        .arg("dagger")
        .output()
        .await
        .context("failed to run `tar` to extract dagger")?;
    anyhow::ensure!(
        output.status.success(),
        "failed to extract dagger from its release archive: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let extracted = staging.join("dagger");
    let metadata = tokio::fs::symlink_metadata(&extracted)
        .await
        .context("the dagger release archive has no `dagger` binary")?;
    anyhow::ensure!(
        metadata.is_file(),
        "`dagger` in the release archive is not a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&extracted, std::fs::Permissions::from_mode(0o755))
            .await
            .context("failed to mark dagger executable")?;
    }
    let target = install_dir.join("dagger");
    tokio::fs::rename(&extracted, &target)
        .await
        .context("failed to move dagger into the install directory")?;
    Ok(target)
}

/// Whether `image` (e.g. `ghcr.io/mbround18/paws-builders/linux-gnu:v0.0.1`)
/// can actually be pulled — used to decide between starting a `dagger core`
/// pipeline from a prebuilt registry image (`container from --address=...`)
/// versus building `./builders/<name>/Dockerfile` locally from scratch.
/// Goes through `dagger core container from ... platform` (the sanctioned
/// container-execution seam per ADR-0001) rather than a `docker manifest
/// inspect`/registry-API probe, so this never becomes a second place that
/// talks to a registry directly. `platform` (not `id`, which isn't a valid
/// terminal call on `container from` — verified directly against a real
/// `dagger` CLI, not assumed) is just the cheapest real scalar that forces
/// Dagger to actually resolve the image.
pub async fn remote_image_exists(image: &str) -> bool {
    // Single-shot, not `core` (which already retries transient errors
    // itself): `remote_image_exists_with_retry` below is the retrying
    // entry point for this check, with its own backoff tuned for
    // existence-checking specifically — going through `core`'s retry too
    // would nest two 4-attempt loops for the same transient failure.
    core_once(
        &[
            "container".into(),
            "from".into(),
            format!("--address={image}"),
            "platform".into(),
        ],
        &[],
    )
    .await
    .is_ok()
}

/// [`remote_image_exists`], retried with backoff before giving up — a
/// separate build-builders job pushed `image` moments earlier in the same
/// workflow run, and both registry read-after-write propagation and
/// transient pull errors have been observed to make a real, freshly-pushed
/// image briefly report as missing here. 4 attempts, 3s/6s/12s backoff
/// between them (~21s worst case) is enough headroom for that without
/// masking a genuinely absent image for long.
pub async fn remote_image_exists_with_retry(image: &str) -> bool {
    for attempt in 1..=RETRY_ATTEMPTS {
        if remote_image_exists(image).await {
            return true;
        }
        if attempt < RETRY_ATTEMPTS {
            retry_backoff(attempt).await;
        }
    }
    false
}

pub async fn call(invocation: DaggerCall) -> Result<String> {
    let output = Command::new("dagger")
        .arg("call")
        .arg("-m")
        .arg(&invocation.module)
        .arg(&invocation.function)
        .args(&invocation.args)
        .output()
        .await
        .context("failed to spawn `dagger` CLI - is it installed and on PATH?")?;

    if !output.status.success() {
        anyhow::bail!(
            "dagger call {} {} failed: {}",
            invocation.module,
            invocation.function,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    Ok(String::from_utf8(output.stdout)?)
}

/// Flags whose value may carry a caller's data (an `--env` value, a written
/// file, Docker build args) and so never goes into an error message.
const VALUE_FLAGS: &[&str] = &["--value=", "--contents=", "--build-args="];

/// `args` joined for an error message, with every [`VALUE_FLAGS`] value
/// replaced by `***`: the error is printed to the CI log, which only masks
/// the secrets it was told about.
fn redacted_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            VALUE_FLAGS
                .iter()
                .find(|flag| arg.starts_with(*flag))
                .map_or_else(|| arg.clone(), |flag| format!("{flag}***"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The argv `dagger` is spawned with for the chain `args`: `core
/// --progress=plain <args>`, or, when `secrets` is non-empty, the same
/// chain as a dagger shell script (see [`build_secret`]) behind
/// `--progress=plain -c`. Either way it carries secret *names* only.
///
/// # Errors
/// When `secrets` is non-empty and `args` has no single `docker-build`.
pub fn dagger_argv(args: &[String], secrets: &[BuildSecret]) -> Result<Vec<String>> {
    if secrets.is_empty() {
        return Ok(["core", "--progress=plain"]
            .into_iter()
            .map(String::from)
            .chain(args.iter().cloned())
            .collect());
    }
    Ok(vec![
        "--progress=plain".to_string(),
        "-c".to_string(),
        build_secret::shell_script(args, secrets)?,
    ])
}

async fn core_once(args: &[String], secrets: &[BuildSecret]) -> Result<String> {
    // Plain progress, even though nobody watches it: dagger's default
    // non-TTY summary says only `! exit code: 1` for a failed step, so a
    // `paws ci --silent` that failed in `vitest` after a 20-minute build
    // gave no hint which test. The plain log carries each step's output,
    // and `failed_step_output` picks the failed step's lines back out.
    let output = Command::new("dagger")
        .args(dagger_argv(args, secrets)?)
        .output()
        .await
        .context("failed to spawn `dagger` CLI - is it installed and on PATH?")?;

    if !output.status.success() {
        let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
        match failed_step_output(&stderr) {
            Some(step_output) => anyhow::bail!(
                "dagger core {}: failed: {}\n--- output of the failed step ---\n{step_output}",
                redacted_args(args),
                dagger_error_line(&stderr).unwrap_or("a step failed"),
            ),
            None => anyhow::bail!("dagger core {}: failed: {stderr}", redacted_args(args)),
        }
    }

    Ok(String::from_utf8(output.stdout)?)
}

/// How many lines of a failed step's output a `--silent` failure reports.
/// The full log stays in dagger's own trace; this is what fits a terminal.
pub const FAILED_STEP_OUTPUT_LINES: usize = 200;

/// What the failed `with-exec` step(s) printed, from a `--progress=plain`
/// log: each line there is `<id> : <event>`, a step's own output arrives
/// as `<id> : [<elapsed>] | <text>`, and the failing step is marked
/// `<id> : Container.withExec ERROR [...]`. `None` when no exec step
/// failed (an image pull or Dockerfile build did), so the caller reports
/// the whole log instead. Keeps the last [`FAILED_STEP_OUTPUT_LINES`].
pub fn failed_step_output(plain_log: &str) -> Option<String> {
    let event = |line: &str| -> Option<(String, String)> {
        let (id, rest) = line.split_once(':')?;
        let id = id.trim();
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| (id.to_string(), rest.trim_start().to_string()))
    };
    let failed: std::collections::BTreeSet<String> = plain_log
        .lines()
        .filter_map(event)
        .filter(|(_, rest)| rest.starts_with("Container.withExec ERROR"))
        .map(|(id, _)| id)
        .collect();
    if failed.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = plain_log
        .lines()
        .filter_map(event)
        .filter(|(id, _)| failed.contains(id))
        .filter_map(|(_, rest)| {
            rest.strip_prefix('[')
                .and_then(|r| r.split_once("] | "))
                .map(|(_, text)| text.to_string())
                .or_else(|| rest.strip_prefix("! ").map(ToString::to_string))
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    if lines.len() > FAILED_STEP_OUTPUT_LINES {
        let dropped = lines.len() - FAILED_STEP_OUTPUT_LINES;
        lines.drain(..dropped);
        lines.insert(0, format!("… {dropped} earlier line(s) omitted"));
    }
    Some(lines.join("\n"))
}

/// `text` without ANSI escape sequences (`ESC [ … m` and friends). Dagger
/// colours its plain log even into a pipe, which would stop the step
/// markers above from matching and makes an error message hard to read.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // CSI: ESC [ <params> <final byte 0x40..=0x7e>; anything else: ESC + one char.
        if chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&next) {
                    break;
                }
            }
        } else {
            chars.next();
        }
    }
    out
}

/// Dagger's own one-line verdict (`Error: exit code: 1 [traceparent:…]`),
/// without the trace id, when the plain log has one.
fn dagger_error_line(plain_log: &str) -> Option<&str> {
    plain_log
        .lines()
        .find_map(|line| line.strip_prefix("Error: "))
        .map(|rest| rest.split(" [traceparent:").next().unwrap_or(rest).trim())
}

/// Runs a moduleless `dagger core <args...>` pipeline — chained core
/// functions (`host directory`, `docker-build`, `with-exec`, `export`, ...)
/// without needing a custom Dagger module. This is how `paws-release` builds
/// against `./builders/*` Dockerfiles and smoke-tests cross-platform/cross-
/// arch binaries (via `container --platform=...`), keeping this crate the
/// single seam that spawns `dagger` (SC-004) even for ad-hoc pipelines.
///
/// Every pipeline built here starts with `container from --address=...`
/// (or pulls further images mid-chain, e.g. a multi-stage `docker-build`),
/// so a transient registry/CloudFront blip anywhere in the chain fails the
/// whole pipeline — a real, observed failure
/// (mbround18/paws#5's CI run: `rust:1-bookworm` pull reset mid-transfer)
/// that had nothing to do with the code under test. Retried the same way
/// as the retry helper for registry checks, gated to actual network/registry
/// signatures, so a real build/test/lint failure still fails on the first
/// attempt instead of burning ~21s).
pub async fn core(args: &[String]) -> Result<String> {
    core_with_build_secrets(args, &[]).await
}

/// [`core`] for a `docker-build` chain that mounts Dockerfile build
/// secrets (`RUN --mount=type=secret,id=ID`). Each secret's variable must
/// be set in this process's environment; its value reaches the engine
/// through dagger's own environment, never an argv (see [`build_secret`]).
/// With no secrets this is exactly [`core`].
///
/// # Errors
/// When a secret's variable is unset or empty, or the pipeline fails.
pub async fn core_with_build_secrets(args: &[String], secrets: &[BuildSecret]) -> Result<String> {
    build_secret::check_present(secrets, |name| std::env::var(name).ok())?;
    for attempt in 1..=RETRY_ATTEMPTS {
        match core_once(args, secrets).await {
            Ok(stdout) => return Ok(stdout),
            Err(err)
                if attempt < RETRY_ATTEMPTS && is_transient_registry_error(&err.to_string()) =>
            {
                eprintln!(
                    "dagger core: transient registry error (attempt {attempt}/{RETRY_ATTEMPTS}), retrying: {err}"
                );
                retry_backoff(attempt).await;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("loop always returns by the final attempt")
}

/// Same pipeline as [`core`], but streams `dagger`'s own live progress
/// output straight to this process's stdout/stderr as it runs, instead of
/// buffering everything and only printing it once the whole pipeline
/// finishes. Capturing it via `.output()` (as [`core`] does) throws that
/// away and leaves a caller sitting with no visible progress on a build
/// that can take minutes, only ever seeing the small handful of
/// `println!`s a `paws ci` caller wraps around it.
///
/// Uses `--progress=plain`, not `dagger core`'s default renderer —
/// verified directly that the default renderer redraws in place via
/// cursor-repositioning escape codes, which only makes sense on a real
/// TTY: piped to a file (the same situation a GitHub Actions log is in),
/// it writes nothing at all until the pipeline finishes, then dumps
/// everything at once — exactly the "nothing for minutes, then everything"
/// behavior this function exists to fix. `--progress=plain` is append-only
/// and was confirmed (via a deliberately slow, non-cacheable step) to
/// write lines incrementally as they happen, under a redirected/piped
/// stdout, not just on a real terminal.
///
/// This is what `paws ci` uses by default now; [`core`] (captured, silent
/// until done) remains for `--silent` and for callers that need the
/// output text itself, not just pass/fail.
///
/// stderr is piped (not inherited) so a transient registry blip can be
/// detected and retried the same way [`core`] does, but every chunk read
/// is written straight back out to this process's real stderr as it
/// arrives — the same live, incremental behavior as full inheritance,
/// just tapped for a copy. stdout stays directly inherited: `dagger`'s own
/// `--progress=plain` output and error text land on stderr, and nothing
/// here needs to inspect stdout.
async fn core_streaming_once(args: &[String], secrets: &[BuildSecret]) -> Result<(bool, String)> {
    let mut child = Command::new("dagger")
        .args(dagger_argv(args, secrets)?)
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn `dagger` CLI - is it installed and on PATH?")?;

    let mut child_stderr = child
        .stderr
        .take()
        .expect("stderr was configured as piped above");
    let mut captured = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = child_stderr.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut std::io::stderr(), &chunk[..n])?;
        captured.extend_from_slice(&chunk[..n]);
    }

    let status = child.wait().await?;
    Ok((
        status.success(),
        String::from_utf8_lossy(&captured).into_owned(),
    ))
}

pub async fn core_streaming(args: &[String]) -> Result<()> {
    core_streaming_with_build_secrets(args, &[]).await
}

/// [`core_streaming`] with Dockerfile build secrets; see
/// [`core_with_build_secrets`].
///
/// # Errors
/// When a secret's variable is unset or empty, or the pipeline fails.
pub async fn core_streaming_with_build_secrets(
    args: &[String],
    secrets: &[BuildSecret],
) -> Result<()> {
    build_secret::check_present(secrets, |name| std::env::var(name).ok())?;
    for attempt in 1..=RETRY_ATTEMPTS {
        let (success, captured_stderr) = core_streaming_once(args, secrets).await?;
        if success {
            return Ok(());
        }
        if attempt < RETRY_ATTEMPTS && is_transient_registry_error(&captured_stderr) {
            eprintln!(
                "dagger core: transient registry error (attempt {attempt}/{RETRY_ATTEMPTS}), retrying..."
            );
            retry_backoff(attempt).await;
            continue;
        }
        anyhow::bail!(
            "dagger core {}: failed (see output above)",
            redacted_args(args)
        );
    }
    unreachable!("loop always returns or bails by the final attempt")
}

#[cfg(test)]
// `std::env::set_var`/`remove_var` are unsafe in edition 2024, and these
// tests exist precisely to exercise env-var-driven detection. Every call is
// serialized behind this module's env lock, which is what makes it sound.
#[allow(unsafe_code)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_redact_value_carrying_args() {
        let args: Vec<String> = [
            "container",
            "with-env-variable",
            "--name=GITHUB_TOKEN",
            "--value=ghs_secret",
            "with-new-file",
            "--path=/x",
            "--contents=password=hunter2",
            "--build-args=TOKEN=abc",
            "with-exec",
            "--args=cargo,test",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let joined = redacted_args(&args);
        assert_eq!(
            joined,
            "container with-env-variable --name=GITHUB_TOKEN --value=*** with-new-file \
             --path=/x --contents=*** --build-args=*** with-exec --args=cargo,test"
        );
        for secret in ["ghs_secret", "hunter2", "abc"] {
            assert!(!joined.contains(secret), "{secret} leaked");
        }
    }

    #[test]
    fn build_secret_argv_holds_names_and_never_values() {
        let chain: Vec<String> = [
            "host",
            "directory",
            "--path=.",
            "docker-build",
            "--dockerfile=./Dockerfile",
            "sync",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let value = "probe-value-that-must-not-leak";
        let secrets = [BuildSecret::parse("probe=env:PAWS_TEST_BUILD_SECRET").unwrap()];
        // The value is in the environment, exactly as it is at run time, and
        // still nowhere in what `dagger` is spawned with.
        let present = |name: &str| (name == "PAWS_TEST_BUILD_SECRET").then(|| value.to_string());
        build_secret::check_present(&secrets, present).unwrap();

        let spawned = dagger_argv(&chain, &secrets).unwrap();
        assert_eq!(spawned[..2], ["--progress=plain", "-c"]);
        assert!(
            spawned.iter().all(|arg| !arg.contains(value)),
            "{spawned:?}"
        );
        assert!(
            spawned[2].contains("--secrets $(set-secret probe \"$PAWS_TEST_BUILD_SECRET\")"),
            "{spawned:?}"
        );
        assert!(
            !spawned[2].contains("--build-args="),
            "no secret travels as a build arg"
        );

        // No secrets: the `dagger core` argv, unchanged.
        let plain = dagger_argv(&chain, &[]).unwrap();
        assert_eq!(plain[..2], ["core", "--progress=plain"]);
        assert_eq!(plain[2..], chain[..]);
    }

    #[test]
    fn short_cache_version_is_a_deterministic_64_char_hex_sha256() {
        // Both Cache Service generations reject a `version` outside 1-64
        // chars, and — confirmed live, three separate retries with the
        // exact sent body echoed each time — a much-shorter-but-still-in-
        // bound 16-char hash got rejected with the identical error anyway.
        // `actions/toolkit`'s own client always sends a real SHA-256 hex
        // digest for this field; match that exact shape.
        let key = "paws-dagger-engine-state-dagger v0.21.8 (registry.dagger.io/engine:v0.21.8) linux/amd64";
        assert!(key.len() > 64, "fixture key should itself exceed 64 chars");
        let version = short_cache_version(key);
        assert_eq!(version.len(), 64);
        assert!(
            version.chars().all(|c| c.is_ascii_hexdigit()),
            "must be lowercase hex: {version}"
        );
        assert_eq!(
            version,
            short_cache_version(key),
            "must be deterministic across calls (and, by construction, across processes) so a \
             restore in one job run matches a save from another"
        );
        assert_ne!(
            short_cache_version("a different key"),
            version,
            "different keys should not collide for two clearly different inputs"
        );
    }

    #[test]
    fn classifies_real_observed_registry_errors_as_transient() {
        // The exact wording seen on a real CI run (mbround18/paws#5,
        // pulling rust:1-bookworm mid-transfer).
        assert!(is_transient_registry_error(
            r#"pull image "docker.io/library/rust:1-bookworm@sha256:...": failed to copy: httpReadSeeker: failed open: failed to do request: Get "https://production.cloudfront.docker.com/...": read tcp 172.17.0.2:44604->3.170.185.54:443: read: connection reset by peer"#
        ));
        assert!(is_transient_registry_error("dial tcp: i/o timeout"));
        assert!(is_transient_registry_error("429 Too Many Requests"));
        assert!(is_transient_registry_error("received 502 Bad Gateway"));
        assert!(is_transient_registry_error("TLS handshake timeout"));
    }

    #[test]
    fn does_not_classify_a_real_build_failure_as_transient() {
        assert!(!is_transient_registry_error(
            "error[E0425]: cannot find function `foo` in this scope"
        ));
        assert!(!is_transient_registry_error(
            "test result: FAILED. 1 passed; 1 failed"
        ));
        assert!(!is_transient_registry_error(
            r#"pull image "docker.io/library/definitely-not-a-real-image:latest": not found"#
        ));
    }

    // Serialized: every test below mutates process-wide env vars
    // (DAGGER_CLOUD_TOKEN/ACTIONS_CACHE_URL/ACTIONS_RUNTIME_TOKEN/
    // ACTIONS_RESULTS_URL), and `cargo test` runs test fns in this module
    // concurrently on separate threads by default — without this, one
    // test's env mutation can leak into another's assertions (matches the
    // existing pattern in paws-environment's tests).
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    const CACHE_ENV_VARS_UNDER_TEST: &[&str] = &[
        "DAGGER_CLOUD_TOKEN",
        "ACTIONS_CACHE_URL",
        "ACTIONS_RUNTIME_TOKEN",
        "ACTIONS_RESULTS_URL",
        "ACTIONS_CACHE_SERVICE_V2",
    ];

    /// SAFETY: guarded by `ENV_LOCK` above — no concurrent env access from
    /// other tests in this module while a guard is held.
    unsafe fn clear_cache_env() {
        for var in CACHE_ENV_VARS_UNDER_TEST {
            unsafe {
                std::env::remove_var(var);
            }
        }
    }

    #[tokio::test]
    async fn detect_prefers_dagger_cloud_when_both_signatures_present() {
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("DAGGER_CLOUD_TOKEN", "dagger-cloud-token-value");
            std::env::set_var("ACTIONS_CACHE_URL", "https://example.invalid/cache");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::DaggerCloud));
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_picks_github_actions_cache_v1_when_only_that_signature_present() {
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_CACHE_URL", "https://example.invalid/cache");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        match CacheBackend::detect() {
            CacheBackend::GitHubActionsCache {
                base_url,
                token,
                version,
            } => {
                assert_eq!(base_url, "https://example.invalid/cache");
                assert_eq!(token, "actions-runtime-token-value");
                assert_eq!(version, CacheApiVersion::V1);
            }
            other => panic!("expected GitHubActionsCache, got {other:?}"),
        }
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_picks_github_actions_cache_v2_when_results_url_and_flag_present() {
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_RESULTS_URL", "https://example.invalid/results");
            std::env::set_var("ACTIONS_CACHE_SERVICE_V2", "true");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        match CacheBackend::detect() {
            CacheBackend::GitHubActionsCache {
                base_url, version, ..
            } => {
                assert_eq!(base_url, "https://example.invalid/results");
                assert_eq!(version, CacheApiVersion::V2);
            }
            other => panic!("expected GitHubActionsCache, got {other:?}"),
        }
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_prefers_v1_url_over_results_url_without_the_v2_flag() {
        // Mirrors actions/toolkit's own getCacheServiceVersion: V2 requires
        // the explicit opt-in flag even when $ACTIONS_RESULTS_URL is set —
        // without it, stay on V1 (falling back to $ACTIONS_RESULTS_URL only
        // if $ACTIONS_CACHE_URL itself is absent).
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_CACHE_URL", "https://example.invalid/cache");
            std::env::set_var("ACTIONS_RESULTS_URL", "https://example.invalid/results");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        match CacheBackend::detect() {
            CacheBackend::GitHubActionsCache {
                base_url, version, ..
            } => {
                assert_eq!(base_url, "https://example.invalid/cache");
                assert_eq!(version, CacheApiVersion::V1);
            }
            other => panic!("expected GitHubActionsCache, got {other:?}"),
        }
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_falls_through_to_none_with_no_signatures_present() {
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::None));
    }

    #[tokio::test]
    async fn detect_falls_through_to_none_when_both_signature_vars_are_empty_strings() {
        // FR-007/006-paws-doesn-expose: a step exporting the vars as `""`
        // (e.g. `paws-up`'s runner-vars step in a context without real
        // cache-service access) must not be mistaken for a real signature.
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_CACHE_URL", "");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "");
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::None));
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_falls_through_to_none_when_one_signature_var_is_an_empty_string() {
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_CACHE_URL", "https://example.invalid/cache");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "");
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::None));
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_CACHE_URL", "");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::None));
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_falls_through_to_none_when_only_actions_results_url_is_set_and_no_token() {
        // Without $ACTIONS_RUNTIME_TOKEN, no signature is usable regardless
        // of which URL var is present.
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_RESULTS_URL", "https://example.invalid/results");
        }
        assert!(matches!(CacheBackend::detect(), CacheBackend::None));
        unsafe {
            clear_cache_env();
        }
    }

    #[tokio::test]
    async fn detect_uses_v1_against_results_url_when_only_that_url_and_a_token_are_set() {
        // $ACTIONS_CACHE_SERVICE_V2 absent means no V2, but $ACTIONS_RESULTS_URL
        // is still a usable V1 base URL when $ACTIONS_CACHE_URL itself isn't
        // set — same fallback `actions/toolkit`'s own getCacheServiceURL uses.
        let _guard = ENV_LOCK.lock().await;
        unsafe {
            clear_cache_env();
            std::env::set_var("ACTIONS_RESULTS_URL", "https://example.invalid/results");
            std::env::set_var("ACTIONS_RUNTIME_TOKEN", "actions-runtime-token-value");
        }
        match CacheBackend::detect() {
            CacheBackend::GitHubActionsCache {
                base_url, version, ..
            } => {
                assert_eq!(base_url, "https://example.invalid/results");
                assert_eq!(version, CacheApiVersion::V1);
            }
            other => panic!("expected GitHubActionsCache, got {other:?}"),
        }
        unsafe {
            clear_cache_env();
        }
    }

    #[test]
    fn log_line_names_the_correct_backend_for_each_outcome() {
        assert_eq!(
            CacheBackend::DaggerCloud.log_line(),
            "cache: using dagger-cloud"
        );
        assert_eq!(
            CacheBackend::GitHubActionsCache {
                base_url: "https://example.invalid".to_string(),
                token: "t".to_string(),
                version: CacheApiVersion::V1,
            }
            .log_line(),
            "cache: using github-actions"
        );
        assert_eq!(
            CacheBackend::None.log_line(),
            "cache: no backend detected (full rebuild)"
        );
    }

    #[test]
    fn dagger_cloud_token_reaches_the_subprocess_via_inherited_environment() {
        // research.md R6: `DaggerCloud` needs no plumbing beyond detection
        // because `std::process::Command` inherits the full parent
        // environment by default — this only holds as long as nothing in
        // this crate calls `.env_clear()`/`.env_remove()` on the `dagger`
        // command it builds. Characterization test against this file's own
        // source, mirroring how SC-004's lint script mechanically enforces
        // a similar subprocess-hygiene invariant.
        // Only the production code above the test module matters here —
        // slicing it off avoids this assertion's own string literals
        // (which necessarily mention the patterns being checked for)
        // producing a false positive against themselves.
        let source = include_str!("lib.rs");
        let production_code = source
            .split_once("#[cfg(test)]")
            .map_or(source, |(before, _)| before);
        assert!(
            !production_code.contains(".env_clear()"),
            "a .env_clear() call would silently break DAGGER_CLOUD_TOKEN propagation"
        );
        assert!(
            !production_code.contains(".env_remove(\"DAGGER_CLOUD_TOKEN\")"),
            "an explicit .env_remove of DAGGER_CLOUD_TOKEN would break research.md R6's guarantee"
        );
    }

    #[tokio::test]
    async fn an_invalid_dagger_cloud_token_never_fails_restore_or_save() {
        // Edge Cases (spec.md): a broken cache backend must never be worse
        // than no cache backend. `DaggerCloud`'s restore/save are no-ops in
        // this crate (Design Decision 4 — near-zero code, the `dagger` CLI
        // itself owns cloud auth success/failure at pipeline-run time, and
        // Dagger Cloud is documented as additive tracing/caching, not a
        // hard pipeline dependency) — so an invalid token can't hard-fail
        // either function, by construction.
        let backend = CacheBackend::DaggerCloud;
        let restored = restore_cache_backend_for_test(&backend).await;
        assert!(matches!(restored, CacheBackend::DaggerCloud));
        save_cache_backend(&backend).await; // must not panic
    }

    /// Test-only helper mirroring `restore_cache_backend`'s body without
    /// re-detecting from the environment, so this test can exercise a
    /// specific `CacheBackend` value directly.
    async fn restore_cache_backend_for_test(backend: &CacheBackend) -> CacheBackend {
        if let CacheBackend::GitHubActionsCache {
            base_url,
            token,
            version,
        } = backend
        {
            let client = CacheTransport::new(base_url, token.clone(), *version);
            let _ = restore_github_actions_cache(&client).await;
        }
        backend.clone()
    }

    #[test]
    fn each_run_saves_under_its_own_key_below_one_shared_prefix() {
        let first = engine_cache_key_parts("dagger v0.21.9 linux/amd64", "1001-1");
        let second = engine_cache_key_parts("dagger v0.21.9 linux/amd64", "1002-1");

        assert_eq!(
            first.prefix, second.prefix,
            "runs on one dagger version must restore from the same prefix"
        );
        assert_ne!(
            first.save, second.save,
            "a fixed save key is what froze the cache at the first run's state"
        );
        assert!(first.save.starts_with(&first.prefix), "{}", first.save);
        assert_eq!(
            first.version(),
            second.version(),
            "a prefix match only returns entries whose version matches the request's, so \
             every run must send the version of the shared prefix"
        );
    }

    #[test]
    fn a_new_dagger_version_gets_its_own_prefix() {
        let old = engine_cache_key_parts("dagger v0.21.9 linux/amd64", "1001-1");
        let new = engine_cache_key_parts("dagger v0.22.0 linux/amd64", "1001-1");
        assert_ne!(old.prefix, new.prefix);
        assert_ne!(
            old.version(),
            new.version(),
            "state from another engine version must not be restorable into this one"
        );
    }

    #[tokio::test]
    async fn run_marker_follows_the_run_and_its_attempt() {
        let _guard = ENV_LOCK.lock().await;
        let saved = (
            std::env::var_os("GITHUB_RUN_ID"),
            std::env::var_os("GITHUB_RUN_ATTEMPT"),
        );
        unsafe {
            std::env::set_var("GITHUB_RUN_ID", "424242");
            std::env::set_var("GITHUB_RUN_ATTEMPT", "3");
        }
        let marker = run_marker();
        unsafe {
            std::env::remove_var("GITHUB_RUN_ATTEMPT");
        }
        let without_attempt = run_marker();
        unsafe {
            match saved.0 {
                Some(value) => std::env::set_var("GITHUB_RUN_ID", value),
                None => std::env::remove_var("GITHUB_RUN_ID"),
            }
            match saved.1 {
                Some(value) => std::env::set_var("GITHUB_RUN_ATTEMPT", value),
                None => std::env::remove_var("GITHUB_RUN_ATTEMPT"),
            }
        }
        // A re-run is a new attempt of the same run: it must not collide
        // with the entry the first attempt already wrote.
        assert_eq!(marker, "424242-3");
        assert_eq!(without_attempt, "424242-1");
    }

    #[test]
    fn claim_restore_is_granted_once_per_marker() {
        let marker = std::env::temp_dir().join(format!(
            "paws-dagger-restore-marker-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        assert!(
            claim_restore(&marker),
            "the first call in a job should restore"
        );
        assert!(
            !claim_restore(&marker),
            "a later call must not restore over the engine the first one left running"
        );
        std::fs::remove_file(&marker).unwrap();
    }

    #[tokio::test]
    async fn restore_marker_lives_in_runner_temp_when_set() {
        let _guard = ENV_LOCK.lock().await;
        let saved = std::env::var_os("RUNNER_TEMP");
        unsafe {
            std::env::set_var("RUNNER_TEMP", "/tmp/paws-runner-temp-fixture");
        }
        let path = restore_marker_path();
        unsafe {
            match saved {
                Some(value) => std::env::set_var("RUNNER_TEMP", value),
                None => std::env::remove_var("RUNNER_TEMP"),
            }
        }
        assert_eq!(
            path,
            std::path::Path::new("/tmp/paws-runner-temp-fixture/paws-dagger-cache-restored")
        );
    }

    #[tokio::test]
    async fn reserve_claims_the_key_and_yields_when_another_job_has_it() {
        // A local stand-in for the v1 cache API: the first reservation is
        // granted, the second is refused because a concurrent job holds the
        // key. Reserving is what happens *before* the multi-GB archive is
        // built, so the refusal has to come back as a clean `None`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind fixture listener");
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let granted = r#"{"cacheId":42}"#;
            let conflict =
                r#"{"code":"already_exists","msg":"cache entry with the same key exists"}"#;
            let responses = [
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{granted}",
                    granted.len()
                ),
                format!(
                    "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{conflict}",
                    conflict.len()
                ),
            ];
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let transport = CacheTransport::V1(ActionsCacheClient::new(
            &format!("http://{addr}"),
            "fixture-token".to_string(),
        ));
        let key = engine_cache_key_parts("v0.0.0-fixture", "run-1");
        assert!(
            transport
                .reserve(&key)
                .await
                .expect("first reserve")
                .is_some(),
            "the first job of a run must get the key"
        );
        assert!(
            transport
                .reserve(&key)
                .await
                .expect("a taken key is not an error")
                .is_none(),
            "a second job must be told the key is taken, not fail the build"
        );
        server.await.unwrap();
    }

    #[test]
    fn save_policy_defaults_to_pushes_only() {
        // A pull-request run restores and builds, but does not pay to pack and
        // upload several GB that the next PR run will not even match.
        assert!(!CacheSavePolicy::OnPush.allows("pull_request"));
        assert!(CacheSavePolicy::OnPush.allows("push"));
        assert!(CacheSavePolicy::OnPush.allows("workflow_dispatch"));
        // Off a CI provider there is no event name; saving locally is fine.
        assert!(CacheSavePolicy::OnPush.allows(""));
    }

    #[test]
    fn save_policy_overrides_ignore_the_event() {
        assert!(CacheSavePolicy::Always.allows("pull_request"));
        assert!(!CacheSavePolicy::Never.allows("push"));
        assert!(
            CacheSavePolicy::Never
                .skip_reason("push")
                .contains("PAWS_CACHE_SAVE=never")
        );
        assert!(
            CacheSavePolicy::OnPush
                .skip_reason("pull_request")
                .contains("PAWS_CACHE_SAVE=always"),
            "the skip message has to say how to override it"
        );
    }

    #[tokio::test]
    async fn save_policy_reads_its_env_var() {
        let _guard = ENV_LOCK.lock().await;
        let saved = std::env::var_os("PAWS_CACHE_SAVE");
        for (value, expected) in [
            ("always", CacheSavePolicy::Always),
            ("1", CacheSavePolicy::Always),
            ("never", CacheSavePolicy::Never),
            ("0", CacheSavePolicy::Never),
            ("auto", CacheSavePolicy::OnPush),
            ("", CacheSavePolicy::OnPush),
        ] {
            unsafe {
                std::env::set_var("PAWS_CACHE_SAVE", value);
            }
            assert_eq!(CacheSavePolicy::detect(), expected, "for {value:?}");
        }
        unsafe {
            match saved {
                Some(value) => std::env::set_var("PAWS_CACHE_SAVE", value),
                None => std::env::remove_var("PAWS_CACHE_SAVE"),
            }
        }
    }

    #[tokio::test]
    async fn actions_cache_client_find_entry_sends_the_correct_request() {
        // T013: fixture test — a minimal local HTTP server standing in for
        // the real Actions Cache Service v1 REST API, asserting
        // `find_entry` builds the correct URL, auth header, and API-version
        // header, and correctly parses a hit response.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind fixture listener");
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();

            let body = br#"{"archiveLocation":"https://example.invalid/archive.tar.gz"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            request
        });

        let client =
            ActionsCacheClient::new(&format!("http://{addr}"), "fixture-token".to_string());
        let location = client
            .find_entry(&["fixture-key", "fixture-"], "fixture-version")
            .await
            .expect("find_entry against the fixture should succeed");
        assert_eq!(
            location.as_deref(),
            Some("https://example.invalid/archive.tar.gz")
        );

        let request = server.await.unwrap();
        // Every key in one comma-separated `keys` list, exact first and the
        // prefix after it, which is how the API itself takes restore keys.
        assert!(request.starts_with(
            "GET /_apis/artifactcache/cache?keys=fixture-key,fixture-&version=fixture-version"
        ));
        assert!(
            request.contains("authorization: bearer fixture-token")
                || request
                    .to_lowercase()
                    .contains("authorization: bearer fixture-token")
        );
        assert!(
            request
                .to_lowercase()
                .contains(&format!("api-version={CACHE_API_VERSION}"))
        );
    }

    #[tokio::test]
    async fn ensure_available_reports_missing_binary_actionably() {
        // Don't assume `dagger` is absent in every environment this test
        // runs in — only assert the error shape when it actually is absent.
        if let Err(err) = ensure_available().await {
            assert!(
                err.to_string().contains("dagger` CLI not found on PATH")
                    || err.to_string().contains("dagger version"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn failed_step_output_picks_the_failed_exec_lines_out_of_a_plain_log() {
        let log = "\
17  : Container.withWorkdir DONE [0.0s]
18  : withExec sh -c 'pnpm test'
18  : Container.withExec ERROR [0.1s]
19  : Container.stdout ERROR [0.1s]
19  : ! exit code: 3
18  : Container.withExec ERROR [0.1s]
18  : [0.1s] | FAIL src/a.test.ts > renders
18  : [0.1s] | expected 1 to be 2
17  : [0.0s] | not from the failed step
Error: exit code: 3 [traceparent:995ce601c5ede91580cb3f1d1060ef16-13a2553b6e3f2db8]
";
        assert_eq!(
            failed_step_output(log).unwrap(),
            "FAIL src/a.test.ts > renders\nexpected 1 to be 2"
        );
        assert_eq!(dagger_error_line(log), Some("exit code: 3"));
        assert_eq!(
            failed_step_output("5 : Container.from ERROR [1s]\nError: pull failed"),
            None,
            "a failure outside with-exec reports the whole log"
        );
        let many: String = (0..300)
            .map(|i| format!("1 : [0.1s] | line {i}\n"))
            .chain(std::iter::once(
                "1 : Container.withExec ERROR [0.1s]\n".to_string(),
            ))
            .collect();
        let picked = failed_step_output(&many).unwrap();
        assert!(picked.starts_with("… 100 earlier line(s) omitted\nline 100\n"));
        assert!(picked.ends_with("line 299"));
    }

    #[test]
    fn disk_pressure_warning_fires_only_below_the_gc_floor() {
        let full = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/mapper/data-root 3835242120 3068454864 571892820 85% /\n";
        let warning = disk_pressure_warning_from_df(full).unwrap();
        assert!(
            warning
                .starts_with("cache: the Dagger engine's disk has 14% free (545 GiB of 3657 GiB)")
        );
        assert!(warning.contains("minFreeSpace"));

        let roomy = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000000 500000 500000 50% /\n";
        assert_eq!(disk_pressure_warning_from_df(roomy), None);
        assert_eq!(disk_pressure_warning_from_df("garbage"), None);
        assert_eq!(disk_pressure_warning_from_df(""), None);
    }

    #[test]
    fn strip_ansi_removes_colour_codes_so_step_markers_match() {
        let coloured = "28  : \u{1b}[1mContainer.withExec\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m [0.6s]\n28  : [0.6s] | \u{1b}[32mok\u{1b}[0m\n";
        assert_eq!(
            strip_ansi(coloured),
            "28  : Container.withExec ERROR [0.6s]\n28  : [0.6s] | ok\n"
        );
        assert_eq!(failed_step_output(&strip_ansi(coloured)).unwrap(), "ok");
    }

    #[tokio::test]
    async fn core_runs_a_moduleless_pipeline() {
        if ensure_available().await.is_err() {
            return; // no `dagger` on PATH in this environment; nothing to verify
        }
        let output = core(&[
            "container".into(),
            "from".into(),
            "--address=alpine:3.20".into(),
            "with-exec".into(),
            "--args=echo,hello".into(),
            "stdout".into(),
        ])
        .await
        .unwrap();
        assert_eq!(output.trim(), "hello");
    }

    #[tokio::test]
    async fn core_streaming_succeeds_on_a_real_pipeline_and_fails_on_a_bad_one() {
        if ensure_available().await.is_err() {
            return; // no `dagger` on PATH in this environment; nothing to verify
        }
        core_streaming(&[
            "container".into(),
            "from".into(),
            "--address=alpine:3.20".into(),
            "with-exec".into(),
            "--args=echo,hello".into(),
            "stdout".into(),
        ])
        .await
        .unwrap();

        let err = core_streaming(&[
            "container".into(),
            "from".into(),
            "--address=alpine:3.20".into(),
            "with-exec".into(),
            "--args=false".into(),
            "stdout".into(),
        ])
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("failed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn dagger_call_builds_expected_args() {
        let invocation = DaggerCall {
            module: "./crates/paws-semver".into(),
            function: "compute".into(),
            args: vec!["--branch".into(), "main".into()],
        };
        assert_eq!(invocation.module, "./crates/paws-semver");
        assert_eq!(invocation.args, vec!["--branch", "main"]);
    }

    const LINUX_AMD64: &str = "dagger_v0.21.12_linux_amd64.tar.gz";

    // The real v0.21.12 checksums.txt, trimmed: sha256sum's two-space format.
    const CHECKSUMS: &str = "\
bfe036218d3ce8d19b3d46e2c8124e3dd6fc7a7b6c7c1c991c2e249f5bbdee16  dagger_v0.21.12_darwin_amd64.tar.gz
1c8a2949b461c488506e5e668d6e3a0ff3b90ad588fb151f9a8fe77845bc9d7f  dagger_v0.21.12_linux_amd64.tar.gz
922a6644d91f1e0db6d86bd3ffd6d4ffe9624c1b776d780198dbd5f4fcb2cf9f  dagger_v0.21.12_linux_arm64.tar.gz
990ef9cd7050ae1a911f5dc7d4a2a6e511dd665f63935b4d0c2678ba539513c8  dagger_v0.21.12_windows_amd64.zip
";

    #[test]
    fn dagger_version_defaults_and_normalizes_pins() {
        assert_eq!(dagger_version(None), DEFAULT_DAGGER_VERSION);
        assert_eq!(dagger_version(Some("  ")), DEFAULT_DAGGER_VERSION);
        assert_eq!(dagger_version(Some("0.18.10")), "v0.18.10");
        assert_eq!(dagger_version(Some(" v0.18.10 ")), "v0.18.10");
        assert!(DEFAULT_DAGGER_VERSION.starts_with('v'));
    }

    #[test]
    fn dagger_asset_name_maps_rust_platforms_to_dagger_names() {
        let name = |os, arch| dagger_asset_name("v0.21.12", os, arch).unwrap();
        assert_eq!(name("linux", "x86_64"), LINUX_AMD64);
        assert_eq!(
            name("linux", "aarch64"),
            "dagger_v0.21.12_linux_arm64.tar.gz"
        );
        assert_eq!(name("linux", "arm"), "dagger_v0.21.12_linux_armv7.tar.gz");
        assert_eq!(
            name("macos", "aarch64"),
            "dagger_v0.21.12_darwin_arm64.tar.gz"
        );
        assert!(dagger_asset_name("v0.21.12", "windows", "x86_64").is_err());
        assert!(dagger_asset_name("v0.21.12", "macos", "arm").is_err());
        assert!(dagger_asset_name("v0.21.12", "linux", "riscv64").is_err());
    }

    #[test]
    fn expected_sha256_selects_the_exact_asset() {
        assert_eq!(
            expected_sha256(CHECKSUMS, LINUX_AMD64).unwrap(),
            "1c8a2949b461c488506e5e668d6e3a0ff3b90ad588fb151f9a8fe77845bc9d7f"
        );
        // sha256sum's `*` binary-mode marker and uppercase hex are accepted.
        let starred = format!("{}  *{LINUX_AMD64}\n", "AB".repeat(32));
        assert_eq!(
            expected_sha256(&starred, LINUX_AMD64).unwrap(),
            "ab".repeat(32)
        );
    }

    #[test]
    fn expected_sha256_fails_closed() {
        // Missing entry, including a name that only shares a prefix.
        assert!(expected_sha256(CHECKSUMS, "dagger_v0.21.12_linux_armv7.tar.gz").is_err());
        assert!(expected_sha256(CHECKSUMS, "dagger_v0.21.12_linux_amd64.tar").is_err());
        assert!(expected_sha256("", LINUX_AMD64).is_err());
        // Malformed digest.
        let short = format!("abc123  {LINUX_AMD64}\n");
        assert!(expected_sha256(&short, LINUX_AMD64).is_err());
        // Two entries that disagree.
        let conflicting = format!(
            "{}  {LINUX_AMD64}\n{}  {LINUX_AMD64}\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert!(expected_sha256(&conflicting, LINUX_AMD64).is_err());
    }

    /// A unique, empty scratch directory under the system temp dir.
    fn scratch_dir(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "paws-dagger-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A release-shaped tarball (`LICENSE` + `dagger`) built with `tar`.
    fn fixture_archive() -> Vec<u8> {
        let src = scratch_dir("fixture");
        std::fs::write(src.join("dagger"), b"#!/bin/sh\necho fixture\n").unwrap();
        std::fs::write(src.join("LICENSE"), b"fixture").unwrap();
        let archive = src.join("fixture.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .args(["LICENSE", "dagger"])
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&archive).unwrap();
        std::fs::remove_dir_all(&src).unwrap();
        bytes
    }

    #[tokio::test]
    async fn install_verified_archive_installs_on_a_matching_checksum() {
        let archive = fixture_archive();
        let checksums = format!("{}  {LINUX_AMD64}\n", sha256_hex(&archive));
        let dir = scratch_dir("install-ok");

        let installed = install_verified_archive(&archive, &checksums, LINUX_AMD64, &dir)
            .await
            .unwrap();

        assert_eq!(installed, dir.join("dagger"));
        assert_eq!(
            std::fs::read(&installed).unwrap(),
            b"#!/bin/sh\necho fixture\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        // Only the binary is left behind: no staging dir, no LICENSE.
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn install_verified_archive_refuses_a_mismatch_and_keeps_the_old_binary() {
        let archive = fixture_archive();
        let tampered = format!("{}  {LINUX_AMD64}\n", "0".repeat(64));
        let dir = scratch_dir("install-mismatch");
        std::fs::write(dir.join("dagger"), b"previous").unwrap();

        let err = install_verified_archive(&archive, &tampered, LINUX_AMD64, &dir)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
        assert_eq!(std::fs::read(dir.join("dagger")).unwrap(), b"previous");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn install_verified_archive_refuses_a_missing_entry() {
        let archive = fixture_archive();
        let dir = scratch_dir("install-missing");

        let err = install_verified_archive(
            &archive,
            CHECKSUMS,
            "dagger_v9.9.9_linux_amd64.tar.gz",
            &dir,
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("no entry"), "{err}");
        assert!(!dir.join("dagger").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
