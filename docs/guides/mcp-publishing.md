# Publishing from the MCP server

`paws mcp serve` gives an AI agent the same tools as the `paws` CLI. Some of them publish or
change things outside your checkout, using whatever credentials the server inherited
(`GITHUB_TOKEN`, `GH_APP_*`, registry tokens). It never uses your `gh` login, which the CLI falls
back to. Text the agent reads, such as a README, an issue
or tool output, can try to steer it into calling them. Choose how much the server may publish when
you start it.

| Mode | Start it with | What publishing tools do |
| --- | --- | --- |
| No publishing | `--no-publish` or `PAWS_MCP_PUBLISH=deny` | Build, package and report only. Nothing is published, pushed or changed. |
| Publishing, pinned | `--allow-publish` or `PAWS_MCP_PUBLISH=allow` | Publish as the CLI would, but only to this checkout's repository. |
| Not chosen (default) | neither | Publish as before. The server warns on startup and in each publishing tool's response. |

A future major release will make `--no-publish` the default. A flag wins over
`PAWS_MCP_PUBLISH`.

To write `--no-publish` into your client config:

```sh
paws mcp setup --no-publish                          # .mcp.json for Claude Code
paws mcp setup --client claude-desktop --no-publish
```

## What `--no-publish` does to each tool

| Tool | Under `--no-publish` |
| --- | --- |
| `release` | Builds and packages; never uploads (`no_upload` forced, `draft` ignored). |
| `docker` | Builds; never pushes, whatever `push`, the branch or a canary label says. |
| `semver` | Computes the version; `push` is dropped, so no tag or release is created. |
| `assign` | Runs as a dry run; reports who would be assigned. |
| `helm` | Lints and packages; `publish` is refused. |
| `docs` | Builds locally; `provider` is refused. |
| `ci` | Builds and tests; `publish_artifacts` is refused. |

A forced change is noted in the tool's response. `init`, `audit`, `cache`, `run`, `provision`,
`workflow`, `actions` and `auth_github_app` don't publish and behave the same in every mode.

## What `--allow-publish` pins

The server pins publishing to `$GITHUB_REPOSITORY`, or, if that's unset, the `origin` remote of
the directory it started in. `release`, `assign`, `helm` and `docs` refuse a `repository` other
than that one, and use it when none is given. If neither source names a repository, a call that
names one is refused.

`docker`'s `image` isn't pinned: an image can be published under a different name than the
repository.
