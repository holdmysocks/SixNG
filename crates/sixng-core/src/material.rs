//! Material classification without shader names.
//!
//! Shader and parameter names are hashed with an unknown function, so
//! classes come from two structural sources measured over
//! 254 K drawables (`sixng shaders` census):
//! - the shader record's flag bytes at +0x38..+0x40. Byte 4 is a render-bucket
//!   bit mask (0x01 opaque, 0x02 alpha, 0x04 decal, 0x08 cutout, 0x40 water);
//!   byte 1 repeats it as an index and sets 0x80 for instanced / batch-LOD
//!   draws.
//! - known shader families, identified from the models that use them.
use serde_json::{json, Value};

/// (shader name hash, shader name, class, family description). The names are
/// the game's effect names (`sixng shader-bindings`); a test checks each one
/// against its hash. A family is `emissive` only when its shader lights
/// something: an `emissivetex` input, or a colour map that is the light
/// itself (`signs_emissive`, which has no other input).
const FAMILIES: &[(&str, &str, &str, &str)] = &[
    // vehicles (all 41 retail standard_vehicle_* / windshield_wipermask / vehicle_water_stencil shaders)
    ("4aa38282", "standard_vehicle_2lyr", "car_paint", "vehicle body (paint is a runtime colour; colour slot = engine-default white)"),
    ("476ac73a", "standard_vehicle_2lyr_lod", "car_paint", "vehicle body, low LOD"),
    ("4d2b05e7", "standard_vehicle_2lyr_cutout", "car_paint", "vehicle body, cutout"),
    ("697bdce1", "standard_vehicle_2lyr_clearcoat", "car_paint", "vehicle body with dedicated clearcoat pass"),
    ("3f30e16e", "standard_vehicle_2lyr_sheen", "car_paint", "vehicle body / upholstery with velvet/suede sheen"),
    ("e0166a30", "standard_vehicle_2lyr_secmo", "car_paint", "vehicle body with secondary motion"),
    ("f25d4644", "standard_vehicle_2lyr_prop", "car_paint", "vehicle prop / detached body component"),
    ("87493dca", "standard_vehicle_2lyr_prop_secmo", "car_paint", "vehicle prop with secondary motion"),
    ("c5cdbdd2", "standard_vehicle_2lyr_wheel_inst", "car_paint", "wheel rims, instanced (the export gives them a rim stand-in)"),
    ("570fcace", "standard_vehicle_wheel_2lyr", "car_paint", "wheel rims, non-instanced"),
    ("03b27476", "standard_vehicle_2lyr_reflector", "opaque", "vehicle lamp reflectors"),
    ("4f1964cc", "standard_vehicle_2lyr_reflector_prop", "opaque", "vehicle lamp reflectors, prop"),
    ("99ad6fc9", "standard_vehicle_2lyr_tyre_inst", "opaque", "vehicle tyre, instanced"),
    ("b994d670", "standard_vehicle_2lyr_tyre_inst_lod", "opaque", "vehicle tyre, instanced low LOD"),
    ("42ac0460", "standard_vehicle_tyre_2lyr", "opaque", "vehicle tyre, non-instanced"),
    ("0b11a70e", "standard_vehicle_2lyr_licenseplate", "opaque", "vehicle license plate (with retroreflectiontex)"),
    ("f3ad0561", "standard_vehicle_2lyr_emissive_brakedisc_inst", "opaque", "vehicle brake discs (glow driven by brake heat at runtime)"),
    ("a60379a6", "standard_vehicle_interior_2lyr", "opaque", "vehicle cabin interior (part-coloured surfaces)"),
    ("412da645", "standard_vehicle", "opaque", "vehicle single-layer standard surface"),
    ("57be4390", "standard_vehicle_inst", "opaque", "vehicle single-layer standard surface, instanced"),
    ("61e3642d", "standard_vehicle_deform", "opaque", "vehicle deformable single-layer surface"),
    ("389206d1", "standard_vehicle_alpha", "glass", "vehicle lamp lenses and clear covers (Beer-Lambert absorption + opacity in colour alpha)"),
    ("31212453", "standard_vehicle_alpha_secmo", "glass", "vehicle lamp lenses / clear covers with secondary motion"),
    ("c53bc240", "standard_vehicle_alpha_simple", "glass", "vehicle lamp lenses / clear covers, simple"),
    ("0e371966", "standard_vehicle_iridescence_alpha", "glass", "vehicle lamp lenses with thin-film iridescence (iridescencetex)"),
    ("29648098", "standard_vehicle_emissive_animated_bones", "emissive", "vehicle lamps"),
    ("5a693bbe", "standard_vehicle_emissive_layer", "emissive", "vehicle lamps and lit panels"),
    ("17f62112", "standard_vehicle_adverts", "emissive", "vehicle lit advert panels / taxi toppers"),
    ("fa9cc069", "standard_vehicle_glass", "window", "vehicle windows"),
    ("4917c9a9", "standard_vehicle_glass_crack", "window", "vehicle cracked / shattered windows"),
    ("886e660c", "standard_vehicle_glass_windshield", "window", "vehicle windscreen"),
    ("4dc0ac6a", "standard_vehicle_2lyr_alpha", "window", "vehicle windows (helicopters, boats)"),
    ("bd71bdbf", "windshield_wipermask", "window", "windscreen wiper sweep mask: a fan over the glass that marks where the wipers clear rain; not a visible surface"),
    ("921b19e5", "standard_vehicle_2lyr_signs", "decal", "vehicle livery / sign decal"),
    ("469ebe36", "standard_vehicle_2lyr_decal", "decal", "vehicle body two-layer decal"),
    ("4ea57893", "standard_vehicle_2lyr_decal_prop", "decal", "vehicle prop two-layer decal"),
    ("e810a19b", "standard_vehicle_2lyr_decal_secmo", "decal", "vehicle two-layer decal with secondary motion"),
    ("11c0d256", "standard_vehicle_interior_2lyr_decal", "decal", "vehicle interior two-layer decal"),
    ("35186d39", "standard_vehicle_decal", "decal", "vehicle single-layer decal"),
    ("ac0a4bd7", "standard_vehicle_decal_blend", "decal", "vehicle single-layer blended decal"),
    // glass and liquids
    ("298c4c0f", "standard_glass_breakable_dirt", "glass", "exterior window panes"),
    ("653582a4", "standard_glass_breakable_sticker", "glass", "exterior glass"),
    ("6a817597", "standard_glass_breakable", "glass", "interior glass, curtains, doors"),
    ("8f4813d5", "standard_blur_transmission", "glass", "frosted / blurred transmissive glass (Beer-Lambert absorption, PBR model 28)"),
    ("5c884b59", "standard_glass", "glass", "architectural / prop glass"),
    ("2fe574a4", "standard_glass_fp", "glass", "first-person glass"),
    ("706a491e", "standard_alpha_looking_glass", "glass", "looking-glass / lens alpha surface"),
    ("9a1c2a40", "standard_looking_glass_tube", "glass", "glass tube / optic"),
    ("656a1cdb", "standard_alpha_liquid_open_vessel", "glass", "bottles and drinking glasses"),
    ("12839ca7", "standard_alpha_liquid_open_vessel_opaque_liquid", "glass", "drinking glasses with liquid"),
    ("9ceb543e", "standard_alpha_liquid_opaque_liquid", "glass", "cups with liquid"),
    ("9f8ae601", "standard_alpha_liquid", "glass", "bottles"),
    ("0357215a", "standard_alpha_liquid_opaque_vessel", "glass", "cups"),
    // plain forward alpha: no emissive input
    ("e3ba3129", "standard_alpha", "alpha", "forward alpha: building doors and glazing, signs, many props"),
    ("d9ec330c", "standard_alpha_inst", "alpha", "forward alpha, instanced (light-bulb glass among others)"),
    ("d5a93b6f", "standard_alpha_secmo", "alpha", "forward alpha: glass, sheer cloth"),
    ("5b775918", "standard_anisotropy_dirt_alpha", "alpha", "forward alpha with anisotropic highlights and a dirt layer (phone screens among others)"),
    ("fd9f54f8", "standard_iridescence_alpha", "alpha", "forward alpha with thin-film iridescence (iridescencetex)"),
    ("f5c9d271", "standard_diffraction_alpha", "alpha", "forward alpha with diffraction grating highlights (diffractiontex)"),
    // emissive (all 25 retail non-vehicle emissive shaders)
    ("f119f925", "standard_emissive_layer", "emissive", "emissive layer: lamps, neon, lit panels (emissivetex)"),
    ("4035d47e", "standard_emissive_layer_dirt", "emissive", "emissive layer with dirt overlay (emissivetex)"),
    ("b755d549", "standard_emissive_layer_inst", "emissive", "emissive layer, instanced (emissivetex)"),
    ("00b1ecac", "standard_emissive", "emissive", "self-lit surface (colour map is the light)"),
    ("416806db", "standard_emissive_animated", "emissive", "animated emissive display / screen (emissiveanimatedtexture)"),
    ("0caa248e", "standard_emissive_animated_inst", "emissive", "animated emissive display, instanced"),
    ("6dbece2e", "standard_emissive_layer_wind_batch", "emissive", "emissive layer with wind sway, batched"),
    ("933eb8b3", "standard_emissive_layer_batch", "emissive", "emissive layer, batched"),
    ("9a410d39", "standard_emissive_animated_3lyr", "emissive", "three-layer animated emissive display"),
    ("b8916043", "ped_standard_emissive_layer_alpha", "emissive", "ped forward-alpha emissive layer"),
    ("59c1d684", "standard_emissive_animated_bones", "emissive", "bone-driven animated emissive surface"),
    ("2e920e9f", "ped_standard_emissive_layer", "emissive", "ped emissive accessory / lit trim"),
    ("3f3cfce0", "standard_emissive_layer_wind_inst", "emissive", "emissive layer with wind sway, instanced"),
    ("87939bcc", "standard_emissive_animated_distortion", "emissive", "animated emissive surface with distortion"),
    ("6cc7e09f", "ped_standard_emissive_layer_alpha_secmo", "emissive", "ped forward-alpha emissive layer with secondary motion"),
    ("c6524e8b", "standard_emissive_layer_pxm", "emissive", "emissive layer with parallax mapping"),
    ("dfb25ab6", "standard_emissive_layer_secmo", "emissive", "emissive layer with secondary motion"),
    ("a6d10e69", "standard_emissive_layer_batch_underwater", "emissive", "underwater batched emissive layer"),
    ("3e29e9ac", "ped_standard_emissive_layer_secmo", "emissive", "ped emissive layer with secondary motion"),
    ("faec4fc8", "signs_emissive", "emissive", "digital signs / screens (one colour map, which is the light)"),
    ("60643f2e", "signs_emissive_inst", "emissive", "digital signs, instanced (traffic-light counters among others)"),
    ("f5ba53da", "standard_emissive_lightmap_v2", "emissive", "baked lightmap overlay (emissivetex)"),
    ("3bc8ac60", "standard_emissive_lightmap", "emissive", "baked lightmap overlay (emissivetex)"),
    ("3a09c775", "standard_emissive_layer_pxm_inst", "emissive", "emissive layer, parallax, instanced: LED lights and panels (emissivetex)"),
    ("db8b21bd", "standard_emissive_layer_alpha", "emissive", "forward alpha with an emissive layer: glass railings, door glass (emissivetex)"),
    // building parallax interior-mapping cubemap windows
    ("281e9287", "standard_2lyr_interior", "opaque", "building two-layer parallax interior-mapping cubemap window (interiordiffusemap + interiorlayerdiffusemap)"),
    ("4dbcaecb", "standard_2lyr_pxm_interior", "opaque", "building two-layer parallax interior-mapping cubemap window with PXM facade"),
    ("b77d4c90", "standard_interior", "opaque", "building single-layer parallax interior-mapping cubemap window"),
    // clearcoat, flakes, glints, sheen, anisotropy, iridescence, diffraction, retroreflection
    ("a65e1613", "standard_clearcoat", "opaque", "deferred clearcoat surface (clearcoattex, PBR model 1)"),
    ("e13719b7", "standard_clearcoat_dirt", "opaque", "deferred clearcoat surface with dirt overlay"),
    ("67a3558f", "standard_clearcoat_flakes", "opaque", "clearcoat with procedural metallic flakes (flakecoverage/flakesize/flakeorientation)"),
    ("0ba8f32e", "standard_clearcoat_glints", "opaque", "clearcoat with micro-glints (PBR model 17)"),
    ("b94578b1", "standard_clearcoat_glints_dirt", "opaque", "clearcoat with micro-glints and dirt overlay"),
    ("3f458371", "standard_clearcoat_diffraction", "opaque", "clearcoat with diffraction grating (PBR model 14)"),
    ("84027b84", "standard_fabric", "opaque", "cloth / fabric sheen surface (clothsheenblend/clothsheencolor, PBR model 7)"),
    ("08cda4e3", "standard_fabric_secmo", "opaque", "cloth / fabric sheen surface with secondary motion"),
    ("7764fd1c", "standard_fabric_dirt_secmo", "opaque", "cloth / fabric sheen with dirt and secondary motion"),
    ("882980f7", "standard_2lyr_fabric", "opaque", "two-layer cloth / fabric sheen surface"),
    ("d90edbb5", "standard_cloth", "opaque", "cloth surface with sheen"),
    ("55f95227", "standard_cloth_secmo", "opaque", "cloth surface with secondary motion"),
    ("7dd2a845", "ped_standard_cloth", "opaque", "ped cloth surface with sheen"),
    ("07a9e517", "ped_standard_sheen_iridescence", "opaque", "ped fabric with sheen and thin-film iridescence (PBR model 20)"),
    ("7d49797c", "standard_anisotropy", "opaque", "anisotropic metal / brushed surface (anisotex, PBR model 2)"),
    ("d97ffa77", "standard_anisotropy_dirt", "opaque", "anisotropic surface with dirt overlay"),
    ("34daf7cd", "standard_fabric_anisotropy", "opaque", "anisotropic silk / satin fabric (PBR model 18)"),
    ("d8d814c7", "standard_fabric_anisotropy_dirt", "opaque", "anisotropic fabric with dirt overlay"),
    ("19dedd19", "standard_fabric_anisotropy_secmo", "opaque", "anisotropic fabric with secondary motion"),
    ("91fa3873", "standard_2lyr_fabric_anisotropy_secmo", "opaque", "two-layer anisotropic fabric with secondary motion"),
    ("75d099a3", "standard_iridescence", "opaque", "thin-film iridescent surface (iridescencetex, PBR model 3)"),
    ("077f46c1", "standard_iridescence_dirt", "opaque", "thin-film iridescent surface with dirt overlay"),
    ("7d57dc17", "standard_iridescence_decal_hbb_ground", "decal", "ground oil-slick / iridescent height-blended decal"),
    ("d00219c7", "ped_standard_iridescence", "opaque", "ped iridescent material (iridescencetex, PBR model 3)"),
    ("5f562f3f", "standard_diffraction", "opaque", "diffraction grating surface (diffractiontex, PBR model 11)"),
    ("0b3ca885", "standard_2lyr_retroreflection_decal_blend", "decal", "retro-reflective two-layer road/sign decal (PBR model 9)"),
    ("06455782", "standard_retroreflection", "opaque", "retro-reflective signage / markings (retroreflectiontexture, PBR model 9)"),
    ("4f180c2f", "standard_retroreflection_decal_blend", "decal", "retro-reflective blended decal (PBR model 9)"),
    ("d79c18cc", "standard_retroreflection_decal_hbb", "decal", "retro-reflective height-blended decal (PBR model 9)"),
    ("648698bb", "standard_retroreflection_batch", "opaque", "retro-reflective surface, batched (PBR model 9)"),
    ("67aa0bdf", "prop_batch_retroreflection", "opaque", "retro-reflective prop, batched (PBR model 9)"),
    // water
    ("7f3a6aa9", "water_micro_geom", "water", "water surface"),
    ("97596162", "standard_alpha_water", "water", "fountain / VFX water"),
    ("735d2de6", "standard_alpha_waterfall", "water", "waterfall VFX"),
    // terrain / multilayer
    ("61e09df7", "standard_uber_4lyr_dpm_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("360e396b", "standard_uber_4lyr_spx_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("b21f1ba5", "standard_uber_4lyr_pxm_hbb_fixuv1", "terrain_multilayer", "landscape blend (17 params)"),
    ("0ad54cb9", "standard_uber_4lyr_dpm_dm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("27e5c49d", "standard_uber_4lyr_pxm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("61fad45c", "standard_uber_4lyr_dpm_dfm_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("40497278", "standard_uber_4lyr_dpm_dfm_dm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("4a579bbf", "standard_uber_4lyr_pxm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("76fcff28", "standard_uber_4lyr_spx_dm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("88a32075", "standard_uber_4lyr", "terrain_multilayer", "landscape blend (17 params)"),
    ("388f8fb6", "standard_uber_4lyr_dfm_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("f8e1f225", "standard_uber_4lyr_dfm_dm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("d5bdc029", "standard_uber_4lyr_hbo_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("6f968246", "standard_uber_4lyr_mud_dm_hbb", "terrain_multilayer", "landscape blend (17 params)"),
    ("1ae17fd6", "standard_uber_4lyr_mud_dm_hbb_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("5a71e7e1", "standard_uber_4lyr_pxm", "terrain_multilayer", "landscape blend (17 params)"),
    ("10098c2c", "standard_uber_4lyr_pxm_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("7543cefc", "standard_uber_4lyr_uv3", "terrain_multilayer", "landscape blend (17 params)"),
    ("77d8ab27", "standard_2lyr", "terrain_multilayer", "vertex-blended multilayer: ground, walls, interiors (12 params)"),
    ("1251cae5", "standard_2lyr_pxm_ground", "terrain_multilayer", "vertex-blended multilayer: ground, walls, interiors (12 params)"),
    ("cd8ceb5e", "standard_2lyr_ground", "terrain_multilayer", "vertex-blended multilayer: ground, walls, interiors (12 params)"),
    ("4f0b809b", "standard_2lyr_pxm_decal_ground", "terrain_multilayer", "vertex-blended multilayer: ground, walls, interiors (12 params)"),
    ("b217b263", "standard_2lyr_pxm", "terrain_multilayer", "vertex-blended multilayer: ground, walls, interiors (12 params)"),
    // vegetation and foliage
    ("255417c3", "trees_standard_wind", "cutout", "vegetation foliage with wind sway (compact 3-target G-buffer)"),
    ("3b403319", "trees_standard", "cutout", "vegetation foliage"),
    ("f027c753", "trees_standard_vehicle_clip_wind", "cutout", "vegetation foliage with vehicle clipping and wind"),
    ("99578c79", "trees_standard_underwater", "cutout", "underwater aquatic foliage"),
    ("7776f39c", "trees_camera_facing_wind", "cutout", "camera-facing foliage cards with wind"),
    ("eaa102e6", "trees_standard_frag", "cutout", "breakable / fragment foliage"),
    ("40be6a4d", "trunk_wind", "opaque", "tree trunk / bark with wind sway"),
    ("ffd43c48", "grass_batch_underwater", "cutout", "underwater batched grass / kelp"),
    // peds, eyes, skin, clothing and animals
    ("e05f1a42", "distance_map", "decal", "road signs"),
    ("89a1cf72", "ped_standard_eye", "opaque", "ped eyes (cornea Snell refraction 1/1.33, iris parallax, sclera bloodshot, PBR model 21)"),
    ("801d25b1", "ped_standard_eye_emissive", "emissive", "ped eyes (emissive, PBR model 21)"),
    ("1280e07f", "ped_standard_eye_retroreflect", "opaque", "ped / animal eyes (retroreflective tapetum, PBR model 22)"),
    ("0b220a0d", "ped_standard_eye_cap_decal", "decal", "ped eye tear-meniscus straight-alpha wet overlay"),
    ("f74149b5", "ped_standard_eye_cap", "alpha", "ped eye tear-meniscus straight-alpha wet overlay"),
    ("379efcef", "ped_standard_head", "opaque", "ped head / skin (materialctexture Overlay contrast, 3-channel dynamic wrinkle arrays, 0814a7fc bloodflow, PBR model 29)"),
    ("3f0e68ce", "ped_standard_lod_head", "opaque", "ped head / skin, low LOD (PBR model 29)"),
    ("210fbc6a", "ped_standard_skin", "opaque", "ped body skin (PBR model 29)"),
    ("8d69edab", "ped_standard_lod_skin", "opaque", "ped body skin, low LOD (PBR model 29)"),
    ("295b85a9", "ped_standard_animal", "opaque", "animal body / coat / bird feather surface (animalsheencolor/animalsheenblend + anisotex, PBR model 19)"),
    ("d5ed50f4", "ped_standard_muv", "opaque", "ped clothing multi-UV layered fabric"),
    ("ea8d09d0", "ped_standard_lod_muv", "opaque", "ped clothing multi-UV layered fabric, low LOD"),
    ("39ddb9ca", "ped_standard_muv_secmo", "opaque", "ped clothing multi-UV layered fabric with secondary motion"),
    ("c78a3e26", "ped_standard_muv_cutout", "cutout", "ped clothing multi-UV layered fabric with alpha cutout"),
    ("7574b09b", "ped_standard", "opaque", "ped single-layer surface"),
    ("76c45dd8", "ped_standard_lod", "opaque", "ped single-layer surface, low LOD"),
    ("5ab0b830", "ped_standard_skin_tattoo_bake", "opaque", "ped skin tattoo bake surface (PBR model 29)"),
    ("84af5c61", "ped_standard_secmo", "opaque", "ped single-layer surface with secondary motion"),
    ("73055d06", "ped_standard_muv_blendshape", "opaque", "ped clothing multi-UV layered fabric with blendshapes"),
    ("94aec266", "ped_standard_blendshape", "opaque", "ped single-layer surface with blendshapes"),
    ("1c43a65b", "ped_standard_muv_alpha", "alpha", "ped clothing multi-UV layered fabric, forward alpha"),
    ("ff74d1ad", "ped_standard_lod_muv_alpha", "alpha", "ped clothing multi-UV layered fabric, low LOD forward alpha"),
    ("9880a0c9", "ped_standard_muv_alpha_blendshape", "alpha", "ped clothing multi-UV forward alpha with blendshapes"),
    ("10cdeb80", "ped_standard_muv_alpha_secmo", "alpha", "ped clothing multi-UV forward alpha with secondary motion"),
    ("1f747353", "ped_standard_alpha", "alpha", "ped forward-alpha surface"),
    ("8a22ea05", "ped_standard_lod_alpha", "alpha", "ped forward-alpha surface, low LOD"),
    ("9c0a0d55", "ped_standard_alpha_secmo", "alpha", "ped forward-alpha surface with secondary motion"),
    ("6bbcfeda", "ped_standard_lod_muv_cutout", "cutout", "ped clothing multi-UV cutout, low LOD"),
    ("6f3c7994", "ped_standard_muv_cutout_secmo", "cutout", "ped clothing multi-UV cutout with secondary motion"),
    ("1df84fef", "ped_standard_muv_blendshape_cutout", "cutout", "ped clothing multi-UV cutout with blendshapes"),
    ("a9dfb1e7", "ped_standard_cutout", "cutout", "ped alpha-cutout surface"),
    ("81153bcc", "ped_standard_cutout_secmo", "cutout", "ped alpha-cutout surface with secondary motion"),
    ("428b44d6", "ped_standard_lod_cutout", "cutout", "ped alpha-cutout surface, low LOD"),
    ("338ef857", "standard_hair_accessory", "opaque", "hair accessory / clip / ribbon surface"),
    // weapons
    ("e68a4a98", "weapon", "opaque", "weapon layered-material surface (gunmetal stand-in)"),
    ("07fbe618", "weapon_standard", "opaque", "weapon single-layer PBR surface"),
    ("04fc9230", "weapon_standard_anisotropy", "opaque", "weapon anisotropic brushed metal (PBR model 2)"),
    ("4ae2829f", "weapon_standard_dirt", "opaque", "weapon surface with dirt layer"),
    ("348b6795", "weapon_muv_alpha", "glass", "weapon optic / sight / flashlight lens glass (multi-UV alpha)"),
    // world LOD wetness & batched props
    ("d76ad078", "terrain_lod_grass_wetness", "opaque", "terrain LOD surface with grass noise and wetness"),
    ("31873a26", "terrain_lod_2lyr_grass_wetness", "opaque", "two-layer terrain LOD surface with grass noise and wetness"),
    ("5e1dcc16", "structure_lod_wetness", "opaque", "building / structure LOD surface with tint-split materialB mask (381999f3) and wetness"),
    ("32036843", "prop_batch_lod", "opaque", "batched prop LOD"),
    ("6585e65d", "prop_batch_slod", "opaque", "batched prop super-LOD"),
    ("f3d0a43a", "prop_batch_slod_regiontint", "opaque", "batched prop super-LOD with region tint"),
    ("edbfe4dd", "prop_batch_slod_regiontint_cpv", "opaque", "batched prop super-LOD with region tint and vertex colour"),
    ("20852c79", "standard_lod", "opaque", "standard low-LOD surface"),
    ("05a0ce40", "standard_lod_ground", "opaque", "standard low-LOD ground surface"),
    // additional multilayer, interior, roadsign, fabric & anisotropy variants
    ("60ca0367", "standard_3lyr", "terrain_multilayer", "three-layer vertex-blended surface"),
    ("14851398", "standard_3lyr_ground", "terrain_multilayer", "three-layer ground surface"),
    ("ffaf9417", "standard_3lyr_pxm", "terrain_multilayer", "three-layer parallax surface"),
    ("7c2e18f4", "standard_3lyr_pxm_ground", "terrain_multilayer", "three-layer parallax ground surface"),
    ("81bcc254", "standard_3lyr_secmo", "terrain_multilayer", "three-layer surface with secondary motion"),
    ("2b9517c6", "prop_batch_3lyr", "terrain_multilayer", "batched three-layer prop surface"),
    ("bd5aae59", "standard_4lyr", "terrain_multilayer", "four-layer vertex-blended surface"),
    ("4c8a2879", "standard_4lyr_ground", "terrain_multilayer", "four-layer ground surface"),
    ("7628e141", "standard_4lyr_pxm", "terrain_multilayer", "four-layer parallax surface"),
    ("c197e6a3", "standard_4lyr_pxm_ground", "terrain_multilayer", "four-layer parallax ground surface"),
    ("89c8fe07", "prop_2lyr_batch", "terrain_multilayer", "batched two-layer prop surface"),
    ("f4e49239", "prop_batch_standard_2lyr_pxm", "terrain_multilayer", "batched two-layer parallax prop surface"),
    ("002da175", "standard_2lyr_secmo", "terrain_multilayer", "two-layer surface with secondary motion"),
    ("0736a81c", "standard_2lyr_doublesided", "terrain_multilayer", "two-layer double-sided surface"),
    ("dcef5c09", "standard_2lyr_doublesided_secmo", "terrain_multilayer", "two-layer double-sided surface with secondary motion"),
    ("6d8b28b2", "standard_2lyr_curved_interior", "opaque", "curved building parallax interior-mapping cubemap window"),
    ("7f04a63a", "standard_2lyr_roadsign", "opaque", "two-layer road sign surface"),
    ("b9c159da", "prop_batch_2lyr_roadsign", "opaque", "batched two-layer road sign surface"),
    ("9a787b8e", "standard_2lyr_fabric_anisotropy", "opaque", "two-layer anisotropic woven fabric (PBR model 18)"),
    ("e467ac43", "standard_2lyr_fabric_secmo", "opaque", "two-layer fabric with secondary motion (PBR model 7)"),
    ("0c4e8082", "standard_2lyr_fabric_pxm", "opaque", "two-layer parallax fabric (PBR model 7)"),
    ("bb92642a", "standard_2lyr_anisotropy", "opaque", "two-layer anisotropic metal / weave (PBR model 2)"),
    ("99044c22", "standard_fabric_dirt", "opaque", "woven fabric / cloth with dirt layer (PBR model 7)"),
    ("663c4bb9", "standard_fabric_anisotropy_dirt_secmo", "opaque", "anisotropic woven fabric with dirt and secondary motion (PBR model 18)"),
    ("b11b3809", "standard_fabric_pxm_dirt", "opaque", "parallax woven fabric with dirt layer (PBR model 7)"),
    ("8883d020", "standard_fabric_pxm", "opaque", "parallax woven fabric (PBR model 7)"),
    ("b3d24834", "prop_batch_standard_fabric_dirt", "opaque", "batched prop fabric with dirt layer (PBR model 7)"),
    ("cb34f454", "prop_batch_standard_fabric", "opaque", "batched prop fabric (PBR model 7)"),
    ("0ab44d8e", "standard_retroreflection_dirt", "opaque", "retro-reflective surface with dirt layer (PBR model 9)"),
    ("cae0749f", "prop_batch_retroreflection_dirt", "opaque", "batched prop retro-reflective surface with dirt (PBR model 9)"),
    ("05443648", "standard_anisotropy_dirt_plus_normal", "opaque", "anisotropic surface with dirt and detail normal (PBR model 2)"),
    ("4fd1f714", "standard_fur", "opaque", "surface paired with fur shell / groom"),
    ("9b45dc3d", "standard_fur_ground", "opaque", "ground surface paired with fur / moss shell"),
    ("6a00337c", "standard_with_fur", "opaque", "prop / surface with fur attachment"),
    ("f28992e6", "standard_haze", "opaque", "atmospheric haze / heat-shimmer surface"),
    // decals (ground, architectural, text, normal-only, retro-reflective, iridescent)
    ("70746df0", "standard_pxm_decal_ground", "decal", "parallax ground decal"),
    ("d41ddcc3", "standard_decal_blend", "decal", "blended surface decal"),
    ("ec8e6107", "standard_decal_blend_ground", "decal", "blended ground decal"),
    ("e0b4c573", "standard_decal", "decal", "surface decal"),
    ("a36cf645", "terrain_decal_ground", "decal", "terrain ground decal"),
    ("42c64b5e", "standard_2lyr_decal_blend_ground", "decal", "two-layer blended ground decal"),
    ("b637d50d", "standard_2lyr_decal_ground", "decal", "two-layer ground decal"),
    ("5ee453cc", "standard_decal_ground", "decal", "ground decal"),
    ("ea9cce3a", "standard_pxm_decal", "decal", "parallax surface decal"),
    ("0ca0d9a0", "standard_decal_hbb_ground", "decal", "height-blended ground decal"),
    ("9eedd8db", "standard_decal_blend_text", "decal", "blended text / signage decal"),
    ("037206ee", "standard_decal_hbb", "decal", "height-blended surface decal"),
    ("274d56ce", "standard_2lyr_decal", "decal", "two-layer surface decal"),
    ("4431c5c3", "standard_2lyr_decal_blend", "decal", "two-layer blended surface decal"),
    ("6a36eb0a", "terrain_decal", "decal", "terrain decal"),
    ("617b869f", "standard_2lyr_decal_hbb_ground", "decal", "two-layer height-blended ground decal"),
    ("c8fd534c", "prop_batch_decal_blend", "decal", "batched prop blended decal"),
    ("772a456a", "standard_2lyr_terrain_decal_ground", "decal", "two-layer terrain ground decal"),
    ("acc43036", "standard_decal_normal_only_ground", "decal", "normal-only ground decal"),
    ("cb0ad158", "standard_decal_blend_secmo", "decal", "blended decal with secondary motion"),
    ("3a6b37e3", "standard_2lyr_pxm_decal", "decal", "two-layer parallax decal"),
    ("de6b843d", "standard_2lyr_pxm_decal_hbb_ground", "decal", "two-layer parallax height-blended ground decal"),
    ("2b086876", "standard_dirt_decal", "decal", "dirt overlay decal"),
    ("b63ae058", "prop_batch_decal", "decal", "batched prop decal"),
    ("5e927617", "standard_decal_normal_only", "decal", "normal-only surface decal"),
    ("49494ae0", "trunk_nodpm_decal_blend_wind", "decal", "tree trunk wind-swayed blend decal"),
    ("cb3ea093", "standard_2lyr_decal_hbb", "decal", "two-layer height-blended decal"),
    ("6161fc0c", "prop_batch_decal_blend_text", "decal", "batched prop text / signage decal"),
    ("f99979e3", "standard_decal_secmo", "decal", "surface decal with secondary motion"),
    ("f151917d", "prop_batch_dirt_decal", "decal", "batched prop dirt decal"),
    ("f21cbe87", "standard_decal_grass", "decal", "grass surface decal"),
    ("990e2a3c", "prop_batch_standard_2lyr_decal", "decal", "batched two-layer prop decal"),
    ("1d2b3396", "standard_2lyr_pxm_decal_hbb", "decal", "two-layer parallax height-blended decal"),
    ("8d44f1d6", "prop_batch_decal_um_wind", "decal", "batched prop wind-swayed decal"),
    ("21609928", "trunk_nodpm_decal_blend", "decal", "tree trunk blend decal"),
    ("0eda3a8b", "standard_decal_heightmap", "decal", "heightmap surface decal"),
    ("caae2e10", "standard_2lyr_retroreflection_decal_hbb", "decal", "two-layer height-blended retro-reflective decal (PBR model 9)"),
    ("9369cdd3", "standard_2lyr_terrain_decal", "decal", "two-layer terrain decal"),
    ("1178ffaf", "prop_batch_decal_blend_um_wind", "decal", "batched prop wind-swayed blend decal"),
    ("3a7abcb9", "standard_decal_hbb_secmo", "decal", "height-blended decal with secondary motion"),
    ("3e933acd", "standard_2lyr_decal_blend_text", "decal", "two-layer blended text / signage decal"),
    ("d575813a", "standard_decal_tnt", "decal", "tinted surface decal"),
    ("d3bafa31", "prop_batch_decal_hbb", "decal", "batched prop height-blended decal"),
    ("93cc4270", "standard_iridescence_decal", "decal", "iridescent thin-film surface decal (PBR model 3)"),
    ("90f8f85e", "grass_batch_decal", "decal", "batched grass decal"),
    ("6002c3e1", "trunk_decal_blend_vehicle_clip_wind", "decal", "tree trunk vehicle-clipped wind blend decal"),
    // cutouts & grass / vegetation
    ("c18881f1", "standard_dirt_cutout", "cutout", "alpha-cutout surface with dirt layer"),
    ("f83635fb", "standard_doublesided_cutout", "cutout", "double-sided alpha-cutout surface"),
    ("05e643cb", "standard_dirt_cutout_secmo", "cutout", "alpha-cutout surface with dirt and secondary motion"),
    ("aedb0716", "prop_batch_dirt_cutout", "cutout", "batched prop alpha-cutout with dirt"),
    ("f489e365", "standard_dirt_cutout_ground", "cutout", "ground alpha-cutout surface with dirt"),
    ("5d3b9bfa", "standard_cutout_hbb", "cutout", "height-blended alpha-cutout surface"),
    ("b7349a95", "standard_2lyr_cutout_hbb", "cutout", "two-layer height-blended alpha-cutout"),
    ("33970045", "standard_doublesided_cutout_secmo", "cutout", "double-sided alpha-cutout with secondary motion"),
    ("4ce53879", "standard_2lyr_cutout_hbb_ground", "cutout", "two-layer height-blended ground cutout"),
    ("cbe2712d", "standard_cutout_hbb_ground", "cutout", "height-blended ground cutout"),
    ("6f58e927", "standard_2lyr_cutout_hbb_secmo", "cutout", "two-layer height-blended cutout with secondary motion"),
    ("359d791e", "standard_cutout_hbb_secmo", "cutout", "height-blended cutout with secondary motion"),
    ("0f5e3253", "prop_batch_2lyr_cutout_hbb", "cutout", "batched two-layer height-blended cutout"),
    ("46dd8cc9", "prop_batch_cutout_hbb", "cutout", "batched height-blended cutout"),
    ("3b0cbedb", "grass_batch_wind", "cutout", "batched grass with wind sway"),
    ("59901995", "grass_batch_lod_wind", "cutout", "batched grass LOD with wind sway"),
    ("10d73576", "grass_batch", "cutout", "batched grass"),
    ("6a4f2291", "grass_batch_floating_veg_no_bump", "cutout", "floating aquatic vegetation without normal map"),
    ("0a42ec47", "grass_batch_lod", "cutout", "batched grass LOD"),
    ("4fc70b35", "grass_batch_floating_veg", "cutout", "floating aquatic vegetation"),
    ("3917f504", "grass_batch_floating_veg_wind", "cutout", "floating aquatic vegetation with wind sway"),
    ("2719c90f", "grass_batch_camera_facing_wind", "cutout", "camera-facing grass cards with wind sway"),
    ("ca5f58de", "grass_batch_floating_veg_lod", "cutout", "floating aquatic vegetation LOD"),
    ("747e6037", "grass_batch_camera_facing", "cutout", "camera-facing grass cards"),
    // additional forward-alpha variants
    ("18ac9863", "standard_dirt_alpha", "alpha", "forward-alpha surface with dirt layer"),
    ("710b2e3f", "prop_batch_standard_alpha", "alpha", "batched prop forward-alpha surface"),
    ("edd4e64d", "standard_dirt_alpha_secmo", "alpha", "forward-alpha surface with dirt and secondary motion"),
    ("abf8eaf3", "prop_batch_alpha_wind", "alpha", "batched prop forward-alpha surface with wind sway"),
    ("1785ee30", "standard_particle_alpha", "alpha", "forward-alpha particle surface"),
    ("93369a7f", "standard_alpha_wind_inst", "alpha", "instanced forward-alpha surface with wind sway"),
    ("038e4490", "standard_alpha_with_fur", "alpha", "forward-alpha surface paired with fur shell/groom"),
    ("3d461adc", "standard_dirt_alpha_no_spec", "alpha", "forward-alpha surface with dirt, diffuse-only"),
    ("24593a70", "standard_fluorescence_alpha", "alpha", "forward-alpha fluorescent surface"),
];

/// What each known texture parameter slot holds. Roles marked "likely" come
/// from formats and channel statistics, not from names.
pub const SLOTS: &[(&str, &str)] = &[
    ("c8e8c282", "base_color (sRGB)"),
    // not a shader parameter: the export puts the map in under its record key
    ("7afafb01", crate::skinspec::FACE_MAP_ROLE),
    ("1e77bf4c", "normal (BC1, XY in RG, DirectX green)"),
    ("84c69350", "normal (BC5, DirectX green)"),
    ("58b6e707", "normal (BC5, DirectX green)"),
    ("4d56d7fe", "normal atlas (vehicle, BC1)"),
    ("2bb2ede8", "packed layer-0 material data (lyr0materialatex, linear: vehicle metal/rough blend + B occlusion; world 2-layer R metallic, G roughness)"),
    ("739e3d0d", "packed material data, linear (meaning depends on the shader; channel order unverified for most)"),
    ("c6f46e79", "packed material data (speculartex, linear: R metallic, G linear roughness on standard*/ped_standard*; shader-specific on skin/MUV/eye/weapon/foliage)"),
    ("0df47048", "secondary colour / detail albedo (sRGB)"),
    ("7485dafb", "colour with opacity in alpha (sRGB)"),
    ("f151c063", "vehicle decal layer (RGBA)"),
    ("d37026cb", "vehicle dirt mask"),
    ("640111c6", "vehicle dirt mask"),
    ("b9f4bdac", "vehicle grime"),
    ("84d22f74", "vehicle scratches"),
    ("fb03ae36", "vehicle mask pack (green-dominant)"),
    ("19df25d7", "vehicle material palette (128x256 RGBA8 colour bands, one texture shared by the two-layer vehicle shaders; how it is indexed is not decoded, so it is never a base colour)"),
    ("8e0d63ee", "emissive map (emissivetex: the lit parts of a lamp or panel)"),
    ("e5b043d3", "animated emissive map (emissiveanimatedtexture: 2D UV-rotated via aee83fa0 and multiplied with emissivetex in standard_emissive_animated*)"),
    ("6f5ab90c", "animated emissive UV-distortion map (emissivedistortiontexture, linear RG remapped [-1, 1] * scale offsetting emissivetex UV in standard_emissive_animated_distortion)"),
    ("5737dcca", "third animated emissive layer (RGBA, blended with emissivetex via b62a61fc modes 0=replace/1=darken/2=multiply/3=screen/4=overlay in standard_emissive_animated_3lyr)"),
    ("815bad47", "vehicle glass micro-scratch & dust haze map (R coarse scratches, G uniform dust/haze, B fine hairline scratches)"),
    ("2c8d7182", "tint palette (embedded in the model: rows of RGBA8 colours, picked per instance by the placement tint row)"),
    ("dc7cd7b2", "clearcoat map (clearcoattex, RGBA: clearcoat normal / roughness / mask)"),
    ("4a9601ba", "thin-film iridescence thickness map (iridescencetex, linear R channel: thickness = thinfilmmaxthickness * R^thinfilmthicknessexponent)"),
    ("7e180823", "diffraction grating direction map (diffractiontex, linear RG tangent direction)"),
    ("25598509", "anisotropy direction / strength map (anisotex)"),
    ("d9511328", "retro-reflection intensity mask (retroreflectiontex, linear R: non-zero switches GBuffer0.A to PBR model 9)"),
    ("decba2cd", "retro-reflection intensity mask (retroreflectiontexture, linear R)"),
    ("17d3b5c2", "building parallax interior room cubemap (interiordiffusemap, TextureCube with (-0.99,-0.99,-1.0) mip 0 corner sentinel: 0.4335->0, 0.20898->-1, 0.03->-2, <0.01->-3)"),
    ("6994ef3f", "building parallax interior mid-plane 2x2 quadrant RGBA atlas (interiorlayerdiffusemap, curtains / blinds / furniture with per-room H-flip & +0.5 quadrant offset)"),
    ("633aef4d", "building parallax interior lit-room mask cubemap (interiordiffusemaskmap, TextureCube emissive room mask)"),
    ("12f4ebeb", "ped head material-C map (materialctexture, RGB: R/G SSS-cavity weight, B Photoshop Overlay micro-cavity contrast)"),
    ("0814a7fc", "ped head 3-channel wrinkle stretch/compression bloodflow mask (RGB paired with the 3 active facial wrinkle channels)"),
    ("150ee289", "glass refraction normal map (refractionbumptexture, linear RG)"),
    ("2f4646cf", "legacy extinction LUT slot (extinctionlut; unused in retail vehicle/blur glass PS, superseded by analytical Beer-Lambert constants)"),
    ("1ab4ab97", "cracked vehicle glass diffuse/opacity swap map (replaces diffusetex when window damage bit is set)"),
    ("49b14848", "cracked vehicle glass normal swap map (replaces bumptex RG when window damage bit is set)"),
    ("1ec9b02b", "cracked vehicle glass specular/roughness swap map (replaces speculartex RGA when window damage bit is set)"),
    ("eb05325e", "cracked vehicle glass refraction normal swap map (replaces refractionbumptexture RG when window damage bit is set)"),
    ("d9005af0", "water surface oil-slick thin-film iridescence map (surfacedetailiridescence)"),
    ("8fc59620", "water surface flow map (flowtexture)"),
    ("eea16b15", "water height map (waterheighttexture)"),
    ("e0548ad3", "water surface map (watersurfacemaptexture)"),
    ("ffb38cd5", "secondary packed material data (materialbtexture, linear; B channel drives tint mask / tint-split weight via 381999f3 in LOD wetness shaders)"),
];

/// Slots whose meaning depends on the shader: (shader hash, param hash, role).
/// These are read from the shader programs, so they replace the generic role.
pub const SHADER_SLOTS: &[(&str, &str, &str)] = &[
    // weapon pixel program: R times a block strength is a wear amount (lerps the
    // colour toward a wear ramp, scales metalness by 1 - wear, moves roughness
    // toward a block value); G modulates gloss. Metalness comes from another map.
    ("e68a4a98", "739e3d0d", "wear overlay amount (R) and gloss modulation (G), linear; not a metal mask"),
    // weapon pixel program (0xFD0 abrasion tail): speculartex.B compared against
    // abrasionthreshold +/- abrasionthresholdrange drives metallic/roughness/albedo/height abrasion wear.
    ("e68a4a98", "c6f46e79", "weapon spec map (speculartex), linear: B is the abrasion wear mask (smoothstepped against abrasionthreshold +/- abrasionthresholdrange)"),
    // ped eye (`ped_standard_eye`, `PS_DeferredPedTexturedNC`):
    ("89a1cf72", "c8e8c282", "eye base colour (diffusetex, sRGB RGB) and cornea dome height / iris mask (A: iris blend = saturate(2*A), Snell refraction activates at A > 0.05)"),
    ("89a1cf72", "c6f46e79", "eye spec map (speculartex, linear): only G (roughness) is sampled; R/B/A are unread"),
    ("89a1cf72", "739e3d0d", "eye detail/sclera map (speculartex2, linear): R * eyewetness micro-detail mask, G * 16 detail region index, B sclera bloodshot/vein mask (lerps scleracolorvalue -> 0701602c)"),
    // ped eye tear-meniscus decal (`ped_standard_eye_cap_decal`, `PS_DeferredPedDecalTextured`):
    ("0b220a0d", "c8e8c282", "tear-meniscus overlay colour (sRGB RGB) and straight-alpha blend opacity (A)"),
    ("0b220a0d", "c6f46e79", "tear-meniscus spec map (speculartex, linear): R metalness, G wetness roughness, B porosity/cavity"),
    // ped head (`ped_standard_head`, `ped_standard_lod_head`, `PS_DeferredPedTexturedNC`):
    ("379efcef", "12f4ebeb", "head material-C map (materialctexture): B is Photoshop Overlay micro-cavity contrast on diffusetex (0.5 = identity), R * lerp(1, G, s) modulates SSS/cavity"),
    ("379efcef", "0814a7fc", "head 3-channel dynamic wrinkle stretch/compression bloodflow mask (RGB paired with the 3 active wrinkle normal slices)"),
    ("379efcef", "c6f46e79", "skin spec map (speculartex) from the wardrobe material asset, linear, read from the skin pixel program: R translucency mask (sat(R - constant) goes to a G-buffer target of its own; non-zero only on thin parts such as fingers), G roughness (stored as 1 - roughness after overlays, detail and specular anti-aliasing), B occlusion (lerp(1, B, strength), 6 bits in the G-buffer)"),
    ("379efcef", "739e3d0d", "skin detail map (speculartex2) from the wardrobe material asset, linear: R detail strength mask, G skin region (high nibble, 0-15) that picks the detail-normal / detail-control atlas layer through a per-draw table"),
    ("3f0e68ce", "c6f46e79", "skin spec map (speculartex) from the wardrobe material asset, linear, read from the skin pixel program: R translucency mask (sat(R - constant) goes to a G-buffer target of its own; non-zero only on thin parts such as fingers), G roughness (stored as 1 - roughness after overlays, detail and specular anti-aliasing), B occlusion (lerp(1, B, strength), 6 bits in the G-buffer)"),
    ("3f0e68ce", "739e3d0d", "skin detail map (speculartex2) from the wardrobe material asset, linear: R detail strength mask, G skin region (high nibble, 0-15) that picks the detail-normal / detail-control atlas layer through a per-draw table"),
    // ped skin (`ped_standard_skin`, `ped_standard_lod_skin`): the two spec
    // maps of the wardrobe material asset (see `skinspec`), channels as the
    // skin pixel program (`PS_DeferredPedTexturedNC`) reads them.
    ("210fbc6a", "c6f46e79", "skin spec map (speculartex) from the wardrobe material asset, linear, read from the skin pixel program: R translucency mask (sat(R - constant) goes to a G-buffer target of its own; non-zero only on thin parts such as fingers), G roughness (stored as 1 - roughness after overlays, detail and specular anti-aliasing), B occlusion (lerp(1, B, strength), 6 bits in the G-buffer)"),
    ("210fbc6a", "739e3d0d", "skin detail map (speculartex2) from the wardrobe material asset, linear: R detail strength mask, G skin region (high nibble, 0-15) that picks the detail-normal / detail-control atlas layer through a per-draw table"),
    ("8d69edab", "c6f46e79", "skin spec map (speculartex) from the wardrobe material asset, linear, read from the skin pixel program: R translucency mask (sat(R - constant) goes to a G-buffer target of its own; non-zero only on thin parts such as fingers), G roughness (stored as 1 - roughness after overlays, detail and specular anti-aliasing), B occlusion (lerp(1, B, strength), 6 bits in the G-buffer)"),
    ("8d69edab", "739e3d0d", "skin detail map (speculartex2) from the wardrobe material asset, linear: R detail strength mask, G skin region (high nibble, 0-15) that picks the detail-normal / detail-control atlas layer through a per-draw table"),
    // vehicle license plate (`standard_vehicle_2lyr_licenseplate`, `PS_TexturedDeferred`):
    ("0b11a70e", "d9511328", "license plate retro-reflection mask (retroreflectiontex, linear R): non-zero overrides GBuffer0.A shading model to 9 (RETROREFLECTION) and writes R to GBuffer2.A"),
    // world LOD wetness (`structure_lod_wetness`, `PS_TexturedDeferred_062b2704`):
    ("5e1dcc16", "ffb38cd5", "structure LOD material-B map (materialbtexture, linear RGB): B * 381999f3 (tintmaskweight) blends vertex/palette tint (1 - B*w) and splits into sRGB-to-linear tintsplitcolor when enabletintsplit is active"),
    ("d76ad078", "ffb38cd5", "terrain LOD material-B map (materialbtexture, linear RGB): grass / wetness modulation masks"),
    // foliage wind (`trees_standard_wind`, `PS_PropFoliageDeferred_ColorPass` & `PS_PropFoliageDeferredTo_GBuffer`):
    ("255417c3", "c6f46e79", "foliage spec map (speculartex, linear): R = 1 - translucency/AO, G = roughness, A = region-tint mask (view-angle cutout discards when alpha < min(alphamin, alphaoffset + (1 - |Ng.V|^alphapower)))"),
    // vehicle glass (`standard_vehicle_glass`, `fa9cc069`):
    ("fa9cc069", "f151c063", "windshield wiper-arc dirt/mud/splatter map (R heavy mud cleared inside wiper sweep fans, G residual wiper-blade streak arcs, B outer wiper-arc mud/water ridge)"),
];

/// Texture parameter slot (`c6f46e79` `speculartex`, or `2bb2ede8`
/// `lyr0materialatex` on non-vehicle two-layer shaders) carrying verified
/// `R = metallic, G = linear roughness` (`dmask:0x3`) for automatic glTF 2.0
/// `metallicRoughnessTexture` repacking (`R = 255, G = roughness, B = metallic`).
///
/// Excludes shaders whose `speculartex` / `lyr0materialatex` has a different
/// channel layout (skin/head SSS+roughness+AO, eye/eye-cap, MUV clothing
/// wear/curvature/abrasion, layered weapon wear, vehicle body/parts/glass,
/// foliage translucency, water, 3/4-layer terrain, LOD wetness, or unknown
/// shaders).
pub fn rg_pbr_spec_slot(shader_hash: &str) -> Option<&'static str> {
    if crate::skinspec::is_skin_shader(shader_hash)
        || crate::skinspec::is_eye_or_cap_shader(shader_hash)
        || crate::fabric::is_muv_shader(shader_hash)
    {
        return None;
    }
    let fam_name = FAMILIES.iter().find(|f| f.0 == shader_hash).map(|f| f.1);
    let owned_name;
    let sname: &str = match fam_name {
        Some(n) => n,
        None => {
            owned_name = crate::names::shader(shader_hash)?;
            owned_name.as_str()
        }
    };
    if sname.contains("vehicle")
        || sname.contains("windshield")
        || sname.contains("_muv")
        || sname.contains("_skin")
        || sname.contains("_head")
        || sname.contains("_eye")
        || sname.contains("_garment_")
        || sname.contains("face_mask")
        || sname.contains("water")
        || sname.contains("liquid")
        || sname.contains("blur_transmission")
        || sname.contains("looking_glass")
        || sname.contains("particle")
        || sname.contains("haze")
        || sname.contains("_3lyr")
        || sname.contains("_4lyr")
        || sname.contains("uber_4lyr")
        || sname.contains("terrain_lod")
        || sname.contains("structure_lod")
        || sname.contains("_slod")
        || sname.starts_with("trees_")
        || sname.starts_with("grass_")
        || sname.starts_with("trunk_")
        || sname == "weapon"
        || sname.starts_with("weapon_muv")
        || sname.starts_with("weapon_garment")
        || sname.starts_with("weapon_slod")
    {
        return None;
    }
    if sname.starts_with("standard_2lyr")
        || sname.starts_with("prop_2lyr")
        || sname.starts_with("prop_batch_2lyr")
        || sname.starts_with("prop_batch_standard_2lyr")
    {
        return Some("2bb2ede8");
    }
    if sname == "standard"
        || sname.starts_with("standard_")
        || sname == "ped_standard"
        || sname.starts_with("ped_standard_")
        || sname.starts_with("prop_batch")
        || sname.starts_with("weapon_standard")
        || sname.starts_with("terrain_decal")
    {
        return Some("c6f46e79");
    }
    None
}

/// Slot role for a slot as one shader uses it, else the generic role.
pub fn slot_role_in(shader_hash: &str, param_hash: &str) -> Option<&'static str> {
    if let Some(s) = SHADER_SLOTS.iter().find(|s| s.0 == shader_hash && s.1 == param_hash) {
        return Some(s.2);
    }
    if param_hash == "739e3d0d" {
        let is_pxm = FAMILIES.iter().find(|f| f.0 == shader_hash).is_some_and(|f| f.1.contains("_pxm"))
            || crate::names::shader(shader_hash).is_some_and(|n| n.contains("_pxm"));
        if is_pxm {
            return Some(
                "parallax occlusion height & material map (speculartex2, linear, read from standard_pxm*): B = POM raymarch height channel (distance-adaptive 3..18 m fade with IGN jitter + linear intersection refinement), A = tint mask / inverse translucency",
            );
        }
    }
    if is_clothing_shader(shader_hash) {
        match param_hash {
            "c6f46e79" => {
                return Some(
                    "clothing spec map (speculartex), linear, read from ped_standard_muv: R colour-set B variation mask (albedovariationblendamount), G curvature Overlay map (curvaturemultiplier / curvatureblendmidtone / curvatureblendamount), B abrasion Linear Light map (abrasionmapblendmidtone / abrasionmapblendamount)",
                );
            }
            "739e3d0d" => {
                return Some(
                    "clothing secondary spec map (speculartex2), linear, read from ped_standard_muv: carries dirt / roughness / sheen / micro-normal masks (not albedo)",
                );
            }
            _ => {}
        }
    }
    if rg_pbr_spec_slot(shader_hash) == Some(param_hash) {
        return match param_hash {
            "c6f46e79" => Some("PBR material map (speculartex, linear): R = metallic, G = linear roughness (B/A unused; BC5 Z ignored)"),
            "2bb2ede8" => Some("layer-0 PBR material map (lyr0materialatex, linear): R = metallic, G = linear roughness (B unused)"),
            _ => slot_role(param_hash),
        };
    }
    slot_role(param_hash)
}

pub fn slot_role(param_hash: &str) -> Option<&'static str> {
    SLOTS.iter().find(|s| s.0 == param_hash).map(|s| s.1).or_else(|| u32::from_str_radix(param_hash, 16).ok().and_then(crate::headskin::extra_role))
}

/// Classify a shader. `flags` = the 8 record bytes at +0x38.
pub fn classify(name_hash: &str, flags: &[u8]) -> Value {
    let b1 = flags.get(1).copied().unwrap_or(0);
    let b4 = flags.get(4).copied().unwrap_or(0);
    let bucket = match b4 {
        x if x & 0x40 != 0 => "water",
        x if x & 0x04 != 0 => "decal",
        x if x & 0x02 != 0 => "alpha",
        x if x & 0x08 != 0 => "cutout",
        x if x & 0x01 != 0 => "opaque",
        _ => "unknown",
    };
    let fam = FAMILIES.iter().find(|f| f.0 == name_hash);
    // Emissive has no bucket bit: vehicle shaders outside the table are
    // emissive by their recovered name (`standard_vehicle_emissive…`). Map
    // shaders named `…emissive…` keep their bucket class here (the glTF
    // export lights them by name).
    let name = crate::names::shader(name_hash);
    let named_emissive = fam.is_none() && name.as_deref().is_some_and(|n| n.starts_with("standard_vehicle") && n.contains("emissive"));
    let class = fam.map(|f| f.2).unwrap_or(if named_emissive { "emissive" } else { bucket });
    // Parts whose colour is not in a texture (it comes from the vehicle
    // material palette, not decoded): a stand-in surface for converters.
    let stand_in = match (name_hash, name.as_deref()) {
        ("99ad6fc9" | "b994d670" | "42ac0460", _) => Some("rubber"),
        (_, Some(n)) if n.starts_with("standard_vehicle") && n.contains("tyre") => Some("rubber"),
        ("03b27476" | "4f1964cc", _) => Some("chrome"),
        // `weapon`: no colour map (two packed data maps and a normal map);
        // the colour comes from a material palette that is not decoded
        ("e68a4a98", _) => Some("gunmetal"),
        // wiper sweep mask: drawn by the game only into its rain mask
        ("bd71bdbf", _) => Some("hidden"),
        // vehicle_water_stencil: a lid over a boat's hull opening that the
        // game draws only into the stencil buffer, to keep water out
        ("fc34f08b", _) => Some("hidden"),
        _ => None,
    };
    // Known opaque families keep OPAQUE even when the bucket says alpha.
    let alpha_mode = match (class, bucket) {
        ("opaque" | "car_paint", "cutout") => "MASK",
        ("opaque" | "car_paint" | "terrain_multilayer", _) => "OPAQUE",
        ("glass" | "window" | "water" | "alpha" | "decal", _) => "BLEND",
        (_, "alpha" | "decal" | "water") => "BLEND",
        (_, "cutout") => "MASK",
        _ => "OPAQUE",
    };
    // Decal-bucket materials (road markings, grime, signage, terrain blend
    // layers) are coplanar with the surface below them. No per-material
    // priority is known in the shader record (bytes 2-3 are a u16, likely
    // the constant-buffer size), so the order comes from the class:
    // terrain blend layers first (0), then markings / grime / signage (1).
    // bias_m is a recommended offset along the normal (or an equivalent
    // depth bias) for converters.
    let decal = if bucket == "decal" {
        let order: u8 = if class == "terrain_multilayer" { 0 } else { 1 };
        json!({"bias_m": 0.004 + 0.002 * order as f64, "order": order, "order_source": "class: terrain blend layers 0, other decals 1 (no per-material priority found in the record)", "depth_write": alpha_mode == "OPAQUE" || alpha_mode == "MASK"})
    } else {
        Value::Null
    };
    let shader_name = fam.map(|f| f.1).or(name.as_deref());
    let shading_model = shader_name.and_then(pbr_shading_model).map(|(id, label)| json!({"id": id, "name": label}));
    json!({
        "class": class,
        "render_bucket": bucket,
        "decal": decal,
        "alpha_mode": alpha_mode,
        "instanced_or_batch_lod": b1 & 0x80 != 0,
        "family": fam.map(|f| f.3),
        "shader": shader_name.map(str::to_string),
        "shading_model": shading_model,
        "stand_in": stand_in,
        "source": if fam.is_some() { "known shader family + record flags" } else if named_emissive { "shader name (emissive) + record flags" } else { "record flags (+0x38 byte 4)" },
        "record_flags": flags.iter().map(|x| format!("{x:02x}")).collect::<String>(),
    })
}

/// Deferred PBR shading-model ID (`GBuffer0.A * 255 = 0..29`, extracted in
/// numerical order from `PS_MIRROR_PBR_MATERIAL_*` / `TL_PS_PBR_MATERIAL_*`)
/// for shaders that select a non-standard deferred BRDF.
pub fn pbr_shading_model(shader_name: &str) -> Option<(u8, &'static str)> {
    match shader_name {
        "ped_standard_eye" | "ped_standard_eye_emissive" => Some((21, "EYE")),
        "ped_standard_eye_retroreflect" => Some((22, "EYE_RETROREFLECTION")),
        "ped_standard_head" | "ped_standard_lod_head" | "ped_standard_skin" | "ped_standard_lod_skin" | "ped_standard_skin_tattoo_bake" => Some((29, "SKIN")),
        "standard_blur_transmission" => Some((28, "BLURTRANSMISSION")),
        "standard_clearcoat_glints" | "standard_clearcoat_glints_dirt" => Some((17, "CLEARCOAT_GLINTS")),
        "standard_clearcoat_diffraction" => Some((14, "CLEARCOAT_DIFFRACTION")),
        "ped_standard_sheen_iridescence" => Some((20, "SHEEN_IRIDESCENCE")),
        "ped_standard_animal" => Some((19, "SHEEN_ANISOTROPY_SSS")),
        "standard_vehicle_2lyr_licenseplate" => Some((9, "RETROREFLECTION")),
        "standard_vehicle_2lyr_emissive_brakedisc_inst" => None,
        n if n.contains("clearcoat") && n.contains("anisotropy") => Some((13, "CLEARCOAT_ANISOTROPY")),
        n if n.contains("clearcoat") && n.contains("iridescence") => Some((16, "CLEARCOAT_IRIDESCENCE")),
        n if n.contains("clearcoat") => Some((1, "CLEARCOAT")),
        n if (n.contains("fabric") || n.contains("cloth") || n.contains("sheen")) && n.contains("anisotropy") => Some((18, "SHEEN_ANISOTROPY")),
        n if n.contains("fabric") || n.contains("cloth") || n.contains("sheen") => Some((7, "SHEEN")),
        n if n.contains("retroreflection") => Some((9, "RETROREFLECTION")),
        n if n.contains("diffraction") => Some((11, "DIFFRACTION")),
        n if n.contains("iridescence") => Some((3, "IRIDESCENCE")),
        n if n.contains("anisotropy") => Some((2, "ANISOTROPY")),
        n if n.starts_with("trees_") || n.starts_with("grass_") || n.contains("foliage") => Some((5, "TRANSLUCENCY")),
        n if n.contains("emissive") || n == "standard_vehicle_adverts" => Some((4, "EMISSIVE")),
        _ => None,
    }
}

/// Convert a retail `specularfresnel` / `lyr0fresnel` scalar (`F0 = saturate(0.04 + 0.04 * f)`)
/// to a physical dielectric index of refraction `ior = (1 + sqrt(F0)) / (1 - sqrt(F0))`.
/// Returns `None` when the resulting IOR is indistinguishable from glTF's default 1.5
/// (`|ior - 1.5| <= 0.02`) or the input is non-finite.
pub fn fresnel_to_ior(specular_fresnel: f32) -> Option<f32> {
    if !specular_fresnel.is_finite() {
        return None;
    }
    let f0 = (0.04 + 0.04 * specular_fresnel).clamp(0.0, 0.98);
    let s = f0.sqrt();
    let ior = (1.0 + s) / (1.0 - s);
    (ior.is_finite() && (ior - 1.5).abs() > 0.02).then_some(ior)
}

/// Apply physically accurate glTF 2.0 PBR extensions (`KHR_materials_ior`,
/// `KHR_materials_clearcoat`, `KHR_materials_sheen`, `KHR_materials_iridescence`,
/// `KHR_materials_transmission`) derived from verified retail shader constants
/// and decoded texture slots.
pub fn apply_pbr_extensions(shader: &crate::drawable::Shader, class: &Value, entries: &[Value], g: &mut Value) {
    let const_f = |hash: &str| -> Option<f32> {
        shader.constants.iter().find(|c| c.hash == hash).and_then(|c| c.values).map(|v| v[0]).filter(|v| v.is_finite())
    };
    let const_rgb = |hash: &str| -> Option<[f32; 3]> {
        shader
            .constants
            .iter()
            .find(|c| c.hash == hash)
            .and_then(|c| c.values)
            .map(|v| [v[0], v[1], v[2]])
            .filter(|v| v.iter().all(|x| x.is_finite() && *x >= 0.0))
    };
    let slot_png = |param_hash: &str| -> Option<String> {
        entries
            .iter()
            .find(|e| e["param_hash"] == param_hash && e["status"] == "ok")
            .and_then(|e| e["png"].as_str())
            .map(str::to_string)
    };
    let sname = class["shader"].as_str().unwrap_or("");
    let sclass = class["class"].as_str().unwrap_or("");
    let is_hidden = class["stand_in"] == "hidden";
    if is_hidden {
        return;
    }

    // 1. KHR_materials_ior from `specularfresnel` (27b9b2fa) or `lyr0fresnel` (0f0ea676).
    if let Some(f) = const_f("27b9b2fa").or_else(|| const_f("0f0ea676")) {
        if let Some(ior) = fresnel_to_ior(f) {
            g["extensions"]["KHR_materials_ior"] = json!({"ior": (ior * 1000.0).round() / 1000.0});
        }
    }

    // 2. KHR_materials_clearcoat for car paint and `clearcoat` shaders.
    if sclass == "car_paint" || sname.contains("clearcoat") {
        let rough = if sclass == "car_paint" { 0.08 } else { 0.1 };
        let mut cc = json!({"clearcoatFactor": 1.0, "clearcoatRoughnessFactor": rough});
        if let Some(uri) = slot_png("dc7cd7b2") {
            cc["clearcoatTexture"] = json!({"uri": uri});
        }
        g["extensions"]["KHR_materials_clearcoat"] = cc;
    }

    // 3. KHR_materials_sheen for cloth / fabric / sheen shaders (`clothsheenblend`,
    // `clothsheencolor`, `sheenfallbackroughness`) and `ped_standard_animal` bird
    // feathers / coats (`animalsheenblend` 236d4ff4, `animalsheencolor` 0046746c).
    if sname.contains("fabric") || sname.contains("cloth") || sname.contains("sheen") {
        let blend = const_f("803a49c2").unwrap_or(0.5).clamp(0.0, 1.0);
        if blend > 0.01 {
            let col = const_rgb("574b9ecb").unwrap_or([1.0, 1.0, 1.0]);
            let rough = const_f("a1997d41").unwrap_or(0.5).clamp(0.0, 1.0);
            g["extensions"]["KHR_materials_sheen"] = json!({
                "sheenColorFactor": [(col[0] * blend).min(1.0), (col[1] * blend).min(1.0), (col[2] * blend).min(1.0)],
                "sheenRoughnessFactor": rough,
            });
        }
    } else if sname == "ped_standard_animal" {
        let blend = const_f("236d4ff4").unwrap_or(0.0).clamp(0.0, 1.0);
        if blend > 0.01 {
            let col = const_rgb("0046746c").unwrap_or([1.0, 1.0, 1.0]);
            if col.iter().any(|&c| c > 1e-4) {
                g["extensions"]["KHR_materials_sheen"] = json!({
                    "sheenColorFactor": [(col[0] * blend).min(1.0), (col[1] * blend).min(1.0), (col[2] * blend).min(1.0)],
                    "sheenRoughnessFactor": 0.45,
                });
            }
        }
    }

    // 4. KHR_materials_iridescence for thin-film iridescence shaders (`thinfilmior`,
    // `thinfilmmaxthickness`, `thinfilmthicknessexponent`, `iridescencetex`).
    // Cap at 2000 nm so retail bird plumage (e.g. peafowl 1.29–1.60 um, ibis 1.50 um)
    // preserves its exact stored maximum film thickness.
    if sname.contains("iridescence") {
        let ior = const_f("e2990fcc").unwrap_or(1.3).clamp(1.0, 3.0);
        let raw_t = const_f("9e64d03b").unwrap_or(0.6);
        let max_nm = if raw_t <= 10.0 { raw_t * 1000.0 } else { raw_t }.clamp(100.0, 2000.0);
        let mut ir = json!({
            "iridescenceFactor": 1.0,
            "iridescenceIor": (ior * 1000.0).round() / 1000.0,
            "iridescenceThicknessMaximum": max_nm.round(),
        });
        if let Some(uri) = slot_png("4a9601ba") {
            ir["iridescenceThicknessTexture"] = json!({"uri": uri});
        }
        g["extensions"]["KHR_materials_iridescence"] = ir;
        if let Some(exp) = const_f("44ca7f19").filter(|&e| e > 0.0 && (e - 1.0).abs() > 1e-3) {
            g["extras"]["iridescence_exponent"] = json!((exp * 1000.0).round() / 1000.0);
        }
    }

    // 5. KHR_materials_transmission for frosted/blurred glass (`standard_blur_transmission`).
    if shader.name_hash == "8f4813d5" || sname == "standard_blur_transmission" {
        g["extensions"]["KHR_materials_transmission"] = json!({"transmissionFactor": 0.85});
    }

    // 6. KHR_materials_anisotropy for anisotropic surfaces and `ped_standard_animal`
    // bird feathers carrying `anisotex` (25598509) or non-zero Barron/Schlick
    // anisotropy curve slope (`ba8a371c`).
    if sname.contains("anisotropy") || sname == "ped_standard_animal" {
        let slope = const_f("ba8a371c").unwrap_or(0.0).abs().clamp(0.0, 1.0);
        let aniso_uri = slot_png("25598509");
        let active = sname.contains("anisotropy") || slope > 0.01 || aniso_uri.is_some();
        if active {
            let strength = if slope > 0.01 { slope } else { 0.5 };
            let mut an = json!({"anisotropyStrength": (strength * 1000.0).round() / 1000.0});
            if let Some(uri) = aniso_uri {
                an["anisotropyTexture"] = json!({"uri": uri});
            }
            g["extensions"]["KHR_materials_anisotropy"] = an;
        }
    }
}

/// Paint block for car-paint materials: what a converter needs to rebuild it.
pub fn paint_block() -> Value {
    json!({
        "colour": null,
        "colour_source": "runtime (per-vehicle colour tables not decoded); the converter chooses the colour",
        "suggested_default_linear_rgb": [0.55, 0.55, 0.55],
        "masks": {"decal": "f151c063", "dirt": ["d37026cb", "640111c6"], "grime": "b9f4bdac", "scratches": "84d22f74", "mask_pack": "fb03ae36"},
        "csp_hint": "smCarPaint: txDiffuse = white * paint colour, use dirt/scratch masks for txMaps where wanted; clear coat on",
        "beamng_hint": "instanceDiffuse + colorPaletteMap; base colour white so the paint colour shows",
    })
}

/// joaat("emissivemultiplier"): the material constant that scales how bright
/// its emissive map (or lit colour map) is.
pub const EMISSIVE_MULTIPLIER_PARAM: &str = "5eebed48";

/// The colour of the light (float3, linear), the constant right after
/// `emissivemultiplier` in the emissive shaders' buffer:
/// `emissivecolormultiplier` (found by joaat search, 2026-11-26). Neon tubes carry their colour here (light blue, red, green,
/// yellow) over a white emissive map; LEDs with the colour in the map have
/// white.
pub const EMISSIVE_TINT_PARAM: &str = "7ab0fd74";

/// The game's `emissivemultiplier` per glTF unit of emissive strength. The
/// values read like luminance in nits (5 on glass railings, about 600 on a
/// bulb, about 3200 on an LED sign), so 1.0 in the glTF is 100 nits: about
/// the white of a display, which a viewer without exposure control shows
/// as full white.
pub const EMISSIVE_NITS_PER_UNIT: f32 = 100.0;

/// Highest glTF emissive strength written (10 000 nits).
pub const EMISSIVE_MAX_STRENGTH: f32 = 100.0;

/// How bright a lit material is in the glTF, from its `emissivemultiplier`
/// (None when the material has none or it did not read).
///
/// `strength` = multiplier / [`EMISSIVE_NITS_PER_UNIT`], at most
/// [`EMISSIVE_MAX_STRENGTH`]. Up to 1 it goes into `emissiveFactor`; above
/// 1 the factor stays 1 and the rest goes into
/// `KHR_materials_emissive_strength`, as that extension asks.
///
/// A multiplier of 0 (a traffic-light counter, among others) is a light the
/// game switches on while it runs. It is kept lit at strength 1, like a
/// material with no multiplier, so it does not export dark. A negative or
/// non-finite value is treated as no multiplier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmissiveStrength {
    /// The material's `emissivemultiplier`, as read.
    pub multiplier: Option<f32>,
    /// The glTF strength: emissiveFactor x KHR_materials_emissive_strength.
    pub strength: f32,
    /// The light's colour (`EMISSIVE_TINT_PARAM`), when the material has
    /// one that is finite, not negative and not black.
    pub tint: Option<[f32; 3]>,
    /// `multiplier` (the multiplier divided by the unit), `default` (no
    /// multiplier: strength 1), `runtime` (multiplier 0: strength 1) or
    /// `capped` (over [`EMISSIVE_MAX_STRENGTH`]).
    pub source: &'static str,
}

impl EmissiveStrength {
    pub fn from_multiplier(multiplier: Option<f32>) -> Self {
        let (strength, source) = match multiplier {
            Some(m) if m.is_finite() && m > 0.0 => {
                let s = m / EMISSIVE_NITS_PER_UNIT;
                if s > EMISSIVE_MAX_STRENGTH {
                    (EMISSIVE_MAX_STRENGTH, "capped")
                } else {
                    (s, "multiplier")
                }
            }
            Some(m) if m == 0.0 => (1.0, "runtime"),
            _ => (1.0, "default"),
        };
        EmissiveStrength { multiplier: multiplier.filter(|m| m.is_finite()), strength, source, tint: None }
    }

    /// The light's colour from the tint constant's components.
    pub fn with_tint(mut self, tint: Option<&[f32]>) -> Self {
        self.tint = tint
            .filter(|t| t.len() >= 3)
            .map(|t| [t[0], t[1], t[2]])
            .filter(|t| t.iter().all(|x| x.is_finite() && *x >= 0.0) && t.iter().any(|x| *x > 0.001));
        self
    }

    /// The grey part of the glTF `emissiveFactor` (at most 1).
    pub fn factor(&self) -> f32 {
        self.strength.min(1.0)
    }

    /// The glTF `emissiveFactor`: the tint (white without one) times
    /// [`Self::factor`].
    pub fn factor_rgb(&self) -> [f32; 3] {
        let t = self.tint.unwrap_or([1.0; 3]);
        let f = self.factor();
        [t[0] * f, t[1] * f, t[2] * f]
    }

    /// `KHR_materials_emissive_strength.emissiveStrength`, when above 1.
    pub fn extension(&self) -> Option<f32> {
        (self.strength > 1.0).then_some(self.strength)
    }

    /// Set the emissive factor and extension of a glTF material that lights.
    pub fn apply(&self, m: &mut Value) {
        m["emissiveFactor"] = json!(self.factor_rgb());
        match self.extension() {
            Some(s) => m["extensions"]["KHR_materials_emissive_strength"] = json!({"emissiveStrength": s}),
            None => {
                if let Some(x) = m.get_mut("extensions").and_then(|x| x.as_object_mut()) {
                    x.remove("KHR_materials_emissive_strength");
                }
            }
        }
    }

    /// The record written to model.json, materials.json and the GLB extras.
    pub fn json(&self) -> Value {
        json!({"multiplier": self.multiplier, "strength": self.strength, "source": self.source, "tint": self.tint})
    }
}

/// glTF material fields for a classification: alpha mode and stand-in PBR
/// factors so untextured classes (paint, glass) render sensibly.
pub fn gltf_fields(c: &Value, has_base: bool) -> Value {
    let class = c["class"].as_str().unwrap_or("opaque");
    let mut m = json!({"alphaMode": c["alpha_mode"]});
    if c["alpha_mode"] == "MASK" {
        m["alphaCutoff"] = json!(0.5);
    }
    match class {
        "car_paint" => {
            m["pbrMetallicRoughness"] = json!({"metallicFactor": 0.6, "roughnessFactor": 0.25});
            if !has_base {
                m["pbrMetallicRoughness"]["baseColorFactor"] = json!([0.55, 0.55, 0.55, 1.0]);
            }
        }
        "glass" | "window" => {
            m["pbrMetallicRoughness"] = json!({"metallicFactor": 0.0, "roughnessFactor": 0.05});
            if !has_base {
                m["pbrMetallicRoughness"]["baseColorFactor"] = json!([0.08, 0.09, 0.1, 0.35]);
            }
        }
        // Lamps, signs, screens: the colour map lights itself. "base" is
        // resolved by the glTF writer to the base-colour texture (and
        // dropped when there is none).
        "emissive" => {
            m["emissiveFactor"] = json!([1.0, 1.0, 1.0]);
            m["emissiveTexture"] = json!("base");
        }
        "water" => m["pbrMetallicRoughness"] = json!({"metallicFactor": 0.0, "roughnessFactor": 0.05, "baseColorFactor": [0.1, 0.2, 0.25, 0.6]}),
        _ => {}
    }
    // Stand-ins (linear): tyre rubber, lamp-reflector chrome.
    let stand = match c["stand_in"].as_str() {
        Some("rubber") => Some((0.0, 0.85, [0.02, 0.02, 0.022, 1.0])),
        Some("chrome") => Some((1.0, 0.12, [0.9, 0.9, 0.9, 1.0])),
        // interior plastics, fabric, mechanical parts: colours not decoded
        Some("trim") => Some((0.0, 0.6, [0.11, 0.11, 0.115, 1.0])),
        // wheel rims: colour set at runtime; a plain alloy
        Some("rim") => Some((1.0, 0.35, [0.6, 0.6, 0.62, 1.0])),
        // vehicle parts coloured per vertex (COLOR_0): a white base
        Some("parts") => Some((0.0, 0.5, [1.0, 1.0, 1.0, 1.0])),
        // weapons: dark blued steel for every part (wood and polymer
        // furniture included, their colours are not decoded)
        Some("gunmetal") => Some((0.7, 0.45, [0.05, 0.05, 0.055, 1.0])),
        // weapon parts coloured per vertex (COLOR_0) from their
        // layered-material preset: a white base
        Some("weapon_parts") => Some((0.7, 0.45, [1.0, 1.0, 1.0, 1.0])),
        _ => None,
    };
    if let Some((metal, rough, colour)) = stand {
        m["pbrMetallicRoughness"] = json!({"metallicFactor": metal, "roughnessFactor": rough});
        if !has_base {
            m["pbrMetallicRoughness"]["baseColorFactor"] = json!(colour);
        }
    }
    // Not a visible surface (wiper sweep mask, runtime screen overlay):
    // a cutout with alpha 0, which every glTF viewer discards.
    if c["stand_in"] == "hidden" {
        m = json!({"alphaMode": "MASK", "alphaCutoff": 0.5, "pbrMetallicRoughness": {"baseColorFactor": [0.0, 0.0, 0.0, 0.0], "metallicFactor": 0.0, "roughnessFactor": 1.0}});
    }
    m
}

/// `--paint` colour: sRGB hex RRGGBB or AARRGGBB (`#` optional; alpha
/// ignored) as linear RGB.
pub fn parse_paint(s: &str) -> Option<[f32; 3]> {
    let h = s.trim().trim_start_matches('#').trim_start_matches("0x");
    let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6 || h.len() == 8)?;
    let lin = |c: u32| {
        let x = c as f32 / 255.0;
        if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
    };
    Some([lin((v >> 16) & 0xff), lin((v >> 8) & 0xff), lin(v & 0xff)])
}

/// A tyre shader of the shared `tyre_*` models:
/// `standard_vehicle_2lyr_tyre_inst` (99ad6fc9), its `_lod` variant
/// (b994d670, the only material of `tyre_truck_001`), `standard_vehicle_tyre_2lyr`
/// (42ac0460), or any other `standard_vehicle...tyre...` shader by its recovered name.
pub fn is_tyre_shader(name_hash: &str) -> bool {
    matches!(name_hash, "99ad6fc9" | "b994d670" | "42ac0460") || crate::names::shader(name_hash).is_some_and(|n| n.starts_with("standard_vehicle") && n.contains("tyre"))
}

/// A wheel rim shader (`standard_vehicle_2lyr_wheel_inst` c5cdbdd2 or
/// `standard_vehicle_wheel_2lyr` 570fcace).
pub fn is_wheel_rim_shader(name_hash: &str) -> bool {
    matches!(name_hash, "c5cdbdd2" | "570fcace") || crate::names::shader(name_hash).is_some_and(|n| n.starts_with("standard_vehicle") && n.contains("wheel"))
}

pub fn is_paint(name_hash: &str) -> bool {
    FAMILIES.iter().any(|f| f.0 == name_hash && f.2 == "car_paint")
}

/// Layer layout of the two-layer vertex-blended families (terrain_multilayer
/// walls/ground and the terrain blend decal), or None.
///
/// Evidence (2026-11-20, 2,868-model sample, 4.7 K multilayer materials):
/// * Slots group by texture size: inside a material the slots of one group
///   always share their aspect ratio, and the groups differ from each other
///   (b217b263 / 1251cae5 / cd8ceb5e / 77d8ab27: {p0 colour, p6 normal,
///   p7 data, p9 two-channel} and {p4 colour, p10 normal, p5 data, p2
///   two-channel}; 4f0b809b: {p2, p10, p3, p0} and {p7, p4, p5, p9}).
///   `prop_2lyr_batch` 89c8fe07 (rocks, containers) has the first layout,
///   and its recovered slot names confirm it (`lyr0diffusetex`,
///   `lyr0normaltex`, `lyr0materialbtex`, `lyr0materialatex`, `lyr1…`,
///   `dirtdiffusetex` for the overlay).
///   Confidence: high for the grouping.
/// * Layer weight (shader code, 2026-11-25; replaces a guess from vertex
///   statistics that pointed at COLOR0.a): the deferred pixel programs
///   blend `colour = lerp(layer 1, layer 2, w)` with `w` from the second
///   vertex colour set's red (`_COLOR1.r`), the blend mask (slot 11),
///   `blendsoftness`, `blendintensity` and `blendoffset`; see
///   [`TWO_LAYER_BLEND`] and [`two_layer_blend`]. `_COLOR0.a` scales the
///   dirt overlay instead.
/// * UV sets: layer 2 follows TEXCOORD_1 (texel anisotropy matches its
///   textures in 108 of 117 primitives for 1251cae5, 54 of 72 for
///   cd8ceb5e); the base uses TEXCOORD_0 by elimination (TEXCOORD_2 is
///   often constant). Confidence: medium (layer 2), low (base).
/// * Data maps (shader code, `PS_DeferredTextured` of `standard_2lyr` and
///   `prop_2lyr_batch`): `lyr{0,1}materialatex` (`dmask:0x3`, R/G only) holds
///   metallic in R and roughness in G; `lyr{0,1}materialbtex` (`dmask:0xf`)
///   holds detail strength mask in R (overridden when `lyr{0,1}detailamount >= 0`),
///   discrete detail-atlas slice index `floor(G * 16)` in G (slot 3 `0cd27763`
///   `Texture2DArray`, overridden when `lyr{0,1}detailindexoverride >= 0`),
///   cavity/wetness porosity in B (neutral `126/255`), and shared tint mask /
///   inverse translucency in A.
pub fn layers(name_hash: &str, entries: &[Value]) -> Option<Value> {
    let tex = |p: usize| -> Value {
        match entries.iter().find(|e| e["param"].as_u64() == Some(p as u64)) {
            Some(e) => json!({"param": p, "png": e.get("png").cloned().unwrap_or(Value::Null), "status": e.get("status").cloned().unwrap_or(Value::Null)}),
            None => json!({"param": p, "png": null, "status": "no texture bound"}),
        }
    };
    if let Some(v) = FOUR_LAYER.iter().find(|v| v.0 == name_hash) {
        return Some(four_layer(v.1, v.2, &tex));
    }
    // (colour, normal, data, two-channel) for base and layer 2, overlay, extra data
    let (base, l2, overlay, extra): ([usize; 4], [usize; 4], usize, usize) = match name_hash {
        "b217b263" | "1251cae5" | "cd8ceb5e" | "77d8ab27" | "89c8fe07" => ([0, 6, 7, 9], [4, 10, 5, 2], 8, 11),
        "4f0b809b" => ([2, 10, 3, 0], [7, 4, 5, 9], 6, 11),
        _ => return None,
    };
    let layer = |name: &str, s: [usize; 4], uv: &str, weight: &str| {
        json!({"name": name, "colour": tex(s[0]), "normal": tex(s[1]), "data": tex(s[2]), "two_channel": tex(s[3]), "uv_set": uv, "weight": weight})
    };
    let mut out = json!({
        "layers": [
            layer("base", base, "TEXCOORD_0", "1 - w"),
            layer("layer2", l2, "TEXCOORD_1", "w"),
        ],
        "blend": two_layer_blend_text(),
        "data_channels": {
            "two_channel": "lyr{0,1}materialatex (dmask 0x3, R/G only): R = metallic, G = roughness (B/A unread)",
            "data": "lyr{0,1}materialbtex (dmask 0xf): R = detail mask (used when lyr{0,1}detailamount < 0), G = detail-atlas slice index floor(G * 16) (slot 3 Texture2DArray, overridden when lyr{0,1}detailindexoverride >= 0), B = cavity/porosity (neutral 126/255), A = shared tint mask / inverse translucency",
        },
        "overlay": {"colour_alpha": tex(overlay), "uv_set": "TEXCOORD_2", "weight": "texture alpha (grime/dirt)", "uv_note": "TEXCOORD_2 by analogy with prop_2lyr_batch, where a seam test shows it (the tiling wall dirt maps cannot be checked that way). On walls it is constant (0, 1) on most primitives (uniform dirt), exactly the horizontal position at 1 m per unit (rotated, no residual) on ground and track pieces, and an irregular second mapping on others"},
        "extra_data": tex(extra),
        "vertex_color_channels": {"r": "unverified: a baked shading term, mostly 255 (dark blobs on ground tiles where trees stand, 23 on average on trees, 252 on interior shaders; does not follow sky visibility from its own or neighbouring placed geometry in ray tests, nor nearby batch trees, grass AO or road distance)", "g": "unverified: equal to r on 63 % of ordinary vertices; low on ground shaders and varies widely within one collision surface, so not a surface-type mask (looks painted per vertex)", "b": "tint palette index (entry within the palette row)", "a": "multiplies the dirt overlay's alpha (shader code); not the layer weight"},
        "vertex_color1_channels": {"r": "layer 2 weight input c (shader code; see blend)", "g": "subtracted from w for world-space normal blend only: normalize(lerp(nrm0, nrm1, max(0, w - g))); albedo and material maps blend by w", "b": "not read by the blend", "a": "not read by the blend"},
        "confidence": {"grouping": "high", "weight_channel": "high (shader code: mesh and pixel programs)", "weight_formula": "medium-high (read in full for standard_2lyr and prop_2lyr_batch; the pxm and decal ground variants have the same code shape; not compared with a rendered image)", "uv_layer2": "medium", "uv_base": "low", "uv_overlay": "low", "data_channels": "high (shader code: standard_2lyr and prop_2lyr_batch pixel programs)"},
        "note": "Slots from texture-size grouping and recovered slot names; the blend from shader code: lerp(base, layer2, w) for colour and material maps, normalize(lerp(nrm0, nrm1, max(0, w - _COLOR1.g))) for normals, then the overlay by its alpha (TEXCOORD_2) times _COLOR0.a. Normal maps: DirectX green.",
    });
    if name_hash == "89c8fe07" {
        out["vertex_color_channels"]["r"] = json!("unverified on props: 0/1 part masks on containers, varies on concrete barriers (lower on upward faces)");
        out["note"] = json!("Slots from recovered slot names and UV tests; the blend from shader code (same code shape as standard_2lyr): lerp(base, layer2, w) for colour and material maps, normalize(lerp(nrm0, nrm1, max(0, w - _COLOR1.g))) for normals, then the dirt overlay by its alpha on TEXCOORD_2 times _COLOR0.a. Normal maps: DirectX green.");
        out["overlay"].as_object_mut().unwrap().remove("uv_note");
        out["confidence"]["uv_overlay"] = json!("medium");
        out["prop_2lyr"] = json!({
            "slot_names": {"p0": "lyr0diffusetex", "p1": "tintpalettetex (embedded)", "p2": "lyr1materialatex", "p3": "0cd27763 (detail map Texture2DArray)", "p4": "lyr1diffusetex", "p5": "lyr1materialbtex", "p6": "lyr0normaltex", "p7": "lyr0materialbtex", "p8": "dirtdiffusetex", "p9": "lyr0materialatex", "p10": "lyr1normaltex", "p11": "controltexturetex"},
            "tint": "per-layer tint weight from shader code: w_i = lyr{i}tint * (1 - (1 - lyr{i}materialbtex.a) * 381999f3); props with a palette typically set lyr0tint = 1 and lyr1tint = 0 so only the base layer takes the palette colour",
            "dirt_uv": "TEXCOORD_2. On barriers and most containers it is a mapping of its own with almost no seams (27 against about 560 for TEXCOORD_0 and _1 on one barrier), and the dirt map is continuous across those seams while it reads as random across the other sets' seams. On every rock and on some containers it is parked at one point, (1, 0) or (0, 1), so the dirt there is one uniform sample (with wrap and bilinear filtering, the average of the four corner texels: alpha about 64 of 255 on the rock dirt map); sampling it as-is matches the vertex data. Not checked against shader code",
            "note": "prop_2lyr_batch (rocks, containers, concrete barriers): same slot layout as the multilayer walls. Layer 0 is the unwrapped base (rock chunk atlas, painted metal) on TEXCOORD_0 (checked: rock UV0 triangles fall inside the atlas chunks, UV1 ones do not); layer 1 is a tiling overlay (moss, rust). The layer weight comes from _COLOR1.r and the blend mask (slot 11, controltexturetex), not from COLOR0.a as was guessed before (see blend); COLOR0.a scales the dirt overlay.",
        });
    }
    Some(out)
}

/// `layers` plus the material's measured UV mapping (`uv_fit`, from the
/// primitives that use it) and, for the 4-layer ground family, the shader's
/// constants (`params`) and a detail-UV recommendation that follows the
/// measured mapping.
pub fn multilayer(s: &crate::drawable::Shader, entries: &[Value], fit: impl FnOnce() -> Value) -> Option<Value> {
    let mut l = layers(&s.name_hash, entries)?;
    let fit = fit();
    if l["family"] == "four_layer" {
        l["params"] = four_layer_params(&s.constants);
        l["detail_uv"]["recommended"] = four_layer_detail_uv(&fit);
        four_layer_uv(&mut l, &s.constants);
        four_layer_tint(&mut l, &s.constants);
    } else if l["blend"].is_object() {
        two_layer_blend(&mut l, &s.constants);
    }
    if !fit.is_null() {
        l["uv_fit"] = fit;
    }
    Some(l)
}

/// Material constants of the two-layer blend: `blendsoftness`,
/// `blendintensity`, `blendoffset`, the blend mask's channel weights
/// (59eb15c5, `controlfilter`), the mask invert switch (f208e5ee), the mask UV pick
/// (f50070cc, `controluvset`), the instance-value switch (d969fac9) and the layer-2
/// colour-alpha switch (d6de9e14).
pub const TWO_LAYER_BLEND: [(&str, &str); 8] = [
    ("cbc6c5b3", "blendsoftness"),
    ("ba3b95db", "blendintensity"),
    ("29265d05", "blendoffset"),
    ("59eb15c5", "mask_weights"),
    ("f208e5ee", "mask_invert"),
    ("f50070cc", "mask_uv_pair"),
    ("d969fac9", "instance_switch"),
    ("d6de9e14", "layer2_alpha"),
];

/// How the two-layer shaders weight layer 2, as their deferred pixel
/// programs compute it. Read in full in `standard_2lyr`
/// (`PS_DeferredTextured_4dbafe93`) and `prop_2lyr_batch` (`…_aa5a1a1b`);
/// `standard_2lyr_pxm` (`…_1d195d65`, also used by `_pxm_ground`) and
/// `_pxm_decal_ground` (`…_0c91b99b`) have the same code, the pxm ones
/// after a first pass that moves the mask's UV by a preliminary weight.
/// The weight input is the pixel input COLOR1.x, which the mesh programs
/// (`MS_VS_Transform_4dbafe93`, `…_0c91b99b`) load from mesh stream 12 (the
/// exported `_COLOR1`), red byte; COLOR0.a reaches the pixel program as the
/// first colour set's alpha and scales the dirt overlay.
fn two_layer_blend_text() -> Value {
    json!({
        "inputs": {
            "c": "_COLOR1.r / 255 (the second vertex colour set)",
            "M": "the blend mask: slot 11 (extra_data), rgba, on TEXCOORD_0 when mask_uv_pair is 1, else TEXCOORD_1 (2 on 6 to 26 % of sampled materials; the mesh program packs mesh UV sets 0 and 1 into the pixel input TEXCOORD0)",
            "b": "a per-instance value / 255. Batch props (prop_2lyr_batch drawn instanced): the u8 at +0x3E of the 64-byte batch instance record (layer_blend in the decoded batches; 255 on 96 % of 2-layer rock instances, 0 on whole batches, which turns layer 2 off). Other placements: byte 3 of the first dword of the draw's 32-byte per-instance record, filled from the placement by code not read. Not exported; 1 (byte 255) is assumed, which makes m = blendintensity",
        },
        "steps": [
            "h = dot(M, mask_weights)                (mask_weights.z is replaced by b where instance_switch is 1 and b < 1)",
            "h = 1 - h                               where mask_invert is not 0",
            "t = saturate(c x (1 + h))",
            "k = 1 / max(0.001, blendsoftness^2)",
            "s = saturate(t / max(0.01, t + k x (1 - t)))",
            "m = b if b + instance_switch < 1, else min(blendintensity, 3 b)      (b = 1: m = blendintensity)",
            "w = saturate(s x m + blendoffset)",
            "w = w x lyr1diffusetex.a                where layer2_alpha is not 0",
            "colour, metallic, roughness, fresnel, cavity, translucency = lerp(layer0, layer1, w)",
            "normal = normalize(lerp(nrm0, nrm1, max(0, w - _COLOR1.g)))",
        ],
        "simple": "with b = 1 and the mask ignored (h = 0): w = saturate(sharpen(c) x blendintensity + blendoffset), sharpen(c) = c / (c + k (1 - c)); blendsoftness 1 gives sharpen(c) = c",
        "source": "shader code: the deferred pixel programs of standard_2lyr and prop_2lyr_batch read in full, the pxm and decal ground ones compared; the mesh programs' export of _COLOR1.r to the pixel input checked. Not compared with a rendered image",
        "not_read": "which placement field fills b for ordinary entities (two u8 entity fields that default to 255, 0dc5f270 and 540ca436, are candidates but differ from each other on most entities)",
    })
}

/// Resolve [`two_layer_blend_text`] for one material: its own constants
/// (`blend.params`) and the formula with them filled in
/// (`blend.resolved`). Leaves the general text alone when the material
/// lacks the constants.
fn two_layer_blend(l: &mut Value, consts: &[crate::drawable::ShaderConst]) {
    let get = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).filter(|v| !v.is_empty() && v.iter().all(|x| x.is_finite())).map(<[f32]>::to_vec);
    let one = |h: &str| get(h).map(|v| v[0]);
    let mut params = serde_json::Map::new();
    for (h, name) in TWO_LAYER_BLEND {
        if let Some(v) = get(h) {
            params.insert(name.into(), if v.len() == 1 { json!(v[0]) } else { json!(v) });
        }
    }
    l["blend"]["params"] = Value::Object(params);
    let (Some(soft), Some(int), Some(off)) = (one("cbc6c5b3"), one("ba3b95db"), one("29265d05")) else { return };
    let g = |x: f32| format!("{}", (x as f64 * 1e4).round() / 1e4);
    let k = 1.0 / (soft * soft).max(0.001);
    let mask = match get("59eb15c5").filter(|v| v.len() == 4) {
        Some(w) => {
            let terms: Vec<String> = w.iter().zip(["M.r", "M.g", "M.b", "M.a"]).filter(|(x, _)| **x != 0.0).map(|(x, n)| if *x == 1.0 { n.to_string() } else { format!("{} {n}", g(*x)) }).collect();
            let h = if terms.is_empty() { "0".to_string() } else { terms.join(" + ") };
            if one("f208e5ee").is_some_and(|x| x != 0.0) { format!("1 - ({h})") } else { h }
        }
        None => "dot(M, mask_weights)".into(),
    };
    let mut w = format!("saturate(s x {} + {})", g(int.min(3.0)), g(off));
    if one("d6de9e14").is_some_and(|x| x != 0.0) {
        w += " x lyr1diffusetex.a";
    }
    l["blend"]["resolved"] = json!({
        "h": mask,
        "t": "saturate(c x (1 + h))",
        "k": g(k),
        "s": if (k - 1.0).abs() < 1e-6 { "t".to_string() } else { format!("saturate(t / max(0.01, t + {} x (1 - t)))", g(k)) },
        "w": w,
        "mask_uv": if one("f50070cc") == Some(1.0) { "TEXCOORD_0" } else { "TEXCOORD_1" },
        "assumes": "instance value b = 1",
    });
}

/// Fit each UV set as a plane over the horizontal model position
/// (uv = a*x + b*y + c, RAGE Z-up) across the given primitives. Map section
/// tiles have TEXCOORD_0 = position / 512 m; other models using the same
/// shaders (set pieces, rock formations) carry their own mappings, which
/// this measures. Null when there are no vertices.
pub fn uv_fit<'a>(prims: impl Iterator<Item = &'a crate::gltf::TriPrim>) -> Value {
    let prims: Vec<&crate::gltf::TriPrim> = prims.collect();
    let nsets = prims.iter().map(|p| p.uvs.len()).max().unwrap_or(0);
    let r3 = |x: f64| (x * 1000.0).round() / 1000.0;
    let mut out = Vec::new();
    for k in 0..nsets {
        let mut pts: Vec<([f64; 2], [f64; 2])> = Vec::new();
        for p in &prims {
            let Some(uv) = p.uvs.get(k) else { continue };
            for (pos, t) in p.positions.iter().zip(uv) {
                pts.push(([pos[0] as f64, pos[1] as f64], [t[0] as f64, t[1] as f64]));
            }
        }
        if pts.is_empty() {
            continue;
        }
        // centre the positions for conditioning, then normal equations of [x y 1]
        let n = pts.len() as f64;
        let cx = pts.iter().map(|q| q.0[0]).sum::<f64>() / n;
        let cy = pts.iter().map(|q| q.0[1]).sum::<f64>() / n;
        let mut ata = [[0f64; 3]; 3];
        let mut atb = [[0f64; 2]; 3];
        let mut lo = [f64::MAX; 2];
        let mut hi = [f64::MIN; 2];
        for (r, t) in &pts {
            let r = [r[0] - cx, r[1] - cy, 1.0];
            for i in 0..3 {
                for j in 0..3 {
                    ata[i][j] += r[i] * r[j];
                }
                for c in 0..2 {
                    atb[i][c] += r[i] * t[c];
                }
            }
            for c in 0..2 {
                lo[c] = lo[c].min(t[c]);
                hi[c] = hi[c].max(t[c]);
            }
        }
        let span = [hi[0] - lo[0], hi[1] - lo[1]];
        let constant = span[0].max(span[1]) < 1e-4;
        let mut e = json!({"set": format!("TEXCOORD_{k}"), "constant": constant, "span": [r3(span[0]), r3(span[1])]});
        let coef: Option<Vec<[f64; 3]>> = (0..2).map(|c| solve3(ata, [atb[0][c], atb[1][c], atb[2][c]])).collect();
        if let (Some(coef), false) = (coef, constant) {
            let err = pts
                .iter()
                .map(|(r, t)| (0..2).map(|c| (coef[c][0] * (r[0] - cx) + coef[c][1] * (r[1] - cy) + coef[c][2] - t[c]).abs()).fold(0.0, f64::max))
                .fold(0.0, f64::max);
            let mpu: Vec<Value> = coef
                .iter()
                .map(|c| {
                    let g = (c[0] * c[0] + c[1] * c[1]).sqrt();
                    if g > 1e-9 { json!(r3(1.0 / g)) } else { Value::Null }
                })
                .collect();
            e["metres_per_unit"] = json!(mpu);
            e["max_error"] = json!(r3(err));
            e["planar"] = json!(err <= 0.05 * span[0].max(span[1]));
        }
        out.push(e);
    }
    if out.is_empty() { Value::Null } else { Value::Array(out) }
}

fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: [[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(m);
    if d.abs() < 1e-12 {
        return None;
    }
    let mut x = [0f64; 3];
    for (i, xi) in x.iter_mut().enumerate() {
        let mut mi = m;
        for r in 0..3 {
            mi[r][i] = b[r];
        }
        *xi = det(mi) / d;
    }
    Some(x)
}

/// The variants of the clothing shader `ped_standard_muv` (name suffixes),
/// from the shader archive's effect list.
const CLOTHING_SHADERS: [&str; 22] = [
    "", "_alpha", "_alpha_blendshape", "_alpha_secmo", "_anisotropy_alpha", "_anisotropy_sheen", "_anisotropy_sheen_secmo", "_blendshape", "_blendshape_cutout", "_cutout", "_cutout_secmo",
    "_diffraction", "_diffraction_secmo", "_emissive", "_emissive_secmo", "_iridescence", "_iridescence_alpha", "_iridescence_alpha_secmo", "_iridescence_secmo", "_retroreflection",
    "_retroreflection_secmo", "_secmo",
];

pub fn is_clothing_shader(name_hash: &str) -> bool {
    let Ok(hash) = u32::from_str_radix(name_hash.trim(), 16) else { return false };
    CLOTHING_SHADERS.iter().any(|v| crate::meta7a::joaat(&format!("ped_standard_muv{v}")) == hash)
}

/// The three shared stitch textures, by the names the game binds them
/// with: colour and coverage (`ped_stitches_d`), metallic and roughness
/// (`ped_stitches_ma`), and the tangent normal map (`ped_stitches_n`).
/// They are in the game's global graphics texture dictionary (textures
/// archive), not in a texture store.
pub const STITCH_TEXTURES: [&str; 3] = ["ped_stitches_d", "ped_stitches_ma", "ped_stitches_n"];

/// The stitch layer of a clothing material (`ped_standard_muv` and its
/// variants), measured on the material's third UV set. The clothing shader
/// draws seams' stitches from one shared atlas of stitch styles, sampled
/// with that UV set: vertices away from a seam are gathered in one small
/// empty patch of the atlas (on a t-shirt about 24 x 2 texels, right beside
/// the stitch line the garment uses), the others are laid over a stitch
/// line with V running along the seam. None for other
/// shaders or a material without a third UV set.
pub fn stitches(name_hash: &str, uv2: impl Iterator<Item = [f32; 2]>) -> Option<Value> {
    if !is_clothing_shader(name_hash) {
        return None;
    }
    let uv: Vec<[f32; 2]> = uv2.filter(|x| x[0].is_finite() && x[1].is_finite()).collect();
    if uv.is_empty() {
        return None;
    }
    // the rest point: the most common UV, to 0.01; vertices within 0.02 of it count as resting
    let key = |x: &[f32; 2]| ((x[0] * 100.0).round() as i64, (x[1] * 100.0).round() as i64);
    let mut counts: std::collections::HashMap<(i64, i64), u64> = std::collections::HashMap::new();
    for x in &uv {
        *counts.entry(key(x)).or_default() += 1;
    }
    let (&rest, _) = counts.iter().max_by_key(|(k, n)| (**n, std::cmp::Reverse(**k)))?;
    let at_rest = uv.iter().filter(|x| (key(x).0 - rest.0).abs() <= 2 && (key(x).1 - rest.1).abs() <= 2).count() as u64;
    let n = uv.len() as u64;
    Some(json!({
        "uv_set": "TEXCOORD_2",
        "vertices": n,
        "rest_uv": [rest.0 as f64 / 100.0, rest.1 as f64 / 100.0],
        "vertices_at_rest": at_rest,
        "vertices_on_seams": n - at_rest,
        "has_stitches": n > at_rest,
        "textures": {
            "colour": STITCH_TEXTURES[0], "normal": STITCH_TEXTURES[2], "third": STITCH_TEXTURES[1],
            "where": "the game's global graphics texture dictionary in the textures archive (the dictionary that also holds the ped tint ramps); exported with it as <name>.png",
            "size": [2048, 128], "layout": "an atlas of stitch styles side by side: vertical lines that repeat along V, and a few horizontal and looped ones; most of it is empty",
            "colour_channels": "A = coverage (0 where there is no stitch), G = the grey value (255 off a stitch, darker on the thread), R and B = masks for the second and third stitch tint (0 on most styles)",
            "normal_channels": "a tangent normal map (R, G; flat = 127, 127)",
            "third_channels": "R = metallic (0 on cloth thread, up to 255 on metallic studs/rivets/thread), G = roughness (243 on empty background, 36-247 on stitches): sampled by ped_standard_muv (R, G only) and blended into metallic and roughness by weight (porosity/wetness neutralizes toward 126/255). B (0-126) and A (100-255 on stitches, AO/cavity-like) are populated in the BC7 texture but not sampled by ped_standard_muv",
        },
        "weight": "stitch amount (the material library preset's stitchesblendamount) x the colour texture's alpha",
        "colour": "each of the preset's three stitchtint colours is a three-stop gradient indexed by the grey value g (below 0.5: first to second stop by 2g; above: second to third by 2(g - 0.5)); S = mix(g, tint0, tint0.alpha), then S = mix(S, tint1, tint1.alpha x R) and S = mix(S, tint2, tint2.alpha x B); colour = mix(colour, S, weight). Normal, metallic (ped_stitches_ma.R) and roughness (ped_stitches_ma.G) are blended by the same weight",
        "source": "textures: the game's code binds pedstitchesd / pedstitchesma / pedstitchesn to these names (high confidence), and their channels match the decoded BC7/BC1 textures and ped_standard_muv pixel shader. Weight, colour, normal, metallic and roughness: ped_standard_muv pixel program. UV set: of a garment's four UV sets only this one runs along seams (V spans tens to hundreds of repeats), and a garment without stitches has it collapsed to one empty point of the atlas; on a t-shirt the vertices away from seams are gathered in a small empty patch beside a stitch line (medium confidence: six garments, checked by eye; V's direction was not checked). rest_uv is the most common UV to 0.01 and vertices_at_rest those within 0.02 of it: a rough split, not a per-pixel test against the atlas",
        "not_decoded": "the stitch amount and tints of a lone garment without its material library preset (resolved when matlib is loaded). Not applied to the exported textures",
        "changed": "until 2026-11-24 this block named a 128 x 128 mask of the graphics texture store (19a5e59eedc47faa) and counted vertices on its three columns; that was the wrong texture",
    }))
}

/// Where a 4-layer material's layer weights come from, measured on its own
/// vertices: the shader mixes the lookup texture's weights with the second
/// vertex colour set (`_COLOR1`) by that set's alpha, so alpha 1 means the
/// vertex colours alone decide and alpha 0 the lookup texture alone. On map
/// section tiles the alpha is 1 on most vertices (14 tiles, about 150,000
/// vertices: 98 % on the most used variant, 58 to 100 % on the others).
/// Does nothing for other families or a material without that stream.
pub fn four_layer_vertex_weights(l: &mut Value, colours1: impl Iterator<Item = [u8; 4]>) {
    if l["family"] != "four_layer" {
        return;
    }
    let (mut n, mut on, mut off, mut alpha, mut over) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for c in colours1 {
        n += 1;
        on += (c[3] == 255) as u64;
        off += (c[3] == 0) as u64;
        alpha += c[3] as u64;
        over += (c[0] as u32 + c[1] as u32 + c[2] as u32 > 260) as u64;
    }
    if n == 0 {
        return;
    }
    let share = |x: u64| (x as f64 / n as f64 * 1000.0).round() / 1000.0;
    let source = if on == n {
        "vertex colours"
    } else if off == n {
        "lookup texture"
    } else {
        "mixed: per vertex"
    };
    l["weights"]["source"] = json!(source);
    l["weights"]["vertex"] = json!({
        "attribute": "_COLOR1", "vertices": n, "alpha_1": share(on), "alpha_0": share(off), "mean_alpha": (alpha as f64 / n as f64 / 255.0 * 1000.0).round() / 1000.0,
        "rgb_sum_over_1": share(over),
        "use": "weights.rgb = mix(lookup.rgb, _COLOR1.rgb / 255, _COLOR1.a / 255) per vertex; r, g, b weight layers 0, 1, 2 and the remainder layer 3",
        "note": "alpha_1 / alpha_0: share of this material's vertices where the vertex colours alone / the lookup texture alone decide. rgb_sum_over_1: share of vertices whose r + g + b exceeds 1, where the stream is probably not a plain weight triple",
    });
}

/// Each layer's UV of a 4-layer material from the material's own constants,
/// as the shader code applies them (read in two deferred pixel programs,
/// `standard_uber_4lyr` and `…_dpm_dm_hbb`): `724bed95[k] == 1` (`uvset`) gives layer
/// k the first UV set times `4344d2cc.xy` plus `.zw` (`uv0scalebias`), anything else the
/// second set times `9ecaaa1e.xy` plus `.zw` (`uv1scalebias`). Replaces the assumed values
/// in `layers` and the recommendation; nothing changes when a constant is
/// missing.
fn four_layer_uv(l: &mut Value, consts: &[crate::drawable::ShaderConst]) {
    let get = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).filter(|v| v.len() == 4 && v.iter().all(|x| x.is_finite())).map(<[f32]>::to_vec);
    let (Some(first), Some(second), Some(pick)) = (get("4344d2cc"), get("9ecaaa1e"), get("724bed95")) else { return };
    let alt = l["detail_uv"]["alt_uv_set"].as_str().unwrap_or("the second UV set").to_string();
    for (k, layer) in l["layers"].as_array_mut().into_iter().flatten().enumerate().take(4) {
        let (set, t) = if pick[k] == 1.0 { ("TEXCOORD_0".to_string(), &first) } else { (alt.clone(), &second) };
        layer["uv_set"] = json!(set);
        layer["uv_scale"] = if t[0] == t[1] { json!(t[0]) } else { json!([t[0], t[1]]) };
        layer["uv_offset"] = json!([t[2], t[3]]);
        layer["uv_source"] = json!("material constants");
    }
    let l0 = l["layers"][0].clone();
    l["detail_uv"]["recommended"] = json!({"uv": l0["uv_set"], "scale": l0["uv_scale"], "offset": l0["uv_offset"], "per_layer": true,
        "why": "the material's own constants, as the shader applies them: see uv_set, uv_scale and uv_offset of each layer (a layer can use the other UV set)"});
    l["confidence"]["detail_uv_scale"] = json!("high (material constants and shader code)");
}

/// The tint of a 4-layer ground material as the shader computes it, with
/// this material's switches resolved: `tint_formula`. Read from the base
/// pixel program of `standard_uber_4lyr`; the most used variant's program
/// has the same code shape. Does nothing when the material lacks the tint
/// constants.
fn four_layer_tint(l: &mut Value, consts: &[crate::drawable::ShaderConst]) {
    let get = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).filter(|v| v.iter().all(|x| x.is_finite())).map(<[f32]>::to_vec);
    let four = |h: &str| get(h).filter(|v| v.len() == 4);
    let one = |h: &str| get(h).and_then(|v| v.first().copied());
    // per layer: texturetintmethod (8e3fb0aa), tintintensity, tintblendamount, verttintmethod (b1c84936), verttintintensity, verttintblendamount
    let (Some(mode), Some(ti), Some(blend), Some(vmode), Some(vi), Some(ms)) = (four("8e3fb0aa"), four("db26e4de"), four("1caef69a"), four("b1c84936"), four("81bc5bca"), four("896d1e47")) else { return };
    // material switches: vertex tint on, vertex tint second form, blend amount scaled by the mask
    let (Some(von), Some(vform), Some(masked)) = (one("3fb2b8f7"), one("834fb13b"), one("abe2c64d")) else { return };
    let layers: Vec<Value> = (0..4)
        .map(|k| {
            let invert = blend[k] > 0.0 && mode[k] == 0.0;
            let vertex = if von == 0.0 {
                "off"
            } else if vform != 0.0 {
                "second form"
            } else if vmode[k] == 1.0 {
                "multiply"
            } else {
                "luminance"
            };
            json!({
                "mask": if invert { "1 - a" } else { "a" }, "mask_scale": ms[k],
                "vertex_tint": if ms[k] == 0.0 || vi[k] == 0.0 { "off" } else { vertex }, "vertex_tint_intensity": vi[k],
                "texture_tint": if blend[k] == 0.0 || ti[k] == 0.0 { "off" } else if mode[k] == 1.0 { "multiply" } else { "luminance" },
                "texture_tint_intensity": ti[k], "texture_tint_amount": if masked != 0.0 { json!(format!("saturate(a x {})", blend[k])) } else { json!(blend[k]) },
            })
        })
        .collect();
    l["tint_formula"] = json!({
        "status": "not applied by the exporter",
        "inputs": {
            "D": "the layer's colour texture (linear)", "a": "alpha of the layer's data map",
            "C": "the first vertex colour set (_COLOR0) rgb, decoded from sRGB to linear", "C.a": "alpha of that set", "T": "the section's tint texture (macro.tint) rgb",
            "lum(x)": "0.2125 x.r + 0.7154 x.g + 0.0721 x.b",
        },
        "steps": [
            "m = saturate(mask x mask_scale)                       (mask: a, or 1 - a where the layer's blend amount is above 0 and its texture tint mode is luminance)",
            "V = multiply: saturate(C x intensity x D);  luminance: C x intensity x lum(D)",
            "Dv = mix(D, V, m)                                     (the vertex-tinted colour)",
            "D1 = Dv when the vertex tint is on, else D",
            "W = multiply: saturate(T x intensity x D1);  luminance: T x intensity x lum(D1)",
            "D2 = mix(D1, W, amount)                               (amount: the layer's blend amount, times a when the material scales it by the mask)",
            "colour = mix(D2, Dv, C.a)                             (the vertex colour's alpha brings the vertex-tinted colour back over the texture tint)"
        ],
        "second_form": "where vertex_tint is `second form`: Dv = D + mix(C x intensity x lum(D), saturate(D x C), third vertex colour set's blue) - D, scaled by m as above. One of 203 surveyed materials uses it",
        "switches": {"vertex tint on (3fb2b8f7)": von, "vertex tint second form (834fb13b)": vform, "blend amount scaled by the mask (abe2c64d)": masked},
        "per_layer": layers,
        "source": "shader code: the base pixel program of standard_uber_4lyr, read once; the most used variant's program has the same code shape. On 203 ground materials of 14 tiles, 189 have the switches 1, 0, 1. Medium confidence; not compared with a rendered image",
        "not_read": "the switch 7a090c2a beside these, and the tint's effect on the normal (tintbump) and roughness (tintroughnessbias)",
    });
}

