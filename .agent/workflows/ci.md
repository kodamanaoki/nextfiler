---
description: Rust CI Check
---

# Rust CI Check
## 概要
コミット前に必ず実行する品質チェック（Format, Check, Clippy, Test）

## 手順
1. `cargo fmt -- --check`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
2. `cargo check --verbose`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
3. `cargo clippy -- -D warnings`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
4. `cargo test --verbose`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。