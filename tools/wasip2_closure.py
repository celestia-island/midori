#!/usr/bin/env python3
"""Gate: the engine-free crates must compile for `wasm32-wasip2` with a clean closure.

Why this needs a gate: `midori-anim-core` (and every crate that joins it) exists
so the animation maths can run where Bevy does not — a browser-side renderer on
the component model. That holds only while the crate's `wasm32-wasip2` dependency
closure carries none of the bindgen family and no Bevy. A manifest edit that adds
`bevy = ...` to `[dependencies]` (instead of behind the optional feature) shows
up as nothing in the lock and compiles fine natively, and every other check
stays green — measured in the W1 spike, where `midori-plugin-anim`'s closure
held 47 bindgen lines and the wasip2 build failed inside `wgpu-hal`.

Scope is the delivery set, not the workspace: `ENGINE_FREE` names the crates
that promise to compile on wasip2. The check is two-fold and both halves bite:
`cargo tree --target wasm32-wasip2` for the forbidden set, and a real
`cargo build --target wasm32-wasip2 --lib` so a closure that is clean on paper
but does not compile is still red.

Usage:
    python3 tools/wasip2_closure.py --check
    python3 tools/wasip2_closure.py --selftest

Exit codes:
    0   every engine-free crate has a clean closure and builds
    1   a forbidden package is reachable, or a build failed
    2   could not run (cargo missing, tree failed, target not installed)
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = os.environ.get("MIDORI_CARGO_BIN", "/mnt/work/runner-shared/cargo-home/bin")
TARGET = "wasm32-wasip2"

#: The crates that promise to compile without the engine. A new one is a
#: decision; adding it here is what makes the promise checked.
ENGINE_FREE = ("midori-anim-core", "midori-scene", "midori-web")

#: D6's set (`_reports/tairitsu-hikari-wasi-browser-20261121/PLAN.md`), plus
#: the engine itself: a closure that reaches Bevy reaches bindgen.
FORBIDDEN = ("wasm-bindgen", "wasm-bindgen-futures", "js-sys", "web-sys", "chrono", "bevy")

EXIT_OK, EXIT_FAILED, EXIT_ENV = 0, 1, 2


def cargo() -> str:
    """`cargo` as the gate finds it: the bin directory goes on PATH first, so
    the subcommands live beside it are found too, and the binary itself comes
    from wherever PATH has it (on this host `/usr/local/bin`, not the home)."""
    os.environ["PATH"] = CARGO + os.pathsep + os.environ.get("PATH", "")
    return "cargo"


def tree(crate: str) -> list[str]:
    """The `--target wasm32-wasip2` closure of `crate`, one package per line."""
    result = subprocess.run(
        [cargo(), "tree", "-p", crate, "--target", TARGET, "--prefix", "none", "--offline"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        env={**os.environ, "CARGO_NET_OFFLINE": "true"},
    )
    if result.returncode != 0:
        raise RuntimeError(f"cargo tree failed for {crate}: {result.stderr.strip()[-400:]}")
    lines = [line.strip() for line in result.stdout.splitlines() if line.strip()]
    if len(lines) < 2:
        raise RuntimeError(f"cargo tree for {crate} parsed to almost nothing")
    return lines


def forbidden_in(lines: list[str]) -> list[str]:
    """The package names in `lines` whose head is in `FORBIDDEN`, and every
    member of a forbidden FAMILY.

    A tree line is `name vX.Y.Z (source)` or `name vX.Y.Z (*)`; the head
    before ` v` is the package name. `bevy` is matched as a family: a
    closure that reaches `bevy_math` has reached the engine's version pin
    even though no bindgen follows it, and the first cut of this gate let
    exactly that through on the claim that `bevy_math` cannot be reached
    without `bevy` — measured false (`bevy_math`, `bevy_platform` and
    `bevy_reflect` each build clean on wasip2 and each passed the gate).
    """
    hits = []
    for line in lines:
        head = line.split(" v", 1)[0].strip()
        if head in FORBIDDEN or (head.startswith("bevy") and head != "bevy"):
            hits.append(head)
    return sorted(set(hits))


def build(crate: str) -> tuple[bool, str]:
    """A real `cargo build --target wasm32-wasip2 --lib` of `crate`."""
    result = subprocess.run(
        [cargo(), "build", "--target", TARGET, "-p", crate, "--lib", "--offline"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        env={**os.environ, "CARGO_NET_OFFLINE": "true"},
    )
    return result.returncode == 0, (result.stderr or result.stdout).strip()[-600:]


def check() -> tuple[int, str]:
    # An empty set checks nothing and would answer green: the mutation lane
    # emptied it and the gate stayed silent, indistinguishable from a pass.
    if not ENGINE_FREE:
        return EXIT_ENV, "ENGINE_FREE is empty: nothing was checked, and that is not green"
    log = []
    bad = False
    for crate in ENGINE_FREE:
        try:
            lines = tree(crate)
        except RuntimeError as error:
            return EXIT_ENV, f"[{crate}] could not run: {error}"
        hits = forbidden_in(lines)
        if hits:
            bad = True
            log.append(f"[{crate}] FORBIDDEN in the {TARGET} closure: {', '.join(hits)}")
        else:
            log.append(f"[{crate}] closure clean ({len(set(lines))} packages, none forbidden)")
        ok, tail = build(crate)
        if not ok:
            bad = True
            log.append(f"[{crate}] build FAILED on {TARGET}: {tail}")
        else:
            log.append(f"[{crate}] builds on {TARGET}")
    return (EXIT_FAILED if bad else EXIT_OK), "\n".join(log)


def selftest() -> tuple[int, str]:
    """The parser and the forbidden match, against captured shapes."""
    failures = []

    def expect(condition: bool, what: str) -> None:
        if not condition:
            failures.append(what)

    # A clean closure: nothing forbidden.
    clean = ["midori-anim-core v0.1.0 (/x)", "midori-scene v0.1.0 (/x)", "serde v1.0.229", "toml v1.2.3"]
    expect(forbidden_in(clean) == [], "a clean closure has no hits")

    # The set itself is pinned by name. Iterating FORBIDDEN only proves the
    # survivors are each caught; a deleted entry leaves nothing to iterate, and
    # the mutation lane removed `bevy` with every layer green. D6's set plus the
    # engine, and nothing less.
    # Spelled out one name at a time on purpose: a tuple literal shared with
    # the constant is one edit away from agreeing with whatever the constant
    # says, which is how the first pin passed the very mutation it was for.
    for name in ("wasm-bindgen", "wasm-bindgen-futures", "js-sys", "web-sys", "chrono", "bevy"):
        expect(name in FORBIDDEN, f"FORBIDDEN still names {name}")
    expect(len(FORBIDDEN) == 6, "FORBIDDEN is D6's five plus the engine, and no more")
    # Each forbidden name, spelled as cargo tree spells it (with a source).
    for name in FORBIDDEN:
        dirty = clean + [f"{name} v0.2.130 (registry+https://github.com/rust-lang/crates.io-index)"]
        expect(forbidden_in(dirty) == [name], f"{name} is caught")
    # The bevy FAMILY, not just the engine's own name: the adversarial seat
    # reached `bevy_math`, `bevy_platform` and `bevy_reflect` on wasip2
    # with a clean bindgen closure, and each passed this gate.
    for cousin in ("bevy_math", "bevy_platform", "bevy_reflect", "bevy_ecs"):
        dirty = clean + [f"{cousin} v0.20.1 (registry+https://github.com/rust-lang/crates.io-index)"]
        expect(cousin in forbidden_in(dirty), f"{cousin} is the bevy family and is caught")
    # And an empty ENGINE_FREE is a refusal, never a pass.
    global ENGINE_FREE
    expect(len(ENGINE_FREE) >= 2, "ENGINE_FREE names the engine-free crates")
    saved, ENGINE_FREE = ENGINE_FREE, ()
    try:
        code, text = check()
        expect(code == EXIT_ENV and "nothing was checked" in text, "an empty ENGINE_FREE refuses")
    finally:
        ENGINE_FREE = saved

    # A `(*)` suffix (a duplicated entry) still matches on the head.
    star = clean + ["web-sys v0.3.107 (*)"]
    expect(forbidden_in(star) == ["web-sys"], "a (*) line matches")

    # An empty tree is "could not run", never green: `tree` raises before
    # `forbidden_in` sees it, which is the property being pinned here.
    expect(forbidden_in([]) == [], "an empty list is not a hit (tree() refuses it first)")

    # The exit code of `check` is derived from `bad`, not from the log length.
    expect(EXIT_FAILED == 1 and EXIT_OK == 0, "exit codes are the documented ones")

    if failures:
        return EXIT_FAILED, "wasip2-closure selftest: FAILED\n  " + "\n  ".join(failures)
    return EXIT_OK, "wasip2-closure selftest: assertions passed"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--check", action="store_true", help="run the gate")
    group.add_argument("--selftest", action="store_true", help="check the checker")
    args = parser.parse_args()
    if args.selftest:
        code, text = selftest()
    else:
        code, text = check()
    print(text)
    # A complaint that reaches this point is a failure; `code` is 0 only when
    # every engine-free crate had a clean closure and built. The audit in
    # `verify.py` reads this branch rather than the tuple, so the branch is
    # spelled out rather than returned through.
    if code != EXIT_OK:
        return EXIT_FAILED if code == EXIT_FAILED else EXIT_ENV
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
