#!/usr/bin/env python3
"""Update package version across Cargo.toml, Cargo.lock, and arch/PKGBUILD."""

import pathlib
import re
import sys


def replace_once(path: str, pattern: str, replacement: str) -> None:
    file_path = pathlib.Path(path)
    updated, count = re.subn(
        pattern, replacement, file_path.read_text(), count=1, flags=re.MULTILINE
    )
    if count != 1:
        sys.exit(f"failed to update version in {path}")
    file_path.write_text(updated)


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(f"usage: {sys.argv[0]} <version>")
    version = sys.argv[1]
    replace_once("Cargo.toml", r'^version = "[^"]+"', f'version = "{version}"')
    replace_once(
        "Cargo.lock",
        r'(name = "ain"\nversion = ")[^"]+(")',
        rf"\g<1>{version}\g<2>",
    )
    replace_once("arch/PKGBUILD", r"^pkgver=.*", f"pkgver={version}")
    replace_once("arch/PKGBUILD", r"^pkgrel=.*", "pkgrel=1")


if __name__ == "__main__":
    main()
