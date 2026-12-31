<p align="center"><a href="README.md">Русский</a> | English</p>

<h1 align="center">FTX</h1>

<p align="center">
  <img src="assets/logo.png" alt="FTX logo" width="96">
</p>

<p align="center">
  <strong>A native Minecraft Java Edition launcher for Windows.</strong>
</p>

<p align="center"><strong>Your game. Nothing extra.</strong></p>

<p align="center">FTX simplifies launching and setting up Minecraft, so nothing distracts you from the game itself.</p>

FTX brings Minecraft version installation, modpack management, and game launching together in one application. The launcher is written in Rust and has its own graphical interface.

I am the sole developer and primary maintainer of FTX. I plan to use Codex to expand automated test coverage, investigate and fix bugs, and improve release validation.

## Main screen

<p align="center">
  <img src="assets/main-screen.png" alt="FTX launcher main screen" width="900">
</p>

<!-- To replace the screenshot, update assets/main-screen.png. -->

## About the project

This repository contains the source code, interface assets, Russian and English translations, Windows build scripts, and tests.

## Features

- **Minecraft versions:** install and launch release versions and snapshots.
- **Modpacks and mods:** separate instances for Fabric, Forge, NeoForge, and Quilt; import Modrinth modpacks in the `.mrpack` format and add local JAR files.
- **Java management:** automatically discover a suitable Java installation or install the runtime required by the selected Minecraft version.
- **Accounts:** use a local offline profile or sign in with Ely.by for supported servers and skins.
- **Game libraries:** choose where Minecraft is stored, with separate folders for worlds, settings, and mods.
- **Settings:** configure memory allocation, the Java path, the game file location, and the interface language.
- **Download verification:** verify game file integrity, resume incomplete installations, and repair a damaged Java runtime installed by the launcher.

## Quick start

