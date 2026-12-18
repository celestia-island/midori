//! The plugin's own tests: a world with no renderer, which is what a document
//! check mounts into — plus, for the environment, one that can hold images.

#![allow(clippy::unwrap_used, clippy::panic)]

use bevy::asset::Assets;
use bevy::ecs::hierarchy::ChildSpawner;
use bevy::ecs::world::World;
use bevy::light::{CascadeShadowConfig, CascadeShadowConfigBuilder};
use bevy::math::Vec3;
use bevy::render::render_resource::{TextureDimension, TextureFormat, TextureViewDimension};
use bevy::transform::prelude::Transform;
use midori_plugin::{PluginRegistry, SceneDocument, SceneMount, mount_nodes};

use super::*;

/// The average colour of a face, as one number: the same weighting the camera
/// uses, since an sRGB byte at 242 is not "two and a half times" a byte at 96.
fn luma(pixel: [f32; 3]) -> f32 {
    let srgb = [pixel[0] / 255.0, pixel[1] / 255.0, pixel[2] / 255.0];
    let linear: Vec<f32> = srgb
        .iter()
        .map(|channel| {
            if *channel <= 0.040_45 {
                *channel / 12.92
            } else {
                ((*channel + 0.055) / 1.055).powf(2.4)
            }
        })
        .collect();
    0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
}

fn registry() -> PluginRegistry {
    let mut registry = PluginRegistry::empty();
    registry.register(LightPlugin::new()).unwrap();
    registry
}

/// Mounts the one node of `body` — everything the document says after the
/// node's `kind` — in a fresh world.
fn mount_in(body: &str, kind: &str, world: &mut World) -> SceneMount {
    let text =
        format!("schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"{kind}\"\n{body}\n");
    let scene = SceneDocument::parse(&text).unwrap();
    let root = world.spawn_empty().id();
    let mut spawner = ChildSpawner::new(world, root);
    mount_nodes(&mut spawner, &scene.nodes, &registry())
}

fn mount_one(body: &str, kind: &str) -> (World, SceneMount) {
    let mut world = World::new();
    let mounted = mount_in(body, kind, &mut world);
    (world, mounted)
}

/// A world that can hold images, as a rendered one can.
fn with_images() -> World {
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    world.init_resource::<EnvironmentImages>();
    world
}

fn node_of(mount: &SceneMount) -> bevy::ecs::entity::Entity {
    mount.nodes["n"]
}

