# Archived Windows release evidence

These are dated, build-specific results. None establishes the identity or test results of the latest binary.

## Historical functional baseline (before the current redesign)

- `cargo fmt --check` passed.
- `cargo test --release --offline --locked` passed: **51 tests** (49 library and 2 executable tests).
- `cargo build --release --offline --locked` succeeded.
- The standalone Desktop copy `%USERPROFILE%\Desktop\FTX.exe` was checked against the release binary: 13,694,464 bytes, matching SHA-256 `C25571349D228F431D50F8D99C7BA4A49CF4631BD07240C15C3F93964AF6A625`.
- The native GUI started using its default `%APPDATA%\FTX` data root. It prepared the test pack `FTX QA 1.20.4` for Minecraft 1.20.4 with Fabric 0.20.1, downloaded all 3,790 assets and located the bundled Microsoft OpenJDK 17.0.21.1. The Java version probe exited successfully.
- Clicking Play opened the actual Minecraft 1.20.4/Fabric (Modded) title screen, using the downloaded Java runtime.
- Created the singleplayer FTX QA World, verified rendered terrain and HUD, movement (W and Space) and pausing, then saved and exited Minecraft normally. The FTX window returned to the selected pack with Play available. The QA pack/world remain in the AppData data directory.

These results apply to the earlier, hash-identified Windows build and live Fabric workflow, not to the final current candidate or every Minecraft version/loader. Live Ely.by sign-in and Forge, NeoForge, and Quilt end-to-end installation/launch have not been exercised; the relevant automated checks use local fixtures.

## Historical redesigned release (AA62)

The AA62 redesign introduced a fixed 1000 x 640 frameless window with genuinely rounded visible corners, native window actions, a dark library/detail layout, and the user's supplied transparent logo. It retained the default purple modpack cube or an uploaded image without the earlier random/decorate controls.

- `cargo fmt --check`, `cargo test --release --offline --locked` (**62 tests**, 60 library + 2 executable), and `cargo build --release --offline --locked` passed.
- The historical Windows release was copied to `%USERPROFILE%\Desktop\FTX.exe`: **14,441,472 bytes**, SHA-256 `AA62B0592EBF3326FAEEB523000661FE6945BC10D9FC30F1130AA4201B8E05B9`.
- Its executable contained all ten exact supplied-logo ICO resource sizes (16, 20, 24, 32, 40, 48, 64, 96, 128 and 256 px). Actual frameless rounded-window appearance, fixed dimensions, and native window drag were verified, along with compact Launcher and Game settings.
- A brand-new isolated Fabric pack for Minecraft **1.20.4 / Fabric 0.20.1** started after **one primary click**. The launcher downloaded/verified the Mojang client against its manifest (size and SHA-1), all 3,790 asset objects, and bundled Microsoft OpenJDK **17.0.21.1** with 405 runtime files. The actual Minecraft/Fabric title screen opened; a normal Quit returned the launcher to Ready. No prior game/runtime cache was needed; existing AppData/world data was preserved.
- Microsoft Defender custom scan of that exact AA62 Desktop EXE reported **no threats**, exit code 0, with unchanged size/hash. Defender global protection settings were unchanged; cloud reporting and sample submission were verified off. This was a local scan result for AA62, not a guarantee of safety or a scan of a newer build. Evidence: `qa\defender-AA62-final-scan.txt`.
- The AA62 Desktop EXE was executed directly, without a `--data-dir` override, PID 12516. Default `%APPDATA%\FTX` retained the existing Fabric 1.20.4 / 0.20.1 QA pack. One Play click opened Minecraft, then the existing FTX QA World rendered 3D terrain and HUD. Normal Save and Quit to Title and Quit Game returned FTX to Ready with Play enabled. The custom X closed the launcher. Both processes were absent afterward; all dimensions saved normally, updated `level.dat` and four existing region files remained, and the AA62 hash was unchanged. Offline mode was used; no account session was used.

AA62 screenshot evidence is indexed in `qa\design_reference\FEATURE_MAP.md` (screenshots 20-27).

**Historical VirusTotal evidence (AA62 only):** The assistant's website attempt stopped because the available Windows browser did not support required secure navigation controls; no upload was performed by that attempt. The user later manually uploaded the AA62 binary. The exact matching [AA62 report](https://www.virustotal.com/gui/file/aa62b0592ebf3326faeeb523000661fe6945bc10d9fc30f1130aa4201b8e05b9?nocache=1) was independently verified: **1/69** engines detected it, Trapmine with the generic label `Suspicious.low.ml.score`. This is not a conclusion that the detection is a false positive, and neither it nor the local Defender result applies to any newer executable. No new VirusTotal upload or scan has been performed.

