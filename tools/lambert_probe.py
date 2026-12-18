#!/usr/bin/env python3
"""lambert_probe.py — what `intensity = 3` means in each engine, measured.

Round 5 of the matrix recorded an open item called "light-unit": the cubes
example's lit faces came out ~12% brighter in midori than in three.js at the
same `intensity = 3`, and the guess was a unit mismatch (irradiance vs lux
through EV100). That guess was wrong. This probe settles it with one surface
whose shading both engines have to agree on exactly.

A grey plane (`PlaneGeometry`, albedo 0.5 linear, facing a white
`DirectionalLight` of intensity 3, camera on +z, NoToneMapping, exposure 1)
is drawn twice:

  * face on — N·L = 1, where every diffuse model's scattering terms are 1;
  * tilted 60° about x — N·L = 0.5, where they are not.

three.js uses `MeshLambertMaterial`; midori renders the same plane from a glTF
whose scene asks for `lambert = true`, which selects the `LAMBERT` mode of
`BasicMaterial` (`basic.wesl`). Both read **184** face on and **134** at
N·L = 0.5 — three.js `MeshLambertMaterial` is `Σ irradiance · albedo / π`
(`common.glsl.js` `BRDF_Lambert`, `lights_lambert_pars_fragment.glsl.js`), and
that is exactly what the mode computes.

Before that mode existed the tilted reading was 143: Bevy's `StandardMaterial`
shades a roughness-1 surface with Burley's diffuse lobe plus GGX specular, and
Burley's scattering terms exceed 1 at a slant. Round 5 had recorded the gap as
an irradiance-versus-lux unit error; it was not — face on, both engines agreed
even then (185 against 184).

    python3 tools/lambert_probe.py --port 9333

Exit codes: 0 both claims hold / 1 a claim failed or a render failed / 2 the
arguments or prerequisites could not be used.
"""

from __future__ import annotations

import argparse
import io
import json
import subprocess
import sys
import tempfile
from pathlib import Path

import capture_cubes as cc
import still

ROOT = still.ROOT
PROBE = ROOT / "scenes/threejs/lambert-probe"
# The Phong mode has its own scene: the same plane, light and camera with
# `phong = { specular, shininess }` on the node instead of `lambert = true`.
PHONG_PROBE = ROOT / "scenes/threejs/phong-probe"
# The point light probe: the same grey PBR plane under `light.point`, which
# the shader loops do NOT draw — Bevy's own PBR shades this one.
POINT_PROBE = ROOT / "scenes/threejs/point-probe"
# The shadow probe: a PBR floor with a PBR cube under one shadow-casting sun.
# Not a centre-pixel reading — the claim is the shadow's place and shape, so
# the whole 128x128 frame comes back and Python separates the black that the
# floor encloses (the shadow) from the black of the background.
SPOT_PROBE = ROOT / "scenes/threejs/spot-probe"
SHADOW_PROBE = ROOT / "scenes/threejs/shadow-probe"
# The rectangular area light probe: the same grey PBR plane under `light.rect`
# at 1 nit, 2x2, shining down its -Z from z = 1.2. three.js gives nits, Bevy
# takes lumens; the centre pixel says whether pi x L x A was the right bridge.
RECT_PROBE = ROOT / "scenes/threejs/rect-probe"
REFERENCE = PROBE / "reference"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# Measured on llvmpipe, r185, 2026-11-30, at the centre pixel. Both midori
# scenes ask for `lambert = true`, so they are drawn with the Lambert mode and
# match three.js's MeshLambertMaterial exactly — that is what the mode is for,
# and these numbers are the evidence.
MEASURED = {"three_face_on": 184, "midori_face_on": 184, "three_tilted": 134, "midori_tilted": 134,
            "three_phong": 213, "midori_phong": 213, "three_point": 188, "midori_point": 188,
             "three_shadow_px": 277, "midori_shadow_px": 289, "shadow_iou": 0.9057,
             "three_lambert_shadow_px": 277, "midori_lambert_shadow_px": 289, "lambert_shadow_iou": 0.9057,
             "three_point_shadow_px": 646, "midori_point_shadow_px": 639, "point_shadow_iou": 0.9739, "point_shadow_levels": [177, 65],
             "three_spot_shadow_px": 649, "midori_spot_shadow_px": 644, "spot_shadow_iou": 0.971, "spot_shadow_levels": [177, 65],
             "lambert_shadow_floor": 173, "lambert_shadow_cube": 91,  # both engines
             "dark_twin_red": 114, "dark_twin_nonblack": 1300,
             "three_point_lambert": 187, "midori_point_lambert": 186,
             "three_spot_lambert": 187, "midori_spot_lambert": 186,
             "three_spot_edge_lit": 168, "midori_spot_edge_lit": 168,  # y=36, inside the cone
             "three_spot_edge_dark": 0, "midori_spot_edge_dark": 0,    # y=38, outside it
             "three_lambert_doublesided": 184, "midori_lambert_doublesided": 184,
             "three_phong_doublesided": 213, "midori_phong_doublesided": 213,
             "three_single_sided_back": 0, "midori_single_sided_back": 0,
             # transparency: three.js blends in sRGB OUTPUT space (184 x 0.5 = 92), Bevy in linear light (134).
             # The alpha output is guarded on midori's own value; three.js's is recorded.
             "three_reinhard": 154, "midori_reinhard": 154,  # the face-on 184 through Reinhard at exposure 1: 0.4778 / 1.4778 -> sRGB 154
             "three_lambert_half": 92, "midori_lambert_half": 134,
             "three_phong_half": 107, "midori_phong_half": 156,
             "three_rect": 133, "midori_rect": 133,  # three.js reads 132..134 across runs (LTC sampling); midori is steady
             "three_lambert_ambient": 188, "midori_lambert_ambient": 187,
             "three_phong_ambient": 188, "midori_phong_ambient": 187,  # 0.5 linear is sRGB 187.5: a half-level rounding edge
             "three_hemi_level": 137, "midori_hemi_level": 137,
             "three_hemi_tilt": 182, "midori_hemi_tilt": 182,
             "three_hemi_up": 188, "midori_hemi_up": 187,
             "three_fog_linear": 29, "midori_fog_linear": 29,
             "three_fog_exp2": 69, "midori_fog_exp2": 69,
             "three_fog_white": 244, "midori_fog_white": 244,
             "three_headlight_above": 142, "midori_headlight_above": 142,
             "three_headlight_centre": 133, "midori_headlight_centre": 133,
             "three_headlight_below": 123, "midori_headlight_below": 123}  # column x=32, y=28/32/36 on the 4x4 plane tilted 60


