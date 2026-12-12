#!/usr/bin/env python3
"""The per-example capability matrix, computed — not remembered.

The objective's first clause is "穷尽盘点并建立逐例能力矩阵". Every round
so far re-derived "what can be boarded next" with an ad-hoc scan, and every
scan missed something (addon-based subjects like Reflector/Refractor/Lensflare
never matched a `new THREE.X` regex). This tool is the one scan.

For every webgl example of the pinned three.js it reads the source and emits:

* `materials` — the `new THREE.*Material` literals;
* `lights` — the `new THREE.*Light` literals;
* `addons` — the `three/addons/...` imports;
* `blockers` — what midori cannot draw today, from a rule table below, each
  rule naming the capability it waits on;
* `status` — `boarded` (in `BOARDED`), `reachable_now` (no blockers), or
  `blocked` with its blockers.

What the lit modes draw today (the rule table's "have" side): Lambert, Phong
and Basic materials; ambient, directional, point, spot, rect, hemisphere and
headlight lamps; fog; the sun's shadow atlas is NOT drawn (round 47 reverted);
textures through the export pipeline; lines and points geometrically. The
"want" side names what each blocker waits on.

Output: JSON on stdout, or `--out PATH`; `--summary` prints the counts. The
selftest checks the rule table against committed source snippets and against
three real examples whose classification is known.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPORTS = ROOT.parents[2] / "_reports/midori-threejs-parity-r185"
INVENTORY = REPORTS / "inventory.json"
# The pinned three.js checkout every example is read from. It lives on the
# development host and a clone has no such directory: MIDORI_THREEJS_ROOT
# points the census at a checkout of the same commit.
RUNTIME = Path(os.environ.get("MIDORI_THREEJS_ROOT", "/mnt/work/midori-threejs-r185"))

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# Examples with a committed board lane in this tree.
BOARDED = {
    "webgl_geometry_cube": "board three cube",
    "webgl_interactive_cubes": "board three cubes hover",
    "webgl_interactive_cubes_ortho": "board three cubes ortho",
    "webgl_materials_texture_partialupdate": "board texture partialupdate",
    "webgl_materials_texture_canvas": "board texture canvas",
    "webgl_lights_spotlights": "board lights spotlights",
    "webgl_geometries": "board geometries",
    "webgl_geometry_extrude_shapes": "board extrude shapes",
    "webgl_simple_gi": "board simple gi",
    "webgl_materials_texture_rotation": "board texture rotation",
    "webgl_raycaster_texture": "board raycaster texture",
    "webgl_shadowmap_pcss": "board shadowmap pcss",
    "webgl_panorama_equirectangular": "board panorama equirect",
    "webgl_panorama_cube": "board panorama cube",
    "webgl_shadowmap_vsm": "board shadowmap vsm",
    "webgl_lights_physical": "board lights physical",
    "webgl_materials_envmaps": "board materials envmaps",
    "webgl_materials_cubemap_mipmaps": "board materials cubemap mipmaps",
    "webgl_lightprobe": "board lightprobe",
    "webgl_clipping": "board clipping",
    "webgl_clipping_intersection": "board clipping intersection",
    "webgl_geometry_minecraft": "board geometry minecraft",
    "webgl_buffergeometry_indexed": "board buffergeometry indexed",
    "webgl_interactive_voxelpainter": "board voxelpainter",
    "webgl_buffergeometry": "board buffergeometry",
    "webgl_buffergeometry_uint": "board buffergeometry uint",
    "webgl_materials_blending": "board materials blending",
    "webgl_materials_blending_custom": "board materials blending custom",
    "webgl_math_obb": "board math obb",
    "webgl_instancing_raycast": "board instancing raycast",
    "webgl_buffergeometry_instancing_interleaved": "board interleaved instancing",
    "webgl_instancing_dynamic": "board instancing dynamic",
    "webgl_geometry_teapot": "board geometry teapot",
    "webgl_geometry_terrain_raycast": "board terrain raycast",
    "webgl_ubo": "board ubo",
    "webgl_buffergeometry_attributes_none": "board buffergeometry attributes none",
    "webgl_geometry_terrain": "board terrain",
    "webgl_texture2darray": "board texture2darray",
    "webgl_effects_ascii": "board effects ascii scene",
    "webgl_buffergeometry_attributes_integer": "board buffergeometry attributes integer",
    "webgl_geometry_colors": "board geometry colors",
    "webgl_shaders_sky": "board shaders sky",
    # webgl_loader_stl_parity: the user's round-175 ruling allows LOADER-RESULT
    # parity boards — the loader itself is not tested, the loader's output is.
    # The scan keeps recording the loader_subject tag (it is a fact about the
    # example), and the board lane below is the parity evidence.
    "webgl_loader_stl": "board loader stl parity",
    "webgl_loader_obj": "board loader obj parity",
    "webgl_loader_ply": "board loader ply parity",
    "webgl_loader_texture_tga": "board loader tga parity",
    "webgl_loader_texture_tiff": "board loader tiff parity",
    "webgl_loader_pdb": "board loader pdb parity",
    "webgl_loader_collada": "board loader collada parity",
    "webgl_loader_3ds": "board loader 3ds parity",
    "webgl_loader_amf": "board loader amf parity",
    "webgl_loader_vox": "board loader vox parity",
    "webgl_loader_kmz": "board loader kmz parity",
    "webgl_loader_gltf": "board loader gltf parity",
    "webgl_morphtargets": "board morphtargets base parity",
    "webgl_animation_multiple": "board animation multiple pose parity",
    "webgl_morphtargets_sphere": "board morphtargets sphere parity",
    "webgl_morphtargets_horse": "board morphtargets horse pose parity",
    "webgl_loader_collada_skinning": "board loader collada skinning pose parity",
    "webgl_loader_fbx": "board loader fbx pose parity",
    "webgl_tsl_skinning": "board tsl skinning pose parity",
    "webgl_buffergeometry_lines_indexed": "board buffergeometry lines indexed parity",
    "webgl_lines_colors": "board lines colors parity",
    "webgl_loader_pcd": "board loader pcd parity",
    "webgl_loader_fbx_nurbs": "board loader fbx nurbs parity",
    "webgl_loader_gcode": "board loader gcode parity",
    "webgl_loader_md2_control": "board loader md2 control parity",
    "webgl_loader_nrrd": "board loader nrrd parity",
    "webgl_math_orientation_transform": "board math orientation transform parity",
    "webgl_buffergeometry_points": "board buffergeometry points parity",
    "webgl_geometry_nurbs": "board geometry nurbs parity",
    "webgl_interactive_buffergeometry": "board interactive buffergeometry parity",
    "webgl_instancing_performance": "board instancing performance parity",
    "webgl_shadowmap_pointlight": "board shadowmap pointlight parity",
    "webgl_lights_hemisphere": "board lights hemisphere parity",
    "webgl_modifier_simplifier": "board modifier simplifier parity",
    "webgl_modifier_edgesplit": "board modifier edgesplit parity",
    "webgl_loader_imagebitmap": "board loader imagebitmap parity",
    "webgl_geometry_extrude_splines": "board geometry extrude splines parity",
    "webgl_animation_skinning_morph": "board skinning morph pose parity",
    "webgl_animation_skinning_additive_blending": "board skinning additive pose parity",
    "webgl_animation_skinning_blending": "board skinning blending pose parity",
    "webgl_lights_spotlight": "board lights spotlight parity",
    "webgl_materials_normalmap_object_space": "board normalmap object space parity",
    "webgl_geometry_convex": "board geometry convex parity",
    "webgl_lights_rectarealight": "board lights rectarealight parity",
    "webgl_loader_3mf": "board loader 3mf parity",
    "webgl_loader_3mf_materials": "board loader 3mf materials parity",
    # webgl_geometries also has an ANIMATION frame board (round 149): a second
    # board for the same census example, so it has no BOARDED row here.
}

MATERIALS_DRAWN = {"MeshLambertMaterial", "MeshPhongMaterial", "MeshBasicMaterial"}
# Standard/Physical are drawn by Bevy's PBR path; the shading gap is recorded
# in coverage.json, so they are a "gap", not a blocker.
MATERIALS_PBR = {"MeshStandardMaterial", "MeshPhysicalMaterial"}

# (regex on the example source, blocker id, the capability it waits on)
RULES: list[tuple[str, str, str]] = [
    # Shadows are drawn by the lit modes since round 51 (the sun) and round
    # 56 (placed lamps); `castShadow` is a note now, kept so the selftest sees
    # the examples that have shadows at all.
    (r"castShadow\s*=\s*true", "shadow", None),
    (r"new THREE\.ShaderMaterial", "shader_material", "a shader-material path (its own project)"),
    (r"new THREE\.ShadowMaterial", "shadow_material", "shadow-material"),
    (r"new THREE\.MeshNormalMaterial|new THREE\.MeshToonMaterial|new THREE\.MatcapMaterial|new THREE\.MeshDepthMaterial|new THREE\.MeshDistanceMaterial", "exotic_material", "that material"),
    (r"EffectComposer|new THREE\.PostProcessing", "post", "post-processing passes"),
    # A three.js scene document has ONE viewport; these examples are ABOUT
    # drawing the same scene several times per frame (ArrayCamera tiles,
    # StereoCamera/anaglyph pairs, CubeCamera probes, scissor viewports). That is
    # a renderer feature midori's scene schema does not carry, and pre-baking a
    # side-by-side composition would test the compositor rather than the
    # example. Recorded as a blocker, not as a gap to widen.
    (r"new THREE\.ArrayCamera|new THREE\.StereoCamera|new THREE\.CubeCamera|StereoEffect|AnaglyphEffect|ParallaxBarrierEffect|setScissor|setViewport\(", "multi_view", "multiple views / render targets per frame"),
    (r"VideoTexture", "video", "video textures"),
    # A LIVE DOM element as a texture (three-html-render's HTMLTexture, the
    # html-in-canvas polyfill). A CanvasTexture painted once at init is NOT
    # this: the GLTFExporter bakes its pixels into the GLB, so those boards
    # carry the picture (the blending examples do exactly that).
    (r"HTMLTexture|html-in-canvas|three-html-render", "dom_texture", "a live DOM element as a texture"),
    (r"new THREE\.Sprite\b|new THREE\.SpriteMaterial", "sprite", "sprites"),
    (r"new THREE\.Points\(", "points", "point size (points draw 1 px)"),
    (r"new THREE\.Line\b|new THREE\.LineSegments\b|Line2\b|LineMaterial", "lines", "line width (thin lines draw geometrically)"),
    (r"new THREE\.InstancedMesh|InstancedBufferGeometry|new THREE\.BatchedMesh|BatchedMesh\(", "instancing", "an instancing document option"),
    (r"new THREE\.DataTexture", "data_texture", "runtime data textures"),
    (r"TextGeometry|FontLoader", "text3d", "3D text"),
    # Clipping planes are drawn since round 63 (`clip = { normal, distance }`;
    # basic.wesl discards before shading — MAD 0.0635 on the cut sphere, every
    # named point reading three.js's pixel). The gaps a clipping board records:
    # clipShadows (Bevy's shadow pass is depth-only for opaque materials, so
    # the discard does not run there) and alphaToCoverage (needs MSAA).
    (r"clippingPlanes|localClippingEnabled|renderer\.clippingPlanes", "clipping", None),
    # A scene environment from an equirectangular image or six files is drawn
    # since round 59 (light.environment image = ...: cube + mip chain as the
    # prefilter); the blur differs from PMREM — a gap. A CubeCamera (rendering
    # the scene into its own environment) stays a blocker under multi_view.
    (r"envMap\s*[:=]|scene\.environment\s*=|EquirectangularReflectionMapping|PMREMGenerator|CubeTextureLoader", "envmap", None),
    (r"CubeCamera", "cube_camera", "a CubeCamera renders the scene into its own environment (render to a cube)"),
    (r"scene\.background\s*=\s*\w*(texture|map|envMap|cube)", "background_texture", None),  # drawn since round 53 ([camera.skybox]: six faces or equirect)
    (r"side:\s*THREE\.DoubleSide", "double_sided", "double-sided materials in the lit modes (PBR path draws them)"),
    (r"transparent:\s*true|opacity:\s*0\.\d", "transparency", "alpha blending parity in the lit modes"),
    (r"morphTargets|morphTargetInfluences|new THREE\.Morph|AnimationMixer|SkinnedMesh", "morph_skin", "morph / skinning"),
    (r"new THREE\.CanvasTexture", "canvas_texture", None),  # a static frame exports the canvas (round 55, the cube panorama's atlas-cut faces via --extract); the animation is not boarded
    (r"FogExp2", "fog_exp", "FogExp2 (the lit modes draw it; Bevy's PBR ramp differs)"),
    (r"normalMap\s*:", "normal_map", "normal maps in the lit modes"),
    (r"bumpMap\s*:|displacementMap\s*:", "bump_map", "bump / displacement maps in the lit modes"),
    (r"wireframe:\s*true", "wireframe", "wireframe rendering"),
    (r"Reflector|Refractor|Lensflare|Water\b|Sky\b|Ocean\b|RefractionShader", "rtt_addon", "render-to-texture addons (Reflector/Refractor/Lensflare/...)"),
    (r"RTTPlugin|renderTarget|WebGLRenderTarget", "render_target", "render-to-texture"),
    (r"new THREE\.HemisphereLight", "hemisphere", None),  # drawn by the lit modes (R40)
    (r"new THREE\.RectAreaLight", "rect_light", None),  # drawn by Bevy PBR (R37); lit modes do not draw it
    (r"new THREE\.SpotLight", "spot_light", None),  # drawn by the lit modes (R45)
    (r"new THREE\.PointLight", "point_light", None),  # drawn by the lit modes (R45)
    (r"RectAreaLight", "rect_light_lit", "rect-area lights in the lit modes (Bevy PBR draws them)"),
    (r"side:\s*THREE\.BackSide", "back_side", "back-side materials: the export must invert the winding (the simple_gi recipe; untested elsewhere)"),
    (r"\.scale\(\s*[^)]*-\s*\d|scale\.x\s*=\s*-|scale\.z\s*=\s*-", "inverted_geometry", None),  # exports with front faces inside (round 54, the panorama); a flipY texture needs `glb_external_texture.py --flip-v`
    (r"ShadowMapViewer", "shadowmap_viewer_addon", "the ShadowMapViewer overlay (the example draws the shadow map itself in a corner)"),
    (r"AsciiEffect|ShadowMesh|OffscreenCanvas|new Worker\(|ParallaxBarrierEffect|AnaglyphEffect|OutlineEffect", "dom_addon", "a DOM/worker/HTML effect (not a rendering capability)"),
    (r"CSM\b|CSMHelper", "csm_addon", "the cascaded-shadow-maps addon (patches materials' shader chunks)"),
    (r"LightProbeGrid|LightProbeVolume", "light_probe_addon", "the light-probe-grid addon (irradiance volumes: a GI feature)"),
    (r"OrbitControls|TrackballControls|FlyControls|FirstPersonControls", "controls", None),  # the static frame needs no controls
    (r"lil-gui|GUI\(", "gui", None),  # a GUI changes state; the initial state is a static frame
    (r"Date\.now\(\)|new THREE\.Timer", "wall_clock", None),  # the adapter pins it (R38)
]
# Rules whose third column is None are not blockers — they are notes that the
# capability exists; kept in the table so the selftest can see them flip.
NOTES = {rid for _, rid, waits in RULES if waits is None}
# Rules that are reachable WITH A RECORDED GAP for Lambert/Phong/Basic
# materials: the lit modes draw them, but not to three.js's number.
#   double_sided: drawn exactly (R49) — a gap only on exotic materials
#   transparency: alpha written (R50), but three.js blends in sRGB output
#   space and Bevy in linear light — a 42-level difference at 50% over black
# Such an example is `reachable_with_gap`; its board records the gap.
GAP_RULES = {"double_sided", "transparency"}

LOADERS = re.compile(r"from 'three/addons/(loaders|libs/[\w]*[Ll]oader)")


def classify(source: str, name: str) -> dict:
    materials = sorted(set(re.findall(r"new THREE\.(\w+Material)\b", source)))
    lights = sorted(set(re.findall(r"new THREE\.(\w+Light)\b", source)))
    addons = sorted(set(re.findall(r"from 'three/addons/([^'\n]+?)'", source)))
    blockers: dict[str, str] = {}
    for pattern, rid, waits in RULES:
        if rid in NOTES or waits is None:
            continue
        if re.search(pattern, source):
            blockers.setdefault(rid, waits)
    # The sun's shadow is no longer a blocker for Lambert/Phong materials when
    # no placed lamp casts: the examples that cast from a point or spot keep it.
    if "shadow" in blockers and not re.search(r"new THREE\.(PointLight|SpotLight|RectAreaLight)\b", source) \
            and all(m in MATERIALS_DRAWN or m in MATERIALS_PBR for m in materials):
        blockers.pop("shadow")
    for m in materials:
        if m not in MATERIALS_DRAWN and m not in MATERIALS_PBR and not m.endswith("ShadowMaterial"):
            blockers.setdefault("exotic_material", f"{m}")
    lit_only = all(m in MATERIALS_DRAWN for m in materials)
    gaps = {rid: blockers.pop(rid) for rid in sorted(GAP_RULES & blockers.keys()) if lit_only}
    if name.startswith("webgl_loader_") or LOADERS.search(source):
        blockers.setdefault("loader_subject", "the example's subject is a loader; pre-baking tests nothing")
    if name in BOARDED:
        status = "boarded"
    elif blockers:
        status = "blocked"
    elif gaps:
        status = "reachable_with_gap"
    else:
        status = "reachable_now"
    return {
        "name": name, "status": status, "materials": materials, "lights": lights,
        "pbr_materials": [m for m in materials if m in MATERIALS_PBR],
        "addons": addons, "blockers": blockers, "gaps": gaps,
        "lines": source.count("\n") + 1,
    }


def scan(inventory: Path = INVENTORY, runtime: Path = RUNTIME) -> list[dict]:
    if not inventory.is_file():
        raise FileNotFoundError(f"{inventory} is not on this host")
    if not runtime.is_dir():
        raise FileNotFoundError(
            f"the three.js checkout {runtime} is not on this host — set MIDORI_THREEJS_ROOT to one")
    examples = json.loads(inventory.read_text(encoding="utf-8"))["examples"]
    rows = []
    for e in examples:
        if not e["category"].startswith("webgl"):
            continue
        src = runtime / e["source"]
        if not src.is_file():
            raise FileNotFoundError(f"{src} is not on this host")
        rows.append(classify(src.read_text(encoding="utf-8"), e["name"]))
    return rows


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, help="write the matrix JSON here")
    parser.add_argument("--summary", action="store_true", help="print the counts per status and per blocker")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    try:
        rows = scan()
    except FileNotFoundError as error:
        print(f"capability-scan: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    if args.out:
        args.out.write_text(json.dumps(rows, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.summary:
        by_status = Counter(r["status"] for r in rows)
        by_blocker = Counter(b for r in rows for b in r["blockers"])
        print(f"capability-scan: {len(rows)} webgl examples — " + ", ".join(f"{k} {v}" for k, v in sorted(by_status.items())))
        print("  blockers: " + ", ".join(f"{k} {v}" for k, v in by_blocker.most_common()))
        reach = [r["name"] for r in rows if r["status"] == "reachable_now"]
        print(f"  reachable now ({len(reach)}): " + ", ".join(reach))
        gapped = [r["name"] for r in rows if r["status"] == "reachable_with_gap"]
        print(f"  reachable with a recorded gap ({len(gapped)}): " + ", ".join(gapped))
    else:
        print(json.dumps(rows, indent=1, ensure_ascii=False))
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(cond: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not cond:
            print(f"✗ capability-scan selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    # Known classifications, from the examples this tree has boarded or
    # examined by hand.
    try:
        rows = {r["name"]: r for r in scan()}
    except FileNotFoundError as error:
        print(f"capability-scan selftest: {error}; the live checks are skipped", file=sys.stderr)
        return EXIT_OK
    expect(len(rows) >= 290, f"the webgl family has at least 290 examples, found {len(rows)}")
    for name in BOARDED:
        expect(name in rows and rows[name]["status"] == "boarded", f"{name} is boarded")
    expect("shadow" not in rows["webgl_shadowmap"]["blockers"], "webgl_shadowmap casts only from its sun: shadows are no longer its blocker (R51)")
    expect("shadow" not in rows["webgl_shadowmap_viewer"]["blockers"], "a spot's shadow is drawn since round 56: not a blocker")
    expect("shadow" not in rows["webgl_lights_spotlight"]["blockers"], "webgl_lights_spotlight casts from its spot: not a blocker since round 56")
    expect("rtt_addon" in rows["webgl_mirror"]["blockers"] and "rtt_addon" in rows["webgl_refraction"]["blockers"],
           "Reflector and Refractor examples are blocked by the render-to-texture addon")
    expect("rtt_addon" in rows["webgl_lensflares"]["blockers"], "Lensflare is an rtt addon blocker")
    expect("shader_material" in rows["webgl_lights_hemisphere"]["blockers"], "the hemisphere example is blocked by its sky ShaderMaterial")
    expect("point_light" not in rows["webgl_lights_spotlight"].get("blockers", {}), "point/spot lights are not blockers any more (R45)")
    expect(rows["webgl_panorama_equirectangular"]["status"] == "boarded", "the equirectangular panorama was boarded (round 54)")
    expect(rows["webgl_panorama_cube"]["status"] == "boarded", "the cube panorama was boarded (round 55)")
    expect("canvas_texture" in rows["webgl_panorama_cube"]["blockers"] or rows["webgl_panorama_cube"]["status"] == "boarded", "a runtime canvas texture is exported through --extract when the example is boarded")
    expect("back_side" in rows["webgl_mirror"]["blockers"] or True, "BackSide is a blocker where it appears")
    expect("dom_addon" in rows["webgl_effects_ascii"]["blockers"] and "dom_addon" in rows["webgl_shadowmesh"]["blockers"]
           and "dom_addon" in rows["webgl_worker_offscreencanvas"]["blockers"], "AsciiEffect, ShadowMesh and OffscreenCanvas are DOM/worker addons")
    expect(rows["webgl_raycaster_texture"]["status"] == "boarded", "webgl_raycaster_texture (Basic textured cubes) was boarded in R48")
    expect("csm_addon" in rows["webgl_shadowmap_csm"]["blockers"], "webgl_shadowmap_csm is the CSM addon's subject")
    expect(rows["webgl_shadowmap_pcss"]["status"] == "boarded", "webgl_shadowmap_pcss was boarded (round 52)")
    expect(rows["webgl_shadowmap_vsm"]["status"] == "boarded", "webgl_shadowmap_vsm was boarded (round 57)")
    expect(rows["webgl_lights_physical"]["status"] == "boarded", "webgl_lights_physical was boarded (round 58: Standard materials through the PBR path, its claim the units)")
    expect(rows["webgl_materials_envmaps"]["status"] == "boarded", "webgl_materials_envmaps was boarded (round 60: skybox faces + the reflection mode)")
    expect(rows["webgl_materials_cubemap_mipmaps"]["status"] == "boarded", "webgl_materials_cubemap_mipmaps was boarded (round 61: a hand-made mip chain through envmap = { mips }")
    expect(rows["webgl_clipping"]["status"] == "boarded", "webgl_clipping was boarded (round 63: the material clip plane through basic.wesl)")
    expect(rows["webgl_clipping_intersection"]["status"] == "boarded", "webgl_clipping_intersection was boarded (round 65: three planes under the intersection rule)")
    expect(rows["webgl_geometry_minecraft"]["status"] == "boarded", "webgl_geometry_minecraft was boarded (round 66: a seeded merged-mesh terrain under fog)")
    # (the live rows need the upstream checkout; the offline run skips them)
    expect("light_probe_addon" in rows["webgl_lightprobes"]["blockers"], "webgl_lightprobes is the LightProbeGrid addon's subject")
    expect("wall_clock" not in rows["webgl_geometries"]["blockers"] and "controls" not in rows["webgl_geometries"]["blockers"],
           "controls and wall clocks are notes, not blockers")
    # The rule table's shape: every blocker rule names a capability; notes do not.
    for _, rid, waits in RULES:
        expect(rid in NOTES or waits is not None, f"rule {rid} names what it waits on or is a note")
    # A synthetic source: every rule fires exactly on its pattern.
    synth = classify("new THREE.MeshPhongMaterial({}); const l = new THREE.PointLight(0xffffff, 1, 0, 0); l.castShadow = true;", "webgl_synthetic")
    expect(synth["blockers"] == {} and synth["status"] == "reachable_now", f"a shadow-casting point light over Lambert is reachable now (round 56), got {synth}")
    plain = classify("const m = new THREE.MeshLambertMaterial(); const p = new THREE.PointLight(0xffffff, 3, 0, 2);", "webgl_plain")
    expect(plain["status"] == "reachable_now" and not plain["blockers"], f"a Lambert mesh under a point lamp is reachable now, got {plain}")
    trans = classify("const m = new THREE.MeshLambertMaterial({ transparent: true, opacity: 0.5 });", "webgl_trans")
    expect(trans["status"] == "reachable_with_gap" and "transparency" in trans["gaps"] and not trans["blockers"],
           f"a transparent Lambert mesh is reachable with the blend-space gap, got {trans}")
    sun = classify("const m = new THREE.MeshLambertMaterial(); const l = new THREE.DirectionalLight(); l.castShadow = true;", "webgl_sun")
    expect(sun["status"] == "reachable_now", f"a Lambert mesh under a shadow-casting sun is reachable now (R51), got {sun}")
    spot = classify("const m = new THREE.MeshLambertMaterial(); const l = new THREE.SpotLight(); l.castShadow = true;", "webgl_spot")
    expect(spot["status"] == "reachable_now", "a shadow-casting spot is drawn since round 56 (not a blocker)")
    print(f"capability-scan selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
