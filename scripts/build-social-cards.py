#!/usr/bin/env python3
"""Render the link-preview cards (og:image / twitter:image) for ramwarden.com.

The design lives in scripts/social-card.html and reuses the site's own sprites,
wordmark and city art. This script screenshots it at 1200x630 with headless
Chromium (or Chrome / Edge) and writes:

  web/assets/social/ramwarden-card.png     (index.html)
  web/assets/social/threatwarden-card.png  (threat.html)

Usage: python scripts/build-social-cards.py [--browser PATH]
After re-rendering, bump the ?v= query on og:image / twitter:image in both pages
so chat apps refetch the card.
"""
from __future__ import annotations

import argparse
import glob
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "scripts" / "social-card.html"
OUT = ROOT / "web" / "assets" / "social"
CARDS = {"ram": "ramwarden-card.png", "threat": "threatwarden-card.png"}
WIDTH, HEIGHT = 1200, 630


def find_browser() -> str:
    candidates = [os.environ.get("CHROME", "")]
    home = Path.home()
    for base in (home / "AppData/Local/ms-playwright", home / ".cache/ms-playwright",
                 home / "Library/Caches/ms-playwright"):
        candidates += sorted(glob.glob(str(base / "chromium-*/chrome-*/chrome*")), reverse=True)
    candidates += [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ]
    candidates += [shutil.which(n) or "" for n in ("chromium", "chromium-browser", "google-chrome", "chrome")]
    for c in candidates:
        if c and Path(c).is_file() and Path(c).stem.lower() in {"chrome", "chromium", "msedge", "google chrome", "chromium-browser", "google-chrome"}:
            return c
    sys.exit("No Chromium-family browser found; pass --browser or set CHROME.")


def render(browser: str, warden: str, out: Path) -> None:
    url = SOURCE.as_uri() + f"?warden={warden}"
    with tempfile.TemporaryDirectory() as profile:
        subprocess.run([
            browser, "--headless=new", "--disable-gpu", "--hide-scrollbars",
            "--allow-file-access-from-files", f"--user-data-dir={profile}",
            f"--window-size={WIDTH},{HEIGHT}", "--force-device-scale-factor=1",
            "--virtual-time-budget=3000", f"--screenshot={out}", url,
        ], check=True, capture_output=True, timeout=120)
    try:
        from PIL import Image
        with Image.open(out) as im:
            assert im.size == (WIDTH, HEIGHT), im.size
            im.convert("RGB").save(out, optimize=True)
    except ImportError:
        pass
    print(f"{out.relative_to(ROOT)}  {out.stat().st_size // 1024} KB")


def main() -> None:
    ap = argparse.ArgumentParser(description="Render the ramwarden.com link-preview cards.")
    ap.add_argument("--browser", help="Chromium-family executable")
    args = ap.parse_args()
    browser = args.browser or find_browser()
    OUT.mkdir(parents=True, exist_ok=True)
    for warden, name in CARDS.items():
        render(browser, warden, OUT / name)


if __name__ == "__main__":
    main()