def three_side(page: cc.Page) -> dict:
    """The grey plane through three.js Lambert, at N·L = 1 and N·L = 0.5."""
    return page.evaluate("""(() => {
        const T = window.__official.THREE;
        const centre = (tilt) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.DirectionalLight(0xffffff, 3); light.position.set(0, 0, 1); scene.add(light);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) }));
            m.rotation.x = tilt; scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // `MeshPhongMaterial` at the same point: the highlight is at its
        // maximum there (L = V = N = +z), so F_Schlick degenerates to the
        // specular colour and the two shadings are ~29 levels apart.
        const phong = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.DirectionalLight(0xffffff, 3); light.position.set(0, 0, 1); scene.add(light);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshPhongMaterial({
                color: new T.Color(0.5, 0.5, 0.5),
                specular: new T.Color().setRGB(0.05, 0.05, 0.05),
                shininess: 30 }));
            scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        const point = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.PointLight(0xffffff, 4.5, 0, 2); light.position.set(0, 0, 1.2); scene.add(light);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshStandardMaterial({
                color: new T.Color(0.5, 0.5, 0.5), roughness: 1.0, metalness: 0.0 }));
            scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // The shadow scene: the floor and cube the GLB carries, under the sun
        // the document mounts — rendered whole, because the shadow's place and
        // shape are the claim, not one pixel.
        const shadow = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const cam = new T.PerspectiveCamera(40, 1, 0.1, 100); cam.position.set(0, 3, 4); cam.lookAt(0, 0.3, 0);
            const plane = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshStandardMaterial({ color: new T.Color(0.5, 0.5, 0.5), roughness: 1.0, metalness: 0.0 }));
            plane.rotation.x = -Math.PI / 2; plane.receiveShadow = true; scene.add(plane);
            const box = new T.Mesh(new T.BoxGeometry(1, 1, 1), new T.MeshStandardMaterial({ color: new T.Color(0.5, 0.5, 0.5), roughness: 1.0, metalness: 0.0 }));
            box.position.set(0, 0.5, 0); box.castShadow = true; box.receiveShadow = true; scene.add(box);
            const sun = new T.DirectionalLight(0xffffff, 3); sun.position.set(2, 4, 1); sun.castShadow = true; scene.add(sun); scene.add(sun.target);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(128, 128);
            r.shadowMap.enabled = true; r.shadowMap.type = T.PCFShadowMap;
            sun.shadow.mapSize.set(512, 512); sun.shadow.camera.near = 0.5; sun.shadow.camera.far = 20;
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const all = new Uint8Array(128 * 128 * 4);
            gl.readPixels(0, 0, 128, 128, gl.RGBA, gl.UNSIGNED_BYTE, all);
            // readPixels fills bottom-up; PNG and PIL read top-down. Flip the
            // rows here so the three.js frame and the midori frame share an
            // orientation — the first version did not, and the same two shadows
            // overlapped at IoU 0.22 while the committed PNGs read 0.91.
            const grey = [];
            for (let y = 0; y < 128; y++) for (let x = 0; x < 128; x++) {
                const row = 127 - y; grey.push(all[(row * 128 + x) * 4]);
            }
            r.dispose();
            return grey;
        };
        // RectAreaLight at the same point, 1 nit over a 2x2 face. The LTC
        // uniform tables must be initialised once or the shader reads zeros.
        const rect = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.RectAreaLight(0xffffff, 1, 2, 2); light.position.set(0, 0, 1.2); light.lookAt(0, 0, 0); scene.add(light);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshStandardMaterial({
                color: new T.Color(0.5, 0.5, 0.5), roughness: 1.0, metalness: 0.0 }));
            scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // The lit modes under nothing but a white ambient of π. Irradiance π,
        // diffuse 0.5 linear, sRGB ~188 — or the mode is dropping the ambient.
        const ambientOnly = (mat) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            scene.add(new T.AmbientLight(0xffffff, Math.PI));
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            scene.add(new T.Mesh(new T.PlaneGeometry(4, 4), mat));
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // The hemisphere light alone (white sky, black ground, pi, sky in +y):
        // irradiance = mix(ground, sky, 0.5*N.y + 0.5) — 137 level, 182 at a
        // 60-degree tilt, 188 facing the sky. three.js has this light; Bevy does
        // not, so the lit modes draw it themselves and this reads them back.
        const hemi = (camPos, rotX) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const h = new T.HemisphereLight(0xffffff, 0x000000, Math.PI); h.position.set(0, 1, 0); scene.add(h);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(...camPos); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) }));
            m.rotation.x = rotX; scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // Fog over the ambient-only Lambert plane. three.js mixes the fog in
        // the OUTPUT colour space (fog_fragment follows colorspace_fragment),
        // so a 188-grey at depth 5 under Fog(black, 2, 6) reads 188 x (1 -
        // smoothstep(2, 6, 5)) = 29 — not the 78 a linear-light mix gives.
        const fogged = (fog) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000); scene.fog = fog;
            scene.add(new T.AmbientLight(0xffffff, Math.PI));
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            scene.add(new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) })));
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose();
            return Array.from(px.slice(0, 3));
        };
        // Transparency: the lit plane at opacity 0.5 over black. three.js blends
        // in sRGB output space (the shader encodes, then the fixed function
        // blends), so it reads the opaque value halved: 184 -> 92.
        // Reinhard: the face-on plane through three.js's ReinhardToneMapping at
        // exposure 1 — the same `x / (1 + x)` Bevy applies in the lit modes.
        const reinhard = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.DirectionalLight(0xffffff, 3); light.position.set(0, 0, 1); scene.add(light); scene.add(light.target);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            scene.add(new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) })));
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.ReinhardToneMapping; r.toneMappingExposure = 1.0; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4); gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose(); return px[0];
        };
        const half = (mk) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.DirectionalLight(0xffffff, 3); light.position.set(0, 0, 1); scene.add(light); scene.add(light.target);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const mat = mk(); mat.transparent = true; mat.opacity = 0.5;
            scene.add(new T.Mesh(new T.PlaneGeometry(4, 4), mat));
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose(); return px[0];
        };
        const L3 = () => new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) });
        const P3 = () => new T.MeshPhongMaterial({ color: new T.Color(0.5, 0.5, 0.5), specular: new T.Color().setRGB(0.05, 0.05, 0.05), shininess: 30 });
        // Double-sided: the plane turned around so its BACK face is what the
        // camera sees. three.js `side: DoubleSide` draws it lit with the
        // flipped normal (the face-on reading); `FrontSide` culls it (0).
        const doubleSided = (mk, side) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const light = new T.DirectionalLight(0xffffff, 3); light.position.set(0, 0, 1); scene.add(light); scene.add(light.target);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), mk()); m.material.side = side; m.rotation.y = Math.PI; scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); r.dispose(); return px[0];
        };
        const L2 = () => new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) });
        const P2 = () => new T.MeshPhongMaterial({ color: new T.Color(0.5, 0.5, 0.5), specular: new T.Color().setRGB(0.05, 0.05, 0.05), shininess: 30 });
        // The Lambert mode drawing a point lamp and a spot itself: must match
        // three.js's MeshLambertMaterial under the same lamps.
        const lambertUnder = (mk) => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            const l = mk(); l.position.set(0, 0, 1.2); scene.add(l); if (l.target) { l.target.position.set(0, 0, 0); scene.add(l.target); }
            scene.add(new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) })));
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            const at = (y) => { gl.readPixels(32, 63 - y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); return px[0]; };
            const out = { centre: at(32), lit: at(36), dark: at(38) }; r.dispose(); return out;
        };
        // The headlight: camera.add(PointLight(white, 3, 0, 0)) over the 4x4
        // Lambert plane tilted 60 degrees. Its direction is per-pixel, so the
        // column varies (149 at the top edge to 117 at the bottom); a directional
        // light would read 134 everywhere. Read at three interior pixels.
        const headlight = () => {
            const scene = new T.Scene(); scene.background = new T.Color(0x000000);
            const cam = new T.PerspectiveCamera(70, 1, 0.1, 100); cam.position.set(0, 0, 5); cam.lookAt(0, 0, 0);
            cam.add(new T.PointLight(0xffffff, 3, 0, 0)); scene.add(cam);
            const m = new T.Mesh(new T.PlaneGeometry(4, 4), new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) }));
            m.rotation.x = Math.PI / 3; scene.add(m);
            const r = new T.WebGLRenderer({ antialias: false }); r.setPixelRatio(1); r.setSize(64, 64);
            r.toneMapping = T.NoToneMapping; r.render(scene, cam);
            const gl = r.getContext(); const px = new Uint8Array(4);
            const at = (y) => { gl.readPixels(32, 63 - y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); return px[0]; };
            const out = { above: at(28), centre: at(32), below: at(36) }; r.dispose(); return out;
        };
        return { face_on: centre(0), tilted: centre(Math.PI / 3), phong: phong(), point: point(), shadow: shadow(), rect: rect(),
                headlight: headlight(),
                lambert_doublesided: doubleSided(L2, T.DoubleSide), phong_doublesided: doubleSided(P2, T.DoubleSide),
                reinhard: reinhard(),
                lambert_half: half(L3), phong_half: half(P3),
                single_sided_back: doubleSided(L2, T.FrontSide),
                point_lambert: lambertUnder(() => new T.PointLight(0xffffff, 4.5, 0, 2)),
                spot_lambert: lambertUnder(() => new T.SpotLight(0xffffff, 4.5, 0, Math.PI / 6, 0, 2)),
                fog_linear: fogged(new T.Fog(0x000000, 2, 6)), fog_exp2: fogged(new T.FogExp2(0x000000, 0.2)),
                fog_white: fogged(new T.Fog(0xffffff, 2, 6)),
                 hemi_level: hemi([0, 0, 5], 0), hemi_tilt: hemi([0, 0, 5], -Math.PI / 3), hemi_up: hemi([0, 5, 0], -Math.PI / 2),
                 lambert_ambient: ambientOnly(new T.MeshLambertMaterial({ color: new T.Color(0.5, 0.5, 0.5) })),
                 phong_ambient: ambientOnly(new T.MeshPhongMaterial({ color: new T.Color(0.5, 0.5, 0.5),
                     specular: new T.Color().setRGB(0.05, 0.05, 0.05), shininess: 30 })) };
    })()""")


