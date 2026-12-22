<p align="center">
  <strong><a href="README.md">English</a></strong> | <a href="README.ru.md">Русский</a>
</p>

<p align="center">
  <img src="assets/readme/ftx-logo.png" alt="FTX logo" width="152">
</p>
<h1 align="center">FTX</h1>
<p align="center"><strong>A launcher for Minecraft Java Edition</strong></p>
<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#what-ftx-can-do">Features</a> ·
  <a href="#modpacks">Modpacks</a> ·
  <a href="#project-structure">Project structure</a>
</p>

FTX installs and launches versions of Minecraft Java Edition, selects a compatible Java runtime, and helps you keep the worlds and mods for each modpack in a separate folder. From the main window, you can launch a vanilla version, create your own modpack, or import a Modrinth file.

![The FTX main window with the Minecraft version selector and the Download button](assets/readme/ftx-main.jpg)

## Quick start

These commands are for Windows and Python 3.14. Run them in PowerShell from the project folder.

```powershell
py -3.14 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt
.\.venv\Scripts\python.exe -B main.py
```

1. Select a Minecraft version in the main window. You can enable snapshots in the settings.
2. Click **Download**. FTX will download the game client, libraries, and assets and select a compatible Java runtime.
3. When the button changes to **Play**, click it. The first time you launch a vanilla version, FTX will ask you to choose a shared or separate game folder.

An internet connection is required to refresh the catalog and download components. Once the game is ready, you can launch it with an offline profile.

## What FTX can do

| Feature | How it works |
| --- | --- |
| **Version catalog** | Combines local installations, modpacks, and versions from the Mojang catalog. You can search, filter with **Show installed versions only**, and refresh with `F5`. |
| **File verification** | Checks the installed game before launch. **Repair** downloads missing or damaged game files. |
| **Java** | Looks for a compatible Java installation on your computer and downloads a runtime from the Minecraft catalog if needed. You can also set the Java path manually. |
| **Player profile** | Supports offline mode with a local nickname and Ely.by sign-in with two-factor authentication. On compatible game versions, an Ely.by profile lets you use your skin and join servers that support Ely.by. |
| **Settings** | Russian and English interface languages, manual or automatic RAM allocation, and a choice of shared or separate game folders for vanilla versions. |

## Modpacks

The **+** button next to the version selector opens the modpack window. Each modpack has its own game folder for worlds, mods, and Minecraft settings.

### Create a modpack

1. Click **Create modpack**, enter a name, and choose an icon and a Minecraft version.
2. Choose **Vanilla** for a modpack without a mod loader or select **Fabric**, **Forge**, **NeoForge**, or **Quilt**. You can specify the exact compatible version of the loader.
3. If you select a loader, you can add local `.jar` mod files while creating the modpack.
4. Save the modpack. In the main window, click **Prepare modpack** to install any missing components, then click **Play**.

### Import from Modrinth

Open **Import .mrpack** and select a local Modrinth modpack file. FTX reads the Minecraft version, mod loader, and file list. Before importing, you can choose whether to include optional components. The launcher downloads the modpack files, verifies them against the archive metadata, and extracts the contents into a separate game folder.

## Project structure

FTX is written in Python. The interface uses **CustomTkinter**, **Pillow** handles images, and **Requests** handles downloads. FTX uses **minecraft-launcher-lib** to build the Minecraft launch command and work with mod loaders. Package versions are pinned in [requirements.txt](requirements.txt).

| Path | Contents |
| --- | --- |
| [`main.py`](main.py) | Launcher entry point. |
| [`launcher/ui/`](launcher/ui/) | Main window, version list, settings, and modpack dialogs. |
| [`launcher/core/`](launcher/core/) | Version catalog, game verification, Java selection, game launch, settings, and modpack storage. |
| [`launcher/downloads/`](launcher/downloads/) | File downloads and installation of Java and mod loader components. |
| [`launcher/auth/`](launcher/auth/) | Ely.by sign-in and optional session storage on Windows. |
| [`launcher/locales/`](launcher/locales/) | Russian and English interface translations. |
| [`assets/`](assets/) | Launcher icons and README images. |
| [`tests/`](tests/) | Automated checks for the catalog, downloads, modpacks, settings, and interface. |

### Where game data is stored

Paths are relative to the project folder. The launcher creates them as needed.

| Path | Contents |
| --- | --- |
| `minecraft_data/` | Installed versions, shared libraries and assets, and the shared game folder. Separate version profiles use `minecraft_data/profiles/<version>/`. |
| `modpacks/<modpack-folder>/` | Modpack metadata and icon. Game data is stored in the `game/` subfolder. |
| `modpacks/.runtime/` | Shared components used to launch modpacks, including game versions, libraries, and the Java runtime. |
| `config/config.json` | Local launcher settings. |
| `ftx.log` | Launcher log. The Minecraft log is at `logs/latest.log` inside the selected game folder. |

### Tests

```powershell
.\.venv\Scripts\python.exe -B -X utf8 -m unittest discover -s tests -v
```
