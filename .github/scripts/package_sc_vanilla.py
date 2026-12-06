#!/usr/bin/env python3
"""Discover, build, package, and validate all plugins under crates/sc_vanilla.

Each plugin is packaged into `<name>.scplugin` (a ZIP archive containing
`manifest.json` and the platform-specific native library name expected by
`crates/sc_plugin/src/loader.rs`: `plugin.so`, `plugin.dylib`, or `plugin.dll`).
"""

import argparse
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from typing import Dict, List, Optional, Tuple

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 fallback
    tomllib = None

FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)

MACHO_MAGICS = (
    b"\xcf\xfa\xed\xfe",  # MH_MAGIC_64 (little-endian)
    b"\xce\xfa\xed\xfe",  # MH_MAGIC (little-endian)
    b"\xfe\xed\xfa\xcf",  # MH_CIGAM_64 (big-endian)
    b"\xfe\xed\xfa\xce",  # MH_CIGAM (big-endian)
    b"\xca\xfe\xba\xbe",  # FAT_MAGIC
    b"\xbe\xba\xfe\xca",  # FAT_CIGAM
)


def parse_cargo_toml_minimal(cargo_path: Path) -> Tuple[str, Optional[str], List[str]]:
    """Return (package_name, lib_name, crate_types) from Cargo.toml."""
    text = cargo_path.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(text)
        pkg_name = data.get("package", {}).get("name")
        if not pkg_name:
            raise SystemExit(f"missing [package].name in {cargo_path}")
        lib_section = data.get("lib", {})
        lib_name = lib_section.get("name")
        crate_types = list(lib_section.get("crate-type", []))
        return pkg_name, lib_name, crate_types

    # Lightweight fallback for Python < 3.11.
    stripped = "\n".join(line.split("#", 1)[0] for line in text.splitlines())
    pkg_match = re.search(r"(?m)^\[package\]\s*$(.*?)(?=^\[|\Z)", stripped, re.S)
    pkg_body = pkg_match.group(1) if pkg_match else ""
    name_match = re.search(r'(?m)^name\s*=\s*"([^"]+)"', pkg_body)
    pkg_name = name_match.group(1) if name_match else None
    if not pkg_name:
        raise SystemExit(f"missing [package].name in {cargo_path}")

    lib_match = re.search(r"(?m)^\[lib\]\s*$(.*?)(?=^\[|\Z)", stripped, re.S)
    lib_body = lib_match.group(1) if lib_match else ""
    lib_name_match = re.search(r'(?m)^name\s*=\s*"([^"]+)"', lib_body)
    lib_name = lib_name_match.group(1) if lib_name_match else None
    crate_types_match = re.search(r"crate-type\s*=\s*\[(.*?)\]", lib_body, re.S)
    crate_types = re.findall(r'"([^"]+)"', crate_types_match.group(1)) if crate_types_match else []
    return pkg_name, lib_name, crate_types


def detect_target_os(target: Optional[str]) -> str:
    """Map Rust target triple (or host platform) to 'linux', 'macos', or 'windows'."""
    if target:
        lower = target.lower()
        if "windows" in lower:
            return "windows"
        if "apple-darwin" in lower or "darwin" in lower:
            return "macos"
        if "linux" in lower:
            return "linux"
        raise SystemExit(f"unsupported target triple: {target}")

    if sys.platform.startswith("win"):
        return "windows"
    if sys.platform == "darwin":
        return "macos"
    if sys.platform.startswith("linux"):
        return "linux"
    raise SystemExit(f"unsupported host platform: {sys.platform}")


def platform_library_spec(target_os: str) -> Tuple[str, str, str]:
    """Return (archive_entry_name, cdylib_prefix, cdylib_ext) for target_os."""
    if target_os == "windows":
        return "plugin.dll", "", "dll"
    if target_os == "macos":
        return "plugin.dylib", "lib", "dylib"
    if target_os == "linux":
        return "plugin.so", "lib", "so"
    raise SystemExit(f"unsupported target OS: {target_os}")