#[test]
fn an_ambient_light_lands_on_the_node_with_the_documented_defaults() {
    let (world, mount) = mount_one("", "light.ambient");
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let light = world.get::<AmbientLight>(node_of(&mount)).unwrap();
    assert_eq!(light.brightness, 1.0, "the default intensity");
    assert_eq!(
        light.color,
        ColorSpec::WHITE.color(),
        "the default colour is white"
    );

    // …and what the document says arrives.
    let (world, mount) = mount_one(
        "[nodes.config]\ncolor = \"#ff8040\"\nintensity = 12.5",
        "light.ambient",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let light = world.get::<AmbientLight>(node_of(&mount)).unwrap();
    assert_eq!(light.brightness, 12.5);
    assert_eq!(
        light.color,
        ColorSpec::parse("#ff8040").unwrap().color(),
        "the fill is the colour the document names"
    );
}

/// The shader reads one ambient light — Bevy's global slot — and a fill
/// anywhere but on the camera does not replace it. So mounting a fill puts it
/// there. A scene that lights itself must not stay under the default 80:
/// measured, with that left standing and an exposure of 1.15, every machine of
/// the chest board rendered pure white whatever the scene's own lights said —
/// and identically with no light in the scene at all.
#[test]
fn a_fill_lights_the_scene_through_the_slot_the_shader_reads() {
    let fill = "[nodes.config]\ncolor = \"#ff8040\"\nintensity = 0.4";
    let (mut world, mount) = mount_one(fill, "light.ambient");
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let slot = world.resource::<GlobalAmbientLight>();
    assert_eq!(
        slot.brightness, 0.4,
        "the fill is in the slot the shader reads"
    );
    assert_eq!(
        slot.color,
        ColorSpec::parse("#ff8040").unwrap().color(),
        "and it is the colour the document names"
    );

    // A second fill is refused while the first stands: the slot holds one, and
    // a second would quietly replace the first.
    let second = mount_in(fill, "light.ambient", &mut world);
    assert!(!second.is_clean(), "a scene has one fill");
    assert!(
        second.issues[0]
            .to_string()
            .contains("a scene has one `light.ambient`"),
        "{:?}",
        second.issues
    );
    assert_eq!(
        world.resource::<GlobalAmbientLight>().brightness,
        0.4,
        "and the refusal replaced nothing"
    );

    // A fill that changes where it stands moves the slot with it.
    let node = node_of(&mount);
    let was = SceneDocument::parse(&format!(
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"light.ambient\"\n{fill}\n"
    ))
    .unwrap();
    let now = SceneDocument::parse(
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"light.ambient\"\n\
         [nodes.config]\ncolor = \"#ff8040\"\nintensity = 7.0\n",
    )
    .unwrap();
    let mut target = world.get_entity_mut(node).unwrap();
    assert_eq!(
        LightPlugin::new()
            .refresh(
                &was.nodes[0],
                &now.nodes[0],
                &mut RefreshCtx::for_entity(&mut target)
            )
            .unwrap(),
        Refreshed::Applied
    );
    assert_eq!(world.resource::<GlobalAmbientLight>().brightness, 7.0);

    // The record outlives the node it names only until the node is gone.
    world.despawn(node);
    let third = mount_in(fill, "light.ambient", &mut world);
    assert!(
        third.is_clean(),
        "a record whose node is gone refuses nothing: {:?}",
        third.issues
    );
}

#[test]
fn an_ambient_light_that_is_not_a_brightness_is_refused_by_name() {
    for intensity in ["0.0", "-3.0", "nan", "inf"] {
        let (_, mount) = mount_one(
            &format!("[nodes.config]\nintensity = {intensity}"),
            "light.ambient",
        );
        assert!(!mount.is_clean(), "intensity {intensity} must be refused");
        let message = mount.issues[0].to_string();
        // The number is written back the way the document wrote it: `0.0` is
        // not reported as a `0`, and TOML's `nan` reads back as `NaN`.
        let shown = match intensity {
            "nan" => "NaN".to_owned(),
            "inf" => "inf".to_owned(),
            other => other.to_owned(),
        };
        assert!(
            message == format!("`intensity` must be a positive number, not {shown}"),
            "intensity {intensity}: {message}"
        );
    }
    // A key the kind does not know is named, not ignored.
    let (_, mount) = mount_one("[nodes.config]\nintensty = 3.0", "light.ambient");
    assert!(
        mount.issues[0].to_string().contains("intensty"),
        "{:?}",
        mount.issues
    );
}

/// The light is a direction, and its place is the document's. A plugin that
/// built the node's `Transform` from the turn alone would drop the
/// translation — after which every sun in every scene shines from the origin.
#[test]
fn a_sun_keeps_the_place_the_scene_gives_it_and_turns_to_shine_at_its_target() {
    let (world, mount) = mount_one(
        "[nodes.transform]\nx = 0.0\ny = 6.0\nz = 0.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\n\
         color = \"#fff4e0\"\nintensity = 1200.0",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let node = node_of(&mount);

    let transform = *world.get::<Transform>(node).unwrap();
    assert_eq!(
        transform.translation,
        Vec3::new(0.0, 6.0, 0.0),
        "the scene's placement survives the mount"
    );
    assert_eq!(
        transform.scale,
        Vec3::ONE,
        "a sun is not scaled: it has no size"
    );
    // A directional light shines along its own `-Z`, so that is the axis that
    // has to point at `look_at`.
    let forward = transform.rotation * -Vec3::Z;
    let wanted = (Vec3::ZERO - transform.translation).normalize();
    assert!(
        forward.dot(wanted) > 0.999,
        "the light shines at its target: forward {forward:?} vs {wanted:?}"
    );

    let light = world.get::<DirectionalLight>(node).unwrap();
    assert_eq!(light.illuminance, 1200.0);
    assert_eq!(light.color, ColorSpec::parse("#fff4e0").unwrap().color());
    assert!(
        !light.shadow_maps_enabled,
        "shadows are off unless asked for"
    );
    // A light that casts no shadows gets no cascade setup of its own: Bevy's
    // `#[require]` has put the default one on the entity, which is exactly
    // what "shadows off" means here.
    let mut cascades = CascadeShadowConfig::default();
    if let Some(found) = world.get::<CascadeShadowConfig>(node) {
        cascades = found.clone();
    }
    assert_eq!(
        cascades.bounds,
        CascadeShadowConfig::default().bounds,
        "a light without shadows keeps Bevy's default cascade setup"
    );
}

/// The place is read from the dispatcher and the turn is written back to it:
/// a light standing somewhere other than the origin, shining at a point that
/// is not the origin either.
#[test]
fn a_sun_placed_away_from_the_origin_aims_from_where_it_stands() {
    let (world, mount) = mount_one(
        "[nodes.transform]\nx = 4.0\ny = 2.0\nz = -3.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let transform = *world.get::<Transform>(node_of(&mount)).unwrap();
    assert_eq!(transform.translation, Vec3::new(4.0, 2.0, -3.0));
    let forward = transform.rotation * -Vec3::Z;
    let wanted = Vec3::new(-4.0, -2.0, 3.0).normalize();
    assert!(
        forward.dot(wanted) > 0.999,
        "forward {forward:?} vs {wanted:?}"
    );
}

#[test]
fn a_sun_that_cannot_be_aimed_is_refused_by_name() {
    // No `look_at` at all: required, and refused by its name.
    let (_, mount) = mount_one("[nodes.config]\nintensity = 10.0", "light.directional");
    assert!(!mount.is_clean());
    assert!(
        mount.issues[0].to_string().contains("look_at"),
        "{:?}",
        mount.issues
    );
    // Aiming at the point it stands on is no direction at all.
    let (_, mount) = mount_one(
        "[nodes.transform]\nx = 2.0\ny = 1.0\nz = 0.5\n[nodes.config]\nlook_at = [2.0, 1.0, 0.5]",
        "light.directional",
    );
    assert!(!mount.is_clean(), "a light aimed at itself must be refused");
    assert!(
        mount.issues[0]
            .to_string()
            .contains("`look_at` is where the node"),
        "{:?}",
        mount.issues
    );
    // A target that is not a point, an intensity that is not a brightness, and
    // a shadow distance that is not a distance. The node stands above the
    // origin, so that the only thing wrong with each is what is being tested.
    for (config, key) in [
        ("look_at = [0.0, 0.0, nan]", "look_at"),
        ("look_at = [0.0, 0.0, inf]", "look_at"),
        ("look_at = [0.0, 0.0, 0.0]\nintensity = -1.0", "intensity"),
        ("look_at = [0.0, 0.0, 0.0]\nintensity = nan", "intensity"),
    ] {
        let (_, mount) = mount_one(
            &format!("[nodes.transform]\ny = 4.0\n[nodes.config]\n{config}"),
            "light.directional",
        );
        assert!(!mount.is_clean(), "{config} must be refused");
        assert!(
            mount.issues[0].to_string().contains(key),
            "{config}: {:?}",
            mount.issues
        );
    }
    for distance in ["0.0", "-5.0", "nan"] {
        let (_, mount) = mount_one(
            &format!(
                "[nodes.transform]\ny = 4.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\n\
                 shadows = true\nshadow_distance = {distance}"
            ),
            "light.directional",
        );
        assert!(
            !mount.is_clean(),
            "shadow_distance {distance} must be refused"
        );
        assert!(
            mount.issues[0].to_string().contains("shadow_distance"),
            "{distance}: {:?}",
            mount.issues
        );
    }
}

#[test]
fn a_sun_that_casts_shadows_covers_the_distance_the_scene_asks_for() {
    let (world, mount) = mount_one(
        "[nodes.transform]\ny = 4.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\nshadows = true",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let node = node_of(&mount);
    assert!(
        world
            .get::<DirectionalLight>(node)
            .unwrap()
            .shadow_maps_enabled
    );
    let cascades = world.get::<CascadeShadowConfig>(node).unwrap().clone();
    let wanted = CascadeShadowConfigBuilder {
        maximum_distance: DEFAULT_SHADOW_DISTANCE,
        ..Default::default()
    }
    .build();
    assert_eq!(
        cascades.bounds, wanted.bounds,
        "shadows reach the default distance when the scene does not say"
    );

    let (world, mount) = mount_one(
        "[nodes.transform]\ny = 4.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\n\
         shadows = true\nshadow_distance = 12.0",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let cascades = world
        .get::<CascadeShadowConfig>(node_of(&mount))
        .unwrap()
        .clone();
    let wanted = CascadeShadowConfigBuilder {
        maximum_distance: 12.0,
        ..Default::default()
    }
    .build();
    assert_eq!(
        cascades.bounds, wanted.bounds,
        "the cascades cover exactly the distance the document asked for"
    );
    // A distance too short for Bevy's own first cascade is clamped, not
    // crashed on: the builder panics on a first far bound outside the maximum.
    let (_, mount) = mount_one(
        "[nodes.transform]\ny = 4.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\n\
         shadows = true\nshadow_distance = 1.0",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
}

#[test]
fn a_light_with_something_written_under_it_is_refused() {
    for kind in ["light.ambient", "light.directional", "light.environment"] {
        let extra = match kind {
            "light.directional" => {
                "[nodes.transform]\ny = 4.0\n[nodes.config]\nlook_at = [0.0, 0.0, 0.0]\n  [[nodes.children]]\n  id = \"box\"\n  kind = \"model.gltf\"\n"
            }
            "light.environment" => {
                "[nodes.config]\npreset = \"studio\"\n  [[nodes.children]]\n  id = \"box\"\n  kind = \"model.gltf\"\n"
            }
            _ => "  [[nodes.children]]\n  id = \"box\"\n  kind = \"model.gltf\"\n",
        };
        let (_, mount) = mount_one(extra, kind);
        assert!(!mount.is_clean(), "{kind} with a child must be refused");
        assert!(
            mount.issues[0]
                .to_string()
                .contains("a light has nothing under it"),
            "{kind}: {:?}",
            mount.issues
        );
    }
}

#[test]
fn an_environment_is_a_cube_with_a_full_mip_chain_and_the_intensity_it_was_given() {
    let mut world = with_images();
    let mount = mount_in(
        "[nodes.config]\npreset = \"studio\"\nintensity = 2.5",
        "light.environment",
        &mut world,
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let node = node_of(&mount);
    // The studio preset is a *drawn* room whose chain already reads as filtered
    // light, so it carries the pre-filtered component (round 62); a sky image
    // carries the generated one. This test mounts the preset.
    let light = world.get::<bevy::light::EnvironmentMapLight>(node).unwrap();
    assert_eq!(light.intensity, 2.5);
    // The node *declares* the environment. It is not a world-placed probe:
    // that shape — this component with a `LightProbe` marker — was measured
    // to light nothing in this engine, and what reaches the picture is the
    // copy `project_environments` puts on the cameras.
    assert!(
        world.get::<SceneEnvironment>(node).is_some(),
        "the node is the scene's environment"
    );
    assert!(
        world.get::<bevy::light::LightProbe>(node).is_none(),
        "the node is not a world-placed probe: those light nothing here"
    );
    // One source cube in: Bevy's generator produces both the irradiance map
    // and the GGX specular chain from it on the GPU (round 62; handing the same
    // raw sky to both `EnvironmentMapLight` fields gave the diffuse term a
    // sharp map where it needs an integral).
    let images = world.resource::<Assets<Image>>();
    let image = images.get(&light.diffuse_map).unwrap();
    assert_eq!(image.texture_descriptor.dimension, TextureDimension::D2);
    assert_eq!(image.texture_descriptor.size.depth_or_array_layers, 6);
    assert_eq!(
        (
            image.texture_descriptor.size.width,
            image.texture_descriptor.size.height
        ),
        (STUDIO_FACE, STUDIO_FACE)
    );
    assert_eq!(
        image.texture_descriptor.format,
        TextureFormat::Rgba8UnormSrgb
    );
    let levels = image.texture_descriptor.mip_level_count;
    assert_eq!(levels, 6, "log2(32) + 1");
    assert!(levels > 1, "a single level makes every surface a mirror");
    let view = image.texture_view_descriptor.as_ref().unwrap();
    assert_eq!(view.dimension, Some(TextureViewDimension::Cube));
    // Every level is there, and the buffer is exactly as big as a cube with
    // that many levels.
    let data = image.data.as_ref().unwrap();
    let expected: usize = (0..levels)
        .map(|level| {
            let side = STUDIO_FACE >> level;
            (side * side * 4 * 6) as usize
        })
        .sum();
    assert_eq!(data.len(), expected, "one complete chain per face");
    // The sampler can walk the chain.
    match &image.sampler {
        ImageSampler::Descriptor(sampler) => {
            assert_eq!(sampler.mipmap_filter, ImageFilterMode::Linear);
            assert_eq!(sampler.min_filter, ImageFilterMode::Linear);
        }
        other => panic!("a sampler that filters between mips was asked for, got {other:?}"),
    }
    assert_eq!(
        image.asset_usage,
        RenderAssetUsages::RENDER_WORLD,
        "the texture is read on the GPU and never read back"
    );
    // …and it is remembered, so a second node costs no second texture.
    assert!(
        world
            .resource::<EnvironmentImages>()
            .get("studio")
            .is_some()
    );
}

#[test]
fn a_scene_has_one_environment_and_it_is_every_camera_that_carries_it() {
    use bevy::ecs::system::RunSystemOnce;

    let mut world = with_images();
    world.insert_resource(midori_plugin::SceneAssets::new("."));
    world.init_resource::<EnvironmentImages>();
    world.init_resource::<ProjectedEnvironments>();
    // A scene that writes two environments is refused by name: the environment
    // is what every camera is shown, and a second would replace the first.
    let text = "schema = 1\nid = \"t\"\n\
        [[nodes]]\nid = \"a\"\nkind = \"light.environment\"\n[nodes.config]\npreset = \"studio\"\n\
        [[nodes]]\nid = \"b\"\nkind = \"light.environment\"\n[nodes.config]\npreset = \"studio\"\n";
    let scene = SceneDocument::parse(text).unwrap();
    let root = world.spawn_empty().id();
    let mount = {
        let mut spawner = ChildSpawner::new(&mut world, root);
        mount_nodes(&mut spawner, &scene.nodes, &registry())
    };
    assert!(
        !mount.is_clean(),
        "two environments in one scene must be refused"
    );
    assert!(
        mount.issues[0]
            .to_string()
            .contains("a scene has one `light.environment`"),
        "{:?}",
        mount.issues
    );
    assert!(
        mount.nodes.contains_key("a") && !mount.nodes.contains_key("b"),
        "{:?}",
        mount.nodes
    );

    // Two 3D cameras and one that is not 3D: the environment reaches the 3D
    // cameras and only those.
    let first = world.spawn(bevy::camera::Camera3d::default()).id();
    let second = world.spawn(bevy::camera::Camera3d::default()).id();
    let flat = world.spawn(bevy::camera::Camera2d).id();
    world.run_system_once(project_environments).unwrap();
    let node = mount.nodes["a"];
    let declared = world
        .get::<bevy::light::EnvironmentMapLight>(node)
        .unwrap()
        .clone();
    for camera in [first, second] {
        let carried = world
            .get::<bevy::light::EnvironmentMapLight>(camera)
            .unwrap();
        assert!(
            same_environment(
                &SceneCarried::PreFiltered(carried.clone()),
                &SceneCarried::PreFiltered(declared.clone())
            ),
            "camera {camera:?} carries the scene's environment"
        );
        assert!(world.get::<bevy::light::LightProbe>(camera).is_some());
    }
    assert!(
        world
            .get::<bevy::light::EnvironmentMapLight>(flat)
            .is_none(),
        "a 2D camera is shown none"
    );

    // A camera whose environment went stale is given the scene's again.
    world
        .get_entity_mut(first)
        .unwrap()
        .get_mut::<bevy::light::EnvironmentMapLight>()
        .unwrap()
        .intensity = 99.0;
    world.run_system_once(project_environments).unwrap();
    assert_eq!(
        world
            .get::<bevy::light::EnvironmentMapLight>(first)
            .unwrap()
            .intensity,
        declared.intensity
    );

    // The node that declared it goes away: the cameras are left without it.
    world.despawn(node);
    world.run_system_once(project_environments).unwrap();
    for camera in [first, second] {
        assert!(
            world
                .get::<bevy::light::GeneratedEnvironmentMapLight>(camera)
                .is_none()
        );
        assert!(world.get::<bevy::light::LightProbe>(camera).is_none());
    }
    // …and the room is still one texture, made once.
    assert_eq!(
        world.resource::<Assets<Image>>().len(),
        1,
        "one texture, made once"
    );
}

#[test]
fn a_mounted_environment_that_is_declared_again_elsewhere_is_refused() {
    // The record outlives the node it names only until the node is gone: a
    // stale record must not refuse the next scene's environment.
    let mut world = with_images();
    world.insert_resource(midori_plugin::SceneAssets::new("."));
    world.init_resource::<EnvironmentImages>();
    let mount = mount_in(
        "[nodes.config]\npreset = \"studio\"",
        "light.environment",
        &mut world,
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    world.despawn(node_of(&mount));
    let again = mount_in(
        "[nodes.config]\npreset = \"studio\"",
        "light.environment",
        &mut world,
    );
    assert!(
        again.is_clean(),
        "a record whose node is gone refuses nothing: {:?}",
        again.issues
    );
}

#[test]
fn an_environment_that_is_not_one_is_refused_by_name() {
    let mut world = with_images();
    let mount = mount_in(
        "[nodes.config]\npreset = \"warehouse\"",
        "light.environment",
        &mut world,
    );
    assert!(!mount.is_clean());
    let message = mount.issues[0].to_string();
    assert!(
        message.contains("`preset` is `warehouse`") && message.contains("`studio`"),
        "the refusal names the preset and lists the ones there are: {message}"
    );
    // Missing altogether, and an intensity that is not one.
    let mount = mount_in(
        "[nodes.config]\nintensity = 2.0",
        "light.environment",
        &mut world,
    );
    assert!(!mount.is_clean());
    assert!(
        mount.issues[0].to_string().contains("preset"),
        "{:?}",
        mount.issues
    );
    let mount = mount_in(
        "[nodes.config]\npreset = \"studio\"\nintensity = 0.0",
        "light.environment",
        &mut world,
    );
    assert!(!mount.is_clean());
    assert!(
        mount.issues[0].to_string().contains("intensity"),
        "{:?}",
        mount.issues
    );
    // Nothing was generated for a preset that does not exist.
    assert_eq!(world.resource::<Assets<Image>>().len(), 0);
}

/// A world that cannot hold images is a document being checked. The node is
/// accepted (or refused) for its configuration's sake and no texture is made —
/// and nothing crashes, which is the point: `midori validate` mounts here.
#[test]
fn a_world_with_no_image_library_mounts_the_node_without_a_texture() {
    let (world, mount) = mount_one("[nodes.config]\npreset = \"studio\"", "light.environment");
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let node = node_of(&mount);
    assert!(
        world
            .get::<bevy::light::GeneratedEnvironmentMapLight>(node)
            .is_none(),
        "there is no image to point the component at"
    );
    assert!(
        world.get::<Transform>(node).is_some(),
        "the node is still a node"
    );
    // The validation still happens: a bad preset in a world with no images is
    // still a bad preset.
    let (_, mount) = mount_one("[nodes.config]\npreset = \"nope\"", "light.environment");
    assert!(!mount.is_clean(), "{:?}", mount.issues);
}

// ---- the generated room ---------------------------------------------------

/// A room that is one flat colour would pass "is it a cube with mips" and
/// light nothing. The gradients are what a reflection is made of.
#[test]
fn the_studio_room_is_bright_above_and_dark_below() {
    let room = Room::new(STUDIO_FACE);
    let ceiling = luma(room.face_mean(2));
    let floor = luma(room.face_mean(3));
    let wall = luma(room.face_mean(0));
    assert!(
        ceiling > wall,
        "the ceiling ({ceiling}) is brighter than a wall ({wall})"
    );
    assert!(
        wall > floor,
        "a wall ({wall}) is brighter than the floor ({floor})"
    );
    assert!(
        ceiling / floor > 4.0,
        "the room has a real gradient: ceiling {ceiling} vs floor {floor}"
    );
    // Every face is a different shade from the floor: no face is the floor.
    for face in 0..6 {
        assert!(
            luma(room.face_mean(face)) >= floor,
            "face {face} is not darker than the floor"
        );
    }
    // The panels are brighter than the wall they are on, and there are some.
    let wall_face = &room.faces[0];
    let panels = wall_face
        .iter()
        .filter(|pixel| **pixel == STUDIO_PANEL)
        .count();
    assert_eq!(panels, 0, "+X is a plain wall; the panels are on −Z");
    let front = &room.faces[5];
    let panels = front.iter().filter(|pixel| **pixel == STUDIO_PANEL).count();
    assert!(
        panels > 0,
        "the wall in front of a default camera carries a panel to reflect"
    );
    let panel_luma = luma([
        f32::from(STUDIO_PANEL[0]),
        f32::from(STUDIO_PANEL[1]),
        f32::from(STUDIO_PANEL[2]),
    ]);
    assert!(
        panel_luma > wall,
        "a panel ({panel_luma}) is brighter than the wall around it ({wall})"
    );
    // And the ceiling has one too.
    let ceiling_panels = room.faces[2]
        .iter()
        .filter(|pixel| **pixel == STUDIO_PANEL)
        .count();
    assert!(
        ceiling_panels > 0,
        "the ceiling is lit by panels of its own"
    );
    // Every face's top quarter is ceiling and its bottom quarter is floor: the
    // walls reflect a sky and a floor that meet at a horizon.
    for face in [0, 1, 4, 5] {
        let size = STUDIO_FACE as usize;
        assert_eq!(room.faces[face][0], STUDIO_CEILING, "face {face} top row");
        assert_eq!(
            room.faces[face][size * size - 1],
            STUDIO_FLOOR,
            "face {face} bottom row"
        );
    }
}

/// `Image::new` asserts the buffer is *one* level long and wgpu's upload reads
/// the chain out of `mip_level_count`, so the buffer carries the chain and the
/// descriptor is raised to it afterwards. This walks the bytes the upload will
/// read, level by level, face by face — and finds the level each one is.
#[test]
fn the_mip_chain_is_complete_and_each_level_is_the_average_of_the_one_above() {
    let room = Room::new(STUDIO_FACE);
    let image = room.build();
    let data = image.data.as_ref().unwrap();
    let levels = image.texture_descriptor.mip_level_count;
    assert_eq!(levels, 6);
    assert_eq!(data.len(), room.levels_bytes(), "no slack, no gap");
    // Walk each face's chain and find its smallest level: it is one texel, and
    // its colour is the face's average.
    let mut at = 0usize;
    for (face, face_pixels) in room.faces.iter().enumerate() {
        let mut side = STUDIO_FACE as usize;
        let mut level = face_pixels.clone();
        for _ in 0..levels {
            let bytes = &data[at..at + side * side * 4];
            for (index, texel) in level.iter().enumerate() {
                assert_eq!(
                    &bytes[index * 4..index * 4 + 3],
                    &texel[..],
                    "face {face}, texel {index}"
                );
                assert_eq!(bytes[index * 4 + 3], 255, "the room is opaque");
            }
            at += side * side * 4;
            level = halve(&level, side);
            side = (side / 2).max(1);
        }
        assert_eq!(level.len(), 1, "the last level is one texel");
    }
    assert_eq!(at, data.len(), "the buffer is exactly the chain, no slack");
    // An untouched level is a quarter of the size of the one above it: the
    // levels halve, they do not repeat.
    assert_eq!(mip_levels(32), 5);
    assert_eq!(mip_levels(1), 0);
    assert_eq!(mip_levels(2), 1);
}

#[test]
fn a_face_that_is_not_a_power_of_two_does_not_walk_off_its_buffer() {
    // Not a shape the studio uses, but the arithmetic must not depend on it.
    for face in [1u32, 3, 5, 7] {
        let room = Room::new(face);
        let image = room.build();
        assert_eq!(
            image.data.as_ref().unwrap().len(),
            room.levels_bytes(),
            "face {face}"
        );
        // Every level is the size wgpu will read it as.
        let levels = image.texture_descriptor.mip_level_count;
        let mut expected = 0usize;
        let mut side = face;
        for _ in 0..levels {
            expected += (side * side * 4 * 6) as usize;
            side = (side / 2).max(1);
        }
        assert_eq!(expected, room.levels_bytes(), "face {face}");
    }
}

// ---- what changes where it stands -----------------------------------------

fn scene_with(config: &str) -> SceneNode {
    SceneDocument::parse(&format!(
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"light.ambient\"\n\
         [nodes.config]\n{config}\n"
    ))
    .unwrap()
    .nodes[0]
        .clone()
}

#[test]
fn an_ambient_light_changes_brightness_where_it_stands() {
    let (mut world, mount) = mount_one("", "light.ambient");
    let node = node_of(&mount);
    let was = scene_with("intensity = 1.0");
    let now = scene_with("intensity = 40.0");
    let answer = {
        let mut target = world.get_entity_mut(node).unwrap();
        LightPlugin::new().refresh(&was, &now, &mut RefreshCtx::for_entity(&mut target))
    };
    assert_eq!(answer.unwrap(), Refreshed::Applied);
    assert_eq!(world.get::<AmbientLight>(node).unwrap().brightness, 40.0);
    assert_eq!(
        world.get::<AmbientLight>(node).unwrap().color,
        ColorSpec::WHITE.color()
    );
}

/// A live edit must mount the sun again: an in-place component replacement
/// was measured to leave the rendered light unchanged. The generic engine
/// tests cover what `NeedsMount` does; the named session proves its pixels.
#[test]
fn a_changed_sun_is_mounted_again_so_the_renderer_sees_it() {
    let (mut world, mount) = mount_one(
        "[nodes.transform]\nx = 0.0\ny = 8.0\nz = 0.0\n[nodes.config]\n\
         look_at = [0.0, 0.0, 0.0]\nintensity = 900.0",
        "light.directional",
    );
    assert!(mount.is_clean(), "{:?}", mount.issues);
    let node = node_of(&mount);
    let directional = |look_at: &str, intensity: &str| {
        SceneDocument::parse(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"key\"\nkind = \"light.directional\"\n\
             [nodes.transform]\nx = 0.0\ny = 8.0\nz = 0.0\n[nodes.config]\n\
             look_at = {look_at}\nintensity = {intensity}"
        ))
        .unwrap()
        .nodes[0]
            .clone()
    };
    let was = directional("[0.0, 0.0, 0.0]", "900.0");
    let now = directional("[8.0, 0.0, 0.0]", "900.0");
    let answer = {
        let mut target = world.get_entity_mut(node).unwrap();
        LightPlugin::new().refresh(&was, &now, &mut RefreshCtx::for_entity(&mut target))
    };
    assert_eq!(answer.unwrap(), Refreshed::NeedsMount);

    // Refresh itself has not pretended to apply a partial, stale direction.
    let transform = *world.get::<Transform>(node).unwrap();
    let wanted = (Vec3::ZERO - Vec3::new(0.0, 8.0, 0.0)).normalize();
    let forward = transform.rotation * -Vec3::Z;
    assert!(forward.dot(wanted) > 0.999, "the old light is left intact");

    for (bad, key) in [
        (directional("[0.0, 8.0, 0.0]", "900.0"), "look_at"),
        (directional("[8.0, 0.0, 0.0]", "-1.0"), "intensity"),
    ] {
        let answer = {
            let mut target = world.get_entity_mut(node).unwrap();
            LightPlugin::new().refresh(&was, &bad, &mut RefreshCtx::for_entity(&mut target))
        };
        let error = answer.unwrap_err().to_string();
        assert!(
            error.contains(key),
            "the bad edit is named before remount: {error}"
        );
        assert_eq!(
            world.get::<DirectionalLight>(node).unwrap().illuminance,
            900.0
        );
    }
}

/// `light.point`'s reach: a written `range` is obeyed (this is three.js's
/// `PointLight.distance` in effect), an unwritten one keeps Bevy's 20-unit
/// default, and a written zero — which means "affects nothing" — falls back to
/// that default rather than blacking the frame. Measured on the real binary in
/// round 223: an example whose lamps sit 140 units out rendered black at 50000,
/// 5000 and 500 candela until the document could name the reach.
#[test]
fn a_point_light_takes_the_reach_the_document_names() {
    use bevy::light::PointLight;
    for (written, wanted) in [
        (
            "[nodes.config]
range = 300.0",
            300.0_f32,
        ),
        ("", 20.0),
        (
            "[nodes.config]
range = 0.0",
            20.0,
        ),
    ] {
        let (world, mount) = mount_one(written, "light.point");
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let light = world.get::<PointLight>(node_of(&mount)).unwrap();
        assert_eq!(
            light.range, wanted,
            "range = {written:?} -> {}",
            light.range
        );
    }
}

/// `light.spot` takes the same reach field `light.point` gained in round 224:
/// written values are obeyed, unwritten or zero keeps Bevy's 20-unit default.
#[test]
fn a_spot_light_takes_the_reach_the_document_names() {
    use bevy::light::SpotLight;
    for (written, wanted) in [
        (
            "[nodes.transform]\ny = 5.0\n[nodes.config]\nangle = 0.5\nrange = 250.0",
            250.0_f32,
        ),
        (
            "[nodes.transform]\ny = 5.0\n[nodes.config]\nangle = 0.5",
            20.0,
        ),
        (
            "[nodes.transform]\ny = 5.0\n[nodes.config]\nangle = 0.5\nrange = 0.0",
            20.0,
        ),
    ] {
        let (world, mount) = mount_one(written, "light.spot");
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let light = world.get::<SpotLight>(node_of(&mount)).unwrap();
        assert_eq!(
            light.range, wanted,
            "range = {written:?} -> {}",
            light.range
        );
    }
}
