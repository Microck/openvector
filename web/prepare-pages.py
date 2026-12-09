"""Prepare a built web/dist bundle for Cloudflare Pages (25 MiB per-file limit)."""
import argparse
import hashlib
from pathlib import Path

LIMIT = 25 * 1024 * 1024
CHUNK = 20 * 1024 * 1024


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path, help="Path to built web bundle directory")
    parser.add_argument("--commit", default="", help="Git commit SHA for archive instructions")
    args = parser.parse_args()

    root = args.bundle.resolve()
    archive = root / "licenses" / "openvector-source.tar.gz"
    if archive.is_file() and archive.stat().st_size > LIMIT:
        original = archive.read_bytes()
        sha = hashlib.sha256(original).hexdigest()
        parts = []
        for idx, start in enumerate(range(0, len(original), CHUNK), 1):
            part = archive.with_name(f"{archive.name}.part-{idx:02d}")
            part.write_bytes(original[start : start + CHUNK])
            parts.append(part.name)

        joined_names = " ".join(parts)
        header = (
            f"Complete corresponding source for OpenVector web build {args.commit}.\n\n"
            if args.commit
            else "Complete corresponding source for OpenVector web build.\n\n"
        )
        (root / "licenses" / "SOURCE-ARCHIVE.txt").write_text(
            header
            + "The full gzip archive is split because Cloudflare Pages limits each file to 25 MiB.\n"
            + "Download all parts into the same directory, then reassemble and verify:\n\n"
            + f"cat {joined_names} > openvector-source.tar.gz\n"
            + "shasum -a 256 openvector-source.tar.gz\n\n"
            + f"Expected SHA-256: {sha}\n\n"
            + "Extract with: tar -xzf openvector-source.tar.gz\n"
            + "Build instructions are in web/README.md. No source files were omitted.\n",
            encoding="utf-8",
            newline="\n",
        )
        archive.unlink()

        editor_html = root / "editor" / "index.html"
        if editor_html.is_file():
            editor_html.write_text(
                editor_html.read_text(encoding="utf-8").replace(
                    'type="application/gzip" title="OpenVector source" href="/licenses/openvector-source.tar.gz"',
                    'type="text/html" title="OpenVector source" href="/licenses/"',
                ),
                encoding="utf-8",
                newline="\n",
            )

        licenses_dir = root / "licenses"
        files = sorted(
            p.relative_to(licenses_dir).as_posix()
            for p in licenses_dir.rglob("*")
            if p.is_file() and p.name != "index.html"
        )
        (licenses_dir / "index.html").write_text(
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">"
            "<title>OpenVector licenses and source</title>"
            "<h1>OpenVector licenses and source</h1>"
            f"<p>The complete source archive is split into {len(parts)} parts. "
            'Read <a href="SOURCE-ARCHIVE.txt">the download, reassembly and verification instructions</a>.</p>'
            "<ul>"
            + "".join(f'<li><a href="{name}">{name}</a></li>' for name in files)
            + "</ul></html>\n",
            encoding="utf-8",
            newline="\n",
        )
        print(f"Split source archive ({len(original)} bytes) into {len(parts)} parts; SHA-256 {sha}")

    oversized = [
        (str(p.relative_to(root)), p.stat().st_size)
        for p in root.rglob("*")
        if p.is_file() and p.stat().st_size > LIMIT
    ]
    if oversized:
        raise SystemExit(f"Files exceed Cloudflare Pages 25 MiB limit: {oversized}")
    print(f"Verified Pages bundle at {root}: all files <= 25 MiB")


if __name__ == "__main__":
    main()