## Historical intermediate UX candidate (324A, superseded)

This intermediate candidate incorporated additional user-requested interface refinements while retaining the then-current one-click preparation-and-launch architecture:

- Separate Player profile and general Settings dialogs. The profile owns Offline/Ely.by mode, nickname, sign-in/out, and remember controls; Launcher/Game settings contain only general preferences. Account sign-in and Java configuration remain distinct routes.
- New modpack, Play (or current game action), and Open folder share the main action row. At this intermediate stage, automatic restoration of damaged game files still ran within the single primary Play workflow, rather than a separate Repair button. That restoration behavior was subsequently removed at the user's request.
- Dark, compact native dialogs and static labels that do not enter text-selection mode. Editable names, search fields and other inputs retain normal text selection and copying.
- The compact modpack form retains Minecraft/loader selection, stable/latest/other choices, .mrpack import, local .jar selection, and uploaded icon or deterministic default purple cube. No Random/Decorate controls.
- Native Close Game uses the exact launched child process and its own visible Windows windows. It posts a graceful `WM_CLOSE`, never kills Java by process name, bounds the window lookup, and presents a retry state if the game is still running. Prelaunch cancellation remains separate from running-game closure.

### Candidate verification completed

- Candidate release executable: **14,471,680 bytes**, SHA-256 `324AB864BB1DFA33CD99393BB88100CEA12129EE377EABF45858329414F79A23`.
- Formatting, release build and the release test suite passed (**74 tests**).
- Independent implementation review and visual checks passed. The historical visual evidence includes [31 main](qa/design_after/31-ux-final-main.png), [32 Player profile](qa/design_after/32-ux-final-profile.png), [33 Launcher settings](qa/design_after/33-ux-final-settings.png), [34 Game settings](qa/design_after/34-ux-final-game-settings.png), and [35 empty Ely.by form](qa/design_after/35-ux-final-ely-empty.png).
- Independent PE icon extraction verified all ten exact icon image sizes and bytes against the supplied-logo ICO.
- Native Close Game state/cancellation/timeout/late-result fixtures and source review passed. A live Close Game acceptance result was not recorded for this intermediate candidate. The earlier AA62 game exit used Minecraft's normal on-screen Quit, not the new Close Game action.

In an isolated live launch, the 324A candidate automatically restored a deliberately corrupted asset to its official SHA-1 `9DD32387135EEFA7AB95996D52A5CA4CEC8A3B30` and started Minecraft 1.20.4 (Java PID 8072). The user explicitly asked to stop that behavior. **324A was an intermediate candidate, not a delivered release, and is superseded by the strict missing-only revision below.**

## Historical strict missing-only candidate (3BD1, superseded by F4D2)

This candidate retains the separate Player profile, compact native dialogs, fixed dark main window, one-row New/Play/Open actions, upload-or-default-purple-cube pack icons, and native graceful Close Game. At the user's explicit request:

- Automatic restoration of existing corrupt or modified game files is disabled. The separate Repair action is not present.
- A normal first-time installation still downloads verified missing files. Existing immutable artifacts are checked for known integrity mismatches and unsafe linked/inaccessible paths; mismatches stop preparation and preserve the affected existing file. New files are published without replacing existing files, including concurrent publication races.
- The existing-file rule applies to verified manifests, game client/libraries/assets, extracted natives and virtual resources, Java runtime components, loader artifacts and managed pack downloads. Legacy artifacts that provide no expected hash can be checked only against their available metadata; an existing file is not silently overwritten.
- Play stops with a clear integrity error rather than launching Minecraft against detected mismatched files. Ordinary preferences, saved game data, and explicitly chosen import/create operations remain distinct from immutable game downloads.

### Verification completed for exact 3BD1 candidate

