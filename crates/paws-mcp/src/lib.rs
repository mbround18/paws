//! MCP server exposing every `paws` CLI subcommand as an MCP tool — calling
//! `paws-cli-core`'s `run_*` functions directly, never shelling out to the
//! `paws` binary itself.

pub mod confine;

use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};

use paws_cli_core::{
    AssignArgs, AuditArgs, CacheArgs, CiArgs, DockerArgs, DocsArgs, GithubAppLoginArgs, HelmArgs,
    InitArgs, ProvisionArgs, ReleaseArgs, RunArgs, SemverArgs, WorkflowGenerateArgs,
};

/// Runs `f`, capturing anything it prints to stdout/stderr instead of
/// letting it reach the real process stdout — under stdio transport, process
/// stdout *is* the JSON-RPC channel, so a stray `println!` from a `run_*`
/// function would corrupt framing.
///
/// `gag::BufferRedirect` redirects at the OS file-descriptor level, which is
/// process-wide, and rmcp serves `tools/call` requests concurrently. A
/// process-wide lock serializes every capture, so one call's output can never
/// land in another call's result, or on the raw fd 1 a second redirect would
/// have failed to take over.
async fn capture_output<F, Fut>(f: F) -> (anyhow::Result<()>, String)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    use std::io::Read;

    static CAPTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _serialized = CAPTURE.lock().await;

    let stdout_gag = gag::BufferRedirect::stdout().ok();
    let stderr_gag = gag::BufferRedirect::stderr().ok();

    let result = f().await;

    let mut captured = String::new();
    if let Some(mut gag) = stdout_gag {
        let _ = gag.read_to_string(&mut captured);
    }
    if let Some(mut gag) = stderr_gag {
        let mut stderr_captured = String::new();
        let _ = gag.read_to_string(&mut stderr_captured);
        if !stderr_captured.is_empty() {
            captured.push_str(&stderr_captured);
        }
    }

    (result, captured)
}

fn tool_result(outcome: anyhow::Result<()>, captured: String) -> Result<String, McpError> {
    match outcome {
        Ok(()) => Ok(if captured.is_empty() {
            "ok (no output)".to_string()
        } else {
            captured
        }),
        Err(err) => Err(McpError::internal_error(
            format!("{err:#}\n\n{captured}"),
            None,
        )),
    }
}

/// Over MCP, `--env` takes `NAME=value` literals only. A bare `NAME` would
/// copy the host's value into the container, where any step can print it in
/// a form (base64, reversed) Dagger's exact-value scrubbing won't catch, so a
/// prompt-injected caller could read `GH_APP_PRIVATE_KEY` or any other host
/// secret. The CLI keeps the passthrough: its user already has the host env.
fn refuse_host_env(env: &[String]) -> Result<(), McpError> {
    env.iter()
        .find(|entry| !entry.contains('='))
        .map_or(Ok(()), |name| {
            Err(McpError::invalid_params(
                format!(
                    "--env {name:?}: over MCP, --env takes NAME=value literals only; a bare \
                     NAME (passing the host's value through) is refused so host secrets can't \
                     reach the container. Use the `paws` CLI for host passthrough."
                ),
                None,
            ))
        })
}

/// Over MCP, `--build-secret` is refused outright: every one copies a host
/// variable into a build the caller's Dockerfile controls, the same leak
/// [`refuse_host_env`] closes for `--env`.
fn refuse_build_secrets(secrets: &[String]) -> Result<(), McpError> {
    secrets.first().map_or(Ok(()), |entry| {
        Err(McpError::invalid_params(
            format!(
                "--build-secret {entry:?}: refused over MCP, since it passes a host variable \
                 into the build. Use the `paws` CLI for build secrets."
            ),
            None,
        ))
    })
}

#[derive(Debug, Clone)]
pub struct PawsMcpServer {
    tool_router: ToolRouter<Self>,
    /// The canonical directory the server started in: every host path a
    /// caller names must stay inside it (see [`confine`]). An error if it
    /// could not be determined or is too broad to confine anything (see
    /// [`confine::server_root`]), in which case path-taking calls are
    /// refused with that message.
    root: Result<std::path::PathBuf, String>,
}

