#!/usr/bin/env python3
"""three_examples — census every example in one pinned three.js checkout.

The official ``examples/files.json`` and the HTML files on disk are two inputs,
not two interchangeable truths. This tool reconciles both, reads every example,
and writes a relocatable JSON inventory, a flat CSV, and a human-readable
coverage matrix. The initial matrix deliberately marks every example's midori
parity as ``not_implemented`` and its performance as ``not_measured``: a source
census is not evidence that either engine rendered anything.

MIDORI_THREEJS_ROOT is the pinned checkout to census (a clone has none; the
selftest's default is the development host's) and MIDORI_REPORTS is the reports
root the parity tools share:

    python3 tools/three_examples.py "$MIDORI_THREEJS_ROOT" \
      --expect-version 0.185.1 \
      --expect-commit 2431a09f46f34c560bc8e44b33be0e567723d5b9 \
      --expect-examples 588 \
      --out "$MIDORI_REPORTS/midori-threejs-parity-r185"
    python3 tools/three_examples.py "$MIDORI_THREEJS_ROOT" \
      --out "$MIDORI_REPORTS/midori-threejs-parity-r185" --check
    python3 tools/three_examples.py --selftest

Static analysis supplies leads for later human/runtime classification, not a
proof of what conditional JavaScript does. In particular, computed imports,
computed asset paths, runtime feature detection, and server responses need the
browser lane. Those limits are embedded in the JSON rather than hidden in a
README. Official screenshots are integrity-checked fixtures, not substitutes
for same-host, same-moment browser captures.

Exit codes: 0 inventory written or matched / 1 invalid or incomplete inventory,
expectation mismatch, or --check difference / 2 unusable arguments.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import io
import json
import os
import re
import subprocess
import sys
from collections import Counter
from html.parser import HTMLParser
from pathlib import Path

SCHEMA = 1
SHELL_DOCUMENTS = {"index"}
ARTIFACTS = ("inventory.json", "inventory.csv", "MATRIX.md")
# The pinned three.js checkout the selftest checks its counts against. It is the
# development host's and a clone has none; MIDORI_THREEJS_ROOT points the
# selftest at a checkout of the same commit.
THREEJS_ROOT = Path(os.environ.get("MIDORI_THREEJS_ROOT", "/mnt/work/midori-threejs-r185"))
STATIC_LIMITS = [
    "Computed or dynamically imported modules can escape static import extraction.",
    "Computed asset paths and server-selected assets need runtime network evidence.",
    "Feature flags describe source signals, not proof that a branch executes.",
    "Official screenshots do not pin browser version, viewport, backend, or animation time.",
    "Parity and performance columns are initial accounting states, not test results.",
]

# A signal is deliberately simple and auditable. More specific addon imports
# are retained verbatim in each row, so adding a broad signal never throws away
# the evidence from which a later classifier can make a finer distinction.
SIGNALS = {
    "webxr": re.compile(r"(?:\b(?:XRButton|VRButton|ARButton|XRController)\b|\bnavigator\.xr\b|\brenderer\.xr\b|\bsetSession\s*\()"),
    "offscreen-canvas": re.compile(r"(?:\bOffscreenCanvas\b|\btransferControlToOffscreen\b)"),
    "tsl": re.compile(r"\bTSL\."),
    "compute": re.compile(r"(?:\bcomputeNode\b|\bStorage(?:Instanced)?Buffer|\bwebgpu_compute_|\.compute(?:Async)?\s*\()"),
    "audio": re.compile(r"(?:\bAudioContext\b|\bAudioLoader\b|\bAudioListener\b|\bPositionalAudio\b|\bTHREE\.Audio\b|<audio\b)"),
    "video": re.compile(r"(?:\bVideo(?:Frame)?Texture\b|<video\b|\.(?:mp4|webm)\b)"),
    "camera-input": re.compile(r"\bgetUserMedia\b"),
    "network-fetch": re.compile(r"\bfetch\s*\("),
    "worker": re.compile(r"\bnew\s+Worker\s*\("),
    "websocket": re.compile(r"\bnew\s+WebSocket\s*\("),
    "animation": re.compile(r"(?:\bAnimationMixer\b|\bsetAnimationLoop\b|\brequestAnimationFrame\s*\()"),
    "skinning": re.compile(r"(?:\bSkinnedMesh\b|\bSkeleton\b|skinning)", re.I),
    "morph": re.compile(r"(?:\bmorph[A-Z]\w*|\bMorph[A-Z]\w*|(?i:\bmorph(?:ing|targets?)?\b))"),
    "controls": re.compile(r"\b\w*Controls\b"),
    "dom-input": re.compile(r"(?:\baddEventListener\s*\(|\brequestPointerLock\b|\bdataTransfer\b)"),
    "gui": re.compile(r"(?:lil-gui|\bGUI\b|\bInspector\b)"),
    "postprocessing": re.compile(r"(?:\bEffectComposer\b|\bPostProcessing\b|postprocessing/)"),
    "custom-shader": re.compile(r"(?:\b(?:Raw)?ShaderMaterial\b|\bNodeMaterial\b|\bonBeforeCompile\b)"),
    "render-target": re.compile(r"(?:\b\w*RenderTarget\b|\bsetRenderTarget\b)"),
    "shadows": re.compile(r"(?:\bcastShadow\b|\breceiveShadow\b|\bshadowMap\b)"),
    "instancing": re.compile(r"(?:\bInstanced(?:Mesh|BufferAttribute)\b|\binstancedBufferAttribute\b|\binstanceIndex\b)"),
    "raycast": re.compile(r"(?:\bRaycaster\b|\.raycast\s*\()", re.I),
    "physics": re.compile(r"(?:\b(?:Ammo|Rapier|Jolt)Physics\b|physics/)"),
    "environment": re.compile(r"(?:\bPMREMGenerator\b|\bCubeTextureLoader\b|\bscene\.environment\b)"),
    "text-geometry": re.compile(r"(?:\bTextGeometry\b|\bFontLoader\b|\bTTFLoader\b)"),
    "lines": re.compile(r"(?:\bLine(?:Segments|Loop|BasicMaterial)?\b|\bLine2\b)"),
    "points": re.compile(r"(?:\bPoints(?:Material)?\b|\bPointsNodeMaterial\b)"),
    "sprites": re.compile(r"(?:\bSprite(?:Material)?\b|\bSpriteNodeMaterial\b)"),
}

FROM_IMPORT = re.compile(r"\bfrom\s*['\"]([^'\"]+)['\"]")
SIDE_EFFECT_IMPORT = re.compile(r"\bimport\s*['\"]([^'\"]+)['\"]")
DYNAMIC_IMPORT = re.compile(r"\bimport\s*\(\s*['\"]([^'\"]+)['\"]\s*\)")
DOUBLE_QUOTED = re.compile(r'"((?:\\.|[^"\\])*)"')
SINGLE_QUOTED = re.compile(r"'((?:\\.|[^'\\])*)'")
URL = re.compile(r"https?://[^\s'\"<>\\)]+")
ASSET_SUFFIXES = {
    ".3dm", ".3ds", ".3mf", ".amf", ".avif", ".basis", ".bin", ".bvh",
    ".csv", ".dae", ".dds", ".exr", ".fbx", ".gcode", ".gif", ".glb",
    ".gltf", ".hdr", ".htm", ".html", ".ifc", ".ies", ".jpeg", ".jpg",
    ".json", ".kmz", ".ktx", ".ktx2", ".ldraw", ".md2", ".mdd", ".mp3",
    ".mp4", ".nrrd", ".obj", ".ogg", ".pcd", ".pdb", ".ply", ".png",
    ".pvrtc", ".stl", ".svg", ".tga", ".tif", ".tiff", ".ttf", ".usdz",
    ".vox", ".vrml", ".wav", ".wasm", ".webm", ".webp", ".xyz",
}


class InventoryError(Exception):
    """The source tree cannot support a complete, unambiguous census."""


class Page(HTMLParser):
    """The small amount of HTML structure the inventory needs."""

    def __init__(self) -> None:
        super().__init__()
        self.in_title = False
        self.title_parts: list[str] = []
        self.social_image = ""

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag == "title":
            self.in_title = True
        if tag == "meta":
            values = dict(attrs)
            if values.get("property") == "og:image" and values.get("content"):
                self.social_image = values["content"] or ""

    def handle_endtag(self, tag: str) -> None:
        if tag == "title":
            self.in_title = False

    def handle_data(self, data: str) -> None:
        if self.in_title:
            self.title_parts.append(data)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def json_file(path: Path) -> object:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise InventoryError(f"cannot read {path}: {error}") from error


def strings_in(source: str) -> list[str]:
    """Literal strings used as asset leads; JS grammar is deliberately not inferred."""
    return [match.group(1) for pattern in (DOUBLE_QUOTED, SINGLE_QUOTED) for match in pattern.finditer(source)]


def renderers_for(name: str, category: str, source: str, imports: list[str]) -> list[str]:
    found = []
    has_webgl = "WebGLRenderer" in source or "WebGL1Renderer" in source or "three/addons/offscreen/scene.js" in imports
    if has_webgl:
        # offscreen/scene.js owns the onscreen WebGLRenderer; offscreen/offscreen.js
        # owns the second one. The HTML itself only transfers the canvas.
        found.append("webgl")
    # Importing three/webgpu supplies node types to WebGL TSL examples too; it is
    # not evidence of a second renderer when WebGLRenderer is explicitly built.
    if "WebGPURenderer" in source or (not has_webgl and ("three/webgpu" in imports or name.startswith("webgpu_"))):
        found.append("webgpu")
    if "CSS3DRenderer" in source or category == "css3d":
        found.append("css3d")
    if "CSS2DRenderer" in source or category == "css2d":
        found.append("css2d")
    if "SVGRenderer" in source or category == "svg":
        found.append("svg")
    return found or ["none-detected"]


def signals_for(name: str, category: str, source: str, imports: list[str], tags: list[str]) -> list[str]:
    found = {name for name, pattern in SIGNALS.items() if pattern.search(source)}
    if category == "physics":
        found.add("physics")
    if category == "webaudio":
        found.add("audio")
    if category == "webxr":
        found.add("webxr")
    if "three/tsl" in imports or any(item.startswith("three/addons/tsl/") for item in imports) or category == "webgl / tsl" or "tsl" in name.split("_"):
        found.add("tsl")
    if "gpgpu" in tags:
        found.add("compute")
    if any("/loaders/" in item for item in imports):
        found.add("loaders")
    if any("/controls/" in item for item in imports):
        found.add("controls")
    return sorted(found)


def asset_leads(source: str) -> tuple[list[str], list[str]]:
    local, remote = set(), set()
    for value in strings_in(source):
        for url in URL.findall(value):
            remote.add(url.rstrip(".,;"))
        if value.startswith(("http://", "https://")):
            continue
        clean = value.split("?", 1)[0].split("#", 1)[0]
        suffix = Path(clean).suffix.lower()
        concatenated_suffix = clean.startswith(".") and not clean.startswith(("./", "../"))
        if suffix in ASSET_SUFFIXES and not clean.startswith(("three:", "data:")) and not concatenated_suffix:
            local.add(clean)
    return sorted(local), sorted(remote)


def git_commit(root: Path) -> str | None:
    try:
        done = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        return None
    value = done.stdout.strip()
    return value if re.fullmatch(r"[0-9a-f]{40}", value) else None


def inspect_example(root: Path, name: str, category: str, tags: list[str]) -> dict:
    path = root / "examples" / f"{name}.html"
    try:
        source = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as error:
        raise InventoryError(f"cannot read {path}: {error}") from error
    page = Page()
    page.feed(source)
    static_imports = sorted(set(FROM_IMPORT.findall(source) + SIDE_EFFECT_IMPORT.findall(source)))
    dynamic_imports = sorted(set(DYNAMIC_IMPORT.findall(source)))
    all_imports = sorted(set(static_imports + dynamic_imports))
    local_assets, remote_urls = asset_leads(source)
    screenshot = root / "examples" / "screenshots" / f"{name}.jpg"
    if not screenshot.is_file():
        raise InventoryError(f"{name} has no official screenshot at {screenshot}")
    return {
        "name": name,
        "category": category,
        "title": " ".join("".join(page.title_parts).split()),
        "source": f"examples/{name}.html",
        "source_sha256": sha256(path),
        "renderers": renderers_for(name, category, source, all_imports),
        "signals": signals_for(name, category, source, all_imports, tags),
        "official_tags": sorted(tags),
        "imports": static_imports,
        "dynamic_imports": dynamic_imports,
        "asset_leads": local_assets,
        "remote_urls": remote_urls,
        "official_screenshot": f"examples/screenshots/{name}.jpg",
        "official_screenshot_sha256": sha256(screenshot),
        "official_screenshot_url": page.social_image,
        "midori_parity": "not_implemented",
        "performance": "not_measured",
    }


def inventory(
    root: Path,
    expected_version: str | None = None,
    expected_commit: str | None = None,
    expected_examples: int | None = None,
) -> dict:
    root = root.resolve()
    package = json_file(root / "package.json")
    categories = json_file(root / "examples" / "files.json")
    tags = json_file(root / "examples" / "tags.json")
    if not isinstance(package, dict) or not isinstance(package.get("version"), str):
        raise InventoryError("package.json has no string version")
    if not isinstance(categories, dict) or not categories:
        raise InventoryError("examples/files.json has no categories")
    if not isinstance(tags, dict):
        raise InventoryError("examples/tags.json is not an object")
    if expected_version is not None and package["version"] != expected_version:
        raise InventoryError(f"upstream is {package['version']}, expected {expected_version}")
    commit = git_commit(root)
    if expected_commit is not None and commit != expected_commit:
        raise InventoryError(f"upstream commit is {commit}, expected {expected_commit}")

    seen: dict[str, str] = {}
    indexed = []
    for category, names in categories.items():
        if not isinstance(category, str) or not isinstance(names, list) or not names:
            raise InventoryError("every files.json category must be a non-empty list")
        for name in names:
            if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", name):
                raise InventoryError(f"invalid example name in {category}: {name!r}")
            if name in seen:
                raise InventoryError(f"{name} occurs in both {seen[name]} and {category}")
            if not (root / "examples" / f"{name}.html").is_file():
                raise InventoryError(f"indexed example {name} has no HTML file")
            seen[name] = category
            indexed.append(name)
    # Upstream retains tags for removed examples. They are historical metadata,
    # not extra HTML documents; preserve them explicitly instead of failing or
    # silently dropping the discrepancy.
    orphan_tags = sorted(set(tags) - set(indexed))

    html_names = sorted(path.stem for path in (root / "examples").glob("*.html"))
    shells = sorted(set(html_names) & SHELL_DOCUMENTS)
    unindexed = sorted(set(html_names) - set(indexed) - SHELL_DOCUMENTS)
    if unindexed:
        raise InventoryError(f"HTML examples missing from files.json: {unindexed}")
    if set(indexed) - set(html_names):
        raise InventoryError("indexed examples disappeared during the census")
    if not indexed:
        raise InventoryError("zero examples is not a successful census")
    if expected_examples is not None and len(indexed) != expected_examples:
        raise InventoryError(f"found {len(indexed)} examples, expected {expected_examples}")

    examples = [
        inspect_example(root, name, seen[name], tags.get(name, []))
        for name in indexed
    ]
    category_counts = {category: len(names) for category, names in categories.items()}
    renderer_combinations = Counter("+".join(row["renderers"]) for row in examples)
    signal_counts = Counter(signal for row in examples for signal in row["signals"])
    return {
        "schema": SCHEMA,
        "upstream": {
            "name": package.get("name"),
            "version": package["version"],
            "commit": commit,
            "files_json_sha256": sha256(root / "examples" / "files.json"),
            "tags_json_sha256": sha256(root / "examples" / "tags.json"),
        },
        "counts": {
            "examples": len(examples),
            "categories": len(categories),
            "html_documents": len(html_names),
            "shell_documents": shells,
            "unindexed_examples": unindexed,
            "orphan_tag_entries": orphan_tags,
            "official_screenshots": len(examples),
        },
        "category_counts": category_counts,
        "renderer_combinations": dict(sorted(renderer_combinations.items())),
        "signal_counts": dict(sorted(signal_counts.items())),
        "static_analysis_limits": STATIC_LIMITS,
        "examples": examples,
    }


def csv_bytes(document: dict) -> bytes:
    output = io.StringIO(newline="")
    fields = [
        "category", "name", "title", "renderers", "signals", "official_tags",
        "imports", "dynamic_imports", "asset_leads", "remote_urls", "source_sha256",
        "official_screenshot_sha256", "midori_parity", "performance",
    ]
    writer = csv.DictWriter(output, fieldnames=fields, lineterminator="\n")
    writer.writeheader()
    for row in document["examples"]:
        writer.writerow({
            key: ";".join(row[key]) if isinstance(row[key], list) else row[key]
            for key in fields
        })
    return output.getvalue().encode("utf-8")


def json_bytes(document: dict) -> bytes:
    return (json.dumps(document, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def matrix_bytes(document: dict) -> bytes:
    upstream = document["upstream"]
    counts = document["counts"]
    lines = [
        "# three.js example parity inventory",
        "",
        f"Pinned source: `{upstream['name']}@{upstream['version']}`"
        + (f", commit `{upstream['commit']}`" if upstream["commit"] else ", commit unavailable")
        + ".",
        "",
        "This is a source census, not a parity or performance claim. Every example starts as "
        "`not_implemented` / `not_measured`; only later runtime evidence may change those states.",
        "",
        f"- **{counts['examples']} examples** in **{counts['categories']} official categories**.",
        f"- **{counts['html_documents']} HTML documents**, including shell(s): "
        + (", ".join(f"`{name}.html`" for name in counts["shell_documents"]) or "none")
        + ".",
        f"- Unindexed examples: **{len(counts['unindexed_examples'])}**; official screenshots: "
        f"**{counts['official_screenshots']} / {counts['examples']}**.",
        "- Orphan tag entries (metadata for removed examples, not additional examples): "
        + (", ".join(f"`{name}`" for name in counts["orphan_tag_entries"]) or "none")
        + ".",
        "- Renderer combinations are mutually exclusive rows; individual renderer usage is not summed "
        "into a misleading 100% total.",
        "",
        "## Official categories",
        "",
        "| Category | Examples |",
        "|---|---:|",
    ]
    lines += [f"| {category} | {count} |" for category, count in document["category_counts"].items()]
    lines += [
        "",
        "## Renderer combinations",
        "",
        "| Renderer(s) detected | Examples |",
        "|---|---:|",
    ]
    lines += [f"| {name} | {count} |" for name, count in document["renderer_combinations"].items()]
    lines += [
        "",
        "## Static capability signals",
        "",
        "Signals overlap. They are extraction leads, not executed-feature coverage.",
        "",
        "| Signal | Examples |",
        "|---|---:|",
    ]
    lines += [f"| {name} | {count} |" for name, count in document["signal_counts"].items()]
    lines += [
        "",
        "## Every example",
        "",
        "| Category | Example | Renderer(s) | Signals | Official screenshot | Midori parity | Performance |",
        "|---|---|---|---|---|---|---|",
    ]
    for row in document["examples"]:
        lines.append(
            f"| {row['category']} | `{row['name']}` | {', '.join(row['renderers'])} | "
            f"{', '.join(row['signals']) or '—'} | `{row['official_screenshot']}` | "
            f"{row['midori_parity']} | {row['performance']} |"
        )
    lines += ["", "## Static-analysis limits", ""]
    lines += [f"- {limit}" for limit in document["static_analysis_limits"]]
    return ("\n".join(lines) + "\n").encode("utf-8")


def artifacts(document: dict) -> dict[str, bytes]:
    return {
        "inventory.json": json_bytes(document),
        "inventory.csv": csv_bytes(document),
        "MATRIX.md": matrix_bytes(document),
    }


def write_or_check(document: dict, out: Path, check: bool) -> list[str]:
    expected = artifacts(document)
    differences = []
    for name in ARTIFACTS:
        path = out / name
        content = expected[name]
        if check:
            try:
                actual = path.read_bytes()
            except OSError as error:
                differences.append(f"{name}: {error}")
            else:
                if actual != content:
                    differences.append(f"{name}: {len(actual)} bytes on disk, {len(content)} expected")
        else:
            out.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
    return differences


def selftest() -> int:
    import tempfile

    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def fails(root: Path, needle: str, **expectations: object) -> None:
        try:
            inventory(root, **expectations)
        except InventoryError as error:
            expect(needle in str(error), f"{needle!r} is named by {error}")
        else:
            raise AssertionError(f"invalid fixture survived: {needle}")

    with tempfile.TemporaryDirectory(prefix="three-examples-selftest-") as scratch:
        root = Path(scratch) / "upstream"
        examples = root / "examples"
        shots = examples / "screenshots"
        shots.mkdir(parents=True)
        (root / "package.json").write_text('{"name":"three","version":"0.0.1"}', encoding="utf-8")
        (examples / "files.json").write_text(
            '{"webgl":["webgl_alpha"],"webgpu (wip)":["webgpu_beta-3d"]}', encoding="utf-8"
        )
        (examples / "tags.json").write_text('{"webgpu_beta-3d":["gpgpu"]}', encoding="utf-8")
        (examples / "index.html").write_text("<title>shell</title>", encoding="utf-8")
        (examples / "webgl_alpha.html").write_text(
            """<title>Alpha cube</title><meta property='og:image' content='https://threejs.org/examples/screenshots/webgl_alpha.jpg'>
            <script type='module'>import * as THREE from 'three';
            import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
            import { Node } from 'three/webgpu';
            const r = new THREE.WebGLRenderer(); const t = new THREE.TextureLoader().load('textures/crate.gif');
            const m = new THREE.AnimationMixer(); r.setAnimationLoop(() => { m.update(0.01); });</script>""",
            encoding="utf-8",
        )
        (examples / "webgpu_beta-3d.html").write_text(
            """<title>Beta</title><script type='module'>import * as THREE from 'three/webgpu';
            import { Fn } from 'three/tsl'; const r = new THREE.WebGPURenderer();
            const x = new THREE.StorageBufferAttribute(1, 4); const u = 'models/a.glb';
            const run = async () => { await import('three/addons/loaders/GLTFLoader.js'); };</script>""",
            encoding="utf-8",
        )
        for name in ("webgl_alpha", "webgpu_beta-3d"):
            (shots / f"{name}.jpg").write_bytes(("official:" + name).encode())
        document = inventory(root, expected_version="0.0.1", expected_examples=2)
        expect(document["counts"]["examples"] == 2, "two real examples")
        expect(document["counts"]["html_documents"] == 3, "the shell is counted separately")
        expect(document["counts"]["shell_documents"] == ["index"], "index is the shell")
        expect(document["counts"]["official_screenshots"] == 2, "both official screenshots are pinned")
        alpha, beta = document["examples"]
        expect(alpha["title"] == "Alpha cube", "HTML title is extracted")
        expect(alpha["renderers"] == ["webgl"], "WebGL is detected")
        expect(alpha["signals"] == ["animation", "controls"], "known positive WebGL signals")
        expect(alpha["asset_leads"] == ["textures/crate.gif"], "local asset lead")
        expect(alpha["remote_urls"] == ["https://threejs.org/examples/screenshots/webgl_alpha.jpg"], "remote URL")
        expect(beta["renderers"] == ["webgpu"], "WebGPU is detected")
        expect("compute" in beta["signals"] and "tsl" in beta["signals"], "compute and TSL positives")
        expect(beta["dynamic_imports"] == ["three/addons/loaders/GLTFLoader.js"], "dynamic import lead")
        expect("models/a.glb" in beta["asset_leads"], "second asset lead")
        for false_positive in ("anamorphicPass()", "Morphological AA", "monomorph@2.3.1"):
            expect(SIGNALS["morph"].search(false_positive) is None, f"morph rejects {false_positive}")
        for positive in ("morphTargetInfluences", "morphAttributes", "morphPosition", "morphtargets", "morphing"):
            expect(SIGNALS["morph"].search(positive) is not None, f"morph sees {positive}")
        expect("tsl" in signals_for("webgpu_gamma", "webgpu (wip)", "", ["three/addons/tsl/display/SSAAPassNode.js"], []), "addon TSL import")
        expect(asset_leads("loader.load('fonts/' + fontName + '.typeface.json'); loader.load('./textures/sintel.mp4')") == (["./textures/sintel.mp4"], []), "concatenated suffix is not an asset")
        expect(all(row["midori_parity"] == "not_implemented" for row in document["examples"]), "no fake parity")
        expect(all(row["performance"] == "not_measured" for row in document["examples"]), "no fake speed")
        expect(len({row["source_sha256"] for row in document["examples"]}) == 2, "source hashes differ")
        expect(matrix_bytes(document).count(b"| `webgl_alpha` |") == 1, "matrix contains alpha once")
        expect(b"webgpu_beta-3d" in csv_bytes(document), "CSV contains beta")

        first = artifacts(document)
        second = artifacts(inventory(root))
        expect(first == second, "generation is deterministic")
        out = Path(scratch) / "report"
        expect(write_or_check(document, out, False) == [], "write succeeds")
        expect(write_or_check(document, out, True) == [], "byte check succeeds")
        (out / "inventory.csv").write_bytes(b"stale")
        expect(any("inventory.csv" in item for item in write_or_check(document, out, True)), "stale output is caught")

        duplicate = Path(scratch) / "duplicate"
        duplicate.mkdir()
        import shutil
        shutil.copytree(root, duplicate, dirs_exist_ok=True)
        (duplicate / "examples" / "files.json").write_text(
            '{"webgl":["webgl_alpha","webgl_alpha"],"webgpu (wip)":["webgpu_beta-3d"]}', encoding="utf-8"
        )
        fails(duplicate, "occurs in both")
        unindexed = Path(scratch) / "unindexed"
        shutil.copytree(root, unindexed)
        (unindexed / "examples" / "webgl_extra.html").write_text("extra", encoding="utf-8")
        fails(unindexed, "missing from files.json")
        missing = Path(scratch) / "missing"
        shutil.copytree(root, missing)
        (missing / "examples" / "webgl_alpha.html").unlink()
        fails(missing, "has no HTML file")
        no_shot = Path(scratch) / "no-shot"
        shutil.copytree(root, no_shot)
        (no_shot / "examples" / "screenshots" / "webgl_alpha.jpg").unlink()
        fails(no_shot, "has no official screenshot")
        bad_tags = Path(scratch) / "bad-tags"
        shutil.copytree(root, bad_tags)
        (bad_tags / "examples" / "tags.json").write_text('{"webgl_absent":[]}', encoding="utf-8")
        expect(inventory(bad_tags)["counts"]["orphan_tag_entries"] == ["webgl_absent"], "orphan tags stay visible")
        fails(root, "expected 0.9.9", expected_version="0.9.9")
        fails(root, "expected 99", expected_examples=99)
        fails(root, "expected", expected_commit="0" * 40)
    # The real pinned tree, checked against the counts every consumer hard-codes
    # or derives: capability_scan builds its 296-row matrix from the webgl
    # family, and the parity report quotes the 588 total. When the pinned
    # upstream moves, these are the numbers that have to move with it.
    pinned = THREEJS_ROOT
    if pinned.is_dir():
        live = inventory(pinned)
        counts = live["counts"]
        expect(counts["examples"] == 588, f"the pinned census has {counts['examples']} examples, expected 588")
        webgl_family = sum(n for cat, n in live["category_counts"].items() if cat.startswith("webgl"))
        expect(webgl_family == 296, f"the webgl family is {webgl_family} examples, expected 296")
        expect(counts["unindexed_examples"] == [], "every example is reachable from the index")
        checks += 1
        # three.js r185 ships six tag entries whose html was removed upstream
        # (webgl2_multiple_rendertargets and friends): the tags.json references
        # survive but the files do not. That is a fact about the PINNED SOURCE,
        # not an inventory bug - pin the count so a change in the pinned tree
        # (a re-vendor, a version bump) is noticed rather than absorbed.
        expect(len(counts["orphan_tag_entries"]) == 6,
               f"orphan tag entries moved: {counts['orphan_tag_entries']}")
        checks += 1

    print(f"three_examples selftest: {checks} assertions passed")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("upstream", type=Path, nargs="?", help="a complete three.js source checkout")
    parser.add_argument("--out", type=Path, help="directory for inventory.json, inventory.csv and MATRIX.md")
    parser.add_argument("--expect-version", help="fail unless package.json has this exact version")
    parser.add_argument("--expect-commit", help="fail unless git HEAD has this exact full commit")
    parser.add_argument("--expect-examples", type=int, help="fail unless the census has exactly this many examples")
    parser.add_argument("--check", action="store_true", help="compare artifacts byte for byte instead of writing")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args(argv)
    if args.selftest:
        if args.upstream or args.out:
            parser.error("--selftest takes no upstream or --out")
        return selftest()
    if args.upstream is None or args.out is None:
        parser.error("upstream and --out are required unless --selftest is used")
    if args.expect_examples is not None and args.expect_examples < 1:
        parser.error("--expect-examples must be positive")
    try:
        document = inventory(args.upstream, args.expect_version, args.expect_commit, args.expect_examples)
        problems = write_or_check(document, args.out, args.check)
    except InventoryError as error:
        print(f"three_examples: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"three_examples: {error}", file=sys.stderr)
        return 2
    if problems:
        for problem in problems:
            print(f"✗ {problem}", file=sys.stderr)
        return 1
    counts = document["counts"]
    action = "matched" if args.check else "wrote"
    print(
        f"✓ {action} {counts['examples']} examples / {counts['categories']} categories; "
        f"{counts['official_screenshots']} screenshots pinned; {args.out}",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
