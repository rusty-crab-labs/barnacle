# Rust Workspace (`crates/`)

Single-workspace Rust crates powering Barnacle. All workspace crates move in
lockstep versions managed by [`knope.toml`](../knope.toml).

## Crates

| Crate                                   | Type    | Description                                                                      |
| :-------------------------------------- | :------ | :------------------------------------------------------------------------------- |
| [`barnacle_core`](./barnacle_core/)     | Library | Pure parsers (`junit`, `cargo_test`, `coverage`, `github_jobs`) and data models. |
| [`barnacle_report`](./barnacle_report/) | Library | Markdown layout of summaries: view model, value formatting, and GFM block AST.   |
| [`barnacle_cli`](./barnacle_cli/)       | Binary  | `barnacle` CLI (`analyze`, `render`, `comment`, `run`) and GitHub client.        |

`barnacle_core` performs zero filesystem I/O, network I/O, or Markdown
rendering so downstream consumers and WebAssembly targets can embed the parsers
and data models directly.