def midori_side() -> dict:
    """The same plane through midori, at the two tilts, headless."""
    import numpy as np
    from PIL import Image

    out = {}
    for name, scene in (
        ("face_on", PROBE / "probe-face-on.toml"),
        ("reinhard", PROBE / "probe-reinhard.toml"),
        ("tilted", PROBE / "probe-tilted.toml"),
        ("phong", PHONG_PROBE / "probe-face-on.toml"),
        ("point", POINT_PROBE / "probe-plane.toml"),
        ("rect", RECT_PROBE / "probe-plane.toml"),
        ("lambert_ambient", PROBE / "probe-ambient.toml"),
        ("phong_ambient", PHONG_PROBE / "probe-ambient.toml"),
        ("hemi_level", PROBE / "probe-hemisphere.toml"),
        ("hemi_tilt", PROBE / "probe-hemisphere-tilt.toml"),
        ("hemi_up", PROBE / "probe-hemisphere-up.toml"),
        ("fog_linear", PROBE / "probe-fog-linear.toml"),
        ("fog_exp2", PROBE / "probe-fog-exp2.toml"),
        ("fog_white", PROBE / "probe-fog-white.toml"),
        ("headlight", PROBE / "probe-headlight.toml"),
        ("point_lambert", POINT_PROBE / "probe-lambert.toml"),
        ("spot_lambert", SPOT_PROBE / "probe-lambert.toml"),
        ("lambert_doublesided", PROBE / "probe-doublesided.toml"),
        ("lambert_half", PROBE / "probe-half.toml"),
        ("phong_half", PHONG_PROBE / "probe-half.toml"),
        ("phong_doublesided", PHONG_PROBE / "probe-doublesided.toml"),
        ("shadow", SHADOW_PROBE / "probe.toml"),
        ("shadow_lambert", SHADOW_PROBE / "probe-lambert.toml"),
        ("shadow_point", SHADOW_PROBE / "probe-point-lambert.toml"),
        ("shadow_spot", SHADOW_PROBE / "probe-spot-lambert.toml"),
    ):
        with tempfile.TemporaryDirectory(prefix="lambert-probe-") as scratch:
            png = Path(scratch) / f"{name}.png"
            command = still.render_command([], scene, png, 0, 180, headless=True, at=0.0)
            run = subprocess.run(command, cwd=ROOT, check=False, timeout=300, capture_output=True)
            if run.returncode != 0 or not png.is_file():
                raise RuntimeError(f"the {name} render exited with {run.returncode} and wrote no frame")
            pixels = np.array(Image.open(png).convert("RGB"))
            if name == "reinhard":
                out[name] = [int(v) for v in pixels[32, 32]]
                continue
            if name in ("shadow", "shadow_lambert", "shadow_point", "shadow_spot"):
                out[name] = pixels[:, :, 0].astype(int).flatten().tolist()
            elif name == "headlight":
                grey = pixels[:, :, 0].astype(int)
                out[name] = {"above": int(grey[28, 32]), "centre": int(grey[32, 32]), "below": int(grey[36, 32])}
            elif name in ("lambert_doublesided", "phong_doublesided", "lambert_half", "phong_half"):
                out[name] = [int(v) for v in pixels[32, 32]]
            elif name in ("point_lambert", "spot_lambert"):
                grey = pixels[:, :, 0].astype(int)
                out[name] = {"centre": int(grey[32, 32]), "lit": int(grey[36, 32]), "dark": int(grey[38, 32])}
            else:
                out[name] = [int(v) for v in pixels[32, 32]]
    return out


def enclosed_black(grey: list[int]) -> "np.ndarray":
    """The black the frame's border cannot reach: the shadow on the floor.

    The background and a shadow are both pure black here (no ambient light), so
    "dark" alone cannot tell them apart. What can: the background touches the
    frame's edge, a shadow on the floor is enclosed by lit floor on every side.
    Flood from the border through black 4-connected pixels; what is black and
    unreached is the shadow.
    """
    import numpy as np
    from collections import deque

    a = np.array(grey, dtype=int).reshape(128, 128)
    black = a <= 3
    reached = np.zeros_like(black)
    queue = deque()
    for i in range(128):
        for y, x in ((0, i), (127, i), (i, 0), (i, 127)):
            if black[y, x] and not reached[y, x]:
                reached[y, x] = True
                queue.append((y, x))
    while queue:
        y, x = queue.popleft()
        for dy, dx in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            ny, nx = y + dy, x + dx
            if 0 <= ny < 128 and 0 <= nx < 128 and black[ny, nx] and not reached[ny, nx]:
                reached[ny, nx] = True
                queue.append((ny, nx))
    return black & ~reached


