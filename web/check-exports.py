"""Compare downloads from the browser editor with native default exports."""
import argparse
import hashlib
import io
import os
import re
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

from PIL import Image
from playwright.sync_api import sync_playwright

FIXTURES = Path(__file__).resolve().parents[1] / "test/fixtures"
JPEG = FIXTURES / "browser-session-logo.jpeg"
PNG = FIXTURES / "browser-session-logo.png"

# One native automatic trace of JPEG. EMF uses a 960x960, 254x254 mm
# reference display. The EPS digest excludes only its variable date value.
FORMATS = {
    "ai":  (920, 178, "0602f1350bd7cb5dd9305377b21f639271835f3cb5e324082867b428d562d211"),
    "dxf": (1020, 178, "adf40000a69096955633ec76a6ed09eeaee6eee0810dccf123b693c380d1e2d6"),
    "emf": (1110, 178, "1d0fe86de5fef59b7fbfd3436367a8aa0213816bd8e958bf6e429e3654bf6cc3"),
    "eps": (920, 214, "f39cbd4c7dbae1b79aa7476d1580a36796677ae5458602aed990851acb197269"),
    "pdf": (1020, 214, "63fb32770606f7264e94bf8f28570f8c58b743209a7253c2f0486d5f30283e2f"),
    "svg": (1110, 214, "53e3505b92a2bd155e791d5e319c25b683305a674a5577fdcd37c9a4fc723122"),
}
# Native CoreSession with setSource/runAutomatic on PNG, BMP, then JPEG.
REUSED_SVG = "82a972aafc6bf9edcc527d778df306d686abf359bb879c6ce9e2409196cf8498"
BLUE = (47, 111, 236)
SELECTED = (36, 50, 79)


def wait_frame(page, condition, description):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        frame = Image.open(io.BytesIO(page.screenshot())).convert("RGB")
        value = condition(frame)
        if value:
            return value
        page.wait_for_timeout(80)
    raise AssertionError(f"Editor did not show {description}")


def open_editor(browser, url):
    page = browser.new_page(viewport={"width": 1180, "height": 760}, device_scale_factor=1)
    page.goto(url)
    if not page.evaluate("crossOriginIsolated"):
        raise AssertionError("The release is missing cross-origin isolation")
    wait_frame(page, lambda f: f.getpixel((55, 12)) == (49, 50, 56), "Open button")
    return page


def trace(page, source):
    with page.expect_file_chooser() as chooser:
        page.mouse.click(75, 18)
    chooser.value.set_files(str(source))
    wait_frame(page, lambda f: f.getpixel((891, 154)) == (49, 50, 56), "automatic mode")
    page.mouse.click(1020, 155)
    wait_frame(page, lambda f: f.getpixel((1070, 692)) == BLUE, "review step's Next button")
    page.mouse.click(1110, 702)
    wait_frame(page, lambda f: f.getpixel((890, 542)) == BLUE, "export panel")


def download(page, fmt):
    x, y, _ = FORMATS[fmt]
    # A download can arrive before the editor enables the format buttons again.
    wait_frame(page, lambda f: f.getpixel((x - 28, y)) in ((49, 50, 56), SELECTED),
               "enabled format button")
    page.mouse.click(x, y, delay=60)
    page.mouse.move(500, 400)
    wait_frame(page, lambda f: f.getpixel((x - 28, y)) == SELECTED, fmt.upper())
    # Format-specific options change the vertical position of Save vector.
    def save_row(frame):
        return next((row + 4 for row in range(460, 670)
                     if all(frame.getpixel((col, row)) == BLUE for col in (890, 1145))), None)

    row = wait_frame(page, save_row, "Save vector button")
    start = time.time()
    with page.expect_download(timeout=8000) as event:
        page.mouse.click(1020, row)
    if Path(event.value.suggested_filename).suffix != "." + fmt:
        raise AssertionError(f"Expected {fmt}, received {event.value.suggested_filename}")
    content = event.value.path().read_bytes()
    if fmt == "eps":
        dates = re.findall(rb"(?m)^%%CreationDate: ([^\r\n]+)", content)
        if len(dates) != 1:
            raise AssertionError("EPS must contain exactly one creation date")
        timestamp = datetime.strptime(dates[0].decode(), "%a %b %d %H:%M:%S %Y").replace(tzinfo=timezone.utc)
        if not int(start) <= timestamp.timestamp() <= time.time():
            raise AssertionError(f"Unexpected EPS creation date: {timestamp}")
        content = content.replace(b"%%CreationDate: " + dates[0], b"%%CreationDate: <runtime>", 1)
    return hashlib.sha256(content).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url")
    args = parser.parse_args()
    with sync_playwright() as playwright, tempfile.TemporaryDirectory() as tmp:
        browser = playwright.chromium.launch(executable_path=os.environ.get("CHROMIUM"),
            args=["--enable-unsafe-swiftshader", "--use-angle=swiftshader"])
        page = open_editor(browser, args.url)
        trace(page, JPEG)
        for fmt, (_, _, expected) in FORMATS.items():
            actual = download(page, fmt)
            if actual != expected:
                raise AssertionError(f"{fmt}: expected {expected}, got {actual}")
            print(f"{fmt.upper()} passed", flush=True)

        page.close()
        bmp = Path(tmp) / "logo.bmp"
        with Image.open(PNG) as pixels:
            pixels.save(bmp)
        page = open_editor(browser, args.url)
        for source in (PNG, bmp, JPEG):
            trace(page, source)
        actual = download(page, "svg")
        if actual != REUSED_SVG:
            raise AssertionError(f"Reused JPEG: expected {REUSED_SVG}, got {actual}")
        browser.close()
        print("Reused-session JPEG passed")


if __name__ == "__main__":
    main()
