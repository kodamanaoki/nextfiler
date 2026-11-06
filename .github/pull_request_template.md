<!--
Write the title as `<type>(#<issue>): <summary>`. On squash merge the title becomes the commit
subject, except for a PR with a single commit, which keeps that commit's subject; the commit body
is made of the branch's commit messages, so write those in the same format.
Write the title and body in English. Conventions: docs/dev/development/guide.md §2.
-->

## Summary

<!-- What changes and why. Say what was decided, so that a reader does not have to open the Issue. -->

## Related issue

Closes #

<!-- Use `Refs #<n>` for an Issue this PR touches but does not finish (a parent Issue, for example). -->

## Tests

<!-- Tests added or changed, and what each one fails on. How the change was checked in the running app, if it changes behavior. -->

## Checklist

- [ ] `cargo fmt`, `cargo check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass.
- [ ] New UI text is in every catalog (`assets/i18n/*/nextfiler.ftl`), with the terms of `docs/dev/glossary.md` and of each catalog's term list.
- [ ] Documents that describe the changed behavior are updated.
