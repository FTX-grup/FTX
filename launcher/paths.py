"""Resolve installed paths relative to the launcher, independent of working directory."""
from pathlib import Path

APP_DIR = Path(__file__).resolve().parent.parent
ASSETS_DIR = APP_DIR / "assets"
CONFIG_PATH = APP_DIR / "config" / "config.json"
MINECRAFT_DIR = APP_DIR / "minecraft_data"
MODPACKS_DIR = APP_DIR / "modpacks"