/// Detail-layer UV for a 4-layer material from its measured mapping:
/// section tiles (TEXCOORD_0 planar at about 512 m per unit, 430-620 allowing for quantisation on small patches) repeat the layers
/// 64 times per TEXCOORD_0 unit (every 8 m); other models use the first
/// planar UV set at a detail scale (0.5-20 m per unit), else position / 8 m.
fn four_layer_detail_uv(fit: &Value) -> Value {
    let sets = fit.as_array().cloned().unwrap_or_default();
    let planar = |e: &Value| e["planar"] == true && e["constant"] == false;
    let mpu = |e: &Value| e["metres_per_unit"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).fold(0.0, f64::max)).unwrap_or(0.0);
    if sets.first().is_some_and(|e| planar(e) && (430.0..=620.0).contains(&mpu(e))) {
        return json!({"uv": "TEXCOORD_0", "scale": 64.0, "section_tile": true, "why": "TEXCOORD_0 is section position / 512 m (map section tile)"});
    }
    if let Some(e) = sets.iter().skip(1).find(|e| planar(e) && (0.5..=20.0).contains(&mpu(e))) {
        return json!({"uv": e["set"], "scale": 1.0, "section_tile": false, "metres_per_unit": e["metres_per_unit"], "why": "not a section tile; this set is a planar detail mapping"});
    }
    json!({"uv": "position", "scale": 0.125, "section_tile": false, "why": "not a section tile and no planar detail UV: tile from position, one repeat per 8 m"})
}

