//! Unified world environment, atmosphere, rendering, transit, and ground-cover
//! metadata decoder (`sixng world-env`) for `common.rpf`.
//!
//! Decodes 11 retail XML / text configuration datasets stored in `common.rpf`
//! (handling concatenated multi-document XML entries via `timecycle::parse_xml_all`):
//!
//! 1. **`FogVolumeProfileList`** + **`CScatteringTransmittance__FogVolumeListData`**:
//!    named volumetric fog profiles (anisotropy, droplet density, scattering,
//!    absorption) cross-linked to world-placed 3D fog volumes.
//! 2. **`CustomClouds`**: regional/scripted volumetric cloud groups and layers
//!    (world XY positions, coverage radius, density, rain, fog, lightning, and
//!    `Nimbus0`/`Nimbus1`/`Cumulus`/`Stratus`/`CirroStratus` layer masks).
//! 3. **`visualsettings.dat`**: global rendering, RTGI (`gi.*`), clouds, rain,
//!    water, shadows, bloom, wetness, and vehicle lighting configuration table.
//! 4. **`CTrainConfigs`**: rail/freight/tram/metro consist configurations
//!    (carriage model sequences, dwell times, spacing, interior lights, groups).
//! 5. **`CProceduralInfo`**: procedural ground-cover tag table (`procTagTable`)
//!    and procedural object / plant definitions.
//! 6. **`RegionTintMap`**: streamed world biome / deep-surface tint grid
//!    (`deepsurfacetype`, tile dimensions & world AABB).
//! 7. **`CScenicViewManager`**: world scenic vista camera & spawn volumes.
//! 8. **`CParkingSplines`**: vehicle parking maneuver spline templates & flags.
//! 9. **`Sprinklers__RootData`**: world sprinkler types, wetness rules, VFX &
//!    prop model mappings.
//! 10. **`DiffractionProfiles`** & **`GlintsProfiles`**: optical grating
//!     diffraction (OLED/LCD/clearcoat) and microfacet glint sparkle profiles.

