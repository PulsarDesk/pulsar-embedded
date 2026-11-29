# Licences of the Pulsar PS5 title folder

This file travels with the application folder (`PPSA78572/LICENSES.md`).

## Pulsar title (`eboot.bin`)

Copyright (C) Pulsar contributors. GNU General Public License, version 3 or later (GPL-3.0-or-later).
Source: https://github.com/PulsarDesk/pulsar-embedded, directory `app/` (`src/`, `crt/`, `stubs/`, build scripts).
The start-up object (`crt/start.c`), all application sources and the import stub sources are
written for this project.

`eboot.bin` contains one third-party work:

### 8x16 bitmap font (`src/font8x16.h`)

ASCII glyphs of the console font Lat15-VGA16 (Debian `console-setup`), built from `u_vga16.bdf`.

    Copyright (c) 2000, 2001 by Dmitry Bolkhovityanov.  All Rights Reserved.

    Permission is hereby granted, free of charge, to any person obtaining a copy
    of this software and associated documentation files (the "Software"), to deal
    in the Software without restriction, including without limitation the rights
    to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
    copies of the Software, and to permit persons to whom the Software is
    furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in
    all copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL THE
    XFREE86 PROJECT BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
    IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
    CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

    Except as contained in this notice, the name of Dmitry Bolkhovityanov shall
    not be used in advertising or otherwise to promote the sale, use or other
    dealings in this Software without prior written authorization from the
    Dmitry Bolkhovityanov.

## Payload (`payloads/host.elf`)

The Pulsar payload (host, client, user interface): GPL-3.0-or-later, same owner as Pulsar. It links:

- the Rust crates of its lock files (`ps5/Cargo.lock`), each under its own licence (MIT / Apache-2.0 / BSD family);
- the interface fonts Space Grotesk and Hanken Grotesk (SIL Open Font License 1.1, texts in
  `crates/pulsar-console-ui/assets/`);
- **libopus 1.5.2** (audio decoder), BSD 3-clause:

```
Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
                    Jean-Marc Valin, Timothy B. Terriberry,
                    CSIRO, Gregory Maxwell, Mark Borgerding,
                    Erik de Castro Lopo, Mozilla, Amazon

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of Internet Society, IETF or IETF Trust, nor the
names of specific contributors, may be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

Opus is subject to the royalty-free patent licenses which are
specified at:

Xiph.Org Foundation:
https://datatracker.ietf.org/ipr/1524/

Microsoft Corporation:
https://datatracker.ietf.org/ipr/1914/

Broadcom Corporation:
https://datatracker.ietf.org/ipr/1526/
```

## Companion module (`sce_module/libc.prx`)

Generated, unmodified, by the clean-room runtime emitter of **ProsperoLight**
(`tooling/native/libc_builder.cpp` with the manifests `tooling/native/runtime/api-surface.txt`
and `imports.txt`, wrapped by `ps5-native-tool self --sign`).

- Copyright (C) 2026 BlackBearReloaded. GPL-3.0-or-later.
- Source: <https://github.com/LedyBacer/ProsperoLight>, directory `tooling/native/`,
  commit `df9ba57c6ec296d9905e7580a1f4b2812e054f57`.
- SHA-256 `48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575`, 1,284,674 bytes:
  byte-identical to the module ProsperoLight ships. It contains no Sony code.

## Build inputs that are not part of the folder

Used to produce `eboot.bin`; none of their code is inside it.

| Input | Licence | Role |
| --- | --- | --- |
| ProsperoLight `tooling/native/` host tools (`native_app_builder.cpp`, `self_container.cpp`, `elf_object.cpp`, `sce_module_writer.cpp`, `hash.hpp`); the module writer has portions derived from SharpProspero, (C) 2026 SvenGDK, GPL-3.0 | GPL-3.0-or-later | Converts the linked PIE into the console's ELF layout and wraps it as a development FSELF. Compiled from a scratch copy of the checkout. |
| ProsperoLight `tooling/native/ps5-pie.ld`, `app-symbols.map` | GPL-3.0-or-later | Linker script and symbol-visibility script, referenced from the scratch copy at link time. |
| PS5 payload SDK (ps5-payload-dev/sdk) | GPL-3.0-or-later (tools); FreeBSD headers under their BSD licences | Target headers and link-time import stubs. Its `crt1.o`, `libc.a` and other archives are not linked. |
| zlib 1.3.2 | zlib licence | Linked into the host FSELF tool only. |
| LLVM / Clang / lld | Apache-2.0 WITH LLVM-exception | Compiler and linker. |

## Icon

`sce_sys/icon0.png` is the Pulsar brand mark (four concentric pulse rings), from the Pulsar
design system; same owner and licence as Pulsar.

## Before distributing this folder

A public release must also carry the full text of the GPL-3.0 and a pointer to the exact
source revision of Pulsar it was built from. This bring-up build is for the maintainer's own
console and does not include them yet.
