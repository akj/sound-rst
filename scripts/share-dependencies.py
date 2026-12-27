"""Give this worktree the dependencies that the main checkout has compiled.

Run it in a new worktree before the first build. It takes the compiled
third-party crates of the main checkout's debug build, most of them as hard
links, so they take little space and Cargo does not compile them again. It
never takes this repository's own crates: Cargo cannot tell one checkout's
from another's, and would run the other branch's tests. It also leaves tolk-sys
for Cargo to compile. Safe to run again; it adds only what is missing.
"""

import json
import os
import shutil
import subprocess
import sys
from collections import defaultdict
from pathlib import Path


def output(*command):
    return subprocess.check_output(command, text=True, encoding="utf-8")


def place(source, target):
    target.parent.mkdir(parents=True, exist_ok=True)
    if target.exists():
        return
    # The compiler replaces these two kinds of file and never writes into one.
    # A link to any other kind lets a build here change the main checkout's
    # file: Microsoft's linker writes into the .dll that is there.
    if source.suffix in (".rlib", ".rmeta"):
        try:
            os.link(source, target)
            return
        except FileNotFoundError:
            raise
        except OSError:
            pass  # Another drive: a copy still saves the time.
    shutil.copy2(source, target)


def main():
    here = Path(output("git", "rev-parse", "--show-toplevel").strip())
    worktrees = output("git", "worktree", "list", "--porcelain").splitlines()
    checkout = Path(worktrees[0].removeprefix("worktree "))
    source = checkout / "target/debug"
    target = here / "target/debug"
    if checkout.resolve() == here.resolve():
        sys.exit("This is the main checkout. Run this in a worktree.")
    # The build script of tolk-sys copies the DLLs that reach the screen reader
    # next to the program, outside its own folder, so it has to run here. An
    # earlier version of this script shared the crate without them: forget it.
    if not all((target / dll).exists() for dll in ("nvdaControllerClient64.dll", "SAAPI64.dll")):
        for unit in (target / ".fingerprint").glob("tolk-sys-*"):
            shutil.rmtree(unit)
    if not (source / ".fingerprint").is_dir():
        print(f"Nothing to share: {checkout} has no debug build.")
        return

    metadata = json.loads(
        output("cargo", "metadata", "--no-deps", "--format-version=1", "--manifest-path", str(here / "Cargo.toml"))
    )
    ours = {package["name"] for package in metadata["packages"]}

    # A compiled file's name ends in the id of its unit: libserde-<id>.rlib.
    files = defaultdict(list)
    for file in (source / "deps").iterdir():
        files[file.name.split(".")[0].rpartition("-")[2]].append(file)

    shared = 0
    for unit in (source / ".fingerprint").iterdir():
        package, _, id = unit.name.rpartition("-")
        done = target / ".fingerprint" / unit.name
        if package in ours or package == "tolk-sys" or done.exists():
            continue
        # The fingerprint tells Cargo that the unit is compiled. Read it first
        # and put it in place last, so a build in the main checkout, or a stop
        # half-way, leaves a unit that Cargo compiles again.
        partial = target / ".fingerprint-partial"
        shutil.rmtree(partial, ignore_errors=True)
        try:
            shutil.copytree(unit, partial)
            built = source / "build" / unit.name
            for file in files[id] + [f for f in built.rglob("*") if f.is_file()]:
                place(file, target / file.relative_to(source))
        except (FileNotFoundError, shutil.Error):
            continue  # The main checkout is compiling it now.
        done.parent.mkdir(exist_ok=True)
        partial.rename(done)
        shared += 1
    shutil.rmtree(target / ".fingerprint-partial", ignore_errors=True)
    print(f"Shared {shared} compiled dependencies from {checkout}.")


main()