/// Constants of a 4-layer ground material: the float4 constants are per
/// layer (component k belongs to layer k, as the shader code uses them),
/// the others belong to the material. Keys are names where the name is
/// known, with the hash.
pub fn four_layer_params(consts: &[crate::drawable::ShaderConst]) -> Value {
    let key = |h: &str| match crate::names::param(h) {
        Some(n) => format!("{n} ({h})"),
        None => h.to_string(),
    };
    let mut layers: Vec<serde_json::Map<String, Value>> = vec![serde_json::Map::new(); 4];
    let mut other = serde_json::Map::new();
    for c in consts {
        let Some(v) = c.components().filter(|v| v.iter().all(|x| x.is_finite())) else { continue };
        if v.len() == 4 && !UV_TRANSFORMS.contains(&c.hash.as_str()) {
            for (k, l) in layers.iter_mut().enumerate() {
                l.insert(key(&c.hash), json!(v[k]));
            }
        } else {
            other.insert(key(&c.hash), c.json().unwrap_or(Value::Null));
        }
    }
    json!({
        "per_layer": layers,
        "material": other,
        "uv_transforms": {"4344d2cc": "scale (xy) and offset (zw) of the first UV set", "9ecaaa1e": "scale and offset of the second UV set", "724bed95": "listed per layer: 1 = the layer uses the first UV set, else the second", "source": "shader code (one deferred pixel program of standard_uber_4lyr)"},
        "note": "Constant values from the material's constant buffers (see drawable.shaders[].constants: buffer, byte offset, component count). float4 constants are split per layer; what most of them do is not decoded. Values exported before 2026-11-24 were read from wrong offsets and should be discarded.",
    })
}