def dark_twin() -> tuple[int, int]:
    """Is the lamp still drawn when it is the only light?

    `probe-lambert-refused-dark.toml` is the loud twin: the 1-candela point
    lamp is the ONLY light (`lights = "scene"`) and the crate asks for the
    Lambert mode. Until round 45 the mode had to DECLINE (the PBR path drew
    the lamp); now the mode draws the lamp itself, and the crate must still be
    lit — black would mean the lamp was dropped from the baked list.

    Returns (centre_red, nonblack) for the lane to judge.
    """
    import numpy as np
    from PIL import Image

    with tempfile.TemporaryDirectory(prefix="lambert-probe-") as scratch:
        png = Path(scratch) / "dark.png"
        command = still.render_command([], POINT_PROBE / "probe-lambert-refused-dark.toml", png, 0, 180, headless=True, at=0.0)
        run = subprocess.run(command, cwd=ROOT, check=False, timeout=300, capture_output=True)
        if run.returncode != 0 or not png.is_file():
            raise RuntimeError(f"the dark twin render exited with {run.returncode} and wrote no frame")
        dark = np.array(Image.open(png).convert("RGB")).astype(int)
    return int(dark[64, 64][0]), int((dark.max(2) > 3).sum())


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=9333)
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    try:
        page = cc.Page(arguments.port, 64, 64)
        try:
            page.load()
            three = three_side(page)
        finally:
            page.close()
        midori = midori_side()
    except (cc.CaptureFailed, RuntimeError) as error:
        print(f"lambert-probe: {error}", file=sys.stderr)
        return EXIT_FAILED
    found = {
        "three_face_on": three["face_on"][0], "midori_face_on": midori["face_on"][0],
        "three_tilted": three["tilted"][0], "midori_tilted": midori["tilted"][0],
        "three_phong": three["phong"][0], "midori_phong": midori["phong"][0],
        "three_point": three["point"][0], "midori_point": midori["point"][0],
        "three_rect": three["rect"][0], "midori_rect": midori["rect"][0],
        "three_lambert_ambient": three["lambert_ambient"][0], "midori_lambert_ambient": midori["lambert_ambient"][0],
        "three_phong_ambient": three["phong_ambient"][0], "midori_phong_ambient": midori["phong_ambient"][0],
        "three_hemi_level": three["hemi_level"][0], "midori_hemi_level": midori["hemi_level"][0],
        "three_hemi_tilt": three["hemi_tilt"][0], "midori_hemi_tilt": midori["hemi_tilt"][0],
        "three_hemi_up": three["hemi_up"][0], "midori_hemi_up": midori["hemi_up"][0],
        "three_fog_linear": three["fog_linear"][0], "midori_fog_linear": midori["fog_linear"][0],
        "three_fog_exp2": three["fog_exp2"][0], "midori_fog_exp2": midori["fog_exp2"][0],
        "three_fog_white": three["fog_white"][0], "midori_fog_white": midori["fog_white"][0],
        **{f"{side}_headlight_{k}": three["headlight"][k] if side == "three" else midori["headlight"][k]
           for side in ("three", "midori") for k in ("above", "centre", "below")},
        **{f"{side}_point_lambert": (three if side == "three" else midori)["point_lambert"]["centre"] for side in ("three", "midori")},
        **{f"{side}_spot_lambert": (three if side == "three" else midori)["spot_lambert"]["centre"] for side in ("three", "midori")},
        "three_spot_edge_lit": three["spot_lambert"]["lit"], "midori_spot_edge_lit": midori["spot_lambert"]["lit"],
        "three_spot_edge_dark": three["spot_lambert"]["dark"], "midori_spot_edge_dark": midori["spot_lambert"]["dark"],
        "three_lambert_doublesided": three["lambert_doublesided"], "midori_lambert_doublesided": midori["lambert_doublesided"][0],
        "three_reinhard": three["reinhard"], "midori_reinhard": midori["reinhard"][0],
        "three_lambert_half": three["lambert_half"], "midori_lambert_half": midori["lambert_half"][0],
        "three_phong_half": three["phong_half"], "midori_phong_half": midori["phong_half"][0],
        "three_phong_doublesided": three["phong_doublesided"], "midori_phong_doublesided": midori["phong_doublesided"][0],
        "three_single_sided_back": three["single_sided_back"],
    }
    # The shadow: shape and place, as the overlap of the two engines' enclosed
    # black — and the level inside it, which must be pure black on both sides
    # (the scene has no ambient light, so a shadowed floor receives nothing).
    import numpy as np
    three_shadow = enclosed_black(three["shadow"])
    midori_shadow = enclosed_black(midori["shadow"])
    found["three_shadow_px"] = int(three_shadow.sum())
    found["midori_shadow_px"] = int(midori_shadow.sum())
    found["shadow_iou"] = (three_shadow & midori_shadow).sum() / max(1, (three_shadow | midori_shadow).sum())
    three_grey = np.array(three["shadow"]).reshape(128, 128)
    midori_grey = np.array(midori["shadow"]).reshape(128, 128)
    found["three_shadow_level"] = int(np.median(three_grey[three_shadow])) if three_shadow.any() else -1
    # The same sun shadow read through the LAMBERT mode (round 51): the lit
    # modes cast and receive, so the shadow must be where three.js's Lambert
    # puts it, and the lit levels either side must agree.
    from PIL import Image
    lambert_ref = np.array(Image.open(SHADOW_PROBE / "reference/three-lambert-128x128.png").convert("L")).astype(int).flatten().tolist()
    lambert_ours = np.array(midori["shadow_lambert"]).reshape(128, 128)
    lr, lm = enclosed_black(lambert_ref), enclosed_black(midori["shadow_lambert"])
    found["three_lambert_shadow_px"] = int(lr.sum())
    found["midori_lambert_shadow_px"] = int(lm.sum())
    found["lambert_shadow_iou"] = (lr & lm).sum() / max(1, (lr | lm).sum())
    ref_img = np.array(lambert_ref).reshape(128, 128)
    found["lambert_shadow_floor"] = (int(ref_img[100, 100]), int(lambert_ours[100, 100]))
    found["lambert_shadow_cube"] = (int(ref_img[64, 75]), int(lambert_ours[64, 75]))
    # Placed lamps' shadows (round 56): the same floor and cube under a
    # shadow-casting point lamp and under a spot, each against three.js's frame.
    for kind, three_png in (("point", "three-point-lambert-128x128.png"), ("spot", "three-spot-lambert-128x128.png")):
        ref = np.array(Image.open(SHADOW_PROBE / "reference" / three_png).convert("L")).astype(int).flatten().tolist()
        ours = midori[f"shadow_{kind}"]
        rm, om = enclosed_black(ref), enclosed_black(ours)
        found[f"three_{kind}_shadow_px"] = int(rm.sum())
        found[f"midori_{kind}_shadow_px"] = int(om.sum())
        found[f"{kind}_shadow_iou"] = (rm & om).sum() / max(1, (rm | om).sum())
        rimg = np.array(ref).reshape(128, 128); oimg = np.array(ours).reshape(128, 128)
        found[f"{kind}_shadow_floor"] = (int(rimg[100, 100]), int(oimg[100, 100]))
        found[f"{kind}_shadow_cube"] = (int(rimg[64, 75]), int(oimg[64, 75]))
    found["midori_shadow_level"] = int(np.median(midori_grey[midori_shadow])) if midori_shadow.any() else -1
    print(f"lambert-probe: N·L=1 three.js {found['three_face_on']} midori {found['midori_face_on']}; "
          f"N·L=0.5 three.js {found['three_tilted']} midori {found['midori_tilted']} "
          f"({'the Lambert mode matches three.js' if abs(found['three_tilted'] - found['midori_tilted']) <= 2 else 'STILL DIFFERS'}); "
          f"Phong N·L=1 three.js {found['three_phong']} midori {found['midori_phong']} "
          f"({'the Phong mode matches three.js' if abs(found['three_phong'] - found['midori_phong']) <= 1 else 'STILL DIFFERS'}); "
          f"point plane three.js {found['three_point']} midori {found['midori_point']} "
          f"({'matches' if abs(found['three_point'] - found['midori_point']) <= 1 else 'STILL DIFFERS'}); "
          f"shadow three.js {found['three_shadow_px']}px midori {found['midori_shadow_px']}px "
          f"IoU {found['shadow_iou']:.4f} "
          f"({'same place, same shape' if found['shadow_iou'] >= 0.88 else 'THE SHADOWS DISAGREE'}); "
          f"Lambert-mode shadow three.js {found['three_lambert_shadow_px']}px midori {found['midori_lambert_shadow_px']}px "
          f"IoU {found['lambert_shadow_iou']:.4f}, floor {found['lambert_shadow_floor']} cube {found['lambert_shadow_cube']} "
          f"({'the lit modes cast and receive' if found['lambert_shadow_iou'] >= 0.88 and found['lambert_shadow_floor'][0] == found['lambert_shadow_floor'][1] and found['lambert_shadow_cube'][0] == found['lambert_shadow_cube'][1] else 'THE LAMBERT SHADOW DIFFERS'}); "
          f"placed-lamp shadows: point three.js {found['three_point_shadow_px']}px midori {found['midori_point_shadow_px']}px IoU {found['point_shadow_iou']:.4f}, "
          f"spot three.js {found['three_spot_shadow_px']}px midori {found['midori_spot_shadow_px']}px IoU {found['spot_shadow_iou']:.4f} "
          f"({'both cast through the Lambert mode' if found['point_shadow_iou'] >= 0.88 and found['spot_shadow_iou'] >= 0.88 else 'A PLACED SHADOW IS MISSING'}); "
          f"rect plane three.js {found['three_rect']} midori {found['midori_rect']} "
          f"({'matches' if abs(found['three_rect'] - found['midori_rect']) <= 1 else 'STILL DIFFERS'}); "
          f"ambient-only Lambert three.js {found['three_lambert_ambient']} midori {found['midori_lambert_ambient']}, "
          f"Phong three.js {found['three_phong_ambient']} midori {found['midori_phong_ambient']} "
          f"({'both keep the ambient' if max(abs(found['three_lambert_ambient'] - found['midori_lambert_ambient']), abs(found['three_phong_ambient'] - found['midori_phong_ambient'])) <= 1 else 'A LIT MODE DROPS THE AMBIENT'}); "
          f"hemisphere level/tilt/up three.js {found['three_hemi_level']}/{found['three_hemi_tilt']}/{found['three_hemi_up']} "
          f"midori {found['midori_hemi_level']}/{found['midori_hemi_tilt']}/{found['midori_hemi_up']} "
          f"({'matches' if max(abs(found['three_hemi_level'] - found['midori_hemi_level']), abs(found['three_hemi_tilt'] - found['midori_hemi_tilt']), abs(found['three_hemi_up'] - found['midori_hemi_up'])) <= 1 else 'STILL DIFFERS'}); "
          f"fog linear/exp2/white three.js {found['three_fog_linear']}/{found['three_fog_exp2']}/{found['three_fog_white']} "
          f"midori {found['midori_fog_linear']}/{found['midori_fog_exp2']}/{found['midori_fog_white']} "
          f"({'matches' if max(abs(found['three_fog_linear'] - found['midori_fog_linear']), abs(found['three_fog_exp2'] - found['midori_fog_exp2']), abs(found['three_fog_white'] - found['midori_fog_white'])) <= 1 else 'STILL DIFFERS'}); "
          f"headlight above/centre/below three.js {found['three_headlight_above']}/{found['three_headlight_centre']}/{found['three_headlight_below']} "
          f"midori {found['midori_headlight_above']}/{found['midori_headlight_centre']}/{found['midori_headlight_below']} "
          f"({'matches' if max(abs(found[f'three_headlight_{k}'] - found[f'midori_headlight_{k}']) for k in ('above', 'centre', 'below')) <= 1 else 'STILL DIFFERS'})")
    try:
        dark_red, dark_nonblack = dark_twin()
    except RuntimeError as error:
        print(f"lambert-probe: {error}", file=sys.stderr)
        return EXIT_FAILED
    found["dark_twin_red"] = dark_red
    found["dark_twin_nonblack"] = dark_nonblack
    print(f"lambert-probe: placed lamps — Lambert point three.js {found['three_point_lambert']} midori {found['midori_point_lambert']}; "
          f"spot three.js {found['three_spot_lambert']}/{found['three_spot_edge_lit']}/{found['three_spot_edge_dark']} "
          f"midori {found['midori_spot_lambert']}/{found['midori_spot_edge_lit']}/{found['midori_spot_edge_dark']} (centre/inside/outside the cone); "
          f"dark twin reads {dark_red} over {dark_nonblack} lit px; "
          f"double-sided back face Lambert three.js {found['three_lambert_doublesided']} midori {found['midori_lambert_doublesided']}, "
          f"Phong three.js {found['three_phong_doublesided']} midori {found['midori_phong_doublesided']}, "
          f"single-sided back three.js {found['three_single_sided_back']} "
          f"({'both lit modes draw and light the back face' if max(abs(found['three_lambert_doublesided'] - found['midori_lambert_doublesided']), abs(found['three_phong_doublesided'] - found['midori_phong_doublesided'])) <= 1 else 'BACK FACES DIFFER'}); "
          f"Reinhard face-on three.js {found['three_reinhard']} midori {found['midori_reinhard']} "
          f"({'same curve' if found['three_reinhard'] == found['midori_reinhard'] else 'THE CURVES DIFFER'}); "
          f"half-transparent Lambert three.js {found['three_lambert_half']} midori {found['midori_lambert_half']}, Phong three.js {found['three_phong_half']} midori {found['midori_phong_half']} "
          f"({'alpha written; the two engines blend in different spaces (three.js sRGB, midori linear) — a recorded gap' if found['midori_lambert_half'] == MEASURED['midori_lambert_half'] and found['midori_phong_half'] == MEASURED['midori_phong_half'] else 'THE ALPHA OUTPUT CHANGED'})")
    failures = []
    # Claim 1: the light units agree — face-on, the two engines draw the same grey.
    if abs(found["three_face_on"] - found["midori_face_on"]) > 3:
        failures.append(f"face-on differs by {abs(found['three_face_on'] - found['midori_face_on'])} (> 3): the units do not agree")
    # Claim 2: at a slant midori is brighter — Burley, not a unit error. The
    # Lambert material closes this exactly and cannot be registered yet (a
    # third MaterialPlugin breaks the bindless path; see the plugin source).
    if abs(found["midori_point"] - found["three_point"]) > 1:
        failures.append(f"the point-light plane differs by {abs(found['midori_point'] - found['three_point'])} (> 1): "
                        "the point lamp or its falloff is not three.js's")
    for mode in ("lambert", "phong"):
        if abs(found[f"midori_{mode}_doublesided"] - found[f"three_{mode}_doublesided"]) > 1:
            failures.append(f"the {mode} mode's double-sided back face reads {found[f'midori_{mode}_doublesided']} against three.js "
                            f"{found[f'three_{mode}_doublesided']}: back faces are culled or not lit with the flipped normal")
    if found["midori_reinhard"] != found["three_reinhard"]:
        failures.append(f"the face-on plane through Reinhard reads {found['midori_reinhard']} against three.js {found['three_reinhard']}: the lit modes stopped applying the view's tone curve")
    # Transparency: the lit modes write three.js's alpha (opacity x texel.a);
    # the two engines then blend in different spaces, so the pair is recorded,
    # not equated. What IS asserted is midori's own blended reading: a mode
    # that wrote alpha 1.0 would read the opaque 184 / 213.
    for mode, opaque in (("lambert", 184), ("phong", 213)):
        if found[f"midori_{mode}_half"] != MEASURED[f"midori_{mode}_half"]:
            failures.append(f"the {mode} mode's half-transparent plane reads {found[f'midori_{mode}_half']}, not {MEASURED[f'midori_{mode}_half']}: "
                            f"the alpha output changed (opaque would read {opaque})")
        if abs(found[f"three_{mode}_half"] * 2 - opaque) > 2:
            failures.append(f"three.js's half-transparent {mode} plane reads {found[f'three_{mode}_half']}: it no longer blends in sRGB output space")
    if found["three_single_sided_back"] != 0:
        failures.append("three.js's single-sided back face is not culled — the probe scene is wrong")
    for k in ("above", "centre", "below"):
        if abs(found[f"midori_headlight_{k}"] - found[f"three_headlight_{k}"]) > 1:
            failures.append(f"the headlight reads {found[f'midori_headlight_{k}']} against three.js {found[f'three_headlight_{k}']} at '{k}': "
                            "the lit mode's headlight is not a per-pixel lamp at the camera (or is a directional light)")
    for fog in ("linear", "exp2", "white"):
        if abs(found[f"midori_fog_{fog}"] - found[f"three_fog_{fog}"]) > 1:
            failures.append(f"the fog reads {found[f'midori_fog_{fog}']} against three.js {found[f'three_fog_{fog}']} on '{fog}': "
                            "the lit mode's fog is not three.js's (depth axis, smoothstep, or the output-space mix)")
    for tilt in ("level", "tilt", "up"):
        if abs(found[f"midori_hemi_{tilt}"] - found[f"three_hemi_{tilt}"]) > 1:
            failures.append(f"the hemisphere light reads {found[f'midori_hemi_{tilt}']} against three.js "
                            f"{found[f'three_hemi_{tilt}']} at '{tilt}': the lit mode's hemisphere term is not three.js's")
    for mode in ("lambert", "phong"):
        if abs(found[f"midori_{mode}_ambient"] - found[f"three_{mode}_ambient"]) > 1:
            failures.append(f"the {mode} mode under ambient-only light reads {found[f'midori_{mode}_ambient']} against "
                            f"three.js {found[f'three_{mode}_ambient']}: the lit mode drops or misreads the ambient")
    if abs(found["midori_rect"] - found["three_rect"]) > 1:
        failures.append(f"the area-light plane differs by {abs(found['midori_rect'] - found['three_rect'])} (> 1): "
                        "nits were not bridged to lumens by pi x L x A, or the LUT feature is off")
    if abs(found["midori_phong"] - found["three_phong"]) > 1:
        failures.append(f"the Phong highlight differs by {abs(found['midori_phong'] - found['three_phong'])} (> 1): "
                        "the Blinn-Phong branch is not three.js's")
    if abs(found["midori_tilted"] - found["three_tilted"]) > 2:
        failures.append(f"the slant faces differ by {abs(found['midori_tilted'] - found['three_tilted'])} (> 2): the Lambert path is not taking effect")
    # Claim: the sun's shadow lands in the same place with the same shape. Not
    # 1.0 and not meant to be: the two engines filter the shadow edge
    # differently (three.js PCF against Bevy's own), and a ~280-pixel blob's
    # perimeter is where they disagree — 28 px at last measure. 0.88 sits
    # under that reading with room for a rasteriser's one-pixel opinion.
    if found["shadow_iou"] < 0.88:
        failures.append(f"the shadows disagree: IoU {found['shadow_iou']:.4f} (< 0.88), "
                        f"three.js {found['three_shadow_px']}px midori {found['midori_shadow_px']}px")
    for side in ("three", "midori"):
        if found[f"{side}_shadow_level"] != 0:
            failures.append(f"{side}'s shadow is not black ({found[f'{side}_shadow_level']}): the floor is lit inside the shadow")
    if found["three_shadow_px"] == 0 or found["midori_shadow_px"] == 0:
        failures.append("one side cast no shadow at all")
    # The same through the Lambert mode (round 51). A material with
    # `enable_shadows() -> false` reads no shadow here — that was the whole of
    # the rounds 47-50 mystery.
    if found["lambert_shadow_iou"] < 0.88 or found["midori_lambert_shadow_px"] == 0:
        failures.append(f"the Lambert mode's shadow reads {found['midori_lambert_shadow_px']}px IoU {found['lambert_shadow_iou']:.4f}: "
                        "the lit modes stopped casting or receiving")
    for what in ("floor", "cube"):
        a, b = found[f"lambert_shadow_{what}"]
        if abs(a - b) > 1:
            failures.append(f"the Lambert mode's {what} beside the shadow reads {b} against three.js {a}")
    # Placed lamps' shadows (round 56): a light plugin that drops `shadows`
    # under light.point, or a lit mode that reads no placed shadow, fails here.
    for kind in ("point", "spot"):
        if found[f"{kind}_shadow_iou"] < 0.88 or found[f"midori_{kind}_shadow_px"] == 0:
            failures.append(f"the Lambert mode's {kind}-lamp shadow reads {found[f'midori_{kind}_shadow_px']}px IoU {found[f'{kind}_shadow_iou']:.4f}: "
                            "the lit modes stopped reading a placed lamp's shadow")
        for what in ("floor", "cube"):
            a, b = found[f"{kind}_shadow_{what}"]
            if abs(a - b) > 1:
                failures.append(f"the {kind}-lamp {what} beside the shadow reads {b} against three.js {a}")
    # Claim (round 45): the lit modes draw point and spot lamps themselves, in
    # three.js's units, and match three.js's Lambert under the same lamps —
    # centre, inside the cone, and outside it. And the lamp is never dropped
    # from the baked list: the dark twin (the lamp as the only light) stays lit.
    for k in ("point_lambert", "spot_lambert", "spot_edge_lit", "spot_edge_dark"):
        if abs(found[f"midori_{k}"] - found[f"three_{k}"]) > 1:
            failures.append(f"the Lambert mode under a placed lamp reads {found[f'midori_{k}']} against three.js "
                            f"{found[f'three_{k}']} on '{k}': the attenuation is not three.js's")
    if found["dark_twin_nonblack"] < 1000 or found["dark_twin_red"] < 60:
        failures.append(f"the dark twin reads {found['dark_twin_red']} over {found['dark_twin_nonblack']} px: "
                        "the lamp was dropped from the material's baked list")
    for line in failures:
        print(f"✗ {line}")
    return EXIT_FAILED if failures else EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # The claim is a relation between four numbers, and the relation is what
    # the tool asserts; pin the numbers themselves so a drift is visible.
    expect(MEASURED["three_face_on"] == 184 and MEASURED["midori_face_on"] == 184,
           "face-on: both draw 184 — the units agree and the Lambert lobe matches")
    expect(MEASURED["three_tilted"] == 134 and MEASURED["midori_tilted"] == 134,
           "tilted: both draw 134 — no Burley scattering on the Lambert path")
    # sRGB 184 -> 0.485 linear and 134 -> 0.243 linear: the +13% the matrix saw.
    def decode(v: int) -> float:
        u = v / 255
        return u / 12.92 if u <= 0.04045 else ((u + 0.055) / 1.055) ** 2.4
    ratio = decode(MEASURED["midori_tilted"]) / decode(MEASURED["three_tilted"])
    expect(abs(ratio - 1.0) < 0.01, f"the slant gap is gone (measured ratio {ratio:.3f})")
    for scene in (PROBE / "probe-face-on.toml", PROBE / "probe-tilted.toml"):
        expect(scene.is_file(), f"{scene.name} is committed")
    # The rendered numbers pin the *result*; this pins the recipe, because no
    # pixel in this lane would move if `basic.wesl` lost its `/ PI` — it would
    # only be wrong. (lambert-mode-r1: deleting it left every selftest green.)
    shader = Path(__file__).resolve().parent.parent / "packages/midori-model/basic.wesl"
    expect(shader.is_file(), "basic.wesl is where the Lambert mode lives")
    if shader.is_file():
        text = shader.read_text(encoding="utf-8")
        expect("material.mode == 1u" in text, "the shader branches on the Lambert mode")
        expect("(light_sum + headlight_irradiance(n, vertex.world_position.xyz)\n"
               "                + lights.ambient_color.rgb + hemisphere_irradiance(n)) / PI" in text.replace("    ", "    ") or
               "light_sum + headlight_irradiance(n, vertex.world_position.xyz)" in text and "+ hemisphere_irradiance(n)) / PI" in text,
               "and divides the summed light — headlight, ambient and hemisphere included — by pi exactly once")
        expect("lights.n_directional_lights" in text, "and reads the directional lights")
        expect("clamp(dot(n, light.direction_to_light), 0.0, 1.0)" in text,
               "and clamps N·L the way three.js saturate() does")
        # The Phong branch is three.js's `bsdfs.glsl.js` transcribed. Its parts
        # are the claim: G is the constant 0.25, D is
        # (1/π)(s/2+1)·dotNH^s, and F is F_Schlick with f90 = 1.
        expect("material.mode == 2u" in text, "the shader branches on the Phong mode")
        expect("fn brdf_blinn_phong(" in text, "and has the Blinn-Phong BRDF as a function")
        expect("(1.0 / PI) * (shininess * 0.5 + 1.0) * pow(dot_nh, shininess)" in text,
               "and D_BlinnPhong is (1/π)(s/2+1)·dotNH^s")
        expect("let g = 0.25;" in text, "and G_BlinnPhong_Implicit is the constant 0.25")
        expect("(vec3<f32>(1.0) - specular_color) * pow(1.0 - dot_vh, 5.0)" in text,
               "and F_Schlick has f90 = 1")
        expect("view.world_position - vertex.world_position.xyz" in text,
               "and the view direction comes from the view's world position")
    # The four numbers above are only meaningful if the committed frames still
    # produce them (lambert-probe-r1: the literals and the artefacts had drifted
    # apart and nothing noticed).
    from PIL import Image
    import numpy as np
    # A scene with a shadow-casting light must **not** take the Lambert mode:
    # Since round 51 a shadow-casting sun no longer refuses the lit modes: the
    # Lambert mode takes this plane and reads its face-on value (nothing stands
    # between the sun and the plane, so the shadow factor is 1). The PBR
    # reading, 185, is what a refusal would leave behind.
    shadowed = REFERENCE / "midori-shadowed.png"
    expect(shadowed.is_file(), "the shadowed probe's frame is committed")
    if shadowed.is_file():
        centre = int(np.array(Image.open(shadowed).convert("RGB"))[32, 32][0])
        expect(
            centre == MEASURED["midori_face_on"],
            f"a shadow-casting sun no longer refuses the Lambert mode: {centre} should be "
            f"{MEASURED['midori_face_on']}, not the PBR reading one level above",
        )
    for kind, three_px, ours_px, iou in (("point", 646, 639, 0.9739), ("spot", 649, 644, 0.971)):
        png = SHADOW_PROBE / f"reference/midori-{kind}-lambert-128x128.png"
        expect(png.is_file(), f"the {kind}-lamp shadow frame is committed")
        if png.is_file():
            grey = np.array(Image.open(png).convert("L")).astype(int).flatten().tolist()
            expect(int(enclosed_black(grey).sum()) == ours_px, f"the committed {kind} shadow reads its recorded pixel count")
    # The Lambert-mode shadow frame is committed and reads the lane's numbers.
    lambert_shadow_png = SHADOW_PROBE / "reference/midori-lambert-128x128.png"
    expect(lambert_shadow_png.is_file(), "the Lambert-mode shadow frame is committed")
    if lambert_shadow_png.is_file():
        grey = np.array(Image.open(lambert_shadow_png).convert("L")).astype(int).flatten().tolist()
        mask = enclosed_black(grey)
        expect(int(mask.sum()) == MEASURED["midori_lambert_shadow_px"],
               f"the committed Lambert shadow reads {int(mask.sum())}px and the tool says {MEASURED['midori_lambert_shadow_px']}")
    reinhard_png = REFERENCE / "midori-face-reinhard.png"
    expect(reinhard_png.is_file(), "the Reinhard probe's frame is committed")
    if reinhard_png.is_file():
        centre = int(np.array(Image.open(reinhard_png).convert("RGB"))[32, 32][0])
        expect(centre == MEASURED["midori_reinhard"], f"the Reinhard frame reads {centre} and the tool says {MEASURED['midori_reinhard']}")
    point_png = POINT_PROBE / "reference/midori-point-plane.png"
    expect(point_png.is_file(), "the point-light probe's frame is committed")
    if point_png.is_file():
        centre = int(np.array(Image.open(point_png).convert("RGB"))[32, 32][0])
        expect(centre == MEASURED["midori_point"],
               f"the point frame reads {centre} and the tool says {MEASURED['midori_point']}")
    # The point lamp's conversion lives in the light plugin: candela in the
    # document, lumens on Bevy's wire, and the range a first version wrote as
    # zero — which made the lamp affect nothing at all.
    light_source = Path(__file__).resolve().parent.parent / "packages/midori-light/src/lib.rs"
    expect(light_source.is_file(), "the light plugin is where the point lamp lives")
    if light_source.is_file():
        text = light_source.read_text(encoding="utf-8")
        expect("intensity: intensity * std::f32::consts::TAU * 2.0" in text,
               "the lamp converts candela to lumens (x 4pi = 2 tau)")
        expect("range: 0.0" not in text.split("fn mount_point")[1].split("\nfn ")[0],
               "and never writes Bevy's PointLight range (0 affects nothing)")
    phong_png = PHONG_PROBE / "reference/midori-phong.png"
    expect(phong_png.is_file(), "the Phong probe's frame is committed")
    if phong_png.is_file():
        centre = int(np.array(Image.open(phong_png).convert("RGB"))[32, 32][0])
        expect(centre == MEASURED["midori_phong"],
               f"the Phong frame reads {centre} and the tool says {MEASURED['midori_phong']}")
    for mode, folder in (("lambert", PROBE), ("phong", PHONG_PROBE)):
        amb_png = folder / "reference/midori-ambient.png"
        expect(amb_png.is_file(), f"the {mode} ambient-only probe's frame is committed")
        if amb_png.is_file():
            centre = int(np.array(Image.open(amb_png).convert("RGB"))[32, 32][0])
            expect(centre == MEASURED[f"midori_{mode}_ambient"],
                   f"the {mode} ambient frame reads {centre} and the tool says {MEASURED[f'midori_{mode}_ambient']}")
        if amb_png.is_file():
            expect(centre != 0, f"the {mode} ambient frame is lit: the mode must not drop the ambient")
    hl_png = PROBE / "reference/midori-headlight.png"
    expect(hl_png.is_file(), "the headlight probe's frame is committed")
    if hl_png.is_file():
        grey = np.array(Image.open(hl_png).convert("L")).astype(int)
        for k, y in (("above", 28), ("centre", 32), ("below", 36)):
            expect(int(grey[y, 32]) == MEASURED[f"midori_headlight_{k}"],
                   f"the committed headlight frame reads {int(grey[y, 32])} at '{k}' and the tool says {MEASURED[f'midori_headlight_{k}']}")
        expect(int(grey[28, 32]) != int(grey[36, 32]), "and its column varies: a lamp at the camera is not a directional light")
    for fog in ("linear", "exp2", "white"):
        fog_png = PROBE / f"reference/midori-fog-{fog}.png"
        expect(fog_png.is_file(), f"the fog '{fog}' probe's frame is committed")
        if fog_png.is_file():
            centre = int(np.array(Image.open(fog_png).convert("RGB"))[32, 32][0])
            expect(centre == MEASURED[f"midori_fog_{fog}"],
                   f"the fog '{fog}' frame reads {centre} and the tool says {MEASURED[f'midori_fog_{fog}']}")
    for mode, folder in (("lambert", PROBE), ("phong", PHONG_PROBE)):
        half_png = folder / "reference/midori-half.png"
        expect(half_png.is_file(), f"the {mode} half-transparent probe's frame is committed")
        if half_png.is_file():
            centre = int(np.array(Image.open(half_png).convert("RGB"))[32, 32][0])
            expect(centre == MEASURED[f"midori_{mode}_half"],
                   f"the {mode} half-transparent frame reads {centre} and the tool says {MEASURED[f'midori_{mode}_half']}")
            expect(60 < centre < 180, f"and is a blend, not opaque: {centre}")
    for mode, folder in (("lambert", PROBE), ("phong", PHONG_PROBE)):
        ds_png = folder / "reference/midori-doublesided.png"
        expect(ds_png.is_file(), f"the {mode} double-sided probe's frame is committed")
        if ds_png.is_file():
            centre = int(np.array(Image.open(ds_png).convert("RGB"))[32, 32][0])
            expect(centre == MEASURED[f"midori_{mode}_doublesided"],
                   f"the {mode} double-sided frame reads {centre} and the tool says {MEASURED[f'midori_{mode}_doublesided']}")
            expect(centre > 0, f"the {mode} back face is DRAWN (not culled) and lit")
    basic_rs = Path(__file__).resolve().parent.parent / "packages/midori-model/src/basic.rs"
    if basic_rs.is_file():
        rust = basic_rs.read_text(encoding="utf-8")
        expect("#[bind_group_data(BasicMaterialKey)]" in rust, "the material carries a pipeline key for double-sidedness")
        expect("descriptor.primitive.cull_mode = None;" in rust, "and specialize stops culling for a double-sided material")
        expect('"DOUBLE_SIDED".into()' in rust, "and pushes the shader def the normal flip is gated by")
        expect("fn enable_shadows() -> bool {\n        true" in rust,
               "the material casts and receives: with false, Bevy never renders its meshes into the atlas and no lookup finds a caster")
        expect("standard.cull_mode.is_none() && standard.double_sided" in rust,
               "the unlit conversion accepts a double-sided material (cull None because double_sided) and nothing else that leaves cull None")
    for tilt in ("level", "tilt", "up"):
        hemi_png = PROBE / f"reference/midori-hemisphere{'' if tilt == 'level' else '-' + tilt}.png"
        expect(hemi_png.is_file(), f"the hemisphere '{tilt}' probe's frame is committed")
        if hemi_png.is_file():
            centre = int(np.array(Image.open(hemi_png).convert("RGB"))[32, 32][0])
            expect(centre == MEASURED[f"midori_hemi_{tilt}"],
                   f"the hemisphere '{tilt}' frame reads {centre} and the tool says {MEASURED[f'midori_hemi_{tilt}']}")
    shader = Path(__file__).resolve().parent.parent / "packages/midori-model/basic.wesl"
    expect(shader.is_file(), "basic.wesl is where the lit modes live")
    if shader.is_file():
        wesl = shader.read_text(encoding="utf-8")
        expect("@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;" in wesl,
               "the lit modes apply the view's tone curve in the shader (an LDR view tone-maps there)")
        expect(wesl.count("tone_mapping(vec4<f32>(") == 2, "for every mode and for the sky")
        expect(wesl.index("rgb = tone_mapping(vec4<f32>(rgb, 1.0), view.color_grading).rgb;") < wesl.index("rgb = three_js_fog(rgb, vertex.world_position.xyz);"),
               "tone-mapped first, fogged after: three.js's fragment order")
        expect("0.5 * dot(n, material.hemi_dir.xyz) + 0.5" in wesl,
               "the hemisphere weight is three.js's: 0.5 * N.dir + 0.5")
        expect(wesl.count("hemisphere_irradiance(n)") == 2, "both lit modes add the hemisphere irradiance")
        expect(wesl.count("headlight_irradiance(n, vertex.world_position.xyz)") == 2, "both lit modes add the headlight")
        expect("normalize(view.world_position - world)" in wesl, "the headlight's direction is fragment-to-camera, per pixel")
        expect("@builtin(front_facing) front_facing: bool" in wesl, "the fragment reads gl_FrontFacing")
        expect("let alpha = material.base_color.a * sampled.a * vertex_tint.a;" in wesl,
               "every mode writes opacity x texel.a x vertex-tint alpha (round 80: the unlit mode blends too — the voxel painter's roll-over cursor)")
        expect("import bevy_pbr::render::shadows::fetch_directional_shadow as bevy_shadow;" in wesl,
               "the sun's shadow is Bevy's own directional lookup, imported — not transcribed")
        expect(wesl.count("bevy_shadow(i, vec4<f32>(vertex.world_position.xyz, 1.0), n, shadow_view_z") == 2,
               "both lit loops multiply by the sun's shadow")
        expect("(view.view_from_world * vec4<f32>(vertex.world_position.xyz, 1.0)).z;" in wesl,
               "with the raw view-space z the cascade selection expects (its positive twin selects cascade 0 everywhere)")
        expect("fetch_point_shadow as bevy_point_shadow" in wesl and "fetch_spot_shadow as bevy_spot_shadow" in wesl,
               "placed lamps' shadows are Bevy's own point and spot lookups, imported")
        expect(wesl.count("let shadow = placed_shadow(p, s.w > 0.5, n, world, frag_coord);") == 2,
               "both placed loops (diffuse and specular) read the lamp's shadow")
        expect("clustered_lights.data" in wesl and "PLACED_SHADOWS_ENABLED_BIT" in wesl,
               "the lamp is found in Bevy's cluster data and read only when it casts")
    light_rs = Path(__file__).resolve().parent.parent / "packages/midori-light/src/lib.rs"
    if light_rs.is_file():
        light = light_rs.read_text(encoding="utf-8")
        expect("shadow_maps_enabled: config.shadows," in light and light.count("shadows: config.shadows,") == 2,
               "light.point and light.spot both enable Bevy's shadow maps and tell the lit modes")
        expect("pub shadows: bool," in light[light.index("pub struct PointConfig"):light.index("pub struct SpotConfig")],
               "light.point reads `shadows` (before round 56 it was silently dropped)")
        expect("select(-n, n, front_facing)" in wesl and wesl.count("face_forward(normalize(vertex.world_normal), front_facing)") == 4,
               "both lit modes, the mirror mode and the normal-material mode flip the normal on back faces (three.js normal_fragment_begin)")
        expect(wesl.count("placed_irradiance(n, vertex.world_position.xyz, vertex.position.xy)") == 2, "both lit modes add the placed lamps' irradiance")
        expect(wesl.count("placed_specular(v, n, vertex.world_position.xyz, vertex.position.xy)") == 1, "the Phong mode adds the placed lamps' highlight")
        expect("1.0 / max(pow(distance, c.w), 0.01)" in wesl, "the distance falloff is three.js's Frostbite window over decay")
        expect("smoothstep(k.x, k.y, dot(l, s.xyz))" in wesl, "the spot cone is three.js's smoothstep(coneCos, penumbraCos, angleCos)")
        expect(wesl.count("three_js_fog(") == 3, "every mode fogs through the one tail call (the gated definition and its @else twin)")
        expect("smoothstep(fog.be.x, fog.be.y, depth)" in wesl, "linear fog is three.js's smoothstep over near..far")
        expect("-(view.view_from_world * vec4<f32>(world, 1.0)).z" in wesl,
               "the fog depth is the view-space distance along the camera axis, not the Euclidean one")
        expect("srgb_to_linear(mix(linear_to_srgb(rgb), linear_to_srgb(fog.base_color.rgb), factor))" in wesl,
               "the fog mixes in the OUTPUT space, as three.js does (fog_fragment after colorspace_fragment)")
        # The fog binding exists only on a view that has fog (Bevy gates
        # binding 13 by DISTANCE_FOG). The first version read it unconditionally
        # and every Lambert material on every un-fogged scene drew nothing.
        fog_fn = wesl.find("fn three_js_fog(")
        expect(fog_fn > 0 and "@if(DISTANCE_FOG)" in wesl[max(0, fog_fn - 200):fog_fn],
               "three_js_fog is gated by @if(DISTANCE_FOG)")
        expect(wesl.count("fn three_js_fog(") == 2, "and has an @else twin for un-fogged views")
        # Field order IS the wire layout: the Rust struct lists the hemisphere
        # fields last, so must the WGSL struct — a copy that put them after
        # base_color read 187 at every tilt.
        rust = (Path(__file__).resolve().parent.parent / "packages/midori-model/src/basic.rs").read_text(encoding="utf-8")
        names = ("base_color", "mode", "emissive", "specular", "shininess", "hemi_sky", "hemi_ground", "hemi_dir", "headlight", "n_placed", "placed")
        rust_pos = [rust.find(f"pub {name}:") for name in names]
        wgsl_struct = wesl.split("struct BasicUniform {", 1)[1].split("};", 1)[0]
        wgsl_pos = [wgsl_struct.find(f"{name}:") for name in names]
        expect(all(p >= 0 for p in rust_pos) and all(p >= 0 for p in wgsl_pos), "every uniform field is in both files")
        expect(wgsl_pos == sorted(wgsl_pos) and rust_pos == sorted(rust_pos) and len(set(wgsl_pos)) == 11,
               f"the WGSL uniform lists the fields in the Rust order (wgsl positions {wgsl_pos}, rust {rust_pos})")
        lambert_branch = wesl.split("material.mode == 1u", 1)[1].split("material.mode == 2u", 1)[0]
        phong_branch = wesl.split("material.mode == 2u", 1)[1]
        expect("lights.ambient_color.rgb" in lambert_branch, "the Lambert mode adds the ambient into the irradiance sum")
        expect("lights.ambient_color.rgb" in phong_branch, "the Phong mode adds the ambient into the irradiance sum")
        expect(lambert_branch.count("/ PI") == 1 and phong_branch.count("/ PI") == 1,
               "one division by π per mode, after the ambient and hemisphere join the sum — not a second one for either")
    rect_png = RECT_PROBE / "reference/midori-rect-plane.png"
    expect(rect_png.is_file(), "the area-light probe's frame is committed")
    if rect_png.is_file():
        centre = int(np.array(Image.open(rect_png).convert("RGB"))[32, 32][0])
        expect(centre == MEASURED["midori_rect"],
               f"the area-light frame reads {centre} and the tool says {MEASURED['midori_rect']}")
    workspace_manifest = Path(__file__).resolve().parent.parent / "Cargo.toml"
    expect(workspace_manifest.is_file(), "the workspace manifest is where the bevy features live")
    if workspace_manifest.is_file():
        manifest_text = workspace_manifest.read_text(encoding="utf-8")
        expect('"area_light_luts"' in manifest_text,
               "the area-light LUT feature is enabled: without it RectLight mounts, warns, and lights nothing")
    if light_source.is_file():
        text = light_source.read_text(encoding="utf-8")
        expect("intensity: intensity * std::f32::consts::PI * area" in text.split("fn mount_rect")[1].split("\nfn ")[0],
               "the area lamp bridges nits to lumens by pi x L x A")
    # The placed-lamp contract (round 45): the lit modes draw point and spot
    # lamps themselves. Three frames are committed and must read back as the
    # tool says; the dark twin (the lamp as the only light) must be LIT — it
    # is the one frame that goes black if the lamp drops out of the baked list.
    for frame, keys in ((POINT_PROBE / "reference/midori-lambert-point.png", ("midori_point_lambert",)),
                        (SPOT_PROBE / "reference/midori-lambert-spot.png", ("midori_spot_lambert", "midori_spot_edge_lit", "midori_spot_edge_dark"))):
        expect(frame.is_file(), f"{frame.name} is committed")
        if frame.is_file():
            grey = np.array(Image.open(frame).convert("L")).astype(int)
            pixels = {"midori_point_lambert": int(grey[32, 32]), "midori_spot_lambert": int(grey[32, 32]),
                      "midori_spot_edge_lit": int(grey[36, 32]), "midori_spot_edge_dark": int(grey[38, 32])}
            for key in keys:
                expect(pixels[key] == MEASURED[key], f"the committed {frame.name} reads {pixels[key]} at '{key}' and the tool says {MEASURED[key]}")
    dark_png = POINT_PROBE / "reference/midori-refused-dark-128x128.png"
    expect(dark_png.is_file(), "the dark twin's frame is committed")
    if dark_png.is_file():
        dark = np.array(Image.open(dark_png).convert("RGB")).astype(int)
        expect(int(dark[64, 64][0]) == MEASURED["dark_twin_red"],
               f"the committed dark twin reads {int(dark[64, 64][0])} and the tool says {MEASURED['dark_twin_red']}")
        expect(int((dark.max(2) > 3).sum()) == MEASURED["dark_twin_nonblack"],
               f"the committed dark twin has {int((dark.max(2) > 3).sum())} lit px and the tool says {MEASURED['dark_twin_nonblack']}")
    model_source = Path(__file__).resolve().parent.parent / "packages/midori-model/src/lib.rs"
    expect(model_source.is_file(), "the model plugin is where the dress bakes the lamps")
    if model_source.is_file():
        text = model_source.read_text(encoding="utf-8")
        expect(".with_placed_lights(&lamps)" in text, "the dress bakes the scene's placed lamps into lit-mode materials")
        expect("shadowed_lights" not in text, "a shadow-casting sun no longer refuses the lit modes (round 51)")
        expect("lamp.shadows)" not in text, "and a shadow-casting placed lamp no longer refuses the lit modes either (round 56: its shadow is read through Bevy's lookup)")
        dark_scene = (POINT_PROBE / "probe-lambert-refused-dark.toml").read_text(encoding="utf-8")
        expect('lights = "scene"' in dark_scene and "lambert = true" in dark_scene,
               "the dark twin really is the lamp alone under a lambert request")
    light_source = Path(__file__).resolve().parent.parent / "packages/midori-light/src/lib.rs"
    if light_source.is_file():
        lsrc = light_source.read_text(encoding="utf-8")
        expect(lsrc.count("PlacedLight {") == 2, "both mount_point and mount_spot carry the three.js-unit component (a lost edit once left them out)")
    # The shadow probe's two frames are committed, and reading them back with
    # the tool's own mask must reproduce the tool's own numbers — otherwise the
    # lane measures one thing and the committed evidence shows another.
    three_shadow_png = SHADOW_PROBE / "reference/three-128x128.png"
    midori_shadow_png = SHADOW_PROBE / "reference/midori-128x128.png"
    for frame in (three_shadow_png, midori_shadow_png):
        expect(frame.is_file(), f"{frame.name} is committed")
    if three_shadow_png.is_file() and midori_shadow_png.is_file():
        three_grey = np.array(Image.open(three_shadow_png).convert("L")).astype(int).flatten().tolist()
        midori_grey = np.array(Image.open(midori_shadow_png).convert("L")).astype(int).flatten().tolist()
        three_mask = enclosed_black(three_grey)
        midori_mask = enclosed_black(midori_grey)
        expect(int(three_mask.sum()) == MEASURED["three_shadow_px"],
               f"the committed three.js shadow reads {int(three_mask.sum())}px and the tool says {MEASURED['three_shadow_px']}")
        expect(int(midori_mask.sum()) == MEASURED["midori_shadow_px"],
               f"the committed midori shadow reads {int(midori_mask.sum())}px and the tool says {MEASURED['midori_shadow_px']}")
        iou = (three_mask & midori_mask).sum() / max(1, (three_mask | midori_mask).sum())
        expect(abs(iou - MEASURED["shadow_iou"]) < 1e-3,
               f"the committed pair's IoU is {iou:.4f} and the tool says {MEASURED['shadow_iou']}")
        expect(int(np.median(np.array(midori_grey).reshape(128, 128)[midori_mask])) == 0,
               "the committed midori shadow is pure black: no light reaches the shadowed floor")
    # The mask's negative control: a frame whose black all touches the border
    # is all background — no shadow — and a black blob enclosed by grey is
    # exactly the blob, however much black surrounds the floor.
    all_border = [0] * (128 * 128)
    expect(int(enclosed_black(all_border).sum()) == 0, "an all-black frame has no enclosed shadow")
    floor = [175] * (128 * 128)
    for y in range(50, 60):
        for x in range(40, 50):
            floor[y * 128 + x] = 0
    expect(int(enclosed_black(floor).sum()) == 100, "an enclosed black blob is the whole shadow and nothing else")
    ring = [0] * (128 * 128)
    for y in range(20, 108):
        for x in range(20, 108):
            ring[y * 128 + x] = 175
    for y in range(50, 60):
        for x in range(40, 50):
            ring[y * 128 + x] = 0
    expect(int(enclosed_black(ring).sum()) == 100, "a shadow on a floor that floats in black is still only the blob")
    for name, expected in (("midori-nl-1.png", MEASURED["midori_face_on"]), ("midori-nl-0.5.png", MEASURED["midori_tilted"])):
        frame = REFERENCE / name
        expect(frame.is_file(), f"{name} is committed")
        if frame.is_file():
            centre = int(np.array(Image.open(frame).convert("RGB"))[32, 32][0])
            expect(centre == expected, f"{name}'s centre pixel is {centre}, and the tool says {expected}")
    print(f"lambert-probe selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