1. Get a prebuilt FTX executable for Windows or [build it](#build).
2. Run `ftx.exe` and select a game folder under **Settings → Game**.
3. Choose a Minecraft version or create a modpack.
4. Install the required files, then click **Play**.

An internet connection is required for the first installation, retrieving the version list, signing in, and downloading missing components. Once the game is fully installed, it can be launched offline. FTX is an independent Minecraft launcher.

## Build

### Requirements

- Windows x64.
- Rust with Cargo and the `x86_64-pc-windows-msvc` target.
- Visual Studio 2022 or Visual Studio Build Tools 2022 with the **Desktop development with C++** workload and Windows SDK installed.
- An internet connection for the initial dependency download if the dependencies are not already cached locally.

Check the installed toolchain:

```powershell
rustc --version
cargo --version
rustc -vV
```

The `host` field in the output of the last command should contain `x86_64-pc-windows-msvc`.

### First build and launch

Open PowerShell in the project root, where `Cargo.toml` and `build.ps1` are located. The script automatically configures the Visual Studio build environment and the required linker.

```powershell
.\build.ps1 -Mode release -Online
```

The compiled executable is located at `target\release\ftx.exe`. You can run it directly or move it to your desktop. Interface images and translation dictionaries are embedded in the EXE.

To run the launcher in development mode, use **Developer PowerShell for VS 2022** or **x64 Native Tools Command Prompt for VS 2022**:

```powershell
cargo run
```

If Cargo reports that it cannot find `link.exe`, check that the C++ build tools are installed and run the command from the Visual Studio developer environment or through `build.ps1`.

### Reproducible local builds

The `build.ps1` script configures the Visual Studio environment without changing global system settings.

```powershell
.\build.ps1 -Mode check
.\build.ps1 -Mode test
.\build.ps1 -Mode release-test
.\build.ps1 -Mode debug
.\build.ps1 -Mode release
```

| Mode | Purpose |
| --- | --- |
| `check` | Check compilation without producing a final EXE |
| `test` | Run tests in development mode |
| `release-test` | Run tests with release build optimizations |
| `debug` | Build a debug EXE |
| `release` | Build an optimized EXE and update the release manifest |

The build uses `Cargo.lock` and runs offline by default. The `-Online` option allows Cargo to download missing dependencies; `-Jobs 4`, for example, limits the number of parallel build jobs to four.

If a suitable project-local Windows SDK is available in `.toolchain\sdk`, the script can use it instead of the system SDK. The local SDK is required only for building and is not included in the EXE or game files.

## Technologies

| Component | Technology |
| --- | --- |
| Language | Rust, 2024 edition |
| Graphical interface | eframe / egui |
| HTTP requests | reqwest |
| JSON | serde |
| Archive handling | zip |
| System functions | Windows API |

Java is needed to run the selected Minecraft version, not the launcher interface.

## Data storage

By default, FTX stores its data in `%APPDATA%\FTX` (Roaming AppData), regardless of where the EXE is located.

- `config\config.json` — launcher settings.
- `minecraft_data\` — Minecraft versions, shared assets, libraries, Java, and profiles.
- `modpacks\` — modpack metadata, separate game directories, and shared runtimes.

To use a different launcher data directory, pass the `--data-dir PATH` argument. The original Python project and its data are not overwritten.

The game installation folder can be selected under **Settings → Game**. The selected library retains its versions and separate instances after a restart. Switching libraries does not move or delete worlds: return to the previous path to access them again. Accounts and launcher settings remain in the original data directory.

Installation and launching are separate actions. Installation prepares missing components and reuses a compatible Java runtime where possible, including from previous launcher directories. Minecraft does not launch automatically when installation finishes.

A damaged Java runtime installed by FTX can be repaired automatically; system-installed Java, worlds, and mods are not replaced in the process. Other known game file corruption prevents the game from launching. Ely.by mode may require you to sign in to your account.

New modpacks select the latest compatible stable mod loader version. Imported `.mrpack` files retain the mod loader version specified in the pack. Local JAR files can be added through the context menu of an existing modpack. Vanilla uses a grass block image, and custom modpack cover images are preserved.

## Testing

To test installation and launching from the command line, use a separate data directory. These commands do not load the user's saved account:

```powershell
cargo run -- --data-dir D:\ftx-qa --install 1.21.5
cargo run -- --data-dir D:\ftx-qa --play 1.21.5
cargo test
```

The first command prepares the Minecraft and Java files without launching the game. The second verifies the installation and launches the selected version with the local offline profile **Player**. The process exits when the game closes.

An internet connection is required for tests that need version catalogs or missing components. Offline launching requires a complete local installation.

## Current local build

The release build script creates `release-manifest.json` alongside the compiled EXE. The manifest contains the Cargo package version, file size, SHA-256 checksum, compiler and SDK versions, target platform, Cargo.lock checksum, build mode, and build options.

The build script automatically updates the summary in the Russian README after verifying the executable. The English summary below reflects the current local build. The existence of a local build does not mean that the same EXE has been published or tested against every Minecraft version.

<!-- release:begin -->
- Product version: 0.1.0
- Windows executable: ftx.exe (15859712 bytes, x86_64-pc-windows-msvc)
- SHA-256: C5D46848EFE1AE7A745BD47FCFCC50AB9D9B060E57187AD75227A86018DAD8EF
<!-- release:end -->

Use `build.ps1` rather than Cargo directly to prepare a release for distribution. The script remaps machine-specific paths during compilation and enables reproducible MSVC linking. Byte-for-byte identical builds also require identical source code, dependencies, toolchains, and Windows SDK versions. The results of previous checks are available in the [release history](RELEASE-HISTORY.md).

## Project structure

| Path | Purpose |
| --- | --- |
| `src/ui/` | Graphical interface |
| `src/backend/` | Catalog, downloads, and component installation |
| `src/modpacks/` | Modpack imports, mods, and cover images |
| `src/auth.rs` | Accounts and authentication |
| `src/java.rs` | Java discovery and runtime management |
| `src/launch.rs` | Game launching |
| `assets/` | Logo and graphical assets |
| `locales/` | Russian and English languages |
| `tests/` | Integration tests |
| `scripts/` | Release helper scripts |
| `build.ps1` | Windows build script |
| `Cargo.toml` | Package configuration and dependencies |
| `Cargo.lock` | Locked dependency versions |

## Feedback and contributing

When reporting a bug, include the FTX version, Minecraft version, mod loader (if used), Windows version, steps to reproduce the issue, and the relevant log excerpt. Remove passwords, tokens, and other personal data before publishing logs.

When making changes, update the relevant tests and translations. Before submitting changes, run the checks described in the build section.