/// float4 constants of the four-layer shaders that are a UV scale and
/// offset, not per-layer values.
const UV_TRANSFORMS: [&str; 2] = ["4344d2cc", "9ecaaa1e"];

/// The 4-layer ground shaders: name hash, the variant's suffix after
/// `standard_uber_4lyr`, and whether the variant's own main pixel program
/// was disassembled and compared against `standard_uber_4lyr_dpm_dm_hbb`.
/// All 18 have the same 17 texture slots in the shader archive's tables.
const FOUR_LAYER: [(&str, &str, bool); 18] = [
    ("88a32075", "", true),
    ("388f8fb6", "_dfm_dm_hbb", true),
    ("f8e1f225", "_dfm_dm_hbb_uv3", false),
    ("61fad45c", "_dpm_dfm_dm_hbb", true),
    ("40497278", "_dpm_dfm_dm_hbb_uv3", true),
    ("61e09df7", "_dpm_dm_hbb", true),
    ("0ad54cb9", "_dpm_dm_hbb_uv3", true),
    ("d5bdc029", "_hbo_dm_hbb", true),
    ("6f968246", "_mud_dm_hbb", true),
    ("1ae17fd6", "_mud_dm_hbb_uv3", false),
    ("5a71e7e1", "_pxm", true),
    ("4a579bbf", "_pxm_hbb", true),
    ("b21f1ba5", "_pxm_hbb_fixuv1", true),
    ("27e5c49d", "_pxm_hbb_uv3", true),
    ("10098c2c", "_pxm_uv3", false),
    ("360e396b", "_spx_dm_hbb", true),
    ("76fcff28", "_spx_dm_hbb_uv3", true),
    ("7543cefc", "_uv3", false),
];

