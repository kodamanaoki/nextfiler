---
description: Rust CI Check
---

# Rust CI Check
## 概要
コミット前に必ず実行する品質チェック（Format, Check, Clippy, Test）

## 手順
1. `cargo fmt -- --check --color never 2>&1`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
2. `cargo check --verbose --color never 2>&1`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
3. `cargo clippy --color never -- -D warnings 2>&1`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
4. `cargo test --verbose --color never 2>&1`を実行。エラーがある場合は修正し、エラーがなくなるまで繰り返す。
