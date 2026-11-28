# CycloneDX JSON schemas (test only)

These are the official CycloneDX 1.6 JSON schemas, vendored **unmodified** so that
`tests/third_party_licenses_test.rs` can validate the generated SBOM offline (#3209).

- Source: `https://raw.githubusercontent.com/CycloneDX/specification/1.6/schema/<name>`
- Tag: `1.6`
- Retrieved: 2026-11-28
- License: the CycloneDX specification is licensed under Apache-2.0.

| File | SHA-256 |
| --- | --- |
| `bom-1.6.schema.json` | `3e92dddbc30cf7f6a02b80f0942b1a4cfd4fb1c26f1dfc4310afa9d613cafb93` |
| `spdx.schema.json` | `baa9d3bd1ed57b6751b0887edead6b5063ff53ff7429cf85d476c6c94af0166e` |
| `jsf-0.82.schema.json` | `8bae002c25e723db7ee1f26afde680ae1a2b1a8f6b4b4b0fd65dc3becb090aae` |

They are used by tests only and are not part of any distributed artifact.

When raising the CycloneDX version, replace all three files together with
`CYCLONEDX_SPEC_VERSION` in `src/third_party_licenses.rs`, and update this table.