/// What is known about one variant of the 4-layer ground shader, by the
/// parts of its name: decoded from `PS_TexturedDeferred_*` disassembly
/// across all feature flags (`uv3`, `dfm`, `pxm`, `spx`, `mud`, `hbo`, `hbb`, `dpm`, `fixuv1`).
fn four_layer_variant(suffix: &str, compared: bool) -> Value {
    let has = |part: &str| suffix.split('_').any(|p| p == part);
    let mut differences = Vec::new();
    if has("uv3") {
        differences.push("uv3: adds a second interpolated tangent frame (attr9.xyzw: T2.xyz + handedness sign, B2 = cross(N, T2) * w); TEXCOORD_2 (60-100 m/unit) is selected by lookupuvset (f354f896), tinttextureuvset (39e5683c) and tintbumptextureuvset (227a4928) (1 = UV0, 2 = UV1, 3 = UV2, paired with clamp* sampler switches), and when tintbumptextureuvset == 3 the macro tintbumptexture normal is transformed by (T2, B2)");
    }
    if has("dfm") {
        differences.push("dfm: dynamic terrain deformation (+7 samples) reading engine-supplied deformation height+tag texture bbd20f53, detail normal aeaa26d8 and 16-entry profile cbuffer 291c28ec; bbd20f53.g packs a 4-bit profile index (low nibble) and blend weight (high nibble / 15)^2, and 4-tap central differences on bbd20f53.r at +-2/W plus center (R - 128/255) reconstruct and blend the deformed surface normal with aeaa26d8 micro-track detail");
    }
    if has("pxm") {
        differences.push("pxm: parallax occlusion mapping (+8 image_sample_d on data-map B channel, 2 per layer x 4 layers): per-layer raymarch loop up to 35 steps with explicit ddx/ddy gradients, depth scaled by 0.02 * W[k] * 552311cb[k] * (h[k] - 1 + a7f79e8f[k])");
    }
    if has("spx") {
        differences.push("spx: single-step parallax (+4 image_sample on data-map B channel, 1 per layer x 4 layers, no raymarch loop): blends H = sum(w[k] * h[k]) and shifts layer UVs by a single step (0.7 * scale * view_ts.xy); shares the pxm mesh program");
    }
    if has("fixuv1") {
        differences.push("fixuv1: the second UV set is not used for the layers");
    }
    if has("mud") {
        differences.push("mud: dynamic mud deformation (+8 samples) reading engine-supplied mud heightfield ad2f2d78, shared detail normal aeaa26d8 and profile cbuffer 291c28ec; runs a 2-sample parallax step on ad2f2d78, then center (R - 0.5) + 4-tap central-difference normal reconstruction at +-(1 + mip)/W via image_sample_l plus aeaa26d8 detail normal");
    }
    if has("hbo") {
        differences.push("hbo: horizon-based occlusion without displacement/parallax UV shift; drops per-layer displacement scale/bias (552311cb, a7f79e8f) and keeps all 95 base samples with unconditional height blending");
    }
    let height_blend = if !has("hbb") {
        "confirmed absent in shader code: this variant omits the 4 height-blend pre-samples, the pow(c, p) - 0.001 pass, and constants 03754af2 / b2339a6c / blendsoftness; layers blend by weight alone"
    } else if has("dpm") {
        "as described in height_blend: on per layer by the switch f24b51f2 (dpm also carries tessellationmultiplier 73529a7c)"
    } else {
        "confirmed always on in shader code: has no switch constant f24b51f2 and applies W[k] directly without blending back to w[k]"
    };
    json!({
        "shader": format!("standard_uber_4lyr{suffix}"),
        "program": if compared {
            "its main deferred pixel program (PS_TexturedDeferred_*) was disassembled and compared with standard_uber_4lyr_dpm_dm_hbb: layer UV selection, tint, height-blend and variant-specific code verified"
        } else {
            "tables compared (same 17 texture slots) and feature flags matched to disassembled sibling variants; this exact uv3 combination was not separately disassembled"
        },
        "height_blend": height_blend,
        "differences": differences,
        "confidence": if compared { "high" } else { "medium" },
    })
}