impl PawsMcpServer {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
            root: confine::server_root(
                std::env::current_dir(),
                std::env::var_os("HOME").map(std::path::PathBuf::from),
            ),
        }
    }

    /// Refuses the call unless the server has a usable root and every
    /// `(flag, host path)` pair stays inside it. The root is checked even
    /// when no path is given, since an omitted `--source`/`--context`
    /// defaults to the root itself.
    fn confine<'a>(
        &self,
        paths: impl IntoIterator<Item = (&'static str, Option<&'a str>)>,
    ) -> Result<(), McpError> {
        let root = self
            .root
            .as_deref()
            .map_err(|e| McpError::invalid_params(e.clone(), None))?;
        for (flag, path) in paths {
            let Some(path) = path else { continue };
            confine::ensure_within(root, path).map_err(|e| {
                McpError::invalid_params(
                    format!(
                        "{flag} {e}; over MCP, host paths must stay inside the directory \
                         the server was started in"
                    ),
                    None,
                )
            })?;
        }
        Ok(())
    }
}

impl Default for PawsMcpServer {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_router]
impl PawsMcpServer {
    #[tool(
        description = "Build and test a language target (node, rust, python, ansible, go, java, kotlin, ruby, php, dotnet, elixir, tauri, tauri-android, flatpak, esp32)."
    )]
    async fn ci(&self, Parameters(args): Parameters<CiArgs>) -> Result<String, McpError> {
        self.confine([
            ("--source", args.source.as_deref()),
            (
                "--export",
                args.export.as_deref().and_then(confine::export_destination),
            ),
        ])?;
        refuse_host_env(&args.env)?;
        let (outcome, captured) = capture_output(|| paws_cli_core::run_ci(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Build and gate a container image (build/tag/push across registries).")]
    async fn docker(&self, Parameters(args): Parameters<DockerArgs>) -> Result<String, McpError> {
        // Both are relative to the repo root, which `run_docker` takes to be
        // the current directory, i.e. the server's root.
        self.confine([
            ("--context", args.context.as_deref()),
            ("--dockerfile", args.dockerfile.as_deref()),
        ])?;
        refuse_build_secrets(&args.build_secrets)?;
        let (outcome, captured) = capture_output(|| paws_cli_core::run_docker(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Compute the next semantic version from PR labels or an explicit increment."
    )]
    async fn semver(&self, Parameters(args): Parameters<SemverArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_semver(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Install the `dagger` CLI (most other tools need it on PATH).")]
    async fn init(&self, Parameters(args): Parameters<InitArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_init(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Run the audit/compliance scanner suite.")]
    async fn audit(&self, Parameters(args): Parameters<AuditArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_audit(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Reports which Dagger build-cache backend (dagger-cloud, github-actions, or none) paws ci/paws docker would select right now, and why."
    )]
    async fn cache(&self, Parameters(args): Parameters<CacheArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_cache(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Run arbitrary commands in a container (an image or a toolchain's image, optional apt packages, the repo filtered by .gitignore), the same way locally and in CI."
    )]
    async fn run(&self, Parameters(args): Parameters<RunArgs>) -> Result<String, McpError> {
        self.confine([
            ("--source", args.source.as_deref()),
            (
                "--export",
                args.export.as_deref().and_then(confine::export_destination),
            ),
        ])?;
        refuse_host_env(&args.env)?;
        let (outcome, captured) = capture_output(|| paws_cli_core::run_run(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Assign a GitHub issue or pull request to its CODEOWNERS (PRs by changed files, issues by the catch-all rule)."
    )]
    async fn assign(&self, Parameters(args): Parameters<AssignArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_assign(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Publish generated docs (e.g. rustdoc) to GitHub Pages.")]
    async fn docs(&self, Parameters(args): Parameters<DocsArgs>) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_docs(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Provision toolchains concurrently (rust, node, python, ...).")]
    async fn provision(
        &self,
        Parameters(args): Parameters<ProvisionArgs>,
    ) -> Result<String, McpError> {
        let (outcome, captured) = capture_output(|| paws_cli_core::run_provision(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(description = "Lint (and optionally package/publish) Helm chart(s).")]
    async fn helm(&self, Parameters(args): Parameters<HelmArgs>) -> Result<String, McpError> {
        self.confine([
            ("--source", Some(args.source.as_str())),
            ("--output", Some(args.output.as_str())),
        ])?;
        let (outcome, captured) = capture_output(|| paws_cli_core::run_helm(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Cross-target build, package, and publish a release binary to GitHub Releases."
    )]
    async fn release(&self, Parameters(args): Parameters<ReleaseArgs>) -> Result<String, McpError> {
        self.confine([("--source", Some(args.source.as_str()))])?;
        let (outcome, captured) = capture_output(|| paws_cli_core::run_release(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Detect this repo's ecosystem(s) and generate a starter GitHub Actions workflow wiring in paws-up plus the matching paws subcommands."
    )]
    async fn workflow(
        &self,
        Parameters(args): Parameters<WorkflowGenerateArgs>,
    ) -> Result<String, McpError> {
        self.confine([("--output", Some(args.output.as_str()))])?;
        let (outcome, captured) =
            capture_output(|| paws_cli_core::run_workflow_generate(args)).await;
        tool_result(outcome, captured)
    }

    #[tool(
        description = "Credential check: confirms a GitHub App installation access token can be minted for owner/repo (needs client_id/private_key or the GH_APP_CLIENT_ID/GH_APP_PRIVATE_KEY env vars). The token itself is never returned over MCP; every paws --publish/--push path already mints and uses one automatically when those env vars are set. Use the `paws auth github-app` CLI to get the raw token."
    )]
    async fn auth_github_app(
        &self,
        Parameters(args): Parameters<GithubAppLoginArgs>,
    ) -> Result<String, McpError> {
        // Mints directly rather than through `run_auth_github_app`, which
        // prints the token: the token never reaches stdout, so it can't
        // leak into a capture or onto the JSON-RPC stream. It is dropped
        // here unread.
        let check = async {
            let login = paws_cli_core::resolve_github_app_login(args).await?;
            paws_environment::mint_github_app_installation_token_with(
                &login.creds,
                &login.owner,
                &login.repo,
                &login.permissions,
            )
            .await?;
            anyhow::Ok(format!("{}/{}", login.owner, login.repo))
        };
        match check.await {
            Ok(repository) => Ok(format!(
                "auth: a GitHub App installation token can be minted for {repository} \
                 (credential check only; the token is not returned over MCP)"
            )),
            Err(err) => Err(McpError::internal_error(format!("{err:#}"), None)),
        }
    }

    /// Pure metadata lookup (no subprocess/dagger output to capture), so
    /// this skips the `capture_output` wrapper every other tool here uses.
    #[tool(
        description = "List GitHub Actions this project ships (e.g. paws-up) with their inputs/outputs, for wiring into a consumer repo's CI."
    )]
    async fn actions(&self) -> Result<String, McpError> {
        let actions = paws_cli_core::action_metadata::discover_actions()
            .map_err(|e| McpError::internal_error(format!("{e:#}"), None))?;
        serde_json::to_string_pretty(&actions).map_err(|e| {
            McpError::internal_error(format!("failed to serialize action metadata: {e}"), None)
        })
    }
}

// The lint fires inside `rmcp`'s `#[tool_handler]` expansion, not on code
// written here — the generated `ServerHandler` methods are `async` because
// the trait requires it, and some have nothing to await.
#[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for PawsMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "paws: run-anywhere CI/CD pipelines, backed by Dagger. Every tool here mirrors a \
             `paws` CLI subcommand exactly and calls the same Rust code directly — not a CLI \
             subprocess proxy.",
        )
    }
}

/// Runs the MCP server over stdio until the client disconnects.
pub async fn serve() -> anyhow::Result<()> {
    let server = PawsMcpServer::new();
    let running = server.serve(rmcp::transport::io::stdio()).await?;
    running.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes straight to the real fd 1 or 2. `print!`/`eprint!` would not
    /// do: `cargo test` intercepts those macros before they reach the OS
    /// file descriptor `gag` redirects. A direct `write_all` on the
    /// `io::stdout()`/`io::stderr()` handle is not intercepted, and unlike
    /// reopening `/dev/fd/1` it shares the descriptor's file offset, so
    /// libtest's own progress output (written to the same redirected fd from
    /// other threads) appends after it instead of overwriting it at offset 0.
    /// It stands in for a subprocess (e.g. `dagger`) writing to its
    /// inherited fd.
    fn write_directly_to_fd(fd: u8, text: &str) {
        use std::io::Write;
        let result = if fd == 1 {
            let mut out = std::io::stdout().lock();
            out.write_all(text.as_bytes()).and_then(|()| out.flush())
        } else {
            let mut err = std::io::stderr().lock();
            err.write_all(text.as_bytes()).and_then(|()| err.flush())
        };
        result.expect("write to fd succeeds");
    }

    /// Covers both the success and mid-failure capture scenarios in one
    /// test function, deliberately — not two separate `#[tokio::test]`s.
    /// `gag::BufferRedirect` refuses to redirect the same fd twice at once
    /// (`Gag::stdout()` returns `Err(AlreadyExists)` if one is already
    /// active — see the `gag` crate's own docs), and `capture_output` swallows
    /// that error via `.ok()`, silently capturing nothing instead of
    /// failing loudly. Two separate test functions raced over exactly that
    /// process-wide state on GitHub's runners (flaky ~1 in 10 CI runs)
    /// despite an async mutex meant to serialize them — cross-thread/
    /// cross-runtime serialization of a hand-rolled lock around a crate
    /// with global state is exactly the kind of thing that's easy to get
    /// subtly wrong. Keeping both scenarios in one test function removes
    /// the possibility of overlap entirely: only one thread in this binary
    /// ever calls into `gag`.
    #[tokio::test]
    async fn capture_output_collects_output_on_success_and_before_a_failure() {
        let (outcome, captured) = capture_output(|| async {
            write_directly_to_fd(1, "building thing\n");
            write_directly_to_fd(2, "warning: thing is old\n");
            Ok(())
        })
        .await;

        assert!(outcome.is_ok());
        assert!(captured.contains("building thing"));
        assert!(captured.contains("warning: thing is old"));

        let (outcome, captured) = capture_output(|| async {
            write_directly_to_fd(1, "partial progress\n");
            anyhow::bail!("boom")
        })
        .await;

        assert!(outcome.is_err());
        assert!(captured.contains("partial progress"));
    }

    #[test]
    fn refuse_host_env_allows_literals_and_refuses_bare_names() {
        assert!(refuse_host_env(&[]).is_ok());
        assert!(refuse_host_env(&["CARGO_BUILD_JOBS=4".into(), "EMPTY=".into()]).is_ok());

        let err = refuse_host_env(&["A=1".into(), "GH_APP_PRIVATE_KEY".into()]).unwrap_err();
        let message = err.message.to_string();
        assert!(message.contains("GH_APP_PRIVATE_KEY"), "{message}");
        assert!(message.contains("NAME=value literals only"), "{message}");
    }

    #[test]
    fn refuse_build_secrets_refuses_any_entry() {
        assert!(refuse_build_secrets(&[]).is_ok());
        let err = refuse_build_secrets(&["probe=env:GH_APP_PRIVATE_KEY".into()]).unwrap_err();
        assert!(err.message.contains("refused over MCP"), "{}", err.message);
    }

    #[test]
    fn confine_refuses_every_call_when_the_root_is_too_broad() {
        let server = PawsMcpServer {
            tool_router: PawsMcpServer::tool_router(),
            root: confine::server_root(Ok(std::path::PathBuf::from("/")), None),
        };
        // Even with no path given: an omitted --source defaults to the root.
        let err = server.confine([("--source", None)]).unwrap_err();
        assert!(
            err.message.contains("from a project directory"),
            "{}",
            err.message
        );
    }

    #[test]
    fn tool_result_maps_ok_with_output_to_the_captured_text() {
        let result = tool_result(Ok(()), "some output\n".to_string());
        assert_eq!(result.unwrap(), "some output\n");
    }

    #[test]
    fn tool_result_maps_ok_with_no_output_to_a_placeholder() {
        let result = tool_result(Ok(()), String::new());
        assert_eq!(result.unwrap(), "ok (no output)");
    }

    #[test]
    fn tool_result_maps_err_to_an_mcp_error_containing_the_message_and_captured_output() {
        let err = tool_result(
            Err(anyhow::anyhow!("--toolchains is required")),
            "some progress before it failed\n".to_string(),
        )
        .unwrap_err();

        let message = err.message.to_string();
        assert!(message.contains("--toolchains is required"));
        assert!(message.contains("some progress before it failed"));
    }
}
