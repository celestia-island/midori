//! The sky behind the scene: `[camera.skybox]`, three.js's `scene.background`.
//!
//! Two spellings, as three.js has them. Six cube faces (`CubeTextureLoader`
//! order: +x, -x, +y, -y, +z, -z) become one six-layer `Image` read as a cube
//! and are handed to Bevy's own `Skybox` on the camera. One equirectangular
//! image (`EquirectangularReflectionMapping`, 2:1) is resampled into the same
//! six faces on the CPU with three.js's own mapping (`equirectUv` in
//! `common.glsl.js`: `u = atan2(z, x) / 2π + 0.5`, `v = asin(y) / π + 0.5`)
//! and the standard cube face directions, then takes the same path.
//!
//! The images load asynchronously, so the camera is spawned first and a
//! `SkyboxPending` entity holds the handles; `finish_skyboxes` composes the
//! cube once every image is in and mounts the `Skybox`. Each image is also
//! announced as a [`SceneImage`], which is what the still tool waits for — a
//! capture is not requested while a face is loading, and one that never loads
//! fails the still rather than drawing the scene without its sky.

use bevy::asset::{AssetServer, Assets, Handle};
use bevy::ecs::prelude::*;
use bevy::image::Image;
use bevy::render::render_resource::TextureFormat;
use midori_plugin::{SceneImage, faces_to_equirect};
use midori_scene::SkyboxSpec;

/// Which images a camera's skybox waits for.
#[derive(Component)]
pub struct SkyboxPending {
    /// The camera the finished skybox goes on.
    pub camera: Entity,
    /// The source images, in their spelling.
    pub source: SkyboxSource,
}

/// The two spellings of a skybox's pixels, with the loaded handles.
pub enum SkyboxSource {
    /// six faces, +x, -x, +y, -y, +z, -z
    Faces([Handle<Image>; 6]),
    /// one 2:1 image
    Equirect(Handle<Image>),
}

/// Starts loading a camera's skybox and parks the handles on the camera.
///
/// Called from `spawn_camera` once the camera entity exists. A world without
/// an asset server (the headless test worlds, `midori validate`) logs and
/// mounts nothing: there is nothing to load from.
pub fn start_skybox(world: &mut World, camera_entity: Entity, spec: &SkyboxSpec) {
    let Some(server) = world.get_resource::<AssetServer>() else {
        bevy::log::warn!(
            "midori: this world has no asset server, so the camera's skybox is not mounted"
        );
        return;
    };
    let source = match spec {
        SkyboxSpec::Faces { faces } => {
            let handles: Vec<Handle<Image>> =
                faces.iter().map(|face| server.load(face.clone())).collect();
            let handles = [
                handles[0].clone(),
                handles[1].clone(),
                handles[2].clone(),
                handles[3].clone(),
                handles[4].clone(),
                handles[5].clone(),
            ];
            for handle in &handles {
                world.spawn(SceneImage(handle.clone()));
            }
            SkyboxSource::Faces(handles)
        }
        SkyboxSpec::Equirect { image } => {
            let handle = server.load(image.clone());
            world.spawn(SceneImage(handle.clone()));
            SkyboxSource::Equirect(handle)
        }
    };
    world.spawn(SkyboxPending {
        camera: camera_entity,
        source,
    });
}

/// The pixel data of a loaded image as tightly packed RGBA8 (sRGB-encoded
/// bytes) — level 0 only, for an image whose mip chain was already generated
/// by the model plugin (`give_images_their_mipmaps`, mip-major) — or `None`
/// when it cannot be read: not loaded, not 8-bit RGBA, or too short.
fn rgba8(image: &Image) -> Option<Vec<u8>> {
    if image.texture_descriptor.format != TextureFormat::Rgba8UnormSrgb
        && image.texture_descriptor.format != TextureFormat::Rgba8Unorm
    {
        return None;
    }
    let level0 = (image.width() as usize * image.height() as usize * 4).max(4);
    image
        .data
        .as_deref()
        .and_then(|data| data.get(..level0))
        .map(<[u8]>::to_vec)
}