use crate::classify::Kind;
use crate::scan::Entry;
use crate::timecycle::{self, Node};
use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct FogProfile {
    pub index: usize,
    pub uuid: u64,
    pub name: String,
    pub anisotropy: f32,
    pub water_droplet_density: f32,
    pub water_droplet_variance: f32,
    pub diffusion_intensity: f32,
    pub scattering_color_blend: f32,
    pub absorption_color_blend: f32,
    pub scattering: [f32; 3],
    pub absorption: [f32; 3],
    pub int_ext_mode: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FogVolume {
    pub name: String,
    pub uuid: String,
    pub is_box: bool,
    pub use_world_space_falloff: bool,
    pub position: [f32; 3],
    pub position_offset: [f32; 3],
    pub scale: [f32; 3],
    pub rotation: [f32; 3],
    pub shear: [f32; 3],
    pub wedge: [f32; 4],
    pub falloff: f32,
    pub falloff_curve: f32,
    pub scattering: [f32; 3],
    pub density: f32,
    pub anisotropy: f32,
    pub water_droplet_density: f32,
    pub ambient_intensity: f32,
    pub global_emissive: f32,
    pub blend_mode: i32,
    pub int_ext_mode: i32,
    pub profile_index: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    pub secondary_profile_index: i32,
    pub profile_interpolation: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CloudLayer {
    pub name: String,
    pub position: [f32; 2],
    pub coverage_min_max: [f32; 2],
    pub density: f32,
    pub rain: f32,
    pub fog: f32,
    pub fog_height: f32,
    pub strike_chance: f32,
    pub burst_chance: f32,
    pub nimbus0: bool,
    pub nimbus1: bool,
    pub cumulus: bool,
    pub stratus: bool,
    pub cirro_stratus: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CloudGroup {
    pub name: String,
    pub position: [f32; 2],
    pub layers: Vec<CloudLayer>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrainCarriage {
    pub model_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model_set_name: String,
    pub max_peds_per_carriage: i32,
    pub flip_model_dir: bool,
    pub do_interior_lights: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrainConfig {
    pub name: String,
    pub populate_train_dist: f32,
    pub stop_duration_normal: f32,
    pub stop_duration_player: f32,
    pub stop_duration_player_gang: f32,
    pub carriage_gap: f32,
    pub announce_stations: bool,
    pub doors_beep: bool,
    pub carriages_hang: bool,
    pub carriages_swing: bool,
    pub even_track_spacing: bool,
    pub link_adjacent_stations: bool,
    pub no_random_spawn: bool,
    pub no_driver: bool,
    pub carriages: Vec<TrainCarriage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrainGroup {
    pub name: String,
    pub train_config_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProceduralTag {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proc_obj_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plant_tag: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegionTintGrid {
    pub tint_map_type: String,
    pub filename: String,
    pub world_aabb_min: [f32; 2],
    pub world_aabb_max: [f32; 2],
    pub tiles_x: u32,
    pub tiles_y: u32,
    pub tile_size: [f32; 2],
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenicPrimitive {
    pub volume_type: String,
    pub position: [f32; 3],
    pub orientation: [f32; 3],
    pub scale: [f32; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenicVolume {
    pub name: String,
    pub attach_to_camera: bool,
    pub primitives: Vec<ScenicPrimitive>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenicView {
    pub name: String,
    pub player_volume: String,
    pub spawn_volume: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ParkingSpline {
    pub index: usize,
    pub offsets: Vec<[f32; 3]>,
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SprinklerType {
    pub key: String,
    pub category: String,
    pub min_range: Option<f32>,
    pub max_range: Option<f32>,
    pub default_range: Option<f32>,
    pub arc_deg: Option<f32>,
    pub wetness_lifetime: f32,
    pub wetness_target: f32,
    pub wetness_speed: f32,
    pub wetness_falloff: f32,
    pub vfx_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffractionProfile {
    pub name: String,
    pub index: i32,
    pub grating_slit_width: [f32; 2],
    pub grating_space_width: [f32; 2],
    pub grating_n: f32,
    pub is_on_clearcoat: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GlintProfile {
    pub name: String,
    pub index: i32,
    pub wetness_behaviour: i32,
    pub peak_brightness_scale: f32,
    pub sub_densities: [f32; 4],
    pub sub_randomizations: [f32; 4],
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct VisualSettings {
    pub source_id: Option<String>,
    pub total_keys: usize,
    pub by_prefix: BTreeMap<String, usize>,
    pub values: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WorldEnvDataset {
    pub sources: BTreeMap<String, String>,
    pub fog_profiles: Vec<FogProfile>,
    pub fog_volumes: Vec<FogVolume>,
    pub cloud_groups: Vec<CloudGroup>,
    pub visual_settings: VisualSettings,
    pub train_configs: Vec<TrainConfig>,
    pub train_groups: Vec<TrainGroup>,
    pub procedural_tags: Vec<ProceduralTag>,
    pub procedural_obj_infos: usize,
    pub procedural_plant_infos: usize,
    pub region_tint_maps: Vec<RegionTintGrid>,
    pub scenic_volumes: Vec<ScenicVolume>,
    pub scenic_views: Vec<ScenicView>,
    pub parking_splines: Vec<ParkingSpline>,
    pub sprinkler_types: Vec<SprinklerType>,
    pub sprinkler_models: Vec<String>,
    pub diffraction_profiles: Vec<DiffractionProfile>,
    pub glint_profiles: Vec<GlintProfile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorldEnvSummary {
    pub archive: String,
    pub sources: BTreeMap<String, String>,
    pub fog_profiles: usize,
    pub fog_volumes: usize,
    pub cloud_groups: usize,
    pub cloud_layers: usize,
    pub visual_settings_keys: usize,
    pub visual_settings_top_prefixes: Vec<(String, usize)>,
    pub train_configs: usize,
    pub train_carriages: usize,
    pub train_groups: usize,
    pub procedural_tags: usize,
    pub region_tint_maps: usize,
    pub scenic_volumes: usize,
    pub scenic_views: usize,
    pub parking_splines: usize,
    pub sprinkler_types: usize,
    pub sprinkler_models: usize,
    pub diffraction_profiles: usize,
    pub glint_profiles: usize,
}

fn f32_val(n: &Node, child: &str, default: f32) -> f32 {
    n.child(child)
        .and_then(|c| c.attr("value").or_else(|| (!c.text.trim().is_empty()).then_some(c.text.trim())))
        .and_then(|s| s.trim_end_matches('f').parse::<f32>().ok())
        .unwrap_or(default)
}

fn i32_val(n: &Node, child: &str, default: i32) -> i32 {
    n.child(child)
        .and_then(|c| c.attr("value").or_else(|| (!c.text.trim().is_empty()).then_some(c.text.trim())))
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(default)
}

fn u64_val(n: &Node, child: &str, default: u64) -> u64 {
    n.child(child)
        .and_then(|c| c.attr("value").or_else(|| (!c.text.trim().is_empty()).then_some(c.text.trim())))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(default)
}

fn bool_val(n: &Node, child: &str, default: bool) -> bool {
    n.child(child)
        .and_then(|c| c.attr("value"))
        .map(|s| s.eq_ignore_ascii_case("true") || s == "1")
        .unwrap_or(default)
}

fn text_val(n: &Node, child: &str) -> String {
    n.child(child).map(|c| c.text.trim().to_string()).unwrap_or_default()
}

fn vec2_val(n: &Node, child: &str) -> [f32; 2] {
    let Some(c) = n.child(child) else { return [0.0; 2] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

fn vec3_val(n: &Node, child: &str) -> [f32; 3] {
    let Some(c) = n.child(child) else { return [0.0; 3] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("z").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

fn vec4_val(n: &Node, child: &str) -> [f32; 4] {
    let Some(c) = n.child(child) else { return [0.0; 4] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("z").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("w").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

/// Parse `visualsettings.dat` text into structured key/value entries grouped by prefix.
pub fn parse_visual_settings(src: &str, source_id: Option<String>) -> VisualSettings {
    let mut values: BTreeMap<String, Value> = BTreeMap::new();
    let mut by_prefix: BTreeMap<String, usize> = BTreeMap::new();
    for raw_line in src.lines() {
        // Strip `#` and `//` comments (note line 1 may have an inline `#` after a value).
        let line = raw_line.split('#').next().unwrap_or("");
        let line = line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        // Must look like an identifier key (starts with ASCII letter/underscore).
        if !key.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') {
            continue;
        }
        let rest: Vec<&str> = parts.collect();
        if rest.is_empty() {
            continue;
        }
        let val = if rest.len() == 1 {
            if let Ok(v) = rest[0].parse::<f64>() {
                json!(v)
            } else {
                json!(rest[0])
            }
        } else {
            let nums: Option<Vec<f64>> = rest.iter().map(|s| s.parse::<f64>().ok()).collect();
            match nums {
                Some(ns) => json!(ns),
                None => json!(rest.join(" ")),
            }
        };
        let prefix = key.split('.').next().unwrap_or(key).to_string();
        if values.insert(key.to_string(), val).is_none() {
            *by_prefix.entry(prefix).or_default() += 1;
        }
    }
    VisualSettings {
        source_id,
        total_keys: values.len(),
        by_prefix,
        values,
    }
}

fn parse_fog_profiles(root: &Node) -> Vec<FogProfile> {
    let Some(list) = root.child("ProfileList") else { return Vec::new() };
    list.children
        .iter()
        .enumerate()
        .map(|(i, it)| FogProfile {
            index: i,
            uuid: u64_val(it, "UUID", 0),
            name: text_val(it, "Name"),
            anisotropy: f32_val(it, "Anisotropy", 0.0),
            water_droplet_density: f32_val(it, "WaterDropletDensity", 0.0),
            water_droplet_variance: f32_val(it, "WaterDropletVariance", 0.0),
            diffusion_intensity: f32_val(it, "DiffusionIntensity", 0.0),
            scattering_color_blend: f32_val(it, "ScatteringColorBlend", 0.0),
            absorption_color_blend: f32_val(it, "AbsorptionColorBlend", 0.0),
            scattering: vec3_val(it, "Scattering"),
            absorption: vec3_val(it, "Absorption"),
            int_ext_mode: i32_val(it, "IntExtMode", 0),
        })
        .collect()
}

fn parse_fog_volumes(root: &Node) -> Vec<FogVolume> {
    let Some(list) = root.child("FogVolumeList") else { return Vec::new() };
    list.children
        .iter()
        .map(|it| FogVolume {
            name: text_val(it, "Name"),
            uuid: it.child("uuid").and_then(|c| c.attr("value")).unwrap_or("").to_string(),
            is_box: bool_val(it, "IsBox", true),
            use_world_space_falloff: bool_val(it, "UseWorldSpaceFalloff", false),
            position: vec3_val(it, "Position"),
            position_offset: vec3_val(it, "PositionOffset"),
            scale: vec3_val(it, "Scale"),
            rotation: vec3_val(it, "Rotation"),
            shear: vec3_val(it, "Shear"),
            wedge: vec4_val(it, "Wedge"),
            falloff: f32_val(it, "Falloff", 0.0),
            falloff_curve: f32_val(it, "FalloffCurve", 1.0),
            scattering: vec3_val(it, "Scattering"),
            density: f32_val(it, "Density", 0.0),
            anisotropy: f32_val(it, "Anisotropy", 0.0),
            water_droplet_density: f32_val(it, "WaterDropletDensity", 0.0),
            ambient_intensity: f32_val(it, "AmbientIntensity", 0.0),
            global_emissive: f32_val(it, "GlobalEmissive", 0.0),
            blend_mode: i32_val(it, "BlendMode", 0),
            int_ext_mode: i32_val(it, "IntExtMode", 0),
            profile_index: i32_val(it, "ProfileIndex", -1),
            profile_name: None,
            secondary_profile_index: i32_val(it, "SecondaryProfileIndex", -1),
            profile_interpolation: f32_val(it, "ProfileInterpolation", 0.0),
        })
        .collect()
}

fn parse_custom_clouds(root: &Node) -> Vec<CloudGroup> {
    let Some(list) = root.child("CustomCloudGroupList") else { return Vec::new() };
    list.children
        .iter()
        .map(|grp| {
            let layers = grp
                .child("CustomCloudList")
                .map(|cl| {
                    cl.children
                        .iter()
                        .map(|c| CloudLayer {
                            name: text_val(c, "Name"),
                            position: vec2_val(c, "Position"),
                            coverage_min_max: vec2_val(c, "CoverageMinMax"),
                            density: f32_val(c, "Density", 0.0),
                            rain: f32_val(c, "Rain", 0.0),
                            fog: f32_val(c, "Fog", 0.0),
                            fog_height: f32_val(c, "FogHeight", 0.0),
                            strike_chance: f32_val(c, "StrikeChance", 0.0),
                            burst_chance: f32_val(c, "BurstChance", 0.0),
                            nimbus0: bool_val(c, "Nimbus0", false),
                            nimbus1: bool_val(c, "Nimbus1", false),
                            cumulus: bool_val(c, "Cumulus", false),
                            stratus: bool_val(c, "Stratus", false),
                            cirro_stratus: bool_val(c, "CirroStratus", false),
                        })
                        .collect()
                })
                .unwrap_or_default();
            CloudGroup {
                name: text_val(grp, "Name"),
                position: vec2_val(grp, "Position"),
                layers,
            }
        })
        .collect()
}

fn parse_train_configs(root: &Node) -> (Vec<TrainConfig>, Vec<TrainGroup>) {
    let configs = root
        .child("trainConfigs")
        .map(|tc| {
            tc.children
                .iter()
                .map(|it| {
                    let carriages = it
                        .child("carriages")
                        .map(|cars| {
                            cars.children
                                .iter()
                                .map(|c| TrainCarriage {
                                    model_name: text_val(c, "modelName"),
                                    model_set_name: text_val(c, "modelSetName"),
                                    max_peds_per_carriage: i32_val(c, "maxPedsPerCarriage", 0),
                                    flip_model_dir: bool_val(c, "flipModelDir", false),
                                    do_interior_lights: bool_val(c, "doInteriorLights", false),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    TrainConfig {
                        name: text_val(it, "name"),
                        populate_train_dist: f32_val(it, "populateTrainDist", 0.0),
                        stop_duration_normal: f32_val(it, "stopAtStationDurationNormal", 0.0),
                        stop_duration_player: f32_val(it, "stopAtStationDurationPlayer", 0.0),
                        stop_duration_player_gang: f32_val(it, "stopAtStationDurationPlayerWithGang", 0.0),
                        carriage_gap: f32_val(it, "carriageGap", 0.0),
                        announce_stations: bool_val(it, "announceStations", false),
                        doors_beep: bool_val(it, "doorsBeep", false),
                        carriages_hang: bool_val(it, "carriagesHang", false),
                        carriages_swing: bool_val(it, "carriagesSwing", false),
                        even_track_spacing: bool_val(it, "carriagesUseEvenTrackSpacing", false),
                        link_adjacent_stations: bool_val(it, "bLinkTracksWithAdjacentStations", false),
                        no_random_spawn: bool_val(it, "noRandomSpawn", false),
                        no_driver: bool_val(it, "noDriver", false),
                        carriages,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let groups = root
        .child("trainGroups")
        .map(|tg| {
            tg.children
                .iter()
                .map(|it| {
                    let refs = it
                        .child("trainConfigRefs")
                        .map(|r| r.children.iter().map(|c| c.text.trim().to_string()).filter(|s| !s.is_empty()).collect())
                        .unwrap_or_default();
                    TrainGroup {
                        name: text_val(it, "name"),
                        train_config_refs: refs,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    (configs, groups)
}

fn parse_procedural_info(root: &Node) -> (Vec<ProceduralTag>, usize, usize) {
    let tags = root
        .child("procTagTable")
        .map(|t| {
            t.children
                .iter()
                .map(|it| {
                    let po = text_val(it, "procObjTag");
                    let pl = text_val(it, "plantTag");
                    ProceduralTag {
                        name: text_val(it, "name"),
                        proc_obj_tag: (!po.is_empty()).then_some(po),
                        plant_tag: (!pl.is_empty()).then_some(pl),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let objs = root.child("procObjInfos").map(|c| c.children.len()).unwrap_or(0);
    let plants = root.child("plantInfos").map(|c| c.children.len()).unwrap_or(0);
    (tags, objs, plants)
}

fn parse_region_tint_map(root: &Node) -> Vec<RegionTintGrid> {
    let Some(list) = root.child("RegionTintMaps") else { return Vec::new() };
    list.children
        .iter()
        .map(|it| {
            let sd = it.child("StreamingDesc");
            RegionTintGrid {
                tint_map_type: text_val(it, "TintMapType"),
                filename: text_val(it, "RegionTintMapFilename"),
                world_aabb_min: vec2_val(it, "WorldAABBMin"),
                world_aabb_max: vec2_val(it, "WorldAABBMax"),
                tiles_x: sd.map(|s| i32_val(s, "NumberOfTilesX", 0).max(0) as u32).unwrap_or(0),
                tiles_y: sd.map(|s| i32_val(s, "NumberOfTilesY", 0).max(0) as u32).unwrap_or(0),
                tile_size: sd.map(|s| vec2_val(s, "TileSize")).unwrap_or([0.0; 2]),
            }
        })
        .collect()
}

fn parse_scenic_views(root: &Node) -> (Vec<ScenicVolume>, Vec<ScenicView>) {
    let volumes = root
        .child("Volumes")
        .map(|vs| {
            vs.children
                .iter()
                .map(|v| {
                    let primitives = v
                        .child("PrimitiveVolumes")
                        .map(|pv| {
                            pv.children
                                .iter()
                                .map(|p| ScenicPrimitive {
                                    volume_type: text_val(p, "VolumeType"),
                                    position: vec3_val(p, "Position"),
                                    orientation: vec3_val(p, "Orientation"),
                                    scale: vec3_val(p, "Scale"),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    ScenicVolume {
                        name: text_val(v, "Name"),
                        attach_to_camera: bool_val(v, "AttachToCamera", false),
                        primitives,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let views = root
        .child("ScenicViews")
        .map(|sv| {
            sv.children
                .iter()
                .map(|v| ScenicView {
                    name: text_val(v, "Name"),
                    player_volume: text_val(v, "PlayerVolume"),
                    spawn_volume: text_val(v, "SpawnVolume"),
                    disabled: bool_val(v, "Disabled", false),
                })
                .collect()
        })
        .unwrap_or_default();
    (volumes, views)
}

fn parse_parking_splines(root: &Node) -> Vec<ParkingSpline> {
    let Some(list) = root.child("ParkingSplineVector") else { return Vec::new() };
    list.children
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let offsets = it
                .child("vOffsets")
                .map(|vo| {
                    vo.children
                        .iter()
                        .map(|p| {
                            [
                                p.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
                                p.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
                                p.attr("z").and_then(|s| s.parse().ok()).unwrap_or(0.0),
                            ]
                        })
                        .collect()
                })
                .unwrap_or_default();
            let flags = text_val(it, "SplineFlags")
                .split_whitespace()
                .map(|s| s.to_string())
                .collect();
            ParkingSpline { index: i, offsets, flags }
        })
        .collect()
}

fn parse_sprinklers(root: &Node) -> (Vec<SprinklerType>, Vec<String>) {
    let types = root
        .child("Types")
        .map(|ts| {
            ts.children
                .iter()
                .map(|it| {
                    let range = it.child("Range");
                    let arc = it.child("Arc");
                    let vfx_names = it
                        .child("VFXOptions")
                        .map(|vo| {
                            vo.children
                                .iter()
                                .map(|v| text_val(v, "VFXName"))
                                .filter(|s| !s.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    SprinklerType {
                        key: it.attr("key").unwrap_or("").to_string(),
                        category: text_val(it, "Type"),
                        min_range: range.and_then(|r| r.child("MinRequestRange")).and_then(|c| c.attr("value")).and_then(|s| s.parse().ok()),
                        max_range: range.and_then(|r| r.child("MaxRequestRange")).and_then(|c| c.attr("value")).and_then(|s| s.parse().ok()),
                        default_range: range.and_then(|r| r.child("DefaultRange")).and_then(|c| c.attr("value")).and_then(|s| s.parse().ok()),
                        arc_deg: arc.and_then(|a| a.child("Arc")).and_then(|c| c.attr("value")).and_then(|s| s.parse().ok()),
                        wetness_lifetime: f32_val(it, "WetnessLifetime", 0.0),
                        wetness_target: f32_val(it, "WetnessTarget", 0.0),
                        wetness_speed: f32_val(it, "WetnessSpeed", 0.0),
                        wetness_falloff: f32_val(it, "WetnessFalloff", 0.0),
                        vfx_names,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let models = root
        .child("ModelMappings")
        .map(|mm| {
            mm.children
                .iter()
                .filter_map(|it| it.attr("key").map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    (types, models)
}

fn parse_diffraction_profiles(root: &Node) -> Vec<DiffractionProfile> {
    let Some(list) = root.child("ProfileList") else { return Vec::new() };
    list.children
        .iter()
        .map(|it| DiffractionProfile {
            name: text_val(it, "ProfileName"),
            index: i32_val(it, "ProfileIndex", 0),
            grating_slit_width: vec2_val(it, "GratingSlitWidth"),
            grating_space_width: vec2_val(it, "GratingSpaceWidth"),
            grating_n: f32_val(it, "GratingN", 0.0),
            is_on_clearcoat: bool_val(it, "GratingIsOnClearCoat", false),
        })
        .collect()
}

fn parse_glint_profiles(root: &Node) -> Vec<GlintProfile> {
    let Some(list) = root.child("ProfileList") else { return Vec::new() };
    list.children
        .iter()
        .map(|it| GlintProfile {
            name: text_val(it, "ProfileName"),
            index: i32_val(it, "ProfileIndex", 0),
            wetness_behaviour: i32_val(it, "WetnessBehaviour", 0),
            peak_brightness_scale: f32_val(it, "PeakBrightnessScale", 1.0),
            sub_densities: [
                f32_val(it, "SubProfile0_MicrofacetDensity", 0.0),
                f32_val(it, "SubProfile1_MicrofacetDensity", 0.0),
                f32_val(it, "SubProfile2_MicrofacetDensity", 0.0),
                f32_val(it, "SubProfile3_MicrofacetDensity", 0.0),
            ],
            sub_randomizations: [
                f32_val(it, "SubProfile0_DensityRandomization", 0.0),
                f32_val(it, "SubProfile1_DensityRandomization", 0.0),
                f32_val(it, "SubProfile2_DensityRandomization", 0.0),
                f32_val(it, "SubProfile3_DensityRandomization", 0.0),
            ],
        })
        .collect()
}

/// Decode all supported world/environment XML & text configs from `common.rpf`.
pub fn decode_archive(archive_path: &Path, entries: &[&Entry]) -> Result<WorldEnvDataset> {
    let mut ds = WorldEnvDataset::default();
    for e in entries {
        if e.kind != Kind::Xml && e.kind != Kind::Text {
            continue;
        }
        let Ok(raw) = crate::scan::read_entry(archive_path, e) else { continue };
        let Ok(src) = std::str::from_utf8(&raw) else { continue };

        if e.kind == Kind::Text {
            if src.contains("Visual Configuration Table") || src.contains("heightReflect.width") {
                ds.sources.insert("visualsettings".into(), e.id.clone());
                ds.visual_settings = parse_visual_settings(src, Some(e.id.clone()));
            }
            continue;
        }

        let Some(roots) = timecycle::parse_xml_all(src) else { continue };
        for root in &roots {
            match root.name.as_str() {
                "FogVolumeProfileList" => {
                    ds.sources.insert("fog_profiles".into(), e.id.clone());
                    ds.fog_profiles = parse_fog_profiles(root);
                }
                "CScatteringTransmittance__FogVolumeListData" => {
                    ds.sources.insert("fog_volumes".into(), e.id.clone());
                    ds.fog_volumes = parse_fog_volumes(root);
                }
                "CustomClouds" => {
                    ds.sources.insert("custom_clouds".into(), e.id.clone());
                    ds.cloud_groups = parse_custom_clouds(root);
                }
                "CTrainConfigs" => {
                    ds.sources.insert("train_configs".into(), e.id.clone());
                    let (cfgs, grps) = parse_train_configs(root);
                    ds.train_configs = cfgs;
                    ds.train_groups = grps;
                }
                "CProceduralInfo" => {
                    ds.sources.insert("procedural_info".into(), e.id.clone());
                    let (tags, objs, plants) = parse_procedural_info(root);
                    ds.procedural_tags = tags;
                    ds.procedural_obj_infos = objs;
                    ds.procedural_plant_infos = plants;
                }
                "RegionTintMap" => {
                    ds.sources.insert("region_tint_map".into(), e.id.clone());
                    ds.region_tint_maps = parse_region_tint_map(root);
                }
                "CScenicViewManager" => {
                    ds.sources.insert("scenic_views".into(), e.id.clone());
                    let (vols, views) = parse_scenic_views(root);
                    ds.scenic_volumes = vols;
                    ds.scenic_views = views;
                }
                "CParkingSplines" => {
                    ds.sources.insert("parking_splines".into(), e.id.clone());
                    ds.parking_splines = parse_parking_splines(root);
                }
                "Sprinklers__RootData" => {
                    ds.sources.insert("sprinklers".into(), e.id.clone());
                    let (types, models) = parse_sprinklers(root);
                    ds.sprinkler_types = types;
                    ds.sprinkler_models = models;
                }
                "DiffractionProfiles" => {
                    ds.sources.insert("diffraction_profiles".into(), e.id.clone());
                    ds.diffraction_profiles = parse_diffraction_profiles(root);
                }
                "GlintsProfiles" => {
                    ds.sources.insert("glint_profiles".into(), e.id.clone());
                    ds.glint_profiles = parse_glint_profiles(root);
                }
                _ => {}
            }
        }
    }

    // Cross-link `FogVolume.profile_index` -> `FogProfile.name`.
    for v in &mut ds.fog_volumes {
        if v.profile_index >= 0 {
            if let Some(p) = ds.fog_profiles.get(v.profile_index as usize) {
                v.profile_name = Some(p.name.clone());
            }
        }
    }

    Ok(ds)
}

pub fn summarize(archive: &str, ds: &WorldEnvDataset) -> WorldEnvSummary {
    let mut top_prefixes: Vec<(String, usize)> = ds
        .visual_settings
        .by_prefix
        .iter()
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    top_prefixes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_prefixes.truncate(20);

    WorldEnvSummary {
        archive: archive.to_string(),
        sources: ds.sources.clone(),
        fog_profiles: ds.fog_profiles.len(),
        fog_volumes: ds.fog_volumes.len(),
        cloud_groups: ds.cloud_groups.len(),
        cloud_layers: ds.cloud_groups.iter().map(|g| g.layers.len()).sum(),
        visual_settings_keys: ds.visual_settings.total_keys,
        visual_settings_top_prefixes: top_prefixes,
        train_configs: ds.train_configs.len(),
        train_carriages: ds.train_configs.iter().map(|t| t.carriages.len()).sum(),
        train_groups: ds.train_groups.len(),
        procedural_tags: ds.procedural_tags.len(),
        region_tint_maps: ds.region_tint_maps.len(),
        scenic_volumes: ds.scenic_volumes.len(),
        scenic_views: ds.scenic_views.len(),
        parking_splines: ds.parking_splines.len(),
        sprinkler_types: ds.sprinkler_types.len(),
        sprinkler_models: ds.sprinkler_models.len(),
        diffraction_profiles: ds.diffraction_profiles.len(),
        glint_profiles: ds.glint_profiles.len(),
    }
}

fn box_polygon_xy(cx: f32, cy: f32, hx: f32, hy: f32) -> Value {
    json!([[
        [cx - hx, cy - hy],
        [cx + hx, cy - hy],
        [cx + hx, cy + hy],
        [cx - hx, cy + hy],
        [cx - hx, cy - hy],
    ]])
}

/// Build a GeoJSON `FeatureCollection` of all spatially placed world-environment
/// features (custom cloud layers, volumetric fog boxes, and scenic view volumes).
pub fn to_geojson(ds: &WorldEnvDataset) -> Value {
    let mut features: Vec<Value> = Vec::new();

    for grp in &ds.cloud_groups {
        for layer in &grp.layers {
            let x = grp.position[0] + layer.position[0];
            let y = grp.position[1] + layer.position[1];
            features.push(json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [x, y] },
                "properties": {
                    "kind": "custom_cloud",
                    "group": grp.name,
                    "name": layer.name,
                    "coverage_min_max": layer.coverage_min_max,
                    "density": layer.density,
                    "rain": layer.rain,
                    "fog": layer.fog,
                    "fog_height": layer.fog_height,
                    "strike_chance": layer.strike_chance,
                    "burst_chance": layer.burst_chance,
                    "nimbus0": layer.nimbus0,
                    "nimbus1": layer.nimbus1,
                    "cumulus": layer.cumulus,
                    "stratus": layer.stratus,
                    "cirro_stratus": layer.cirro_stratus,
                }
            }));
        }
    }

    for fv in &ds.fog_volumes {
        let cx = fv.position[0] + fv.position_offset[0];
        let cy = fv.position[1] + fv.position_offset[1];
        let hx = (fv.scale[0] * 0.5).abs().max(0.5);
        let hy = (fv.scale[1] * 0.5).abs().max(0.5);
        features.push(json!({
            "type": "Feature",
            "geometry": { "type": "Polygon", "coordinates": box_polygon_xy(cx, cy, hx, hy) },
            "properties": {
                "kind": "fog_volume",
                "name": fv.name,
                "is_box": fv.is_box,
                "z": fv.position[2] + fv.position_offset[2],
                "scale": fv.scale,
                "density": fv.density,
                "anisotropy": fv.anisotropy,
                "profile_index": fv.profile_index,
                "profile_name": fv.profile_name,
            }
        }));
    }

    for sv in &ds.scenic_volumes {
        for (pi, pr) in sv.primitives.iter().enumerate() {
            let hx = (pr.scale[0] * 0.5).abs().max(0.5);
            let hy = (pr.scale[1] * 0.5).abs().max(0.5);
            features.push(json!({
                "type": "Feature",
                "geometry": { "type": "Polygon", "coordinates": box_polygon_xy(pr.position[0], pr.position[1], hx, hy) },
                "properties": {
                    "kind": "scenic_volume",
                    "name": sv.name,
                    "primitive_index": pi,
                    "volume_type": pr.volume_type,
                    "z": pr.position[2],
                    "scale": pr.scale,
                    "attach_to_camera": sv.attach_to_camera,
                }
            }));
        }
    }

    for rt in &ds.region_tint_maps {
        features.push(json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[
                    [rt.world_aabb_min[0], rt.world_aabb_min[1]],
                    [rt.world_aabb_max[0], rt.world_aabb_min[1]],
                    [rt.world_aabb_max[0], rt.world_aabb_max[1]],
                    [rt.world_aabb_min[0], rt.world_aabb_max[1]],
                    [rt.world_aabb_min[0], rt.world_aabb_min[1]],
                ]]
            },
            "properties": {
                "kind": "region_tint_grid",
                "tint_map_type": rt.tint_map_type,
                "filename": rt.filename,
                "tiles_x": rt.tiles_x,
                "tiles_y": rt.tiles_y,
                "tile_size": rt.tile_size,
            }
        }));
    }

    json!({
        "type": "FeatureCollection",
        "features": features,
    })
}

/// Export all decoded world environment datasets into `<out>/world_env/`.
pub fn export_dataset(archive: &str, ds: &WorldEnvDataset, out: &Path) -> Result<Value> {
    let dir = out.join("world_env");
    fs::create_dir_all(&dir)?;

    let summary = summarize(archive, ds);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;
    crate::atomic::write(
        dir.join("fog.json"),
        serde_json::to_vec_pretty(&json!({
            "profiles": ds.fog_profiles,
            "volumes": ds.fog_volumes,
        }))?,
    )?;
    crate::atomic::write(dir.join("clouds.json"), serde_json::to_vec_pretty(&ds.cloud_groups)?)?;
    crate::atomic::write(dir.join("visualsettings.json"), serde_json::to_vec_pretty(&ds.visual_settings)?)?;
    crate::atomic::write(
        dir.join("trains.json"),
        serde_json::to_vec_pretty(&json!({
            "configs": ds.train_configs,
            "groups": ds.train_groups,
        }))?,
    )?;
    crate::atomic::write(
        dir.join("procedural.json"),
        serde_json::to_vec_pretty(&json!({
            "proc_obj_infos": ds.procedural_obj_infos,
            "plant_infos": ds.procedural_plant_infos,
            "tags": ds.procedural_tags,
        }))?,
    )?;
    crate::atomic::write(dir.join("region_tint.json"), serde_json::to_vec_pretty(&ds.region_tint_maps)?)?;
    crate::atomic::write(
        dir.join("scenic_views.json"),
        serde_json::to_vec_pretty(&json!({
            "volumes": ds.scenic_volumes,
            "views": ds.scenic_views,
        }))?,
    )?;
    crate::atomic::write(dir.join("parking_splines.json"), serde_json::to_vec_pretty(&ds.parking_splines)?)?;
    crate::atomic::write(
        dir.join("sprinklers.json"),
        serde_json::to_vec_pretty(&json!({
            "types": ds.sprinkler_types,
            "models": ds.sprinkler_models,
        }))?,
    )?;
    crate::atomic::write(
        dir.join("optical_profiles.json"),
        serde_json::to_vec_pretty(&json!({
            "diffraction": ds.diffraction_profiles,
            "glints": ds.glint_profiles,
        }))?,
    )?;
    let geo = to_geojson(ds);
    let geo_count = geo["features"].as_array().map(Vec::len).unwrap_or(0);
    crate::atomic::write(dir.join("world_env.geojson"), serde_json::to_vec(&geo)?)?;

    Ok(json!({
        "summary": summary,
        "geojson_features": geo_count,
        "out": dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_visualsettings_filtering_comments_and_arrays() {
        let txt = "\
clouds.stratus.noise_weights.medium 0.3# Visual Configuration Table
# full comment
// cpp comment
heightReflect.width\t100.00
rain.defaultlight\t1.00 0.50 0.25 16.00
gi.bounceScale 1.25
";
        let vs = parse_visual_settings(txt, Some("common.rpf@640000".into()));
        assert_eq!(vs.total_keys, 4);
        assert_eq!(vs.values["clouds.stratus.noise_weights.medium"], json!(0.3));
        assert_eq!(vs.values["heightReflect.width"], json!(100.0));
        assert_eq!(vs.values["rain.defaultlight"], json!([1.0, 0.5, 0.25, 16.0]));
        assert_eq!(vs.by_prefix["gi"], 1);
    }

    #[test]
    fn parses_fog_clouds_trains_optical_and_builds_geojson() {
        let fog_p = timecycle::parse_xml(
            r#"<FogVolumeProfileList><ProfileList>
                <Item><Name>Steam</Name><Anisotropy value="0.98"/><WaterDropletDensity value="0.1"/>
                <Scattering x="1.0" y="0.9" z="0.8"/><Absorption x="0.4" y="0.2" z="0.1"/><UUID value="7"/></Item>
            </ProfileList></FogVolumeProfileList>"#,
        )
        .unwrap();
        let fog_v = timecycle::parse_xml(
            r#"<CScatteringTransmittance__FogVolumeListData><FogVolumeList>
                <Item><Name>Fog01</Name><IsBox value="true"/><Position x="10" y="20" z="5"/>
                <Scale x="4" y="8" z="3"/><Density value="0.02"/><ProfileIndex value="0"/></Item>
            </FogVolumeList></CScatteringTransmittance__FogVolumeListData>"#,
        )
        .unwrap();
        let clouds = timecycle::parse_xml(
            r#"<CustomClouds><CustomCloudGroupList>
                <Item><Name>storm1</Name><Position x="100" y="200"/><CustomCloudList>
                    <Item><Name>c0</Name><Position x="10" y="-20"/><CoverageMinMax x="500" y="2000"/>
                    <Density value="0.8"/><Rain value="0.5"/><Cumulus value="true"/></Item>
                </CustomCloudList></Item>
            </CustomCloudGroupList></CustomClouds>"#,
        )
        .unwrap();
        let trains = timecycle::parse_xml(
            r#"<CTrainConfigs><trainConfigs><Item><name>metro0</name><carriageGap value="0.2"/>
                <carriages><Item><modelName>METRO</modelName><maxPedsPerCarriage value="12"/><doInteriorLights value="true"/></Item></carriages>
            </Item></trainConfigs><trainGroups><Item><name>metro_grp</name><trainConfigRefs><Item>metro0</Item></trainConfigRefs></Item></trainGroups></CTrainConfigs>"#,
        )
        .unwrap();
        let diff = timecycle::parse_xml(
            r#"<DiffractionProfiles><ProfileList><Item><ProfileName>OLED</ProfileName><ProfileIndex value="0"/>
                <GratingSlitWidth x="60" y="60"/><GratingSpaceWidth x="15" y="5"/><GratingN value="5"/><GratingIsOnClearCoat value="false"/>
            </Item></ProfileList></DiffractionProfiles>"#,
        )
        .unwrap();
        let glints = timecycle::parse_xml(
            r#"<GlintsProfiles><ProfileList><Item><ProfileName>Asphalt</ProfileName><ProfileIndex value="1"/>
                <WetnessBehaviour value="1"/><PeakBrightnessScale value="3.0"/><SubProfile0_MicrofacetDensity value="0.5"/>
            </Item></ProfileList></GlintsProfiles>"#,
        )
        .unwrap();

        let mut ds = WorldEnvDataset {
            fog_profiles: parse_fog_profiles(&fog_p),
            fog_volumes: parse_fog_volumes(&fog_v),
            cloud_groups: parse_custom_clouds(&clouds),
            diffraction_profiles: parse_diffraction_profiles(&diff),
            glint_profiles: parse_glint_profiles(&glints),
            ..Default::default()
        };
        let (tc, tg) = parse_train_configs(&trains);
        ds.train_configs = tc;
        ds.train_groups = tg;
        for v in &mut ds.fog_volumes {
            if v.profile_index >= 0 {
                v.profile_name = ds.fog_profiles.get(v.profile_index as usize).map(|p| p.name.clone());
            }
        }
        assert_eq!(ds.fog_volumes[0].profile_name.as_deref(), Some("Steam"));
        assert_eq!(ds.train_configs[0].carriages[0].model_name, "METRO");
        assert_eq!(ds.diffraction_profiles[0].grating_n, 5.0);
        assert_eq!(ds.glint_profiles[0].peak_brightness_scale, 3.0);

        let geo = to_geojson(&ds);
        let feats = geo["features"].as_array().unwrap();
        assert_eq!(feats.len(), 2);
        assert_eq!(feats[0]["properties"]["kind"], "custom_cloud");
        assert_eq!(feats[0]["geometry"]["coordinates"], json!([110.0, 180.0]));
        assert_eq!(feats[1]["properties"]["kind"], "fog_volume");
    }
}
