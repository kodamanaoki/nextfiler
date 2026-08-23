# サードパーティーのライセンス告知

NextFiler 本体は [MIT License](LICENSE) ですが、実行ファイルには Rust のクレートとして
取り込んだサードパーティー製のコードが含まれます。この文書は、そのうち**普通の
MIT / Apache-2.0 の告知では済まないもの**——独自条項を持つもの、複製物への全文同梱を
求めるもの、そして未解消の非互換——を扱います。

MIT / Apache-2.0 / BSD / ISC / Zlib といった許容的ライセンスは、いずれも「著作権表示と
許諾表示を複製物に含めること」を求めます。クレートごとの著作権表示を網羅した一覧は
**機械生成してリリース成果物に同梱する**（#1513）方針で、この文書には載せません。
複数のライセンスから選べるもの（`MIT OR Apache-2.0` のような `OR` 表記）は、いずれも
MIT または Apache-2.0 を選択します。

---

## 依存の全体像

2026-08-23 時点、ビルドに入るランタイム依存（`dev-dependencies` と
`build-dependencies` を除いた通常依存）は 440 クレートです。次のコマンドで数え直せます。

```bash
cargo metadata --format-version 1
```

| ライセンス | クレート数 | この文書での扱い |
| --- | ---: | --- |
| **MIT または Apache-2.0 を選べるもの**（単独および `OR` 組み合わせ） | 405 | 一覧は #1513 で同梱 |
| `Unicode-3.0` | 18 | [全文を掲載](#unicode-30icu4x) |
| `BSD-3-Clause` 単独 | 5 | [下記](#bsd-3-clause--bsd-2-clause) |
| `ISC` 単独 | 2 | `rustls-webpki` / `untrusted`。著作権表示のみ（#1513 の一覧に含める） |
| `(Apache-2.0 OR MIT) AND BSD-3-Clause` | 1 | [encoding_rs](#bsd-3-clause-encoding_rs-の-whatwg-データ) |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 | `unicode-ident`。[Unicode-3.0](#unicode-30icu4x) の告知も要る |
| `Apache-2.0 AND ISC` | 1 | `ring`。両方の告知が要る（#1513 の一覧に含める） |
| `BSD-2-Clause` 単独 | 1 | `arrayref`。[下記](#bsd-3-clause--bsd-2-clause) |
| `CC0-1.0 OR MIT-0` | 1 | `ppmd-rust`。MIT-0 を選択（告知不要） |
| `CDLA-Permissive-2.0` | 1 | [全文を掲載](#cdla-permissive-20-webpki-root-certs) |
| `MPL-2.0` | 1 | [下記](#mpl-20-option-ext) |
| `Zlib` 単独 | 1 | `slotmap`。著作権表示のみ（#1513 の一覧に含める） |
| `bzip2-1.0.6` | 1 | [全文を掲載](#bzip2-106-libbz2-rs-sys) |
| `GPL-3.0` | 1 | [未解消の問題](#未解消の問題-gpl-30-noalloc) |
| **合計** | **440** | |

1 行目に畳んだ 405 クレートには、`OR` の選択肢に**コピーレフトを含むもの**が混ざって
います——`self_cell`（`Apache-2.0 OR GPL-2.0-only`）と `r-efi` 2 本
（`MIT OR Apache-2.0 OR LGPL-2.1-or-later`）で、いずれも許容的なほうを選ぶため義務は
生じません。**選択肢が無い GPL は下から 1 行目の 1 件だけ**です。

`unrar` / `unrar_sys` は上表では 1 行目に数えられていますが、**クレートの申告と同梱物の
実体が食い違います**。次節で扱います。

---

## UnRAR（RAR 書庫の展開）

`unrar` / `unrar_sys` クレートは、`vendor/unrar/` に UnRAR のソースコードを同梱しています。
クレート自体の `license` フィールドは `MIT OR Apache-2.0` ですが、同梱されたコードに
適用されるのは以下の UnRAR ライセンスです。**その第 2 項は、再配布に際して当該条項の
全文を license または documentation に含めることを求めています。**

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

NextFiler は RAR 書庫を**読む**だけで、RAR 形式で圧縮する機能は持ちません
（[圧縮形式プロバイダー](docs/dev/development/archive_providers.md)）。第 2 項の
「RAR 互換アーカイバーの開発」には当たりません。

---

## MPL-2.0: option-ext

`dirs` → `dirs-sys` → `option-ext` が Mozilla Public License 2.0 です。MPL-2.0 は
**ファイル単位**のコピーレフトで、当該ファイルを改変しない限り、他のコードのライセンスには
影響しません。NextFiler は `option-ext` を無改変で利用しています。

ソースコードは https://github.com/soc/option-ext から、ライセンス全文は
https://www.mozilla.org/MPL/2.0/ から入手できます。

---

## Unicode-3.0（ICU4X）

`url` → `idna` 経由で ICU4X のクレート 18 本（`icu_collections` / `icu_locale_core` /
`icu_normalizer` / `icu_normalizer_data` / `icu_properties` / `icu_properties_data` /
`icu_provider` / `litemap` / `potential_utf` / `tinystr` / `writeable` / `yoke` /
`yoke-derive` / `zerofrom` / `zerofrom-derive` / `zerotrie` / `zerovec` / `zerovec-derive`）が
入ります。`unicode-ident` も `(MIT OR Apache-2.0) AND Unicode-3.0` です。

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

ICU4X の一部は ICU4C / ICU4J から取り込まれており、`ICU 1.8.1 to ICU 57.1 © 1995-2016
International Business Machines Corporation and others` の著作権表示も伴います。

---

## bzip2-1.0.6: libbz2-rs-sys

`bzip2` → `libbz2-rs-sys` は bzip2 / libbzip2 と同じライセンス（BSD 類似の 4 条項）です。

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

`reqwest` → `rustls-platform-verifier` → `webpki-root-certs` は、Mozilla の CA 証明書
ストアを Rust のデータとして配布するクレートです。**第 2.1 項が、データを共有する際に
この契約の本文を利用可能にすることを求めます。**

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

## BSD-3-Clause: encoding_rs の WHATWG データ

`encoding_rs` は `(Apache-2.0 OR MIT) AND BSD-3-Clause` です。`AND` の側は WHATWG
Encoding Standard 由来のデータで、著作権者が Mozilla ではなく WHATWG になります。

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

上記のほか、`curve25519-dalek` / `ed25519-dalek` / `subtle` / `tiny-skia` /
`tiny-skia-path`（BSD-3-Clause）と `arrayref`（BSD-2-Clause）が入ります。いずれも
著作権表示と条項の複製を求める同型の告知で足りるため、著作権者ごとの表示は #1513 の
機械生成一覧に含めます。

---

## 未解消の問題: GPL-3.0 (noalloc)

**バイナリーを配布する前に解消が必要です。** 現状、次の経路で GPL-3.0 のクレートが
通常依存に入っています。

```text
noalloc 0.0.1 :: GPL-3.0  <- hadris-common 1.2.1 (MIT) <- hadris-iso 1.2.1 (MIT) <- nextfiler
```

`hadris-iso` は ISO 9660 の展開（`src/infrastructure/iso_provider.rs`）で使っています。
GPL-3.0 のコードをリンクしたバイナリーを配布すると配布物全体が GPL-3.0 になり、この
リポジトリーの MIT 表記と両立しません。さらに GPL は追加の制限を許さないため、上記
UnRAR の利用分野制限とも両立せず、GPL-3.0 へ寄せる逃げ道もありません。

追跡は #1837。ソースコードの公開自体は MIT で問題ありません（`noalloc` のソースを
再配布しているわけではないため）。
