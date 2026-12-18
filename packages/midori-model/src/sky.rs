//! The sky behind the scene: `[camera.skybox]`, as the model plugin draws it.
//!
//! The engine loads the document's images and hands over one equirectangular
//! image as a `SkyboxRequest` (six cube faces are resampled into one by then,
//! with three.js's x mirror for file cubes folded in). This module hangs a
//! double-sided sphere of the [`SKYBOX`] mode behind everything, centred on
//! the camera every frame, so the shader's fragment - camera direction is the
//! ray three.js's background shader indexes by.
//!
//! Why a sphere and not Bevy's `Skybox` node: measured in this engine's
//! headless render-to-texture path, that node's ray directions are wrong for
//! every view but +x (the -x view showed the +x face's bottom above the -x
//! face's top), and right in the windowed path — and every still and board
//! here is headless. A mesh of our own material goes through the same path
//! as everything else that is verified by those boards.
//!
//! The sphere casts no shadow (`NotShadowCaster`): a 2000-unit ball around
//! the camera would shade the whole scene.

use bevy::camera::Camera3d;
use bevy::mesh::Meshable;
use bevy::prelude::*;
use midori_plugin::SkyboxRequest;

use crate::basic::BasicMaterial;

/// The sphere that carries the sky; there is one per request.
#[derive(Component, Debug, PartialEq, Eq)]
pub struct SkySphere;

/// The sphere's radius: inside the engine's far plane (5000) with room, and
/// far beyond anything a three.js example places near its camera.
pub const SKY_RADIUS: f32 = 2000.0;

/// Spawns the sky sphere when a request arrives, replacing any previous one.
fn mount_the_sky(
    request: Option<Res<SkyboxRequest>>,
    meshes: Option<ResMut<Assets<bevy::mesh::Mesh>>>,
    materials: Option<ResMut<Assets<BasicMaterial>>>,
    mut spheres: Query<Entity, With<SkySphere>>,
    mut commands: Commands<'_, '_>,
) {
    let (Some(request), Some(mut meshes), Some(mut materials)) = (request, meshes, materials)
    else {
        return;
    };
    // An added or changed request mounts a sphere; an unchanged one does nothing.
    if !request.is_changed() {
        return;
    }
    for old in spheres.iter_mut() {
        commands.entity(old).despawn();
    }
    let mesh = meshes.add(bevy::shape::Sphere::new(SKY_RADIUS).mesh().build());
    commands.spawn((
        SkySphere,
        bevy::mesh::Mesh3d(mesh),
        bevy::pbr::MeshMaterial3d(materials.add(BasicMaterial::skybox(request.0.clone()))),
        bevy::light::NotShadowCaster,
        Transform::IDENTITY,
    ));
}

/// Keeps the sky centred on the first 3D camera, every frame.
fn follow_cameras(
    cameras: Query<(Entity, &GlobalTransform), With<Camera3d>>,
    mut spheres: Query<(Entity, &mut Transform), With<SkySphere>>,
) {
    let Some((_, camera)) = cameras.iter().min_by_key(|(entity, _)| *entity) else {
        return;
    };
    for (_, mut transform) in spheres.iter_mut() {
        transform.translation = camera.translation();
        transform.rotation = Quat::IDENTITY;
        transform.scale = Vec3::ONE;
    }
}

/// The sky systems, in the schedule.
pub struct SkyPlugin;

impl Plugin for SkyPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            bevy::app::PostUpdate,
            (mount_the_sky, follow_cameras).chain(),
        );
    }
}