def discover_sc_vanilla_plugins(repo_root: Path) -> List[Dict[str, object]]:
    """Find all cdylib plugin crates with manifest.json under crates/sc_vanilla."""
    sc_vanilla_dir = repo_root / "crates" / "sc_vanilla"
    if not sc_vanilla_dir.is_dir():
        raise SystemExit(f"crates/sc_vanilla not found at {sc_vanilla_dir}")

    plugins = []
    for cargo_path in sorted(sc_vanilla_dir.rglob("Cargo.toml")):
        crate_dir = cargo_path.parent
        manifest_path = crate_dir / "manifest.json"
        if not manifest_path.is_file():
            continue

        pkg_name, lib_name, crate_types = parse_cargo_toml_minimal(cargo_path)
        if "cdylib" not in crate_types:
            continue

        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        plugin_name = manifest.get("name")
        kind = manifest.get("kind", "cabi")
        if not plugin_name:
            raise SystemExit(f"missing 'name' in {manifest_path}")
        if kind not in ("rust", "cabi"):
            raise SystemExit(f"unexpected plugin kind '{kind}' in {manifest_path}")

        stem = (lib_name or pkg_name).replace("-", "_")
        plugins.append(
            {
                "plugin_name": plugin_name,
                "package_name": pkg_name,
                "lib_stem": stem,
                "kind": kind,
                "cargo_toml": cargo_path,
                "manifest_json": manifest_path,
            }
        )

    if not plugins:
        raise SystemExit(f"no cdylib plugins with manifest.json found under {sc_vanilla_dir}")
    return plugins


def write_scplugin_archive(
    out_path: Path,
    manifest_bytes: bytes,
    lib_entry_name: str,
    lib_bytes: bytes,
) -> None:
    """Write a deterministic .scplugin ZIP archive."""
    out_path.parent.mkdir(parents=True, exist_ok=True)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
        for entry_name, payload in (
            ("manifest.json", manifest_bytes),
            (lib_entry_name, lib_bytes),
        ):
            info = zipfile.ZipInfo(entry_name, date_time=FIXED_ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, payload)
    out_path.write_bytes(buf.getvalue())


def validate_scplugin(scplugin_path: Path, expected_name: str, target_os: str) -> None:
    """Validate archive structure, manifest fields, and binary magic bytes."""
    expected_entry, _, _ = platform_library_spec(target_os)
    with zipfile.ZipFile(scplugin_path, "r") as zf:
        names = zf.namelist()
        if sorted(names) != sorted(["manifest.json", expected_entry]):
            raise SystemExit(
                f"{scplugin_path}: expected ['manifest.json', '{expected_entry}'], got {names}"
            )
        manifest = json.loads(zf.read("manifest.json").decode("utf-8"))
        if manifest.get("name") != expected_name:
            raise SystemExit(
                f"{scplugin_path}: manifest name mismatch: {manifest.get('name')} != {expected_name}"
            )
        if manifest.get("kind", "cabi") not in ("rust", "cabi"):
            raise SystemExit(f"{scplugin_path}: invalid manifest kind {manifest.get('kind')}")

        lib_data = zf.read(expected_entry)
        if len(lib_data) < 4:
            raise SystemExit(f"{scplugin_path}: {expected_entry} is too small ({len(lib_data)} bytes)")
        head = lib_data[:4]
        if target_os == "windows":
            if head[:2] != b"MZ":
                raise SystemExit(f"{scplugin_path}: {expected_entry} is not a PE DLL ({head!r})")
        elif target_os == "linux":
            if head != b"\x7fELF":
                raise SystemExit(f"{scplugin_path}: {expected_entry} is not an ELF shared object ({head!r})")
        elif target_os == "macos":
            if head not in MACHO_MAGICS:
                raise SystemExit(f"{scplugin_path}: {expected_entry} is not Mach-O ({head!r})")

    print(
        f"validated {scplugin_path.name}: target_os={target_os} "
        f"entry={expected_entry} size={len(lib_data)} bytes"
    )


