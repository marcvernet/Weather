#!/usr/bin/env python3
"""Inline the crate download list into the Flatpak manifest.

Instead of committing 170 MB of crate sources to git, the Flatpak build lets
flatpak-builder itself download each crate from static.crates.io, pinned to
the exact version in Cargo.lock and verified against the sha256 cargo
recorded. The sandboxed `cargo build --offline` then sees a complete ./vendor
and never touches the network — the standard hermetic build for Rust apps.

The list lives as sources entries inside
build-aux/flatpak/com.github.marcvernet.Weather.json (inlined, not via a
"generated" file, because flatpak-builder in the field — e.g. the
org.flatpak.Builder app — does not necessarily support that key).

Run this — and commit the manifest — whenever Cargo.lock changes.
./install.sh refreshes ./vendor and calls this automatically; by hand:

    cargo vendor vendor          # in the SDK, see README "Quick dev loop"
    python3 build-aux/gen-cargo-sources.py
"""
import json
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
LOCK = ROOT / "Cargo.lock"
VENDOR = ROOT / "vendor"
MANIFEST = HERE / "flatpak" / "com.github.marcvernet.Weather.json"
CRATES_IO = "https://static.crates.io/crates"


def crate_sources():
    packages = [p for p in tomllib.loads(LOCK.read_text())["package"]
                if "source" in p]
    non_registry = [p for p in packages if "registry+" not in p["source"]]
    if non_registry:
        sys.exit("only crates.io sources are supported (no git/path deps): "
                 + ", ".join(p["name"] for p in non_registry))
    if not VENDOR.is_dir():
        sys.exit("vendor/ missing — run ./install.sh (or cargo vendor) first")

    sources, missing = [], []
    for pkg in sorted(packages, key=lambda p: (p["name"], p["version"])):
        name, version = pkg["name"], pkg["version"]
        want = pkg.get("checksum", "")
        if len(want) != 64:
            sys.exit(f"{name} {version}: no checksum in Cargo.lock")
        # cargo vendor names directories vendor/<name>, but a crate with two
        # versions in the lock also gets vendor/<name>-<version>. Match the
        # package hash against Cargo.lock so the right tree is picked — and
        # use the lockfile's checksum as the download sha256: it is the
        # authoritative .crate hash, the one cargo itself verifies against.
        found = False
        for d in (VENDOR / name, VENDOR / f"{name}-{version}"):
            f = d / ".cargo-checksum.json"
            if f.is_file() and json.loads(f.read_text()).get("package") == want:
                found = True
                break
        if not found:
            missing.append(f"{name} {version}")
            continue
        # flatpak-builder unpacks each .crate (a gzipped tarball) into dest
        # with the archive's single top-level directory stripped — so dest is
        # exactly vendor/<name>-<version>. "archive"/"inline" source types are
        # what production Flathub Rust manifests use (cf. the format emitted
        # by flatpak-cargo-generator). cargo only needs .cargo-checksum.json
        # to carry the package hash; an empty files map is accepted.
        sources.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"{CRATES_IO}/{name}/{name}-{version}.crate",
            "sha256": want,
            "dest": f"vendor/{name}-{version}",
        })
        sources.append({
            "type": "inline",
            "contents": json.dumps({"package": want, "files": {}}),
            "dest": f"vendor/{name}-{version}",
            "dest-filename": ".cargo-checksum.json",
        })

    if missing:
        sys.exit("vendor/ is out of date, missing: " + ", ".join(missing)
                 + " — refresh it (./install.sh does this) and re-run")
    return len(packages), sources


def main() -> int:
    count, crates = crate_sources()
    manifest = json.loads(MANIFEST.read_text())
    module = next(m for m in manifest["modules"] if m["name"] == "Weather")
    # Keep the hand-written project source (the directory copy); everything
    # else in the list is ours to regenerate.
    keep = [s for s in module["sources"] if s.get("type") == "dir"]
    if len(keep) != 1:
        sys.exit("manifest has lost its dir source — refusing to rewrite")
    module["sources"] = keep + crates
    MANIFEST.write_text(json.dumps(manifest, indent=4) + "\n")
    print(f"{MANIFEST.relative_to(ROOT)}: {count} crates inlined "
          f"({len(crates)} download sources)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
