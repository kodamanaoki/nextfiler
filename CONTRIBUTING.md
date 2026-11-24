# Contributing to NextFiler

Thank you for your interest in NextFiler. This project is developed and maintained by one person.
Please be aware in advance that replies to Issues and Pull Requests can take some time.

## Reporting bugs and suggesting features

Choose a template and fill it in from [Issues](https://github.com/kodamanaoki/nextfiler/issues).
Without write access to the repository, you cannot create a blank Issue that does not use a template
from the Issues page.

| Template | When to use |
| --- | --- |
| Bug report | It does not work as expected, it crashes, or the display is broken |
| Feature request | A suggestion for a new feature or an improvement to an existing one |

Before you write, search Issues for the same report or suggestion.

The "Bug report" template asks you to write the following, so that the cause can be tracked down.

- NextFiler version (shown in Help > About in the menu) and Windows version
- Kind of location that was open when the problem occurred (local, inside an archive, cloud,
  network, device)
- Steps to reproduce
- Expected behavior and actual behavior (error messages or screenshots)

If you attach the operation log (`operation_log.jsonl`) or the configuration file to the "Notes"
field, check first that it does not contain information you do not want to make public, such as file
paths or server names.

The "Feature request" template asks you to write the following.

- Problem or goal: what you are struggling with or want to do (the background of the proposal)
- Proposed behavior
- Alternatives considered: your current workaround, or how other tools behave (optional)
- The NextFiler version you tried (optional)

The developer decides whether to adopt it and when to work on it.

**Do not post security problems in a public Issue.** How to report them is described in
[SECURITY.md](SECURITY.md).

## Pull Requests

For small fixes (typos, errors in the documentation, fixes for obvious bugs), you are welcome to send
a Pull Request right away. For adding a feature or a change that affects the design, please discuss
it in an Issue before you start. This is to avoid the case where a change cannot be accepted because
the direction does not match.

Before you send a Pull Request, check the following.

- It follows the conventions in the [developer guide](docs/dev/development/guide.md) (dependency
  direction between layers, handling of paths, error handling, i18n, asynchronous processing, and so
  on).
- The first four checks listed under "CI workflow" in the same guide (`cargo fmt` / `cargo check` /
  `cargo clippy --all-targets -- -D warnings` / `cargo test`) all pass. No CI runs on a Pull
  Request, so its checks list stays empty; the maintainer runs the same checks locally. The fifth step there is
  the maintainer's only: `cargo test` shows `no_personal_identifiers_remain_in_the_tree` as `ignored`.
- When you add text shown on screen, you have added it to every catalog
  (`assets/i18n/*/nextfiler.ftl`).
- When you change behavior, you have also fixed the related documents (the
  [user guide](docs/user/README.md) and the
  [developer documentation](docs/dev/README.md)).

The build works only on Windows (it uses the Win32 API directly).

## License

A change you send is treated as agreed to be published under the same [MIT License](LICENSE) as this
repository.