/// The 17-slot 4-layer ground shaders (`standard_uber_4lyr` and its 17
/// variants, see `FOUR_LAYER`), same slot layout in all. Slot names are recovered parameter names
/// (`diffusetexture_layer0` …); the unnamed data maps were paired with
/// their layer by co-occurrence (each data-map hash goes with exactly one
/// layer's diffuse over 200 materials). Weights: the section-wide
/// `lookuptexture`, sampled with TEXCOORD_0 (= section position / 512 m);
/// R, G, B weight layers 0, 1, 2 (seam-continuity test across material
/// borders: the slot a channel drives agrees across the border 66 / 74 /
/// 92 % of the time where that channel dominates), the rest goes to layer 3.
///
/// Read from the shader code since (one deferred pixel program of
/// `standard_uber_4lyr`, which the other variants also use for their
/// alpha-clip pass; the variants' own main programs were not read): the
/// channel order and the remainder rule above, the pairing of each data map
/// with its layer, that the second vertex colour set can replace the lookup
/// weights, that a layer is skipped when its weight is 0, and that the
/// layers' results are added weighted.
fn four_layer(suffix: &str, compared: bool, tex: &dyn Fn(usize) -> Value) -> Value {
    // (colour, normal, data) per layer
    const SLOTS: [[usize; 3]; 4] = [[14, 15, 4], [12, 10, 0], [9, 11, 5], [13, 7, 1]];
    let weight = ["lookup.r", "lookup.g", "lookup.b", "1 - (lookup.r + lookup.g + lookup.b)"];
    let layers: Vec<Value> = SLOTS
        .iter()
        .enumerate()
        .map(|(i, s)| json!({"name": format!("layer{i}"), "colour": tex(s[0]), "normal": tex(s[1]), "data": tex(s[2]), "uv_set": "TEXCOORD_0", "uv_scale": 128.0, "uv_offset": [0.0, 0.0], "uv_source": "assumed (the usual values on map section tiles)", "weight": weight[i]}))
        .collect();
    // every variant's pixel program picks a layer's UV the same way; which
    // mesh stream the second input is comes from UV density, not code
    let alt_uv = if suffix.ends_with("_fixuv1") { Value::Null } else { json!("TEXCOORD_1") };
    json!({
        "family": "four_layer",
        "variant": four_layer_variant(suffix, compared),
        "layers": layers,
        "weights": {"texture": tex(2), "uv_set": "TEXCOORD_0 (on section tiles = section position / 512 m; on other models the model's own UV0, see uv_fit)", "channels": {"r": "layer0", "g": "layer1", "b": "layer2", "remainder": "layer3"}, "note": "R+G+B <= 1 (BC7 rounding up to 258/255: clamp); the remainder weights layer 3",
            "vertex_override": "weights = mix(lookup.rgb, COLOR_1.rgb, COLOR_1.a) per channel, and the remainder = saturate(1 - r - g - b) of each side mixed the same way: where the second vertex colour set has alpha 0 (the usual case) the lookup texture alone decides. From the shader code; COLOR_1 is the exported attribute `_COLOR1` (its r + g + b stays at or below 1 on map tiles, as weights do). See weights.source and weights.vertex for this material's own vertices.",
            "result": "each layer's shaded result is multiplied by its weight and the four are added; a layer whose weight is 0 is not sampled"},
        "macro": {"uv_set": "selected per map by lookupuvset (f354f896), tinttextureuvset (39e5683c) and tintbumptextureuvset (227a4928): 1 = TEXCOORD_0, 2 = TEXCOORD_1, 3 = TEXCOORD_2 (paired with clamplookuptexture / clamptinttexture / clamptintbumptexture)", "tint": tex(16), "tint_normal": tex(8), "grass_mask": tex(3), "note": "section-wide maps (one 512 m section per texture): colour variation, large-scale normal, grass placement mask"},
        "detail_uv": {"default": "each layer's uv_set, uv_scale and uv_offset come from the material's constants (4344d2cc = scale and offset of the first UV set, 9ecaaa1e of the second, 724bed95 = which set each layer uses); on most map section tiles that is TEXCOORD_0 * 128 (world-planar, one repeat per 4 m; 64 was assumed until 2026-11-24). Without the constants: `recommended` follows this material's measured mapping (`uv_fit`): set pieces and rock formations using these shaders have their own UV0 (about 35 m per unit on the street-trash grounds), usually with a planar TEXCOORD_1 at 3 m per unit", "alt_uv_set": alt_uv, "note": "The pixel program picks each layer's UV by 724bed95: 1 = the first set, 2 = the second (the same code in all nine variants whose programs were compared, `uv3` ones included). The second set is TEXCOORD_1 by its density: about 3 to 6 m per unit on every variant over 14 tiles, like TEXCOORD_0 x 128 (4 m), while TEXCOORD_2 is 40 to 100 m per unit; medium confidence, the mesh programs that feed the inputs could not be read. Until 2026-11-24 the `uv3` variant 27e5c49d was given TEXCOORD_2 here. 'fixuv1' (b21f1ba5): the second set is taken as unused, so that variant tiles from position. Constants 26cc8f94 / f3ec7ec9 scale the per-layer detail Texture2DArray (0cd27763), and dot(weights, b43d042b) > 0.01 gates a triplanar slope-blended 8x8 terrain-grid overlay"},
        "vertex_color_channels": {"_COLOR1": "rgb = layer weights for layers 0, 1, 2 (the remainder is layer 3), a = how much they replace the lookup texture's weights", "_COLOR0": "rgb = a vertex tint (stored sRGB), a = its blend amount; from the shader code, not applied by the exporter"},
        "texcoord_2": "third macro UV set selected when lookupuvset / tinttextureuvset / tintbumptextureuvset == 3 (in uv3 variants tintbumptexture also switches to the second tangent frame attr9.xyzw); a copy of TEXCOORD_0 on most 61e09df7 primitives, constant elsewhere",
        "height_blend": {
            "source": "shader code: the main deferred pixel program of standard_uber_4lyr_dpm_dm_hbb, verified across shader disassembly and material constants (high confidence)",
            "height": "h[k] = B channel of layer k's data map, sampled with the layer's UV",
            "steps": [
                "a[k] = max(0.01, (h[k] - 03754af2[k]) * b2339a6c[k])        (per-layer height offset and scale; usually 0 and 1)",
                "b[k] = saturate(a[k] * w[k] * fade)                            (w = the layer weights; fade is a distance term, 1 nearby)",
                "c[k] = b[k] / max(b[0], b[1], b[2], b[3])                      (normalised against the maximum of the four layers)",
                "p[k] = 20 - 19 * saturate((blendsoftness[k] - 0.2) * 1.754)    (exponent: 20 at softness 0.2 or less, 1 at 0.77 or more)",
                "d[k] = pow(c[k], p[k]) - 0.001",
                "W[k] = saturate(d[k] / (d[0] + d[1] + d[2] + d[3]))",
                "final[k] = f24b51f2[k] * W[k] + (1 - sum over j of f24b51f2[j] * W[j]) * w[k]"
            ],
            "switch": "f24b51f2[k] is 0 or 1 per layer: with 0 on all four layers (the usual case: 49 of 57 materials on 14 tiles) the weights stay as they are and no height blend happens",
            "constants": "per layer, in params.per_layer of this material: 03754af2, b2339a6c, blendsoftness, f24b51f2",
            "not_read": "the distance fade term; see `variant` for what holds on this material's shader"
        },
        "data_map_channels": {"a": "tint mask of the layer: how much of the tint colour replaces the layer colour (the shader can use 1 - a instead, by a material constant)", "b": "height, for the height-based blend (see height_blend) and 35-step parallax occlusion mapping on layers 0-1; also overlay-blended with the detail array's blue channel", "g": "roughness (accumulated per layer, modulated by the detail array and specular anti-aliasing, exported as smoothness 1 - (roughness + spec_AA) to GBuffer1.R)", "r": "not read by the programs that were read", "source": "shader code (confirmed from standard_uber_4lyr_dpm_dm_hbb GBuffer export)"},
        "detail_array": {"texture": tex(6), "use": "a texture array (0cd27763) sampled once per layer after the layer's colour with scale 26cc8f94 / f3ec7ec9; the slice is a per-layer constant, red and green are a detail normal (x2 - 1), blue (around 0.5) brightens or darkens the layer colour and modulates height and roughness", "source": "shader code (standard_uber_4lyr / standard_uber_4lyr_dpm_dm_hbb); high confidence"},
        "tint": "not applied by the exporter. From the shader code, per layer: the layer colour is mixed towards a tinted colour by the data map's alpha (the tint mask); the tinted colour combines the vertex tint (_COLOR0 rgb, scaled by verttintintensity[k]) and the section's tint texture (macro.tint, scaled by tintintensity[k]) with the layer colour's luminance (weights 0.2125, 0.7154, 0.0721), blended by tintblendamount[k]. Several branches chosen by constants were not resolved, so there is no single formula to apply yet",
        "confidence": {"slots": "high (recovered names)", "data_map_pairing": "high (shader code: each data map is sampled with its layer's colour and normal map)", "weights_uv": "high", "channel_rgb_to_layer012": "high (shader code)", "layer3_remainder": "high (shader code)", "detail_uv_scale": "low"},
        "note": "Slots, pairing, channel order and the remainder rule are confirmed from shader code (one deferred pixel program); the UV scales and the height blend are still from recovered names and UV/seam statistics. Normal maps: DirectX green.",
    })
}

#[cfg(test)]
mod paint_tests {
    use super::*;

