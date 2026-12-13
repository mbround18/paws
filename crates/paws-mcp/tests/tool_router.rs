//! End-to-end MCP protocol tests for `PawsMcpServer`: drives it over a real
//! in-process transport (`tokio::io::duplex`, the same pattern `rmcp`'s own
//! test suite uses) with a real `ServiceExt::serve` client on the other end,
//! rather than calling generated tool methods directly — this exercises the
//! actual `tools/list`/`tools/call` wire protocol, not just the Rust
//! function underneath it.

use rmcp::{ServiceExt, model::CallToolRequestParams};

use paws_mcp::publish::{PublishMode, PublishPolicy};

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

async fn connect() -> (Client, tokio::task::JoinHandle<anyhow::Result<()>>) {
    connect_with(PublishPolicy::unset()).await
}

async fn connect_with(
    policy: PublishPolicy,
) -> (Client, tokio::task::JoinHandle<anyhow::Result<()>>) {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server_task = tokio::spawn(async move {
        let server = paws_mcp::PawsMcpServer::new()
            .with_publish_policy(policy)
            .serve(server_transport)
            .await?;
        server.waiting().await?;
        anyhow::Ok(())
    });
    let client = ().serve(client_transport).await.expect("client connects");
    (client, server_task)
}

#[tokio::test]
async fn tools_list_exposes_every_paws_subcommand() {
    let (client, _server_task) = connect().await;

    let tools = client
        .list_tools(None)
        .await
        .expect("tools/list succeeds")
        .tools;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();

    for expected in [
        "ci",
        "docker",
        "semver",
        "init",
        "audit",
        "docs",
        "provision",
        "helm",
        "release",
        "workflow",
        "actions",
        "auth_github_app",
    ] {
        assert!(
            names.contains(&expected),
            "expected tools/list to include {expected:?}, got {names:?}"
        );
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn calling_actions_returns_paws_up_metadata() {
    let (client, _server_task) = connect().await;

    let result = client
        .call_tool(CallToolRequestParams::new("actions"))
        .await
        .expect("actions is a pure metadata lookup, it should never fail");

    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or_default(|t| t.text.as_str());
    assert!(text.contains("\"paws-up\""), "expected paws-up in: {text}");
    assert!(
        text.contains("\"version\""),
        "expected its version input/output in: {text}"
    );

    let _ = client.cancel().await;
}

#[tokio::test]
async fn calling_provision_with_no_toolchains_returns_an_mcp_error_not_a_crash() {
    let (client, _server_task) = connect().await;

    // provision bails immediately on empty --toolchains, before touching the
    // network or the filesystem — deterministic and fast, so it's a safe
    // real call to make over the wire rather than a fake/mocked one.
    //
    // `PawsMcpServer`'s tools return `Result<String, McpError>`; per rmcp's
    // `IntoCallToolResult for ErrorData` impl, an `Err` here becomes a real
    // JSON-RPC-level error response (`call_tool` itself returns `Err`), not
    // a "soft" `CallToolResult { is_error: true }` — this pins that actual
    // behavior rather than the `is_error` flag a different MCP framework
    // convention might use.
    let err = client
        .call_tool(CallToolRequestParams::new("provision"))
        .await
        .expect_err("run_provision's bail! should surface as a tool call error");

    let message = format!("{err}");
    assert!(
        message.contains("--toolchains is required"),
        "expected run_provision's error message in the tool call error, got: {message}"
    );

    let _ = client.cancel().await;
}

#[tokio::test]
async fn run_refuses_host_paths_outside_the_servers_directory() {
    let (client, _server_task) = connect().await;

    // Refused before anything runs, so neither dagger nor the filesystem is
    // touched.
    for arguments in [
        serde_json::json!({"export": "out=/etc/paws-escape", "command": ["true"]}),
        serde_json::json!({"source": "..", "command": ["true"]}),
    ] {
        let err = client
            .call_tool(
                CallToolRequestParams::new("run")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .await
            .expect_err("a host path outside the server's directory should be refused");
        let message = format!("{err}");
        assert!(
            message.contains("outside the MCP server's working directory"),
            "got: {message}"
        );
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn docker_refuses_context_and_dockerfile_outside_the_servers_directory() {
    let (client, _server_task) = connect().await;

    for arguments in [
        serde_json::json!({"context": ".."}),
        serde_json::json!({"dockerfile": "/etc/passwd"}),
        serde_json::json!({"context": ".", "dockerfile": "../../Dockerfile"}),
    ] {
        let err = client
            .call_tool(
                CallToolRequestParams::new("docker")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .await
            .expect_err("a docker path outside the server's directory should be refused");
        let message = format!("{err}");
        assert!(
            message.contains("outside the MCP server's working directory"),
            "got: {message}"
        );
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn run_and_ci_refuse_bare_env_names() {
    let (client, _server_task) = connect().await;

    for (tool, arguments) in [
        (
            "run",
            serde_json::json!({"env": ["GH_APP_PRIVATE_KEY"], "command": ["true"]}),
        ),
        (
            "ci",
            serde_json::json!({"toolchain": "rust", "env": ["OK=1", "GITHUB_TOKEN"]}),
        ),
    ] {
        let err = client
            .call_tool(
                CallToolRequestParams::new(tool)
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .await
            .expect_err("a bare --env name should be refused over MCP");
        let message = format!("{err}");
        assert!(
            message.contains("NAME=value literals only"),
            "{tool}: got: {message}"
        );
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn calling_an_unknown_tool_fails_cleanly() {
    let (client, _server_task) = connect().await;

    let err = client
        .call_tool(CallToolRequestParams::new("not-a-real-tool"))
        .await
        .expect_err("an unknown tool name should be rejected");
    assert!(
        format!("{err}").to_lowercase().contains("not found")
            || format!("{err}").to_lowercase().contains("unknown")
    );

    let _ = client.cancel().await;
}

async fn call(
    client: &Client,
    tool: &'static str,
    arguments: serde_json::Value,
) -> Result<String, String> {
    client
        .call_tool(
            CallToolRequestParams::new(tool)
                .with_arguments(arguments.as_object().expect("an object").clone()),
        )
        .await
        .map(|result| {
            result
                .content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .map_err(|err| format!("{err}"))
}

const fn policy(mode: PublishMode, pinned: Option<String>) -> PublishPolicy {
    PublishPolicy {
        mode,
        pinned_repository: pinned,
    }
}

#[tokio::test]
async fn every_listed_tool_is_classified_for_publishing() {
    let (client, _server_task) = connect().await;

    let tools = client.list_tools(None).await.expect("tools/list").tools;
    for tool in &tools {
        assert!(
            paws_mcp::publish::class_of(&tool.name).is_some(),
            "{} is not in paws_mcp::publish::TOOL_CLASSES",
            tool.name
        );
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn no_publish_refuses_explicit_publish_requests() {
    let (client, _server_task) = connect_with(policy(PublishMode::Deny, None)).await;

    // Refused before anything runs: no dagger, no network.
    for (tool, arguments, what) in [
        (
            "ci",
            serde_json::json!({"toolchain": "esp32", "publish_artifacts": true}),
            "ci --publish-artifacts",
        ),
        (
            "helm",
            serde_json::json!({"publish": true}),
            "helm --publish",
        ),
        (
            "docs",
            serde_json::json!({"provider": ["github-pages"]}),
            "docs --provider",
        ),
    ] {
        let err = call(&client, tool, arguments)
            .await
            .expect_err("publishing should be refused under --no-publish");
        assert!(err.contains(what), "{tool}: {err}");
        assert!(err.contains("--no-publish"), "{tool}: {err}");
    }

    let _ = client.cancel().await;
}

#[tokio::test]
async fn no_publish_forces_the_rest_to_build_or_report_only() {
    let (client, _server_task) = connect_with(policy(PublishMode::Deny, None)).await;

    // Each call fails on purpose before any network or dagger work; the
    // note shows the safe form was forced before the run.
    let err = call(&client, "release", serde_json::json!({"draft": true}))
        .await
        .expect_err("no --target");
    assert!(err.contains("--target is required"), "{err}");
    assert!(err.contains("nothing is uploaded"), "{err}");

    let err = call(
        &client,
        "docker",
        serde_json::json!({"image": ["example/app"], "target": ["a", "b"], "push": true}),
    )
    .await
    .expect_err("two targets for one image without --prepend-target");
    assert!(err.contains("nothing is pushed"), "{err}");

    let err = call(
        &client,
        "assign",
        serde_json::json!({"number": 1, "repository": "not-a-repo"}),
    )
    .await
    .expect_err("an invalid repository");
    assert!(err.contains("owner/repo"), "{err}");
    assert!(err.contains("nobody was assigned"), "{err}");

    // A successful call carries the note too.
    let text = call(
        &client,
        "release",
        serde_json::json!({"list_targets": true}),
    )
    .await
    .expect("--list-targets is a local query");
    assert!(text.contains("nothing is uploaded"), "{text}");

    let _ = client.cancel().await;
}

#[tokio::test]
async fn allow_publish_refuses_a_foreign_repository() {
    let (client, _server_task) =
        connect_with(policy(PublishMode::Allow, Some("octo/widgets".to_string()))).await;

    for (tool, arguments) in [
        (
            "release",
            serde_json::json!({"target": "x86_64-unknown-linux-gnu", "repository": "evil/repo"}),
        ),
        (
            "assign",
            serde_json::json!({"number": 1, "repository": "evil/repo"}),
        ),
        (
            "helm",
            serde_json::json!({"publish": true, "repository": "evil/repo"}),
        ),
        (
            "docs",
            serde_json::json!({"provider": ["github-pages"], "repository": "evil/repo"}),
        ),
    ] {
        let err = call(&client, tool, arguments)
            .await
            .expect_err("a repository other than the pinned one should be refused");
        assert!(err.contains("\"evil/repo\" refused"), "{tool}: {err}");
        assert!(err.contains("octo/widgets"), "{tool}: {err}");
    }

    // No caller-chosen repository and no pin: refused rather than trusted.
    let (client, _server_task) = connect_with(policy(PublishMode::Allow, None)).await;
    let err = call(
        &client,
        "assign",
        serde_json::json!({"number": 1, "repository": "octo/widgets"}),
    )
    .await
    .expect_err("nothing to pin to");
    assert!(err.contains("refused"), "{err}");

    let _ = client.cancel().await;
}

#[tokio::test]
async fn without_a_mode_publishing_tools_carry_the_default_change_note() {
    let (client, _server_task) = connect().await;

    let text = call(
        &client,
        "release",
        serde_json::json!({"list_targets": true}),
    )
    .await
    .expect("--list-targets is a local query");
    assert!(text.contains("--no-publish"), "{text}");

    // A local tool carries no note.
    let text = call(&client, "actions", serde_json::json!({}))
        .await
        .expect("actions");
    assert!(!text.contains("--no-publish"), "{text}");

    let _ = client.cancel().await;
}
