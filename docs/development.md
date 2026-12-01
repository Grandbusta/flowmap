# Development

## Layout

```
crates/
  flowmap-core/   library: extract → resolve/trace → index model → query → format
  flowmap-cli/    the `flowmap` binary
  flowmap-mcp/    MCP server behind `flowmap mcp`
  flowmap-eval/   `flowmap-eval`: git-history replay evaluation
  flowmap-bench/  storage-format benchmark (not in the default build: `cargo run -p flowmap-bench`)
fixtures/express-app/   small Express + TS app used by tests and demos
fixtures/nest-app/      small NestJS app (guards, DTOs, DI, `src/...` imports) used by tests
eval/                   cloned repos and results (git-ignored)
```

## Build and test

Rust 1.85 (pinned in `rust-toolchain.toml`).

```bash
cargo build --release          # target/release/flowmap
cargo test --release
```

`crates/flowmap-core/tests/golden` pins ranking and output on a frozen fixture index: for each query and ranker, the query terms, edit points, flows, top-40 symbols with scores, and the exact `flowmap find` text. When a change is intentional, re-bless and review the diff:

```bash
FLOWMAP_BLESS=1 cargo test -p flowmap-core --release --test golden
```

## Releasing

Bump `version` in `Cargo.toml`, commit, then tag and push:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

`.github/workflows/release.yml` builds macOS (arm64, x86_64), Linux (x86_64, arm64; static musl) and Windows (x86_64) with `scripts/package.sh`, smoke-tests each binary, and publishes a GitHub Release with the archives, `.sha256` files, `SHA256SUMS` and `install.sh`.