    #[test]
    fn family_names_match_their_hashes() {
        for (h, name, class, _) in FAMILIES {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), *h, "{name}");
            // emissive when the shader carries an emissivetex input (`*emissive*`
            // and `standard_vehicle_adverts`), excluding runtime-heat-only brake discs
            let expects_emissive = (name.contains("emissive") && *name != "standard_vehicle_2lyr_emissive_brakedisc_inst") || *name == "standard_vehicle_adverts";
            assert_eq!(*class == "emissive", expects_emissive, "{name} is labelled {class}");
        }
        let mut hashes: Vec<_> = FAMILIES.iter().map(|f| f.0).collect();
        hashes.sort();
        hashes.dedup();
        assert_eq!(hashes.len(), FAMILIES.len());
    }

    #[test]
    fn relabelled_families() {
        let alpha = [0, 0, 0, 0, 2, 0, 0, 0];
        for (h, class, shader) in [
            ("d9ec330c", "alpha", "standard_alpha_inst"),
            ("5b775918", "alpha", "standard_anisotropy_dirt_alpha"),
            ("e3ba3129", "alpha", "standard_alpha"),
            ("60643f2e", "emissive", "signs_emissive_inst"),
            ("3a09c775", "emissive", "standard_emissive_layer_pxm_inst"),
            ("db8b21bd", "emissive", "standard_emissive_layer_alpha"),
        ] {
            let c = classify(h, &alpha);
            assert_eq!((c["class"].as_str(), c["shader"].as_str(), c["alpha_mode"].as_str()), (Some(class), Some(shader), Some("BLEND")), "{h}");
            assert_eq!(gltf_fields(&c, true)["emissiveFactor"].is_null(), class != "emissive", "{h}");
        }
    }

    #[test]
    fn paint_hex() {
        assert_eq!(parse_paint("ffffff"), Some([1.0, 1.0, 1.0]));
        assert_eq!(parse_paint("#ff000000").map(|c| c[0]), Some(0.0));
        let c = parse_paint("0x00808080").unwrap();
        assert!((c[0] - 0.2158).abs() < 1e-3);
        assert_eq!(parse_paint("fff"), None);
        assert_eq!(parse_paint("zzzzzz"), None);
    }

    #[test]
    fn four_layer_variants() {
        let entries: Vec<Value> = vec![json!({"param": 14, "png": "t14.png", "status": "ok"})];
        // all 18 variants are described, with the same slots; the hashes are the names' hashes
        for (hash, suffix, _) in FOUR_LAYER {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(&format!("standard_uber_4lyr{suffix}"))), hash);
            let l = layers(hash, &entries).unwrap();
            assert_eq!((l["family"].as_str(), l["layers"][0]["colour"]["png"].as_str()), (Some("four_layer"), Some("t14.png")));
            assert_eq!(classify(hash, &[0; 8])["class"], "terrain_multilayer");
        }
        // a disassembled variant with uv3 + dfm: high confidence, uv3 keeps the second UV set, both differences decoded
        let v = &layers("40497278", &entries).unwrap();
        assert_eq!((v["variant"]["confidence"].as_str(), v["variant"]["differences"].as_array().map(Vec::len), v["detail_uv"]["alt_uv_set"].as_str()), (Some("high"), Some(2), Some("TEXCOORD_1")));
        assert!(v["variant"]["height_blend"].as_str().unwrap().starts_with("as described"));
        assert!(v["variant"]["differences"][0].as_str().unwrap().contains("tintbumptextureuvset"));
        assert!(v["variant"]["differences"][1].as_str().unwrap().contains("bbd20f53"));
        // non-dpm hbb variants have height-blend always on; non-hbb variants omit it; mud/hbo/pxm/spx are decoded
        assert!(layers("4a579bbf", &entries).unwrap()["variant"]["height_blend"].as_str().unwrap().contains("always on"));
        let base = &layers("88a32075", &entries).unwrap()["variant"];
        assert!(base["height_blend"].as_str().unwrap().contains("confirmed absent") && base["program"].as_str().unwrap().contains("disassembled"));
        assert_eq!((base["confidence"].as_str(), base["shader"].as_str()), (Some("high"), Some("standard_uber_4lyr")));
        assert!(layers("6f968246", &entries).unwrap()["variant"]["differences"][0].as_str().unwrap().contains("ad2f2d78"));
        assert!(layers("d5bdc029", &entries).unwrap()["variant"]["differences"][0].as_str().unwrap().contains("552311cb"));
        assert!(layers("360e396b", &entries).unwrap()["variant"]["differences"][0].as_str().unwrap().contains("single-step parallax"));
    }

    #[test]
    fn four_layer_slots() {
        let entries: Vec<Value> = [14usize, 15, 4, 2, 16].iter().map(|&p| json!({"param": p, "png": format!("t{p}.png"), "status": "ok"})).collect();
        let l = layers("61e09df7", &entries).unwrap();
        assert_eq!(l["layers"][0]["colour"]["png"], "t14.png");
        assert_eq!(l["layers"][0]["normal"]["png"], "t15.png");
        assert_eq!(l["layers"][0]["data"]["png"], "t4.png");
        assert_eq!(l["layers"][3]["colour"]["param"], 13);
        assert_eq!(l["layers"][3]["colour"]["status"], "no texture bound");
        assert_eq!(l["weights"]["texture"]["png"], "t2.png");
        // stitches: only clothing shaders with a third UV set; vertices away from the rest point are on seams
        let muv = format!("{:08x}", crate::meta7a::joaat("ped_standard_muv_secmo"));
        let x = stitches(&muv, [[2.33f32, 0.53], [2.334, 0.531], [0.5, -3.0], [-0.5, 7.0], [2.33, 0.53], [f32::NAN, 0.0]].into_iter()).unwrap();
        assert_eq!((x["vertices"].as_u64(), x["vertices_at_rest"].as_u64(), x["vertices_on_seams"].as_u64(), x["has_stitches"].as_bool()), (Some(5), Some(3), Some(2), Some(true)));
        assert_eq!((x["rest_uv"][0].as_f64(), x["rest_uv"][1].as_f64(), x["textures"]["colour"].as_str()), (Some(2.33), Some(0.53), Some("ped_stitches_d")));
        let x = stitches(&muv, [[0.72f32, 0.54]; 3].into_iter()).unwrap();
        assert_eq!((x["has_stitches"].as_bool(), x["vertices_on_seams"].as_u64()), (Some(false), Some(0)));
        assert!(stitches(&muv, std::iter::empty()).is_none());
        assert!(stitches(&format!("{:08x}", crate::meta7a::joaat("standard")), [[0.5f32, 0.0]].into_iter()).is_none());
        assert_eq!((l["height_blend"]["steps"].as_array().map(Vec::len), l["detail_array"]["texture"]["param"].as_u64()), (Some(7), Some(6)));
        assert!(l["data_map_channels"]["b"].as_str().unwrap().starts_with("height") && l["tint"].as_str().unwrap().starts_with("not applied"));
        // where the weights come from, measured on the material's vertices
        let mut v = l.clone();
        four_layer_vertex_weights(&mut v, [[10u8, 20, 30, 255], [0, 0, 0, 255]].into_iter());
        assert_eq!((v["weights"]["source"].as_str(), v["weights"]["vertex"]["alpha_1"].as_f64(), v["weights"]["vertex"]["vertices"].as_u64()), (Some("vertex colours"), Some(1.0), Some(2)));
        let mut v = l.clone();
        four_layer_vertex_weights(&mut v, [[0u8, 0, 0, 0], [200, 200, 0, 255], [0, 0, 0, 128], [0, 0, 0, 0]].into_iter());
        assert_eq!((v["weights"]["source"].as_str(), v["weights"]["vertex"]["alpha_0"].as_f64(), v["weights"]["vertex"]["rgb_sum_over_1"].as_f64()), (Some("mixed: per vertex"), Some(0.5), Some(0.25)));
        let mut v = l.clone();
        four_layer_vertex_weights(&mut v, std::iter::empty());
        assert!(v["weights"]["source"].is_null());
        // layer UVs from the material's constants: layer 1 uses the second set
        let c4 = |hash: &str, v: [f32; 4]| crate::drawable::ShaderConst { hash: hash.into(), desc: String::new(), offset: 0, values: Some(v), buffer: 7, count: 4, ty: None };
        let sh = crate::drawable::Shader { index: 0, record_off: 0, name_hash: "61e09df7".into(), param_hashes: vec![], textures: vec![], flags: vec![],
            constants: vec![c4("4344d2cc", [128.0, 128.0, 0.0, 0.0]), c4("9ecaaa1e", [1.0, 2.0, 0.5, 0.0]), c4("724bed95", [1.0, 2.0, 1.0, 1.0])] };
        let m = multilayer(&sh, &entries, || Value::Null).unwrap();
        assert_eq!((m["layers"][0]["uv_set"].as_str(), m["layers"][0]["uv_scale"].as_f64(), m["layers"][0]["uv_source"].as_str()), (Some("TEXCOORD_0"), Some(128.0), Some("material constants")));
        assert_eq!((m["layers"][1]["uv_set"].as_str(), m["layers"][1]["uv_scale"][1].as_f64(), m["layers"][1]["uv_offset"][0].as_f64()), (Some("TEXCOORD_1"), Some(2.0), Some(0.5)));
        assert_eq!(m["detail_uv"]["recommended"]["scale"].as_f64(), Some(128.0));
        // without the constants the assumed values stay and say so
        assert_eq!((l["layers"][0]["uv_scale"].as_f64(), l["layers"][0]["uv_source"].as_str().map(|s| s.starts_with("assumed"))), (Some(128.0), Some(true)));
        // constants: float4s per layer, the UV transforms and scalars with the material
        let k = |hash: &str, count: u8, v: [f32; 4]| crate::drawable::ShaderConst { hash: hash.into(), desc: String::new(), offset: 0, values: Some(v), buffer: 7, count, ty: None };
        let p = four_layer_params(&[k("4344d2cc", 4, [128.0, 128.0, 0.0, 0.0]), k("0f0f0f0f", 4, [1.0, 0.7, 0.2, 1.0]), k("0e0e0e0e", 1, [3.0, 0.0, 0.0, 0.0])]);
        assert_eq!((p["per_layer"][1]["0f0f0f0f"].as_f64().map(|x| (x * 10.0).round()), p["per_layer"][0].as_object().map(|o| o.len())), (Some(7.0), Some(1)));
        assert_eq!((p["material"]["uv0scalebias (4344d2cc)"][0].as_f64(), p["material"]["0e0e0e0e"].as_f64()), (Some(128.0), Some(3.0)));
        assert_eq!((l["weights"]["channels"]["remainder"].as_str(), l["confidence"]["layer3_remainder"].as_str()), (Some("layer3"), Some("high (shader code)")));
        assert!(l["weights"]["vertex_override"].as_str().unwrap().contains("COLOR_1") && l["data_map_channels"]["a"].as_str().unwrap().starts_with("tint mask"));
        assert_eq!(l["macro"]["tint"]["png"], "t16.png");
        assert!(layers("b21f1ba5", &entries).unwrap()["detail_uv"]["alt_uv_set"].is_null());
        assert_eq!(layers("27e5c49d", &entries).unwrap()["detail_uv"]["alt_uv_set"], "TEXCOORD_1");
    }

    fn prim(f: impl Fn(f32, f32) -> [[f32; 2]; 2]) -> crate::gltf::TriPrim {
        let mut positions = Vec::new();
        let (mut u0, mut u1) = (Vec::new(), Vec::new());
        for i in 0..10 {
            for j in 0..10 {
                let (x, y) = (i as f32 * 3.0, j as f32 * 2.0);
                positions.push([x, y, 0.0]);
                let t = f(x, y);
                u0.push(t[0]);
                u1.push(t[1]);
            }
        }
        crate::gltf::TriPrim {
            name: String::new(), positions, normals: None, tangents: None, uvs: vec![u0, u1], colors: None, colors1: None, regions: None, tint: None,
            indices: vec![], material: Some(0), joints: None, weights: None, joints1: None, weights1: None, morphs: Vec::new(),
        }
    }

    #[test]
    fn uv_fit_detail() {
        // section tile: UV0 = position / 512
        let tile = prim(|x, y| [[x / 512.0, y / 512.0], [0.0, 0.0]]);
        let f = uv_fit([&tile].into_iter());
        assert_eq!(f[0]["planar"], true);
        assert!((f[0]["metres_per_unit"][0].as_f64().unwrap() - 512.0).abs() < 1.0);
        assert_eq!(f[1]["constant"], true);
        assert_eq!(four_layer_detail_uv(&f)["section_tile"], true);
        // set piece: UV0 local at 35 m, UV1 planar at 3 m
        let piece = prim(|x, y| [[x / 35.0, y / 35.0], [x / 3.0, -y / 3.0]]);
        let r = four_layer_detail_uv(&uv_fit([&piece].into_iter()));
        assert_eq!(r["uv"], "TEXCOORD_1");
        // nothing planar at a detail scale: from position
        let odd = prim(|x, y| [[(x * y).sin(), x.cos()], [(x * 7.0).sin(), (y * 5.0).cos()]]);
        assert_eq!(four_layer_detail_uv(&uv_fit([&odd].into_iter()))["uv"], "position");
    }

    #[test]
    fn prop_two_layer_slots() {
        let entries: Vec<Value> = [0usize, 4, 6, 8, 10].iter().map(|&p| json!({"param": p, "png": format!("t{p}.png"), "status": "ok"})).collect();
        let l = layers("89c8fe07", &entries).unwrap();
        assert_eq!(l["layers"][0]["colour"]["png"], "t0.png");
        assert_eq!(l["layers"][0]["normal"]["png"], "t6.png");
        assert_eq!(l["layers"][1]["colour"]["png"], "t4.png");
        assert_eq!(l["layers"][1]["normal"]["png"], "t10.png");
        assert_eq!(l["overlay"]["colour_alpha"]["png"], "t8.png");
        assert_eq!(l["overlay"]["uv_set"], "TEXCOORD_2");
        assert!(l["prop_2lyr"].is_object());
        assert_eq!((l["layers"][0]["weight"].as_str(), l["layers"][1]["weight"].as_str()), (Some("1 - w"), Some("w")));
        assert_eq!(layers("b217b263", &entries).unwrap()["layers"][1]["weight"], "w");
        assert_eq!(layers("b217b263", &entries).unwrap()["overlay"]["uv_set"], "TEXCOORD_2");
        assert!(l["blend"]["inputs"]["c"].as_str().unwrap().starts_with("_COLOR1.r"));
    }

    #[test]
    fn two_layer_blend_from_constants() {
        // a pipe stack's prop_2lyr_batch material: intensity 0.4, offset 0.3, softness 0.3, mask = blue
        let k = |hash: &str, v: [f32; 4], count: u8| crate::drawable::ShaderConst { hash: hash.into(), desc: String::new(), offset: 0, values: Some(v), buffer: 7, count, ty: None };
        let s1 = |hash: &str, x: f32| k(hash, [x, 0.0, 0.0, 0.0], 1);
        let sh = crate::drawable::Shader { index: 0, record_off: 0, name_hash: "89c8fe07".into(), param_hashes: vec![], textures: vec![], flags: vec![],
            constants: vec![s1("cbc6c5b3", 0.3), s1("ba3b95db", 0.4), s1("29265d05", 0.3), k("59eb15c5", [0.0, 0.0, 1.0, 0.0], 4), s1("f208e5ee", 1.0), s1("f50070cc", 2.0), s1("d969fac9", 0.0), s1("d6de9e14", 0.0)] };
        let m = multilayer(&sh, &[], || Value::Null).unwrap();
        let b = &m["blend"];
        assert_eq!((b["params"]["blendintensity"].as_f64().map(|x| (x * 10.0).round()), b["params"]["mask_weights"][2].as_f64()), (Some(4.0), Some(1.0)));
        let r = &b["resolved"];
        assert_eq!((r["h"].as_str(), r["k"].as_str(), r["w"].as_str()), (Some("1 - (M.b)"), Some("11.1111"), Some("saturate(s x 0.4 + 0.3)")));
        assert_eq!(r["mask_uv"], "TEXCOORD_1");
        assert!(b["inputs"]["b"].as_str().unwrap().contains("+0x3E of the 64-byte batch instance record"));
        // softness 1: no sharpening; the layer-2 alpha switch multiplies in lyr1diffusetex.a
        let sh = crate::drawable::Shader { constants: vec![s1("cbc6c5b3", 1.0), s1("ba3b95db", 1.0), s1("29265d05", 0.0), s1("d6de9e14", 1.0)], ..sh };
        let r = &multilayer(&sh, &[], || Value::Null).unwrap()["blend"]["resolved"];
        assert_eq!((r["s"].as_str(), r["w"].as_str()), (Some("t"), Some("saturate(s x 1 + 0) x lyr1diffusetex.a")));
        // no constants: the general text only
        let sh = crate::drawable::Shader { constants: vec![], ..sh };
        assert!(multilayer(&sh, &[], || Value::Null).unwrap()["blend"]["resolved"].is_null());
    }

    #[test]
    fn vehicle_classes() {
        let alpha = [0, 0, 0, 0, 2, 0, 0, 0];
        let opaque = [0, 0, 0, 0, 1, 0, 0, 0];
        // lamp lenses blend; reflectors are chrome, not paint; tyres rubber
        let lens = classify("389206d1", &alpha);
        assert_eq!((lens["class"].as_str(), lens["alpha_mode"].as_str()), (Some("glass"), Some("BLEND")));
        let refl = classify("03b27476", &opaque);
        assert_eq!((refl["class"].as_str(), refl["stand_in"].as_str()), (Some("opaque"), Some("chrome")));
        assert!(!is_paint("03b27476") && is_paint("4aa38282"));
        let tyre = classify("99ad6fc9", &opaque);
        assert_eq!(tyre["stand_in"], "rubber");
        assert!(is_tyre_shader("99ad6fc9") && is_tyre_shader("b994d670") && !is_tyre_shader("c5cdbdd2"));
        let g = gltf_fields(&tyre, false);
        assert_eq!(g["pbrMetallicRoughness"]["baseColorFactor"][0], 0.02);
        assert!(gltf_fields(&tyre, true)["pbrMetallicRoughness"]["baseColorFactor"].is_null());
        assert_eq!(classify("5a693bbe", &opaque)["class"], "emissive");
        assert_eq!(classify("4aa38282", &opaque)["stand_in"], Value::Null);
        let mask = classify("bd71bdbf", &alpha);
        assert_eq!(mask["stand_in"], "hidden");
        let g = gltf_fields(&mask, false);
        assert_eq!(g["alphaMode"], "MASK");
        assert_eq!(g["pbrMetallicRoughness"]["baseColorFactor"][3], 0.0);
        assert!(g["emissiveFactor"].is_null());
        assert_eq!(classify("fc34f08b", &opaque)["stand_in"], "hidden");
        assert_eq!(classify("e68a4a98", &opaque)["stand_in"], "gunmetal");
        let rim = gltf_fields(&json!({"class": "opaque", "alpha_mode": "OPAQUE", "stand_in": "rim"}), false);
        assert_eq!(rim["pbrMetallicRoughness"]["metallicFactor"], 1.0);
        let trim = gltf_fields(&json!({"class": "opaque", "alpha_mode": "OPAQUE", "stand_in": "trim"}), false);
        assert_eq!(trim["pbrMetallicRoughness"]["metallicFactor"], 0.0);
        assert_eq!(trim["pbrMetallicRoughness"]["baseColorFactor"][3], 1.0);
    }

    #[test]
    fn emissive_fields() {
        let m = gltf_fields(&json!({"class": "emissive", "alpha_mode": "OPAQUE"}), true);
        assert_eq!(m["emissiveTexture"], "base");
        assert_eq!(m["emissiveFactor"], json!([1.0, 1.0, 1.0]));
    }

    #[test]
    fn emissive_multiplier_hash() {
        assert_eq!(format!("{:08x}", crate::names::joaat_exact("emissivemultiplier")), EMISSIVE_MULTIPLIER_PARAM);
    }

    #[test]
    fn emissive_strength_from_multiplier() {
        let lit = |m: Option<f32>| {
            let mut g = gltf_fields(&json!({"class": "emissive", "alpha_mode": "OPAQUE"}), true);
            let e = EmissiveStrength::from_multiplier(m);
            e.apply(&mut g);
            (e, g)
        };
        // glass railings (5): dim, all in the factor, no extension
        let (e, g) = lit(Some(5.0));
        assert_eq!((e.source, e.strength), ("multiplier", 0.05));
        assert_eq!(g["emissiveFactor"], json!([0.05f32, 0.05f32, 0.05f32]));
        assert!(g["extensions"].is_null());
        // a bulb (628) and an LED sign (3225.8): factor 1, the rest in the extension
        for (m, s) in [(628.0f32, 6.28f32), (3225.8, 32.258)] {
            let (e, g) = lit(Some(m));
            assert!((e.strength - s).abs() < 1e-4, "{m}");
            assert_eq!(g["emissiveFactor"], json!([1.0, 1.0, 1.0]));
            assert_eq!(g["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"], json!(e.strength));
        }
        // 0: switched on at run time, kept lit at strength 1
        let (e, g) = lit(Some(0.0));
        assert_eq!((e.source, e.strength, e.multiplier), ("runtime", 1.0, Some(0.0)));
        assert_eq!(g["emissiveFactor"], json!([1.0, 1.0, 1.0]));
        assert!(g["extensions"].is_null());
        // none, negative or not finite: strength 1
        for m in [None, Some(-3.0), Some(f32::NAN), Some(f32::INFINITY)] {
            let e = EmissiveStrength::from_multiplier(m);
            assert_eq!((e.source, e.strength), ("default", 1.0), "{m:?}");
        }
        // over 10 000 nits: capped
        let e = EmissiveStrength::from_multiplier(Some(50_000.0));
        assert_eq!((e.source, e.strength, e.extension()), ("capped", EMISSIVE_MAX_STRENGTH, Some(EMISSIVE_MAX_STRENGTH)));
        assert_eq!(e.json()["multiplier"], json!(50_000.0));
        // tint: a dim tinted light keeps its colour in the factor; black,
        // negative or short tints are ignored
        let e = EmissiveStrength::from_multiplier(Some(50.0)).with_tint(Some(&[0.2, 0.4, 1.0]));
        assert_eq!(e.factor_rgb(), [0.1, 0.2, 0.5]);
        assert_eq!(e.json()["tint"], json!([0.2f32, 0.4f32, 1.0f32]));
        for t in [&[0.0f32, 0.0, 0.0][..], &[-1.0, 0.5, 0.5], &[0.5, 0.5], &[f32::NAN, 1.0, 1.0]] {
            assert_eq!(EmissiveStrength::from_multiplier(Some(50.0)).with_tint(Some(t)).tint, None, "{t:?}");
        }
    }

    #[test]
    fn four_layer_tint_formula() {
        let k = |hash: &str, v: [f32; 4], count: u8| crate::drawable::ShaderConst { hash: hash.into(), desc: String::new(), offset: 0, values: Some(v), buffer: 7, count, ty: None };
        let mut consts = vec![
            k("8e3fb0aa", [0.0, 1.0, 0.0, 0.0], 4), k("db26e4de", [2.0, 3.0, 0.0, 1.0], 4), k("1caef69a", [1.0, 1.0, 1.0, 0.0], 4), k("b1c84936", [1.0, 0.0, 0.0, 0.0], 4),
            k("81bc5bca", [1.0, 1.5, 1.0, 0.0], 4), k("896d1e47", [1.0, 1.0, 0.0, 1.0], 4), k("3fb2b8f7", [1.0, 0.0, 0.0, 0.0], 1), k("834fb13b", [0.0; 4], 1),
        ];
        let mut l = json!({});
        // a switch is missing: nothing is written
        four_layer_tint(&mut l, &consts);
        assert!(l["tint_formula"].is_null());
        consts.push(k("abe2c64d", [1.0, 0.0, 0.0, 0.0], 1));
        four_layer_tint(&mut l, &consts);
        let p = &l["tint_formula"]["per_layer"];
        // layer 0: luminance texture tint with a blend amount, so the mask is inverted; multiply vertex tint
        assert_eq!((p[0]["mask"].as_str(), p[0]["vertex_tint"].as_str(), p[0]["texture_tint"].as_str(), p[0]["texture_tint_amount"].as_str()), (Some("1 - a"), Some("multiply"), Some("luminance"), Some("saturate(a x 1)")));
        // layer 1: multiply texture tint keeps the mask; layer 2: no intensity and no mask scale; layer 3: no blend amount, no vertex intensity
        assert_eq!((p[1]["mask"].as_str(), p[1]["vertex_tint"].as_str(), p[1]["texture_tint"].as_str()), (Some("a"), Some("luminance"), Some("multiply")));
        assert_eq!((p[2]["vertex_tint"].as_str(), p[2]["texture_tint"].as_str(), p[3]["vertex_tint"].as_str(), p[3]["texture_tint"].as_str()), (Some("off"), Some("off"), Some("off"), Some("off")));
        assert_eq!((l["tint_formula"]["steps"].as_array().map(Vec::len), l["tint_formula"]["switches"]["vertex tint on (3fb2b8f7)"].as_f64()), (Some(7), Some(1.0)));
        // the blend amount as a number when the material does not scale it by the mask
        consts.last_mut().unwrap().values = Some([0.0; 4]);
        four_layer_tint(&mut l, &consts);
        assert_eq!(l["tint_formula"]["per_layer"][0]["texture_tint_amount"].as_f64(), Some(1.0));
    }

    #[test]
    fn weapon_speculartex2_is_wear_not_metal() {
        let w = slot_role_in("e68a4a98", "739e3d0d").unwrap();
        assert!(w.contains("wear") && w.contains("not a metal mask"));
        let ws = slot_role_in("e68a4a98", "c6f46e79").unwrap();
        assert!(ws.contains("abrasion"));
        // all ped_standard_muv variants resolve speculartex & speculartex2
        let muv = format!("{:08x}", crate::meta7a::joaat("ped_standard_muv"));
        let muv_secmo = format!("{:08x}", crate::meta7a::joaat("ped_standard_muv_secmo"));
        for h in [muv.as_str(), muv_secmo.as_str()] {
            let cs = slot_role_in(h, "c6f46e79").unwrap();
            assert!(cs.contains("curvature") && cs.contains("abrasion"), "{h}");
            let cs2 = slot_role_in(h, "739e3d0d").unwrap();
            assert!(cs2.contains("speculartex2"), "{h}");
        }
        assert_eq!(slot_role_in("e3ba3129", "739e3d0d"), slot_role("739e3d0d"));
        assert_eq!(slot_role_in("e68a4a98", "c8e8c282"), slot_role("c8e8c282"));
    }

    #[test]
    fn stitches_and_four_layer_channels_decoded() {
        let muv = format!("{:08x}", crate::meta7a::joaat("ped_standard_muv"));
        let s = stitches(&muv, [[0.1f32, 0.2], [0.5, 1.5]].into_iter()).unwrap();
        let third = s["textures"]["third_channels"].as_str().unwrap();
        assert!(third.contains("R = metallic") && third.contains("G = roughness") && third.contains("sampled by ped_standard_muv"));
        let l = layers("61e09df7", &[]).unwrap();
        let g = l["data_map_channels"]["g"].as_str().unwrap();
        assert!(g.starts_with("roughness") && g.contains("GBuffer1.R"));
    }

    #[test]
    fn two_layer_data_channels_and_slots_decoded() {
        let l = layers("89c8fe07", &[]).unwrap();
        let a = l["data_channels"]["two_channel"].as_str().unwrap();
        let b = l["data_channels"]["data"].as_str().unwrap();
        assert!(a.contains("metallic") && a.contains("roughness"));
        assert!(b.contains("detail mask") && b.contains("floor(G * 16)") && b.contains("cavity") && b.contains("tint mask"));
        assert_eq!(l["confidence"]["data_channels"], "high (shader code: standard_2lyr and prop_2lyr_batch pixel programs)");
        assert_eq!(l["prop_2lyr"]["slot_names"]["p11"], "controltexturetex");
        assert!(l["vertex_color1_channels"]["g"].as_str().unwrap().contains("max(0, w - g)"));
    }

    #[test]
    fn vehicle_shader_families_hashes_and_classes() {
        for &(hash, name, _, _) in FAMILIES {
            if name.starts_with("standard_vehicle") || name == "windshield_wipermask" {
                assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), hash, "hash mismatch for {name}");
            }
        }
        assert_eq!(classify("f3ad0561", &[0, 0, 0, 0, 1])["class"], "opaque");
        assert_eq!(classify("4f1964cc", &[0, 0, 0, 0, 1])["stand_in"], "chrome");
        assert_eq!(classify("42ac0460", &[0, 0, 0, 0, 1])["stand_in"], "rubber");
        assert_eq!(classify("b994d670", &[0, 0, 0, 0, 1])["stand_in"], "rubber");
        assert_eq!(classify("0e371966", &[0, 0, 0, 0, 2])["class"], "glass");
        assert_eq!(classify("4917c9a9", &[0, 0, 0, 0, 2])["class"], "window");
        assert_eq!(classify("886e660c", &[0, 0, 0, 0, 2])["class"], "window");
        assert_eq!(classify("0b11a70e", &[0, 0, 0, 0, 1])["class"], "opaque");
        assert_eq!(classify("17f62112", &[0, 0, 0, 0, 1])["class"], "emissive");
        assert!(is_wheel_rim_shader("c5cdbdd2") && is_wheel_rim_shader("570fcace"));
        assert!(is_tyre_shader("99ad6fc9") && is_tyre_shader("b994d670") && is_tyre_shader("42ac0460"));
        assert!(is_paint("697bdce1") && is_paint("3f30e16e") && !is_paint("a60379a6"));
    }

    #[test]
    fn retail_pbr_shading_models_and_extensions() {
        let opaque = [0, 0, 0, 0, 1, 0, 0, 0];
        let alpha = [0, 0, 0, 0, 2, 0, 0, 0];
        // Deferred PBR shading model IDs verified against PS_MIRROR_PBR_MATERIAL_* (0..29)
        assert_eq!(classify("89a1cf72", &opaque)["shading_model"], json!({"id": 21, "name": "EYE"}));
        assert_eq!(classify("379efcef", &opaque)["shading_model"], json!({"id": 29, "name": "SKIN"}));
        assert_eq!(classify("8f4813d5", &alpha)["shading_model"], json!({"id": 28, "name": "BLURTRANSMISSION"}));
        assert_eq!(classify("a65e1613", &opaque)["shading_model"], json!({"id": 1, "name": "CLEARCOAT"}));
        assert_eq!(classify("0ba8f32e", &opaque)["shading_model"], json!({"id": 17, "name": "CLEARCOAT_GLINTS"}));
        assert_eq!(classify("84027b84", &opaque)["shading_model"], json!({"id": 7, "name": "SHEEN"}));
        assert_eq!(classify("0b11a70e", &opaque)["shading_model"], json!({"id": 9, "name": "RETROREFLECTION"}));
        assert_eq!(classify("5f562f3f", &opaque)["shading_model"], json!({"id": 11, "name": "DIFFRACTION"}));
        assert_eq!(classify("07a9e517", &opaque)["shading_model"], json!({"id": 20, "name": "SHEEN_IRIDESCENCE"}));
        assert_eq!(classify("281e9287", &opaque)["class"], "opaque");
        assert_eq!(classify("f119f925", &opaque)["class"], "emissive");
        assert_eq!(classify("0b220a0d", &[0, 0, 0, 0, 4, 0, 0, 0])["class"], "decal");
        // Disassembled per-shader slot roles
        assert!(slot_role_in("89a1cf72", "c6f46e79").unwrap().contains("only G (roughness)"));
        assert!(slot_role_in("379efcef", "12f4ebeb").unwrap().contains("Overlay"));
        assert!(slot_role_in("0b11a70e", "d9511328").unwrap().contains("RETROREFLECTION"));
        // Cornea IOR from ped_standard_eye specularfresnel = -0.374 -> F0 = 0.02504 -> IOR = 1.376
        let eye_ior = fresnel_to_ior(-0.374).unwrap();
        assert!((eye_ior - 1.376).abs() < 0.005, "eye_ior={eye_ior}");
        assert_eq!(fresnel_to_ior(0.0), None);
        // apply_pbr_extensions: eye IOR, clearcoat+tex, fabric sheen, iridescence+tex, frosted transmission
        let k = |hash: &str, v: [f32; 4]| crate::drawable::ShaderConst {
            hash: hash.into(), desc: String::new(), offset: 0, values: Some(v), buffer: 7, count: 4, ty: None,
        };
        let mk_sh = |h: &str, constants| crate::drawable::Shader {
            index: 0, record_off: 0, name_hash: h.into(), param_hashes: vec![], textures: vec![], flags: vec![], constants,
        };
        // 1. Eye IOR
        let sh_eye = mk_sh("89a1cf72", vec![k("27b9b2fa", [-0.374, 0.0, 0.0, 0.0])]);
        let mut g = json!({});
        apply_pbr_extensions(&sh_eye, &classify("89a1cf72", &opaque), &[], &mut g);
        assert!((g["extensions"]["KHR_materials_ior"]["ior"].as_f64().unwrap() - 1.376).abs() < 0.005);
        // 2. Clearcoat + clearcoattex
        let sh_cc = mk_sh("a65e1613", vec![]);
        let mut g = json!({});
        let cc_entries = vec![json!({"param_hash": "dc7cd7b2", "status": "ok", "png": "textures/cc.png"})];
        apply_pbr_extensions(&sh_cc, &classify("a65e1613", &opaque), &cc_entries, &mut g);
        assert_eq!(g["extensions"]["KHR_materials_clearcoat"]["clearcoatFactor"], 1.0);
        assert_eq!(g["extensions"]["KHR_materials_clearcoat"]["clearcoatTexture"]["uri"], "textures/cc.png");
        // 3. Fabric sheen
        let sh_fab = mk_sh("84027b84", vec![
            k("803a49c2", [0.8, 0.0, 0.0, 0.0]),
            k("574b9ecb", [0.5, 0.25, 1.0, 0.0]),
            k("a1997d41", [0.65, 0.0, 0.0, 0.0]),
        ]);
        let mut g = json!({});
        apply_pbr_extensions(&sh_fab, &classify("84027b84", &opaque), &[], &mut g);
        assert!((g["extensions"]["KHR_materials_sheen"]["sheenColorFactor"][0].as_f64().unwrap() - 0.4).abs() < 1e-4);
        assert!((g["extensions"]["KHR_materials_sheen"]["sheenRoughnessFactor"].as_f64().unwrap() - 0.65).abs() < 1e-4);
        // 4. Thin-film iridescence + iridescencetex
        let sh_ir = mk_sh("0e371966", vec![
            k("e2990fcc", [1.45, 0.0, 0.0, 0.0]),
            k("9e64d03b", [0.75, 0.0, 0.0, 0.0]),
        ]);
        let mut g = json!({});
        let ir_entries = vec![json!({"param_hash": "4a9601ba", "status": "ok", "png": "textures/ir.png"})];
        apply_pbr_extensions(&sh_ir, &classify("0e371966", &alpha), &ir_entries, &mut g);
        assert!((g["extensions"]["KHR_materials_iridescence"]["iridescenceIor"].as_f64().unwrap() - 1.45).abs() < 1e-3);
        assert_eq!(g["extensions"]["KHR_materials_iridescence"]["iridescenceThicknessMaximum"], 750.0);
        assert_eq!(g["extensions"]["KHR_materials_iridescence"]["iridescenceThicknessTexture"]["uri"], "textures/ir.png");
        // 5. Frosted glass blur transmission
        let sh_bt = mk_sh("8f4813d5", vec![]);
        let mut g = json!({});
        apply_pbr_extensions(&sh_bt, &classify("8f4813d5", &alpha), &[], &mut g);
        assert_eq!(g["extensions"]["KHR_materials_transmission"]["transmissionFactor"], 0.85);
        // 6. Newly added LOD wetness, ped LOD head, 2lyr fabric/anisotropy, iridescence decal, cutouts
        assert_eq!(classify("3f0e68ce", &opaque)["shading_model"], json!({"id": 29, "name": "SKIN"}));
        assert_eq!(classify("9a787b8e", &opaque)["shading_model"], json!({"id": 18, "name": "SHEEN_ANISOTROPY"}));
        assert_eq!(classify("93cc4270", &[0, 0, 0, 0, 4, 0, 0, 0])["shading_model"], json!({"id": 3, "name": "IRIDESCENCE"}));
        assert_eq!(classify("c18881f1", &[0, 0, 0, 0, 8, 0, 0, 0])["alpha_mode"], "MASK");
        assert_eq!(classify("5e1dcc16", &opaque)["shader"], "structure_lod_wetness");
        assert!(slot_role_in("5e1dcc16", "ffb38cd5").unwrap().contains("381999f3"));
        // 7. Weapon optic lens (`weapon_muv_alpha`, 348b6795) exports as optical glass
        let wopt = classify("348b6795", &alpha);
        assert_eq!(wopt["shader"], "weapon_muv_alpha");
        assert_eq!(wopt["class"], "glass");
        let wopt_gltf = gltf_fields(&wopt, false);
        assert_eq!(wopt_gltf["pbrMetallicRoughness"]["roughnessFactor"], 0.05);
        assert!(wopt_gltf["pbrMetallicRoughness"]["baseColorFactor"][3].as_f64().unwrap() < 0.5);
        // 8. Wave 2 disassembled slot roles: corrected interior cubemap/atlas, animated emissive distortion/3lyr, POM height, foliage, glass
        assert!(slot_role("6994ef3f").unwrap().contains("2x2 quadrant RGBA atlas"));
        assert!(slot_role("633aef4d").unwrap().contains("TextureCube"));
        assert!(slot_role("6f5ab90c").unwrap().contains("emissivedistortiontexture"));
        assert!(slot_role("5737dcca").unwrap().contains("b62a61fc"));
        assert!(slot_role("815bad47").unwrap().contains("micro-scratch"));
        assert!(slot_role_in("255417c3", "c6f46e79").unwrap().contains("alphapower"));
        assert!(slot_role_in("ea9cce3a", "739e3d0d").unwrap().contains("POM raymarch height channel"));
        assert!(slot_role_in("fa9cc069", "f151c063").unwrap().contains("wiper-arc"));
        assert_eq!(classify("255417c3", &[0, 0, 0, 0, 8, 0, 0, 0])["shading_model"], json!({"id": 5, "name": "TRANSLUCENCY"}));
        // 9. Bird feather & animal plumage shaders (`ped_standard_animal` ID 19, `ped_standard_cutout`, peafowl iridescence)
        assert_eq!(classify("295b85a9", &opaque)["shading_model"], json!({"id": 19, "name": "SHEEN_ANISOTROPY_SSS"}));
        let cut_bird = classify("a9dfb1e7", &[0, 0, 0, 0, 8, 0, 0, 0]);
        assert_eq!(cut_bird["shader"], "ped_standard_cutout");
        assert_eq!(cut_bird["alpha_mode"], "MASK");
        // Bird feather on `ped_standard_animal`: emits sheen from animalsheenblend/animalsheencolor + anisotropy
        let sh_eagle = mk_sh("295b85a9", vec![
            k("236d4ff4", [0.45, 0.0, 0.0, 0.0]),
            k("0046746c", [0.0627, 0.3216, 0.9333, 0.0]),
            k("ba8a371c", [-0.66, 0.0, 0.0, 0.0]),
        ]);
        let mut g = json!({});
        let an_entries = vec![json!({"param_hash": "25598509", "status": "ok", "png": "textures/aniso.png"})];
        apply_pbr_extensions(&sh_eagle, &classify("295b85a9", &opaque), &an_entries, &mut g);
        assert!((g["extensions"]["KHR_materials_sheen"]["sheenColorFactor"][2].as_f64().unwrap() - 0.42).abs() < 0.01);
        assert!((g["extensions"]["KHR_materials_anisotropy"]["anisotropyStrength"].as_f64().unwrap() - 0.66).abs() < 1e-3);
        assert_eq!(g["extensions"]["KHR_materials_anisotropy"]["anisotropyTexture"]["uri"], "textures/aniso.png");
        // Mammal coat on `ped_standard_animal` with animalsheenblend == 0 emits no sheen
        let sh_bear = mk_sh("295b85a9", vec![k("236d4ff4", [0.0, 0.0, 0.0, 0.0])]);
        let mut g = json!({});
        apply_pbr_extensions(&sh_bear, &classify("295b85a9", &opaque), &[], &mut g);
        assert!(g["extensions"].get("KHR_materials_sheen").is_none());
        // Indian Peafowl tail feather (`ped_standard_sheen_iridescence`): 1.60 um = 1600 nm + exponent 0.25
        let sh_peafowl = mk_sh("07a9e517", vec![
            k("e2990fcc", [1.22, 0.0, 0.0, 0.0]),
            k("9e64d03b", [1.60, 0.0, 0.0, 0.0]),
            k("44ca7f19", [0.25, 0.0, 0.0, 0.0]),
            k("803a49c2", [0.0, 0.0, 0.0, 0.0]),
        ]);
        let mut g = json!({});
        apply_pbr_extensions(&sh_peafowl, &classify("07a9e517", &[0, 0, 0, 0, 8, 0, 0, 0]), &[], &mut g);
        assert_eq!(g["extensions"]["KHR_materials_iridescence"]["iridescenceThicknessMaximum"], 1600.0);
        assert!((g["extras"]["iridescence_exponent"].as_f64().unwrap() - 0.25).abs() < 1e-4);
    }

    #[test]
    fn rg_pbr_spec_slot_covers_verified_standard_and_ped_and_excludes_special() {
        // Single-layer standard & non-skin/non-MUV ped shaders -> speculartex (c6f46e79)
        assert_eq!(rg_pbr_spec_slot("7574b09b"), Some("c6f46e79")); // ped_standard
        assert_eq!(rg_pbr_spec_slot("7dd2a845"), Some("c6f46e79")); // ped_standard_cloth
        assert_eq!(rg_pbr_spec_slot("a9dfb1e7"), Some("c6f46e79")); // ped_standard_cutout
        assert_eq!(rg_pbr_spec_slot("1f747353"), Some("c6f46e79")); // ped_standard_alpha
        assert_eq!(rg_pbr_spec_slot("295b85a9"), Some("c6f46e79")); // ped_standard_animal
        assert_eq!(rg_pbr_spec_slot("07a9e517"), Some("c6f46e79")); // ped_standard_sheen_iridescence
        assert_eq!(rg_pbr_spec_slot("e3ba3129"), Some("c6f46e79")); // standard_alpha
        assert_eq!(rg_pbr_spec_slot("a65e1613"), Some("c6f46e79")); // standard_clearcoat
        assert_eq!(rg_pbr_spec_slot("7d49797c"), Some("c6f46e79")); // standard_anisotropy
        assert_eq!(rg_pbr_spec_slot("f119f925"), Some("c6f46e79")); // standard_emissive_layer
        assert_eq!(rg_pbr_spec_slot("07fbe618"), Some("c6f46e79")); // weapon_standard
        assert_eq!(rg_pbr_spec_slot("338ef857"), Some("c6f46e79")); // standard_hair_accessory
        // Non-vehicle two-layer world/prop shaders -> lyr0materialatex (2bb2ede8)
        assert_eq!(rg_pbr_spec_slot("77d8ab27"), Some("2bb2ede8")); // standard_2lyr
        assert_eq!(rg_pbr_spec_slot("89c8fe07"), Some("2bb2ede8")); // prop_2lyr_batch
        // Excluded specialized / non-RG shaders
        assert_eq!(rg_pbr_spec_slot("210fbc6a"), None); // ped_standard_skin
        assert_eq!(rg_pbr_spec_slot("379efcef"), None); // ped_standard_head
        assert_eq!(rg_pbr_spec_slot("5ab0b830"), None); // ped_standard_skin_tattoo_bake
        assert_eq!(rg_pbr_spec_slot("89a1cf72"), None); // ped_standard_eye
        assert_eq!(rg_pbr_spec_slot("0b220a0d"), None); // ped_standard_eye_cap_decal
        assert_eq!(rg_pbr_spec_slot("d5ed50f4"), None); // ped_standard_muv
        assert_eq!(rg_pbr_spec_slot("1c43a65b"), None); // ped_standard_muv_alpha
        assert_eq!(rg_pbr_spec_slot("e68a4a98"), None); // weapon (layered wear)
        assert_eq!(rg_pbr_spec_slot("255417c3"), None); // trees_standard_wind
        assert_eq!(rg_pbr_spec_slot("4aa38282"), None); // standard_vehicle_2lyr
        assert_eq!(rg_pbr_spec_slot("412da645"), None); // standard_vehicle
        assert_eq!(rg_pbr_spec_slot("61e09df7"), None); // standard_uber_4lyr_dpm_dm_hbb
        assert_eq!(rg_pbr_spec_slot("bd5aae59"), None); // standard_4lyr
        assert_eq!(rg_pbr_spec_slot("7f3a6aa9"), None); // water_micro_geom
        assert_eq!(rg_pbr_spec_slot("97596162"), None); // standard_alpha_water
        assert_eq!(rg_pbr_spec_slot("5e1dcc16"), None); // structure_lod_wetness
        assert_eq!(rg_pbr_spec_slot("00000000"), None); // unknown hash
        // slot_role_in reflects verified RG layout on standard / ped_standard / 2lyr
        assert!(slot_role_in("7574b09b", "c6f46e79").unwrap().contains("R = metallic, G = linear roughness"));
        assert!(slot_role_in("77d8ab27", "2bb2ede8").unwrap().contains("R = metallic, G = linear roughness"));
        // Specialized slot roles remain intact
        assert!(slot_role_in("210fbc6a", "c6f46e79").unwrap().contains("translucency"));
        assert!(slot_role_in("d5ed50f4", "c6f46e79").unwrap().contains("curvature"));
    }
}
