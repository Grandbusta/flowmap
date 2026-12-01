# CLI and installation options

## Other ways to install

- **Windows:** download `flowmap-x86_64-pc-windows-msvc.zip` from the [latest release](https://github.com/Grandbusta/flowmap/releases/latest) and put `flowmap.exe` on your `PATH`.
- **Pin a version or change the folder:** `FLOWMAP_VERSION=v0.4.1 FLOWMAP_INSTALL_DIR=/usr/local/bin sh install.sh`. The installer verifies each download's SHA-256 checksum; Linux builds are static and run on any distribution.
- **From source** (Rust 1.85+): `cargo install --locked --git https://github.com/Grandbusta/flowmap flowmap`

## CLI (inspect and script)

You don't need these for day-to-day use; they show exactly what the agent sees, and suit scripts and agents without MCP.

```bash
flowmap index                        # build .flowmap/index.bin for the current folder
flowmap export [--pretty]            # the index as JSON (jq, diffing, other tools)
flowmap find "<task>" [--json] [--top N] [--ranker names|hybrid|hybrid-file]
flowmap expand UserService.updateProfile [--no-code]
flowmap who-uses isValidEmail [--depth N]
flowmap show users.update
flowmap flows                        # one line per flow
flowmap stats
flowmap mcp                          # the MCP server (stdio)
flowmap hook                         # the Claude Code hook (JSON on stdin)
```

Every command takes `--root DIR` (default: the current folder). Try it on the bundled fixture: `flowmap find "orders can be cancelled by other users" --root fixtures/express-app`.