/// Mounts every camera's skybox whose images have all arrived: the faces are
/// resampled into one equirectangular image and announced as a
/// [`SkyboxRequest`], which the model plugin hangs behind the scene.
///
/// Faces that disagree in size are refused with a log (three.js's cube
/// requires six equal images too); an image in a format this cannot read
/// (16-bit, compressed) is refused the same way. The pending entity is
/// despawned either way, so a refused skybox neither hangs nor retries.
pub fn finish_skyboxes(
    server: Option<Res<AssetServer>>,
    images: Option<ResMut<Assets<Image>>>,
    mut pending: Query<(Entity, &SkyboxPending)>,
    mut commands: Commands<'_, '_>,
) {
    let (Some(server), Some(mut images)) = (server, images) else {
        return;
    };
    let mut done: Vec<(Entity, Option<Handle<Image>>)> = Vec::new();
    for (entity, wait) in pending.iter_mut() {
        let _ = wait.camera;
        let mut ready = true;
        let mut failed = false;
        let equirect: Option<(Vec<u8>, u32, u32)> = match &wait.source {
            SkyboxSource::Faces(handles) => {
                let mut faces: [Option<Vec<u8>>; 6] = Default::default();
                let mut size: Option<(u32, u32)> = None;
                for (slot, handle) in handles.iter().enumerate() {
                    match server.load_state(handle.id()) {
                        bevy::asset::LoadState::Loaded => {
                            let face = images.get(handle).and_then(|image| {
                                rgba8(image).map(|bytes| ((image.width(), image.height()), bytes))
                            });
                            match face {
                                Some((dims, bytes)) => {
                                    if size.is_some_and(|s| s != dims) {
                                        bevy::log::warn!(
                                            "midori: the skybox's six faces must be equally sized; the skybox is not mounted"
                                        );
                                        failed = true;
                                    }
                                    size = Some(dims);
                                    faces[slot] = Some(bytes);
                                }
                                None => {
                                    bevy::log::warn!(
                                        "midori: a skybox face is not an 8-bit RGBA image; the skybox is not mounted"
                                    );
                                    failed = true;
                                }
                            }
                        }
                        bevy::asset::LoadState::Failed(_) => failed = true,
                        _ => ready = false,
                    }
                }
                if !ready || failed {
                    None
                } else if let Some((w, h)) = size {
                    if w != h {
                        bevy::log::warn!(
                            "midori: the skybox's faces must be square; the skybox is not mounted"
                        );
                        None
                    } else {
                        let refs: [&[u8]; 6] = [
                            faces[0].as_deref().unwrap_or(&[]),
                            faces[1].as_deref().unwrap_or(&[]),
                            faces[2].as_deref().unwrap_or(&[]),
                            faces[3].as_deref().unwrap_or(&[]),
                            faces[4].as_deref().unwrap_or(&[]),
                            faces[5].as_deref().unwrap_or(&[]),
                        ];
                        Some((faces_to_equirect(refs, w as usize), w * 4, h * 2))
                    }
                } else {
                    None
                }
            }
            SkyboxSource::Equirect(handle) => match server.load_state(handle.id()) {
                bevy::asset::LoadState::Loaded => {
                    let read = images.get(handle).and_then(|image| {
                        rgba8(image).map(|bytes| ((image.width(), image.height()), bytes))
                    });
                    match read {
                        Some(((w, h), _bytes)) if w == 0 || w != h * 2 => {
                            bevy::log::warn!(
                                "midori: the equirectangular skybox must be a 2:1 image; the skybox is not mounted"
                            );
                            failed = true;
                            None
                        }
                        Some(((w, h), bytes)) => Some((bytes, w, h)),
                        None => {
                            bevy::log::warn!(
                                "midori: the equirectangular skybox is not an 8-bit RGBA image; the skybox is not mounted"
                            );
                            failed = true;
                            None
                        }
                    }
                }
                bevy::asset::LoadState::Failed(_) => {
                    failed = true;
                    None
                }
                _ => {
                    ready = false;
                    None
                }
            },
        };
        if ready || failed {
            done.push((
                entity,
                equirect.map(|(data, w, h)| images.add(midori_plugin::equirect_image(data, w, h))),
            ));
        }
    }
    for (pending_entity, handle) in done {
        if let Some(handle) = handle {
            // The latest request wins: the model plugin respawns its sphere.
            commands.insert_resource(midori_plugin::SkyboxRequest(handle));
        }
        commands.entity(pending_entity).despawn();
    }
}

#[cfg(test)]
mod tests {
    use super::faces_to_equirect;

    /// Six solid faces (+x red, -x green, +y blue, -y yellow, +z magenta, -z
    /// cyan) resampled: the equirect's u = 0.5 column (direction +x) must
    /// read three.js's mirrored answer — GREEN, the -x file — because
    /// WebGLBackground mirrors a file cube in x; u = 0 (the -x direction)
    /// reads red; u = 0.75 (+z) magenta, u = 0.25 (-z) cyan; the top row
    /// (+y) blue and the bottom row (-y) yellow.
    #[test]
    fn six_faces_become_the_equirect_three_js_displays() -> Result<(), String> {
        let size = 16usize;
        let solid = |rgb: [u8; 3]| -> Vec<u8> { [rgb[0], rgb[1], rgb[2], 255].repeat(size * size) };
        let faces = [
            solid([230, 40, 40]),
            solid([40, 230, 40]),
            solid([40, 40, 230]),
            solid([230, 220, 40]),
            solid([230, 40, 230]),
            solid([40, 220, 230]),
        ];
        let eq = faces_to_equirect(
            [
                &faces[0], &faces[1], &faces[2], &faces[3], &faces[4], &faces[5],
            ],
            size,
        );
        let (w, h) = (size * 4, size * 2);
        let at = |col: usize, row: usize| -> [u8; 3] {
            let i = (row * w + col) * 4;
            [eq[i], eq[i + 1], eq[i + 2]]
        };
        let mid = h / 2;
        let cases = [
            (
                w / 2,
                mid,
                [40, 230, 40],
                "+x reads the -x file (three.js's mirror)",
            ),
            (0, mid, [230, 40, 40], "-x reads the +x file"),
            (w * 3 / 4, mid, [230, 40, 230], "+z reads the +z file"),
            (w / 4, mid, [40, 220, 230], "-z reads the -z file"),
            (w / 2, 0, [40, 40, 230], "the top row is +y"),
            (w / 2, h - 1, [230, 220, 40], "the bottom row is -y"),
        ];
        for (col, row, want, what) in cases {
            let got = at(col, row);
            if got != want {
                return Err(format!("{what}: got {got:?}, wanted {want:?}"));
            }
        }
        Ok(())
    }
}
