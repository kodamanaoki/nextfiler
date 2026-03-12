---
description: Rust CI Check
---

# Rust CI Check
## 概要
コミット前に必ず実行する品質チェック（Format, Check, Clippy, Test）

## 手順
1. `cargo fmt -- --check && cargo check --verbose && cargo clippy -- -D warnings && cargo test --verbose` を実行。
   - エラーがある場合は修正し、すべてのチェックがパスするまで繰り返す。