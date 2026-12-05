# Third-Party License Notices

The NextFiler program itself is under the [MIT License](LICENSE), but the executable contains
third-party code that was pulled in as Rust crates. This document covers the part of that code for
which **an ordinary MIT / Apache-2.0 notice is not enough** — code with terms of its own, code that
requires the full text to accompany copies, and an unresolved incompatibility.

Permissive licenses such as MIT / Apache-2.0 / BSD / ISC / Zlib all require "including the
copyright notice and the permission notice in copies". The list of copyright notices that covers
every crate is **machine-generated** (#1513) into `THIRD-PARTY-LICENSES.md`, which is bundled in the
release zip. It is not reproduced in this document.
For crates that offer a choice of licenses (the `OR` notation, such as `MIT OR Apache-2.0`), the
choice is always MIT or Apache-2.0.

---

## Overview of the dependencies

As of 2026-12-05, the dependencies that go into the build (regular dependencies, excluding
`dev-dependencies` and `build-dependencies`) come to 442 runtime crates **across every platform**.
You can recount them with the following command; it prints a crate again with ` (*)` where it
repeats, and counts the application itself, so 1 is taken off.

```bash
cargo tree --edges normal --target all --prefix none --format "{p}" | sed 's/ (\*)$//' | sort -u | wc -l
```

Two generations of windows-rs (`windows`, `windows-core` and the crates around them) are present
at once: 0.101, which NextFiler itself uses, and 0.62.2. The older one stays because `pageant` (via
`russh`) and `iana-time-zone` (via `chrono`) still depend on it, and both are at their latest
versions on crates.io (checked when NextFiler moved to 0.101 in #3354). The two will merge into
one when those crates move to 0.101.

This overview and the license check below count every platform on purpose, so that a dependency
of a platform not built today cannot bring in an unchecked license. The `THIRD-PARTY-LICENSES.md`
and `SBOM.cdx.json` in a release zip list fewer crates: only those that the zip's executable was
built with (`--target x86_64-pc-windows-msvc`, 392 crates on the same day). The other 50 are for
other platforms, such as WebAssembly, Android, macOS and Linux, and are not in the executable.

**`tests/publishing_test.rs` checks mechanically both this number and that the dependencies can be
satisfied with permissive licenses alone** (#1837). The check uses an allowlist, so **it also goes
red when an unfamiliar SPDX identifier appears** — the rule is to judge its contents first and then
add it to the table. It goes red in the same way when you add a dependency and the number changes.

| License | Crates | How this document treats it |
| --- | ---: | --- |
| **Those that offer a choice of MIT or Apache-2.0** (alone and in `OR` combinations) | 403 | The list is in `THIRD-PARTY-LICENSES.md` |
| `Unicode-3.0` | 18 | [Full text included](#unicode-30-icu4x) |
| `BSD-3-Clause` alone | 7 | [See below](#bsd-3-clause--bsd-2-clause) |
| `ISC` alone | 2 | `rustls-webpki` / `untrusted` (the latter is now a dependency of `rustls-webpki` alone). Copyright notice only (listed in `THIRD-PARTY-LICENSES.md`) |
| `(Apache-2.0 OR MIT) AND BSD-3-Clause` | 1 | [encoding_rs](#bsd-3-clause-encoding_rs-whatwg-data) |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 | `unicode-ident`. The [Unicode-3.0](#unicode-30-icu4x) notice is also needed |
| `ISC AND (Apache-2.0 OR ISC)` | 1 | `aws-lc-rs`. It ships one LICENSE that carries every text; the notices are needed (listed in `THIRD-PARTY-LICENSES.md`, #3353) |
| `ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)` | 1 | `aws-lc-sys`. It ships one LICENSE that carries every text of that expression; the notices are needed (listed in `THIRD-PARTY-LICENSES.md`, #3353) |
| `BSD-2-Clause` alone | 1 | `arrayref`. [See below](#bsd-3-clause--bsd-2-clause) |
| `BSD-3-Clause AND BSD-2-Clause` | 1 | `zstd-sys`. [See below](#bsd-3-clause--bsd-2-clause) |
| `CC0-1.0 OR MIT-0` | 1 | `ppmd-rust`. MIT-0 is chosen (no notice needed) |
| `CDLA-Permissive-2.0` | 1 | [Full text included](#cdla-permissive-20-webpki-root-certs) |
| `MPL-2.0` | 1 | [See below](#mpl-20-option-ext) |
| `Zlib` alone | 2 | `foldhash` / `slotmap`. Copyright notice only (listed in `THIRD-PARTY-LICENSES.md`) |
| `bzip2-1.0.6` | 1 | [Full text included](#bzip2-106-libbz2-rs-sys) |
| **Total** | **442** | |

The 403 crates folded into the first row include some whose `OR` choices **contain a copyleft
license** — `self_cell` (`Apache-2.0 OR GPL-2.0-only`) and `r-efi`
(`MIT OR Apache-2.0 OR LGPL-2.1-or-later`). Both choose the permissive option, so no obligation
arises. **There is not a single copyleft crate that has no alternative.**

`unrar` / `unrar_sys` are counted in the first row of the table above, but **what the crate declares
and what it actually bundles disagree**. The next section covers them.

---

## UnRAR (extracting RAR archives)

The `unrar` / `unrar_sys` crates bundle the UnRAR source code in `vendor/unrar/`. The crate's own
`license` field is `MIT OR Apache-2.0`, but the license that applies to the bundled code is the
UnRAR license below. **Its clause 2 requires that, on redistribution, the full text of that clause
be included in the license or in the documentation.**

```text
 ******    *****   ******   UnRAR - free utility for RAR archives
 **   **  **   **  **   **  ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
 ******   *******  ******    License for use and distribution of
 **   **  **   **  **   **   ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
 **   **  **   **  **   **         FREE portable version
                                   ~~~~~~~~~~~~~~~~~~~~~

      The source code of UnRAR utility is freeware. This means:

   1. All copyrights to RAR and the utility UnRAR are exclusively
      owned by the author - Alexander Roshal.

   2. UnRAR source code may be used in any software to handle
      RAR archives without limitations free of charge, but cannot be
      used to develop RAR (WinRAR) compatible archiver and to
      re-create RAR compression algorithm, which is proprietary.
      Distribution of modified UnRAR source code in separate form
      or as a part of other software is permitted, provided that
      full text of this paragraph, starting from "UnRAR source code"
      words, is included in license, or in documentation if license
      is not available, and in source code comments of resulting package.

   3. The UnRAR utility may be freely distributed. It is allowed
      to distribute UnRAR inside of other software packages.

   4. THE RAR ARCHIVER AND THE UnRAR UTILITY ARE DISTRIBUTED "AS IS".
      NO WARRANTY OF ANY KIND IS EXPRESSED OR IMPLIED.  YOU USE AT
      YOUR OWN RISK. THE AUTHOR WILL NOT BE LIABLE FOR DATA LOSS,
      DAMAGES, LOSS OF PROFITS OR ANY OTHER KIND OF LOSS WHILE USING
      OR MISUSING THIS SOFTWARE.

   5. Installing and using the UnRAR utility signifies acceptance of
      these terms and conditions of the license.

   6. If you don't agree with terms of the license you must remove
      UnRAR files from your storage devices and cease to use the
      utility.

      Thank you for your interest in RAR and UnRAR.


                                            Alexander L. Roshal
```

NextFiler only **reads** RAR archives and has no feature for compressing into the RAR format
([archive format providers](docs/dev/development/archive_providers.md)). It does not fall under
clause 2's "development of a RAR compatible archiver".

---

## MPL-2.0: option-ext

`dirs` → `dirs-sys` → `option-ext` is under the Mozilla Public License 2.0. MPL-2.0 is a
**file-level** copyleft, and it does not affect the licenses of other code unless that file is
modified. NextFiler uses `option-ext` unmodified.

The source code is available from https://github.com/soc/option-ext, and the full license text from
https://www.mozilla.org/MPL/2.0/.

---

## Unicode-3.0 (ICU4X)

Through `url` → `idna`, 18 ICU4X crates (`icu_collections` / `icu_locale_core` /
`icu_normalizer` / `icu_normalizer_data` / `icu_properties` / `icu_properties_data` /
`icu_provider` / `litemap` / `potential_utf` / `tinystr` / `writeable` / `yoke` /
`yoke-derive` / `zerofrom` / `zerofrom-derive` / `zerotrie` / `zerovec` / `zerovec-derive`) come
in. `unicode-ident` is also `(MIT OR Apache-2.0) AND Unicode-3.0`.

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2020-2024 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0
```

Part of ICU4X was taken from ICU4C / ICU4J, and it also carries the copyright notice `ICU 1.8.1 to
ICU 57.1 © 1995-2016 International Business Machines Corporation and others`.

---

## bzip2-1.0.6: libbz2-rs-sys

`bzip2` → `libbz2-rs-sys` is under the same license as bzip2 / libbzip2 (a BSD-like license with four
clauses).

```text
The original program, "bzip2", the associated library "libbzip2", and all
documentation, are

Copyright (C) 1996-2021 Julian R Seward.
Copyright (C) 2019-2020 Federico Mena Quintero
Copyright (C) 2021 Micah Snyder

This Rust translation, "libbzip2-rs" is a derived work based on "bzip2" and
"libbzip2", and is Copyright (C) 2024-2025 Trifecta Tech Foundation and contributors

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.

2. The origin of this software must not be misrepresented; you must
   not claim that you wrote the original software.  If you use this
   software in a product, an acknowledgment in the product
   documentation would be appreciated but is not required.

3. Altered source versions must be plainly marked as such, and must
   not be misrepresented as being the original software.

4. The name of the author may not be used to endorse or promote
   products derived from this software without specific prior written
   permission.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE
GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

Julian Seward, jseward@acm.org
bzip2/libbzip2 version 1.1.0 of 6 September 2010
```

---

## CDLA-Permissive-2.0: webpki-root-certs

`reqwest` → `rustls-platform-verifier` → `webpki-root-certs` is a crate that distributes
Mozilla's CA certificate store as Rust data. **Clause 2.1 requires that the text of this agreement
be made available when the data is shared.**

```text
# Community Data License Agreement - Permissive - Version 2.0

This is the Community Data License Agreement - Permissive, Version
2.0 (the "agreement"). Data Provider(s) and Data Recipient(s) agree
as follows:

## 1. Provision of the Data

1.1. A Data Recipient may use, modify, and share the Data made
available by Data Provider(s) under this agreement if that Data
Recipient follows the terms of this agreement.

1.2. This agreement does not impose any restriction on a Data
Recipient's use, modification, or sharing of any portions of the
Data that are in the public domain or that may be used, modified,
or shared under any other legal exception or limitation.

## 2. Conditions for Sharing Data

2.1. A Data Recipient may share Data, with or without modifications, so
long as the Data Recipient makes available the text of this agreement
with the shared Data.

## 3. No Restrictions on Results

3.1. This agreement does not impose any restriction or obligations
with respect to the use, modification, or sharing of Results.

## 4. No Warranty; Limitation of Liability

4.1. All Data Recipients receive the Data subject to the following
terms:

THE DATA IS PROVIDED ON AN "AS IS" BASIS, WITHOUT REPRESENTATIONS,
WARRANTIES OR CONDITIONS OF ANY KIND, EITHER EXPRESS OR IMPLIED
INCLUDING, WITHOUT LIMITATION, ANY WARRANTIES OR CONDITIONS OF TITLE,
NON-INFRINGEMENT, MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.

NO DATA PROVIDER SHALL HAVE ANY LIABILITY FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING
WITHOUT LIMITATION LOST PROFITS), HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE DATA OR RESULTS,
EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

## 5. Definitions

5.1. "Data" means the material received by a Data Recipient under
this agreement.

5.2. "Data Provider" means any person who is the source of Data
provided under this agreement and in reliance on a Data Recipient's
agreement to its terms.

5.3. "Data Recipient" means any person who receives Data directly
or indirectly from a Data Provider and agrees to the terms of this
agreement.

5.4. "Results" means any outcome obtained by computational analysis
of Data, including for example machine learning models and models'
insights.
```

---

## BSD-3-Clause: encoding_rs WHATWG data

`encoding_rs` is `(Apache-2.0 OR MIT) AND BSD-3-Clause`. The `AND` side is data derived from the
WHATWG Encoding Standard, and its copyright holder is WHATWG rather than Mozilla.

```text
Copyright © WHATWG (Apple, Google, Mozilla, Microsoft).

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## BSD-3-Clause / BSD-2-Clause

In addition to the above, `curve25519-dalek` / `ed25519-dalek` / `subtle` / `tiny-skia` /
`tiny-skia-path` / `zstd` / `zstd-safe` (BSD-3-Clause; the `zstd` crates moved in 0.14 from MIT /
Apache-2.0 to the same terms as the bundled C zstd — #2767), `arrayref` (BSD-2-Clause) and
`zstd-sys` (BSD-3-Clause AND BSD-2-Clause: its own author's notice and the bundled C zstd's
BSD-3-Clause, plus BSD-2-Clause for the legacy decoders in `zstd/lib/legacy/`) come in. All of them
are covered by the same kind of notice, which requires reproducing the copyright notice and the
terms, so the notice for each copyright holder is listed in `THIRD-PARTY-LICENSES.md`.
