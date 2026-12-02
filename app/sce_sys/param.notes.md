# Notes on `param.json`

The committed file is `param.in.json`; `build.sh` ships it as `sce_sys/param.json`. It is not named
`param.json` in the repository so that the PS5 homebrew catalog reads the `contentVersion` each release really
ships (stamped by `tools/ci/build-release.sh`) from the release `.zip`, not the template's.

JSON has no comments, so the reasons live here. Section numbers refer to
`docs/spec/ps5-app-native.md`; nothing below was checked on a console by this project yet.

The console reads these values when the title is **registered**, not at each launch. After
changing `attribute*`, the category, the name or the icon, remove the tile and register the
title again (ShadowMountPlus keeps its own copy under `/user/appmeta/PPSA78572/`), see 1.10.

| Field | Value | Why |
| --- | --- | --- |
| `titleId` | `PPSA78572` | `PPSA` + five digits; must be unique on the console; the folder has the same name (1.2). |
| `conceptId` | `"78572"` | By convention the digits of the title id (1.2). |
| `contentId` | `UP9000-PPSA78572_00-PULSARDESK000000` | Pattern `XXnnnn-<titleId>_00-<16 characters A-Z0-9>`; `UP9000` is the customary homebrew prefix (1.2). |
| `contentVersion` | `01.000.001` | `NN.NNN.NNN`, the release number. `build.sh` compiles it into the on-screen build line. A folder redeploy does not need a bump (1.2). |
| `masterVersion` | `01.00` | Left at the customary value (1.2). |
| `applicationCategoryType` | `65536` | Media row of the home screen, as the ProsperoSunshine app (`0` would be the Games row). The category grants no capability (1.2, 1.10). |
| `contentBadgeType` | `1` | ProsperoSunshine ships its media title with `1`; that combination is the one measured on firmware 13.00 / 10.20 (1.2). |
| `gameIntent.permittedIntents` | `launchActivity` | Kept by both reference titles, also the media one (1.10). |
| `applicationDrmType` | `free` | As both reference titles; meaning not documented (1.2). |
| `attribute` | `1644167168` = `0x62000000` | ProsperoLight's "hardware-proven main application attribute"; it reports `0` as a functional regression for an application that drives VideoOut itself. The individual bits are not documented (1.2). ProsperoSunshine's `0` belongs to an OpenGL-only 1080p title. |
| `attribute2` | `0` | As both reference titles. |
| `attribute3` | `262208` = `0x40040` | Bit `0x40`: the title may ask for 120 Hz (VideoOut request 15 does nothing without it). Bit `0x40000`: VRR capable. The newer `0x80000` bit is left out: firmware 6.02 rejects it (1.2, 3a). |
| `downloadDataSize` | `256` | Any positive value makes the writable `/download0` exist; the log file is written there. Unit not documented (1.2, 1.8). |
| `kernel.flexibleMemorySize` | `1073741824` (1 GiB) | The memory key a Media-category title uses. The game memory block (`amm`, `cpuPageTableSize`, `gpuPageTableSize`) makes a media title fail to launch with `0x80020016` / CE-100022-5 (1.10). |
| `ageLevel.default` | `0` | As both reference titles. |
| `localizedParameters` | `en-US` / `titleName: Pulsar` | The default language needs a non-empty `titleName`; the Shell draws it on the tile (1.2). |
| `pubtools` | `creationDate`, `loudnessSnd0: -28.00`, `toolVersion: 2.00` | Publisher-tool metadata copied in shape from the reference titles; no behaviour documented (1.2). |
| `requiredSystemSoftwareVersion`, `sdkVersion` | `0x0000000000000000` | Left zero by both reference titles. The SDK version the loader checks is inside `eboot.bin` (application SDK `0x04000000`, companion SDK `0x08050001`, set in `build.sh`), not here (1.3). |
| `versionFileUri` | `""` | As both reference titles. |

Untested combination: no reference title ships **Media category together with
`attribute 0x62000000` / `attribute3 0x40040`**. ProsperoLight (Games) has these attributes
without a memory key; ProsperoSunshine (Media) has the memory key with all attributes `0`.
If the title does not register or launch, the first things to try are `attribute3: 0`, then
`attribute: 0` (re-register after each change).

The icon `icon0.png` (512x512, 8-bit RGB) is made by `tools/make-icon.sh` from the Pulsar
desktop icon. `pic0.dds` / `pic1.dds` (3840x2160 BC7) and `snd0.at9` are optional and absent.