- SHA-256 `3BD16A0F87A02FE4ED95E31C85576CEA61415F4F2B4B8FA901315E0A7AC84B1E`, **14,548,480 bytes**.
- Formatting and release build passed. **92 tests** passed (90 library + 2 executable).
- Independent strict-file-handling and visual review passed; all ten exact Windows PE logo resource sizes and bytes matched the supplied ICO.
- Actual isolated strict-play test: [39 main](qa/design_after/39-strict-final-main.png), [40 integrity warning](qa/design_after/40-strict-no-restoration-error.png). A deliberately altered copy of an 86-byte asset had SHA-1 `314428478150882A4B7F72F87ADC8BB37C4C5EF1`. One Play click produced the integrity error, did not launch Java, left that exact altered asset hash unchanged, and preserved the existing QA world.
- Fresh missing-only installation and real gameplay passed in isolated QA: one Play click for Minecraft **1.20.4 / Fabric 0.20.1**, 3,790 verified assets, and 405 Java runtime files (Microsoft OpenJDK **17.0.21.1**). Actual in-world Close Game stopped the game normally and saved the world (nine region files retained); the natural Minecraft Quit path also passed. [41 running Close Game](qa/design_after/41-strict-running-close.png), [43 fresh world](qa/design_after/43-strict-fresh-world.png).
- The user's actual Downloads .mrpack archive was imported into isolated QA data: Minecraft **1.21.5 / Fabric 0.16.14**, all **95/95** declared files verified by size, SHA-1 and SHA-512 (355,871,093 bytes total), 78 archive overrides, deterministic default cube. [42 successful import](qa/design_after/42-downloads-mrpack-import.png). The source archive remained unchanged, SHA-256 `3B181094A310D7943C0FE9151F5BB1BC9C774CA6C7469230202C05539CDFDDD5`. The imported third-party mods were not executed.

3BD1 is historical acceptance evidence for the strict missing-only implementation, not the delivered Desktop revision. Live Ely.by credentials/authentication and Forge, NeoForge, and Quilt end-to-end checks remain unexercised. No 3BD1 VirusTotal scan or upload was performed; the historical AA62 result cannot be attributed to it.

## Historical Windows release (F4D2)

- Desktop executable: `%USERPROFILE%\Desktop\FTX.exe`, **14,546,944 bytes**, SHA-256 `F4D2571F54D3BB211A653898B7483CC391062C0F434F25788B7DE35695E2B97F`. Previous AA62 Desktop EXE rollback retained at `qa\design_rollback\20261227-170629-051-ux-final-desktop\FTX.exe`.
- Formatting, release build and **93 tests** passed (91 library + 2 executable). Independent PE resource check verified **10/10** exact supplied logo images. Designer's final visual-only review: **24/24**, not a technical/security score. [44 final Running badge](qa/design_after/44-final-running-badge.png).
- The exact F4D2 candidate repeated the no-automatic-restoration test successfully. Real cached gameplay and in-world graceful Close Game passed; the world saved and the launcher returned to Ready. The previously imported pack was visible, and all 95 declared files were rehashed successfully. [45 final imported pack](qa/design_after/45-final-import-visible.png). Its third-party mods/runtime were not launched or executed; the fresh Fabric 1.20.4 game and actual archive import tests above apply to 3BD1.
- A local Microsoft Defender custom scan of the exact F4D2 Desktop executable completed with **exit code 0, no threats** and unchanged SHA-256. [Scan evidence](qa/defender-F4D2-final-scan.txt). This is a local scanner result, not a guarantee of safety.
- Original Python source and existing AppData remained preserved. New download/import and world-save acceptance tests used isolated QA data.

**Direct Desktop acceptance (exact F4D2) passed:** [46 Desktop launcher](qa/design_after/46-final-desktop-main.png), [47 actual Minecraft title](qa/design_after/47-final-desktop-minecraft.png). The delivered EXE started directly (PID 21280), without a data-root override, using the actual default AppData data root and Offline Player. The known Minecraft 1.20.4 / Fabric 0.20.1 QA pack had zero local/managed mods. One Play click opened the real Minecraft/Fabric title screen (Java PID 21396) using the bundled AppData Java. Natural Quit ended normally (Stopping, no fatal errors); the launcher returned to Ready/Play, then custom X closed it. Both processes were absent afterward. The previous AppData QA world was not entered or changed; its four region files were preserved. The Desktop EXE remained exactly 14,546,944 bytes with SHA-256 `F4D2571F54D3BB211A653898B7483CC391062C0F434F25788B7DE35695E2B97F`. This direct Desktop check did not execute imported third-party mods. Live Ely.by credentials/authentication and Forge, NeoForge, and Quilt end-to-end remain unexercised.

No new VirusTotal upload or scan was authorized or performed. The prior AA62 manual report (1/69, Trapmine generic label) is historical only and does not apply to F4D2.
