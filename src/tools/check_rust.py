"""Check a Windows application and its shared library with the application's dependencies."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


PACKAGES = {"gui": "weread-desktop", "worker": "weread-worker"}


def check(component: str) -> None:
    app = Path(__file__).resolve().parents[1] / f"rust-{component}"
    env = os.environ.copy()
    env.pop("CARGO_RESOLVER_LOCKFILE_PATH", None)
    env.setdefault("CARGO_TARGET_DIR", str(app / "target"))

    def cargo(*args: str, **extra: str) -> None:
        print("cargo", *args, flush=True)
        subprocess.run(["cargo", *args], cwd=app, env={**env, **extra}, check=True)

    cargo("fmt", "--all", "--check")
    cargo("fmt", "--manifest-path", "../rust-layout/Cargo.toml", "--check")
    lint = ("--all-targets", "--", "-D", "warnings")
    cargo("clippy", "--locked", *lint)

    # Selecting a path dependency with -p runs its tests but does not make it a
    # workspace member for Clippy. Lint it as the root crate. Cargo prunes the
    # app-only dependencies from a disposable copy of the lockfile (Cargo 1.97+).
    with tempfile.TemporaryDirectory(prefix="rust-layout-") as tmp:
        lock = shutil.copyfile(app / "Cargo.lock", Path(tmp) / "Cargo.lock")
        cargo(
            "clippy", "--offline", "--manifest-path", "../rust-layout/Cargo.toml",
            *lint, CARGO_RESOLVER_LOCKFILE_PATH=str(lock),
        )

    cargo("test", "--locked", "--package", PACKAGES[component], "--package", "weread-export-layout")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("component", choices=PACKAGES)
    try:
        check(parser.parse_args().component)
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