def build_and_package(
    repo_root: Path,
    target: Optional[str],
    out_dir: Path,
    skip_build: bool,
) -> None:
    target_os = detect_target_os(target)
    lib_entry_name, lib_prefix, lib_ext = platform_library_spec(target_os)
    plugins = discover_sc_vanilla_plugins(repo_root)

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or (repo_root / "target"))
    release_dir = target_dir / target / "release" if target else target_dir / "release"

    for plugin in plugins:
        cargo_toml: Path = plugin["cargo_toml"]  # type: ignore[assignment]
        manifest_json: Path = plugin["manifest_json"]  # type: ignore[assignment]
        plugin_name: str = plugin["plugin_name"]  # type: ignore[assignment]
        lib_stem: str = plugin["lib_stem"]  # type: ignore[assignment]

        if not skip_build:
            cmd = [
                "cargo",
                "build",
                "--release",
                "--manifest-path",
                str(cargo_toml),
            ]
            if target:
                cmd.extend(["--target", target])
            print("running:", " ".join(cmd), flush=True)
            subprocess.run(cmd, cwd=repo_root, check=True)

        built_lib = release_dir / f"{lib_prefix}{lib_stem}.{lib_ext}"
        if not built_lib.is_file():
            raise SystemExit(f"expected compiled library not found: {built_lib}")

        out_path = out_dir / f"{plugin_name}.scplugin"
        write_scplugin_archive(
            out_path=out_path,
            manifest_bytes=manifest_json.read_bytes(),
            lib_entry_name=lib_entry_name,
            lib_bytes=built_lib.read_bytes(),
        )
        validate_scplugin(out_path, plugin_name, target_os)


def merge_macos_universal(dirs: List[Path], out_dir: Path) -> None:
    """Combine single-arch macOS .scplugin bundles into universal Mach-O .scplugin bundles."""
    if len(dirs) < 2:
        raise SystemExit("--lipo-from requires at least 2 directories")
    if shutil.which("lipo") is None:
        raise SystemExit("'lipo' tool not found; --lipo-from must run on macOS")

    base_archives = sorted(dirs[0].glob("*.scplugin"))
    if not base_archives:
        raise SystemExit(f"no .scplugin files found in {dirs[0]}")

    out_dir.mkdir(parents=True, exist_ok=True)
    for base_archive in base_archives:
        name = base_archive.name
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            dylib_inputs: List[str] = []
            manifest_bytes: Optional[bytes] = None
            for idx, src_dir in enumerate(dirs):
                candidate = src_dir / name
                if not candidate.is_file():
                    raise SystemExit(f"missing {name} in {src_dir}")
                with zipfile.ZipFile(candidate, "r") as zf:
                    cur_manifest = zf.read("manifest.json")
                    if manifest_bytes is None:
                        manifest_bytes = cur_manifest
                    elif manifest_bytes != cur_manifest:
                        raise SystemExit(f"manifest.json mismatch for {name} in {src_dir}")
                    dylib_path = tmp_path / f"plugin_{idx}.dylib"
                    dylib_path.write_bytes(zf.read("plugin.dylib"))
                    dylib_inputs.append(str(dylib_path))

            universal_dylib = tmp_path / "plugin.dylib"
            subprocess.run(
                ["lipo", "-create", *dylib_inputs, "-output", str(universal_dylib)],
                check=True,
            )
            archs_out = subprocess.check_output(
                ["lipo", "-archs", str(universal_dylib)], text=True
            ).strip()
            print(f"merged {name} universal dylib archs: {archs_out}")

            assert manifest_bytes is not None
            out_path = out_dir / name
            write_scplugin_archive(
                out_path=out_path,
                manifest_bytes=manifest_bytes,
                lib_entry_name="plugin.dylib",
                lib_bytes=universal_dylib.read_bytes(),
            )
            manifest = json.loads(manifest_bytes.decode("utf-8"))
            validate_scplugin(out_path, manifest["name"], "macos")


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Build and package crates/sc_vanilla plugins into .scplugin archives."
    )
    parser.add_argument(
        "--target",
        default=None,
        help="Rust target triple (e.g. x86_64-unknown-linux-gnu, aarch64-apple-darwin, x86_64-pc-windows-msvc)",
    )
    parser.add_argument(
        "--out-dir",
        required=True,
        type=Path,
        help="Output directory for packaged .scplugin files",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Package already-built release binaries without running cargo build",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="Only list discovered sc_vanilla plugins and exit",
    )
    parser.add_argument(
        "--lipo-from",
        nargs="+",
        type=Path,
        help="Create macOS universal .scplugin bundles by merging plugin.dylib from these directories",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parents[2]
    if args.list:
        for p in discover_sc_vanilla_plugins(repo_root):
            print(f"{p['plugin_name']} (package={p['package_name']}, kind={p['kind']})")
        return

    if args.lipo_from:
        merge_macos_universal(args.lipo_from, args.out_dir)
        return

    build_and_package(
        repo_root=repo_root,
        target=args.target,
        out_dir=args.out_dir,
        skip_build=args.skip_build,
    )


if __name__ == "__main__":
    main()
