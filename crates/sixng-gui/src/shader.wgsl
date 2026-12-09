// sixng viewer shaders: PBR-lite meshes (skinned, instanced), wireframe,
// debug lines, procedural surroundings (sky, sun, ground) and a ground shadow.

struct Frame {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    cam_pos: vec4<f32>,
    sun_dir: vec4<f32>,   // xyz towards the sun, w intensity
    sun_col: vec4<f32>,
    sky_top: vec4<f32>,   // w flake size of the body paint's coat
    sky_hor: vec4<f32>,   // w exposure
    mode: vec4<u32>,      // x view mode, y packed channel order (bit 8: ped skin detail off), z paint finish, w slot view
    paint1: vec4<f32>,    // primary paint colour (linear), w the vehicle's own paint roughness
    paint2: vec4<f32>,    // pearl colour (linear), w pearl amount
    misc: vec4<f32>,      // x wetness, y emissive boost, z time, w ambient
    misc2: vec4<f32>,     // x fog density, yzw secondary paint colour
    misc3: vec4<f32>,     // x tint palette on (1) / off (0), w the vehicle's own paint metalness
    prev_view_proj: mat4x4<f32>,
    jitter: vec4<f32>,    // body paint's coat: x clear coat intensity, y clear coat roughness, z flake orientation (0 = no flakes); w vehicle wear (0 to 1; < 0: each part's own amount, column 11 of its coat row)
    frame: vec4<f32>,     // x strand dither index, y, z the target's width and height in pixels (1e9 in the sun shadow pass, x then the strand widening factor, w the accumulation frame)
    light_vp: mat4x4<f32>, // the sun shadow map's view-projection (all zero: none)
};

struct Mat {
    base: vec4<f32>,
    flags: vec4<u32>,     // x has-bits (1 base 2 normal 4 packed 8 emissive, 64 base on the fourth UV set), y cls, z alpha (0 opaque 1 mask 2 blend), w gap in bits 0-1 (0 ok 1 low 2 flat), bit 2 = verified RG metallic/roughness in t_pk (R = metal, G = roughness, B/A unread), bit 8 = stand-in surface with metallic in bits 16-23 and roughness in bits 24-31, bit 9 = base texture is a tint mask, bit 12 = an emissive shader of another class (lit by its emissive map), bit 13 = the packed map is a vehicle material map (with bit 10 = vehicle parts AO; without bit 10 = world 2-layer RG metallic/roughness), bit 14 = the emissive slot holds the part ramp image with the parts' surfaces, bit 5 = the packed map is ped skin's spec map (green = roughness) with the specular factor x 100 in bits 16-23, bit 6 = ped skin's engine detail bound (6 speculartex2, 7 / 8 the normal and control sheets; tiling in strand.yz, colour strength strand.w, normal strength tile.y), bit 7 = ped skin occlusion (strength tile.x); on skin tile.z = 1 + translucency bias when translucent (0 = none)
    tile: vec4<f32>,      // w: 1 = fabric detail tile (x UV scale, y rot, z mean), 2 = vehicle part ramps, 3 = 2-layer world (standard_2lyr/prop_2lyr_batch), 4 = 4-layer ground (standard_uber_4lyr*)
    emis: vec4<f32>,      // x emissive scale of the material (from the GLB's emissive strength), yzw the light's colour
    strand: vec4<f32>,    // x a strand piece's width factor this frame (stored over drawn strands; 1 otherwise)
    glass: array<vec4<f32>, 4>, // ped glass (glass[3].w = 1); when tile.w = 3 or 4 (glass[3].w = 0): 2-layer/4-layer UV & blend params
    pbr0: vec4<f32>,      // Charlie sheen: rgb colour, w roughness (> 0 enables retail Charlie sheen BRDF)
    pbr1: vec4<f32>,      // x clearcoat factor, y clearcoat roughness, z thin-film thickness (um), w thin-film IOR
    pbr2: vec4<f32>,      // x retroreflection, y diffraction grating, z custom dielectric F0, w eye cornea refraction + tear-film
    pbr3: vec4<f32>,      // x translucency (ID 5/19/27), y translucency HG anisotropy g, z POM height scale, w animated emissive mode (1..3)
    pbr4: vec4<f32>,      // x GGX anisotropy strength (ID 2/13/18/19 & KHR_materials_anisotropy, e.g. bird feathers)
};

// rows of the part ramp image: 256 each of the first layer's palette rows,
// the second layer's, the parts' surfaces and the parts' coats, and one row
// with the body paint's coat
const RAMP_ROWS: f32 = 1281.0;

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read> J: array<mat4x4<f32>>;
@group(0) @binding(2) var samp: sampler;

// A sticker placed on a vehicle (custom liveries; `livery::Record`). The
// first record of the list is a header: its flags.x is the number of
// records after it.
struct Sticker {
    zones: array<u32, 8>, // one bit per sticker zone it lies on
    m: vec4<f32>,         // a, b, c, d: u = U*a + V*b + ou, v = U*c + V*d + ov
    o: vec4<f32>,         // ou, ov, opacity, picture layer (-1 = none)
    flags: vec4<u32>,     // x: 1 drawn, 2 colour mask, 4 highlight its zones, 8 outline it, 16 laid on flat; y: model of the vehicle; z: UV set; w: 1 = zone under the pointer
    c0: vec4<f32>,        // colour of the mask's red (or the picture's tint)
    c1: vec4<f32>,
    c2: vec4<f32>,
    // laid on flat: u = pa.xyz . P + ou, v = pb.xyz . P + ov, with P the
    // place on the model as stored, on faces that look along pn.xyz
    pa: vec4<f32>,
    pb: vec4<f32>,
    pn: vec4<f32>,
};

@group(0) @binding(3) var<storage, read> ST: array<Sticker>;
@group(0) @binding(4) var t_stick: texture_2d_array<f32>;
@group(0) @binding(5) var samp_clamp: sampler;
// the game's hair lighting tables (hairlight): lobes along the strand,
// lobes around it, reflectance and path length, and the colour factor
@group(0) @binding(15) var t_hair_m: texture_3d<f32>;
@group(0) @binding(16) var t_hair_n: texture_3d<f32>;
@group(0) @binding(17) var t_hair_a: texture_2d<f32>;
@group(0) @binding(18) var t_hair_p: texture_3d<f32>;
@group(0) @binding(19) var t_sun_map: texture_depth_2d;
@group(0) @binding(20) var samp_sun_map: sampler_comparison;
@group(0) @binding(21) var t_cam_depth: texture_depth_2d;

// The 3D map's scene (atmo.rs, atmo_common.wgsl): the game's atmosphere
// as look-up tables, the exposure and the sky's ambient light. The model
// viewer binds a scene with flags.x = 0 and keeps its own light.
@group(0) @binding(6) var<uniform> S: Scene;
@group(0) @binding(7) var t_trans: texture_2d<f32>;
@group(0) @binding(8) var t_sky: texture_2d<f32>;
@group(0) @binding(9) var t_ap: texture_3d<f32>;
@group(0) @binding(10) var<storage, read> SCN: State;
@group(0) @binding(11) var lin_clamp: sampler;

// Sun and moon shadows (shadow.rs): four cascades from the light.
struct Shadow {
    mats: array<mat4x4<f32>, 4>,
    splits: vec4<f32>,
    texel: vec4<f32>,
    bias: vec4<f32>,
    // x on, y filter radius (texels), z softness
    params: vec4<f32>,
};
@group(0) @binding(12) var<uniform> SH: Shadow;
@group(0) @binding(13) var t_shadow: texture_depth_2d_array;
@group(0) @binding(14) var samp_shadow: sampler_comparison;

// The water maps (atmo.rs `set_water_maps`): A = ground height (m) and the
// water fog's scattering (rgb), B = its extinction (rgb) and 1 where
// loaded; both in the timecycle's units, over the box S.water5.
@group(0) @binding(24) var t_water_a: texture_2d<f32>;
@group(0) @binding(25) var t_water_b: texture_2d<f32>;
// The map's placed lights near the camera (lights.rs): the lights, and a
// grid over them (header: origin x, z and cell size as f32 bits, cells per
// side; per cell the first index and count; then the index list).
struct Light {
    pos_range: vec4<f32>,
    col_fe: vec4<f32>,
};
@group(0) @binding(22) var<storage, read> LT: array<Light>;
@group(0) @binding(23) var<storage, read> LG: array<u32>;

fn hdr() -> bool { return S.flags.x == 1u; }
fn viewer_sky() -> bool { return S.flags.x == 2u; }
fn viewer_postfx() -> bool { return !hdr() && (F.mode.y & 512u) != 0u; }
fn viewer_sky_scale() -> f32 {
    let up = sky_ambient(vec3(0.0, 1.0, 0.0));
    let lum = max(dot(up, vec3(0.2126, 0.7152, 0.0722)), 1.0e-5);
    return clamp(S.post2.w / lum, 1.0e-6, 4.0);
}
fn viewer_sky_rad(d: vec3<f32>, blur: f32) -> vec3<f32> {
    let sc = viewer_sky_scale();
    // Upper hemisphere: physical timecycle sky radiance scaled into viewer units.
    // Lower hemisphere: grounded neutral earth/tarmac bounce so looking down at
    // a model or reflecting below the horizon never washes out to white haze.
    let sky_up = mix(sky_radiance(vec3(d.x, max(d.y, 0.002), d.z)) * 0.42, sky_ambient(d) * 0.72, smoothstep(0.2, 0.85, blur)) * sc;
    let gnd_base = neutral(sky_ambient(vec3(0.0, 1.0, 0.0)) * sc, 0.75) * (0.24 - 0.08 * clamp(-d.y, 0.0, 1.0));
    let w = 0.012 + 0.35 * blur * blur;
    return mix(gnd_base, sky_up, smoothstep(-w, w, d.y));
}

fn safe_norm(v: vec3<f32>, fb: vec3<f32>) -> vec3<f32> {
    let l2 = dot(v, v);
    return select(fb, v * inverseSqrt(l2), l2 > 1e-12);
}

fn safe_hdr(v: vec3<f32>) -> vec3<f32> {
    // Reject NaN/Inf/negative values and clamp finite exposed HDR below 64.0
    // so no degenerate vertex normal or sub-pixel glint can blow up the HDR target.
    let ok = (v == v) & (v >= vec3(0.0)) & (v <= vec3(65000.0));
    return min(select(vec3(0.0), v, ok), vec3(64.0));
}

// 9-tap Poisson disk for shadow PCF, rotated per pixel via `ign(px)`.
const SHADOW_POISSON = array<vec2<f32>, 9>(
    vec2( 0.0000,  0.0000),
    vec2( 0.9455, -0.1563),
    vec2(-0.8819,  0.3420),
    vec2( 0.2588,  0.9397),
    vec2(-0.3420, -0.8988),
    vec2( 0.5000, -0.5000),
    vec2(-0.5299, -0.2588),
    vec2(-0.1736,  0.5736),
    vec2( 0.4695,  0.4067),
);

// How lit p is in cascade c (1 lit, 0 shadowed; -1 outside the cascade).
// Uses receiver normal-offset bias (scaled by cascade texel size and slope)
// plus a small depth bias, and a per-pixel rotated 9-tap Poisson disk PCF.
fn shadow_in(p: vec3<f32>, n: vec3<f32>, ndl: f32, c: u32, rot: vec2<f32>) -> f32 {
    let slope = clamp(1.0 - ndl, 0.0, 1.0);
    let p_off = p + n * (SH.texel[c] * (0.45 + 0.95 * slope));
    let q = SH.mats[c] * vec4(p_off, 1.0);
    let uv = vec2(q.x * 0.5 + 0.5, 0.5 - q.y * 0.5);
    if (any(uv < vec2(0.0)) || any(uv > vec2(1.0)) || q.z > 1.0) { return -1.0; }
    let refd = q.z + SH.bias[c] * 0.35;
    let px = 1.0 / f32(textureDimensions(t_shadow).x);
    let scale = px * SH.params.y * 1.15;
    var lit = 0.0;
    for (var k = 0u; k < 9u; k++) {
        let t = SHADOW_POISSON[k];
        let o = vec2(t.x * rot.x - t.y * rot.y, t.x * rot.y + t.y * rot.x) * scale;
        lit += textureSampleCompareLevel(t_shadow, samp_shadow, uv + o, i32(c), refd);
    }
    return lit * (1.0 / 9.0);
}

// How much of the sun (or moon) reaches world point p (with surface normal n
// and N.L) past the casters in the shadow cascades; 1 beyond their range or
// with shadows off.
fn sun_shadow_n(p: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>) -> f32 {
    if (!hdr() || SH.params.x < 0.5) { return 1.0; }
    let ang = ign(px) * 6.2831853;
    let rot = vec2(cos(ang), sin(ang));
    // view depth: the cascades split the distance along the view axis
    let depth = (F.view_proj * vec4(p, 1.0)).w;
    for (var c = 0u; c < 4u; c++) {
        let far = SH.splits[c];
        if (depth < far) {
            var s = shadow_in(p, n, ndl, c, rot);
            if (s < 0.0) { continue; }
            // last tenth of a cascade: blend into the next (or into lit)
            let fade = clamp((depth - far * 0.9) / (far * 0.1), 0.0, 1.0);
            if (fade > 0.0) {
                var nxt = 1.0;
                if (c < 3u) {
                    let s2 = shadow_in(p, n, ndl, c + 1u, rot);
                    if (s2 >= 0.0) { nxt = s2; }
                }
                s = mix(s, nxt, fade);
            }
            return s;
        }
    }
    return 1.0;
}

fn ground_hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * (q.x + d));
}

fn ground_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(ground_hash(i), ground_hash(i + vec2(1.0, 0.0)), u.x),
               mix(ground_hash(i + vec2(0.0, 1.0)), ground_hash(i + vec2(1.0, 1.0)), u.x), u.y);
}

// Reflectance of made-up ground at p (world, true height) with normal n:
// coastal sand near the sea, sun-warmed coastal grass and scrub inland,
// deeper woods in patches, limestone/rock on steep slopes (our choice:
// the map tiles hold no ground types).
fn filled_ground(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let big = ground_noise(p.xz / 380.0);
    let mid = ground_noise(p.xz / 65.0 + 7.3);
    let fine = ground_noise(p.xz / 18.0 + 3.1);
    let micro = ground_noise(p.xz / 4.5 + 11.7);
    let dry_sand = vec3(0.45, 0.39, 0.29);
    // keep damp shoreline sand strictly at the sea waterline (-4.0..-3.3 m) so
    // low-lying inland industrial/canal pads don't turn muddy brown
    let wet_sand = vec3(0.35, 0.30, 0.22);
    let sand = mix(wet_sand, dry_sand, smoothstep(-4.0, -3.3, p.y));
    let grass = vec3(0.15, 0.175, 0.10);
    let dry_grass = vec3(0.21, 0.20, 0.125);
    let scrub = vec3(0.115, 0.135, 0.08);
    let woods = vec3(0.068, 0.09, 0.05);
    let rock = vec3(0.26, 0.24, 0.21);
    var c = mix(grass, dry_grass, smoothstep(0.30, 0.72, mid));
    c = mix(c, scrub, smoothstep(0.42, 0.75, fine) * 0.50);
    c = mix(c, woods, smoothstep(0.56, 0.74, big) * 0.80);
    // the beach band just above the sea
    c = mix(sand, c, smoothstep(-3.0, -0.4, p.y + (mid - 0.5) * 1.4));
    c = mix(c, rock, smoothstep(0.26, 0.48, 1.0 - n.y));
    let detail = 0.88 + 0.16 * fine + 0.08 * micro;
    return c * detail;
}

// The map bake's colour by height (mapbake `hypso`, sRGB 0 to 1).
fn tile_hypso(z: f32) -> vec3<f32> {
    var zs = array<f32, 7>(-50.0, 0.0, 15.0, 60.0, 150.0, 350.0, 800.0);
    var cs = array<vec3<f32>, 7>(
        vec3(0.20, 0.35, 0.55), vec3(0.55, 0.60, 0.45), vec3(0.50, 0.62, 0.38),
        vec3(0.62, 0.66, 0.42), vec3(0.70, 0.62, 0.45), vec3(0.62, 0.55, 0.48),
        vec3(0.95, 0.95, 0.95));
    for (var k = 0; k < 6; k++) {
        if (z <= zs[k + 1]) {
            return mix(cs[k], cs[k + 1], clamp((z - zs[k]) / (zs[k + 1] - zs[k]), 0.0, 1.0));
        }
    }
    return cs[6];
}

// Relief factor (about 1 on flat ground) from a tile texel (linear) at
// height z: the bake's hill shade (0.35 to 1.1, 0.85 on the flat).
fn tile_relief(tile: vec3<f32>, z: f32) -> f32 {
    let srgb = pow(max(tile, vec3(0.0)), vec3(1.0 / 2.2));
    let h = tile_hypso(z);
    let shade = dot(srgb, vec3(0.3, 0.6, 0.1)) / max(dot(h, vec3(0.3, 0.6, 0.1)), 0.05);
    return mix(1.0, clamp(shade / 0.85, 0.4, 1.4), 0.5);
}

// how far the map's terrain is drawn under its real height (world3d SINK, m)
const TILE_SINK: f32 = 1.5;
// Terrain cells without a height stand at -2 m (world3d WATER_Z); a bed
// height at or above this is that fill, not a height.
const TILE_NO_HEIGHT: f32 = -2.5;

// radius (km from the planet centre) of a world point (m, y up)
fn point_r(p: vec3<f32>) -> f32 {
    return S.radii.x + max(p.y * 0.001, 0.002);
}

// Light of the sun (or the moon, whichever is the frame's light) that
// reaches world point p through the air, in lux times pi (the callers
// divide the Lambert term by pi); the model viewer's own light otherwise.
fn sun_e_n(p: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>) -> vec3<f32> {
    return sun_e_shadowed(p, sun_shadow_n(p, n, ndl, px));
}

// The light of `sun_e` with the shadow `sh` already looked up; the
// clouds' shadow is added here.
fn sun_e_shadowed(p: vec3<f32>, sh: f32) -> vec3<f32> {
    if (!hdr()) { return F.sun_col.rgb * F.sun_dir.w * 3.0; }
    let l = normalize(F.sun_dir.xyz);
    return key_e(p) * sh * cloud_shadow(p, l);
}

// The key light (sun or moon) at p through the air, unshadowed.
fn key_e(p: vec3<f32>) -> vec3<f32> {
    let r = point_r(p);
    let l = normalize(F.sun_dir.xyz);
    if (dot(l, S.moon.xyz) > 0.99) {
        return S.moon_dir_e.rgb * transmittance(r, S.moon.y);
    }
    return S.sun_dir_e.rgb * transmittance(r, S.sun.y);
}

// ---- clouds: one cumulus layer between S.cloud0.y and .z (world y), its
// cover a drifting noise field thresholded by the weather's cloud cover;
// optical depth along a ray from a few samples through the layer.

fn cloud_hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * (q.x + d));
}

// Two-channel cloud cover noise baked once in atmo.rs (512² RG16F, tiling
// every CLOUD_PERIOD coarse cells): R = octaves 0–1, G = octaves 2–4.
// Channel G is sampled at a rotated incommensurate frequency (2.03^2) so
// coarse and fine never tile together and fine cloud detail stays crisp.
@group(0) @binding(26) var t_cloud_noise: texture_2d<f32>;
@group(0) @binding(27) var rep_lin: sampler;
const CLOUD_PERIOD: f32 = 16.0;

// Cloud density (0 to 1) of the column over world (x, z).
fn cloud_density(xz: vec2<f32>) -> f32 {
    let cover = S.cloud0.x;
    if (cover <= 0.01) { return 0.0; }
    // more cover lowers the threshold; the noise sum is about 0.2 to 0.8
    let t = mix(0.74, 0.18, cover);
    let q = (xz - S.cloud1.xy * S.water4.w) / S.cloud1.w;
    let coarse = textureSampleLevel(t_cloud_noise, rep_lin, q / CLOUD_PERIOD, 0.0).r;
    // fine is in [0, 0.75], so f <= coarse * 1.05 + 0.195; skip the fine tap in clear sky
    if (coarse * 1.05 + 0.195 <= t) { return 0.0; }
    let qf = vec2(0.8 * q.x - 0.6 * q.y, 0.6 * q.x + 0.8 * q.y) * 4.1209 + vec2(3.7, 1.9);
    let fine = textureSampleLevel(t_cloud_noise, rep_lin, qf / CLOUD_PERIOD, 0.0).g;
    // centred at 0.46875 with matched variance (std ~0.126) and crisp fine octaves
    let f = (coarse - 0.375) * 1.05 + (fine - 0.375) * 0.32 + 0.46875;
    return smoothstep(t, t + 0.3, f);
}

// Single-tap coarse cloud density for volumetric self-shadowing above a step.
fn cloud_density_coarse(xz: vec2<f32>) -> f32 {
    let cover = S.cloud0.x;
    if (cover <= 0.01) { return 0.0; }
    let t = mix(0.74, 0.18, cover);
    let q = (xz - S.cloud1.xy * S.water4.w) / S.cloud1.w;
    let coarse = textureSampleLevel(t_cloud_noise, rep_lin, q / CLOUD_PERIOD, 0.0).r;
    let f = (coarse - 0.375) * 1.05 + 0.46875;
    return smoothstep(t, t + 0.3, f);
}

// Cloud density (0 to 1) at world point p: the column's cover gives the
// cloud's height, a flat base and a rounded top (cumulus), so a cloud is a
// body and not a flat sheet seen edge on.
fn cloud_density3(p: vec3<f32>) -> f32 {
    let c = cloud_density(p.xz);
    if (c <= 0.0) { return 0.0; }
    let h = (p.y - S.cloud0.y) / max(S.cloud0.z - S.cloud0.y, 1.0);
    // a dome: the top rises with the square root of the cover, so the
    // sides are steep and the top round (not a cone)
    let top = 0.25 + 0.75 * sqrt(c);
    let dome = 1.0 - smoothstep(top * 0.7, top, h);
    // the base rises where the cloud thins out, so its edges are lenses and
    // not curtains down to the layer's floor
    let base = 0.3 * (1.0 - c);
    // thinning out to nothing at the cloud's rim (no hard edge)
    return (0.4 + 0.6 * c) * smoothstep(0.0, 0.08, c) * smoothstep(base, base + 0.06, h) * dome;
}

// Samples along a ray through the cloud layer: one per CLOUD_STEP_M of
// path, from 8 to CLOUD_STEPS (each pixel starts at its own offset, so the
// steps do not show as slices).
const CLOUD_STEPS: i32 = 48;
// The same for the ground seen through the layer (every surface fragment).
const CLOUD_STEPS_GROUND: i32 = 10;
const CLOUD_STEP_M: f32 = 120.0;
// farther out a step is this share of its distance from the eye (a far
// cloud is small on screen)
const CLOUD_DT_FAR: f32 = 0.04;

// Light scattered towards the eye by the clouds along a ray from o in
// direction d up to tmax (rgb), and the ray's transmittance through them (a).
// `max_steps`: at most this many samples (fewer for the ground behind the
// layer than for the sky); `px`: the pixel (target pixels), whose place in
// a gradient pattern sets where in the first step the samples start.
fn clouds_along(o: vec3<f32>, d: vec3<f32>, tmax: f32, max_steps: i32, px: vec2<f32>) -> vec4<f32> {
    if (!(hdr() || viewer_sky()) || S.cloud0.x <= 0.01) { return vec4(0.0, 0.0, 0.0, 1.0); }
    let y0 = S.cloud0.y;
    let y1 = S.cloud0.z;
    var t0 = 0.0;
    var t1 = tmax;
    if (abs(d.y) < 1e-4) {
        if (o.y < y0 || o.y > y1) { return vec4(0.0, 0.0, 0.0, 1.0); }
    } else {
        let ta = (y0 - o.y) / d.y;
        let tb = (y1 - o.y) / d.y;
        t0 = max(min(ta, tb), 0.0);
        t1 = min(max(ta, tb), tmax);
    }
    t1 = min(t1, 40000.0);
    if (t1 <= t0) { return vec4(0.0, 0.0, 0.0, 1.0); }
    let len = t1 - t0;
    let steps = clamp(i32(ceil(len / CLOUD_STEP_M)), min(8, max_steps), max_steps);
    // the pixel's start in the first step: interleaved gradient noise with
    // a little white noise (each alone shows: one as grain, the other as a
    // diagonal hatch)
    let jit = fract(ign(px) + 0.35 * cloud_hash(px * 1.37));
    let l = normalize(F.sun_dir.xyz);
    let is_moon = dot(l, S.moon.xyz) > 0.99;
    let lup = smoothstep(-0.05, 0.05, l.y);
    let c = dot(d, l);
    let g = 0.6;
    let ph = 0.7 * (1.0 - g * g) / (4.0 * PI * pow(1.0 + g * g - 2.0 * g * c, 1.5)) + 0.3 / (4.0 * PI);
    // Keep daytime solar multiple-scattering unchanged; damp lunar cloud scatter
    // at night so clouds read as moon-rimmed silhouettes rather than bright white
    // daytime cutouts once night auto-exposure adapts up.
    let direct_k = select(4.0, 0.28, is_moon);
    let amb_k = select(1.0, 0.35, is_moon);
    let amb = sky_ambient(vec3(0.0, 1.0, 0.0)) * amb_k;
    let sun_key = key_e(vec3(o.x, 0.5 * (y0 + y1), o.z));
    let sig = S.cloud0.w;
    var tr = 1.0;
    var lit = vec3(0.0);
    // the whole path is sampled, with steps growing with the distance from
    // the eye: CLOUD_STEP_M plus a share of the distance, the share raised
    // when the samples would not reach the path's end (a long grazing path
    // still reaches the clouds near the horizon, and its near steps stay
    // short)
    let c0 = CLOUD_STEP_M / CLOUD_DT_FAR;
    let grow = max(CLOUD_DT_FAR, pow((t1 + c0) / (t0 + c0), 1.0 / f32(steps)) - 1.0);
    var t = t0;
    for (var k = 0; k < steps; k++) {
        let dt = (t + c0) * grow;
        let tk = t + jit * dt;
        t += dt;
        if (tk > t1) { break; }
        let p = o + d * tk;
        let dens = cloud_density3(p);
        if (dens <= 0.0) { continue; }
        let od = dens * sig * dt;
        let st = exp(-od);
        // the key light through the cloud above this point (towards the
        // light, to the column's top), darker in a deep cloud's base
        let h = clamp((p.y - y0) / max(y1 - y0, 1.0), 0.0, 1.0);
        let above = cloud_density_coarse(p.xz + l.xz * ((y1 - p.y) * 0.5 / max(l.y, 0.08)));
        let t_key = exp(-above * sig * (y1 - y0) * (1.0 - h) * 0.6 / max(l.y, 0.08)) * lup;
        let powder = 1.0 - exp(-2.0 * od * 4.0);
        let s_in = sun_key * t_key * ph * (0.5 + 0.5 * powder) * direct_k + amb * (0.45 + 0.35 * h + 0.2 * t_key);
        lit += tr * s_in * (1.0 - st);
        tr *= st;
        if (tr < 0.01) { break; }
    }
    if (tr > 0.999) { return vec4(0.0, 0.0, 0.0, 1.0); }
    return vec4(lit, tr);
}

// Share of the key light reaching p past the clouds (their shadow).
fn cloud_shadow(p: vec3<f32>, l: vec3<f32>) -> f32 {
    if (S.cloud0.x <= 0.01 || l.y < 0.02) { return 1.0; }
    let mid = 0.5 * (S.cloud0.y + S.cloud0.z);
    if (p.y > S.cloud0.z) { return 1.0; }
    let t = (mid - p.y) / l.y;
    let d = cloud_density(p.xz + l.xz * t);
    return exp(-d * S.cloud0.w * (S.cloud0.z - S.cloud0.y) * 0.5 / max(l.y, 0.15));
}

// Sky irradiance / pi on a surface facing n (ambient cube from the sky-view LUT).
fn sky_ambient(n: vec3<f32>) -> vec3<f32> {
    let n2 = n * n;
    let x = select(SCN.v[2].rgb, SCN.v[1].rgb, n.x >= 0.0);
    let y = select(SCN.v[4].rgb, SCN.v[3].rgb, n.y >= 0.0);
    let z = select(SCN.v[6].rgb, SCN.v[5].rgb, n.z >= 0.0);
    return n2.x * x + n2.y * y + n2.z * z;
}

// Radiance of the sky along d as seen from the camera (no sun or moon
// disc); under the horizon, smoothly transitions from horizon sky/urban bounce
// into a sunlit ground of the scene's albedo (avoiding a harsh dark cliff at d.y = 0).
fn sky_radiance(d: vec3<f32>) -> vec3<f32> {
    let r = S.radii.x + max(S.radii.z, 0.002);
    var l = textureSampleLevel(t_sky, lin_clamp, sky_uv(d, r), 0.0).rgb;
    if (hits_ground(r, d.y)) {
        let up = sky_ambient(vec3(0.0, 1.0, 0.0));
        let sun = S.sun_dir_e.rgb * SCN.v[7].rgb * max(S.sun.y, 0.0) + S.moon_dir_e.rgb * SCN.v[8].rgb * max(S.moon.y, 0.0);
        let gnd = S.air_glow.w * (up + sun / PI) * 0.95;
        let hor = textureSampleLevel(t_sky, lin_clamp, sky_uv(normalize(vec3(d.x, 0.02, d.z)), r), 0.0).rgb;
        let below = smoothstep(0.0, -0.35, d.y);
        l += mix(hor * 0.55 + gnd * 0.45, gnd, below);
    }
    return l;
}

fn hash3(p: vec3<f32>) -> f32 {
    return fract(sin(dot(p, vec3(127.1, 311.7, 74.7))) * 43758.5453);
}

// The sun's and the moon's discs and the stars along d (unit), as luminance.
fn sky_discs(d: vec3<f32>) -> vec3<f32> {
    var c = vec3(0.0);
    let r = S.radii.x + max(S.radii.z, 0.002);
    let cs = dot(d, S.sun.xyz);
    let ws = S.sun.w;
    if (cs > cos(ws)) {
        let x = acos(clamp(cs, -1.0, 1.0)) / ws;
        let limb = 1.0 - 0.6 * (1.0 - sqrt(max(1.0 - x * x, 0.0)));
        c += S.sun_dir_e.rgb * SCN.v[7].rgb / (PI * ws * ws) * limb * S.post2.y;
    }
    let cm = dot(d, S.moon.xyz);
    let wm = S.moon.w;
    if (cm > cos(wm)) {
        c += S.moon_dir_e.rgb * SCN.v[8].rgb / (PI * wm * wm) * S.moon_dir_e.w;
    }
    if (d.y > 0.0 && S.moon_sky.w > 0.0) {
        // stars: one in some cells of a fine grid of directions
        let g = d * 420.0;
        let cell = floor(g);
        let h = hash3(cell);
        if (h > 0.985) {
            let o = vec3(hash3(cell + 1.7), hash3(cell + 3.1), hash3(cell + 5.3));
            let dd = length(fract(g) - o);
            let b = pow((h - 0.985) / 0.015, 6.0);
            c += vec3(0.85, 0.9, 1.0) * S.moon_sky.w * b * smoothstep(0.35, 0.0, dd) * transmittance(r, d.y);
        }
    }
    return c;
}

// Transmittance of the timecycle's two exponential height fog layers
// between the camera and p.
fn height_fog(p: vec3<f32>) -> f32 {
    let o = F.cam_pos.xyz;
    let len = length(p - o);
    var tau = 0.0;
    let n = 8;
    for (var i = 0; i < n; i++) {
        let y = mix(o.y, p.y, (f32(i) + 0.5) / f32(n));
        tau += S.fog0.x * exp(-max(y - S.fog0.z, 0.0) / max(S.fog0.y, 1.0));
        tau += S.fog1.x * exp(-max(y - S.fog1.z, 0.0) / max(S.fog1.y, 1.0));
    }
    return exp(-tau * len / f32(n));
}

// ---- water ------------------------------------------------------------
// The sea and the game's water meshes on the map: a sum of wind waves for
// the normal (wavelengths from the timecycle's Beaufort number and fetch,
// atmo.rs `sea_waves`), the sky mirrored by Fresnel, the sun's glint, and
// the water body's colour from its scattering and extinction.
const WAVES: u32 = 10u;
// least roughness of the sea's glint (keeps single-pixel sparkles out)
const SEA_MIN_ROUGH: f32 = 0.06;
// the baked map tiles' water colour (mapbake, 40 80 140 sRGB), linear
const TILE_SEA: vec3<f32> = vec3(0.021, 0.080, 0.262);
// share of the sea's slope variance drawn as waves (the rest is roughness)
const WAVE_SHARE: f32 = 0.6;

fn wave_rand(i: u32, k: f32) -> f32 {
    return fract(sin(f32(i) * 12.9898 + k * 78.233) * 43758.5453);
}

// Surface normal of the sea at p (world), and the slope variance of the
// waves too small to draw at this pixel (added to the roughness); `fp` is
// the pixel's size on the surface (m, from the screen derivatives).
fn sea_normal(p: vec3<f32>, fp: f32) -> vec4<f32> {
    let lp = max(S.water0.w, 2.0);
    let var_all = max(S.water1.w, 0.003);
    let s = sqrt(2.0 * WAVE_SHARE * var_all / f32(WAVES));
    let t = S.water4.w * S.water2.w;
    var g = vec2(0.0);
    var lost = 0.0;
    var lam = lp;
    for (var i = 0u; i < WAVES; i++) {
        let a = 0.6 + (wave_rand(i, 1.0) - 0.5) * 2.2;
        let d = vec2(cos(a), sin(a));
        // waves shorter than about eight pixels fade into roughness
        let keep = smoothstep(4.0 * fp, 12.0 * fp, lam);
        lost += (1.0 - keep * keep) * s * s * 0.5;
        if (keep > 0.0) {
            let k = 2.0 * PI / lam;
            let w = sqrt(9.81 * k);
            let ph = k * dot(d, p.xz) - w * t + wave_rand(i, 2.0) * 2.0 * PI;
            g += keep * s * d * cos(ph);
        }
        lam *= 0.62;
    }
    return vec4(normalize(vec3(-g.x, 1.0, -g.y)), lost);
}

// Size of a pixel on the surface at p (m), from the screen derivatives
// (grazing views give long footprints).
fn footprint(p: vec3<f32>) -> f32 {
    return max(length(dpdx(p)), length(dpdy(p)));
}

// Radiance leaving the water surface at p towards the camera; `fp` from
// `footprint` (taken in uniform control flow by the caller).
// Scale from the timecycle's water units to coefficients per metre (atmo.rs
// K_WATER).
const K_WATER: f32 = 0.03;
// The sea's surface height (world y, m) for the depth over the seabed: the
// beaches and dunes reach down to about -4 m (world3d SEA_FLOOR); our
// choice, not decoded.
const SEA_LEVEL: f32 = -4.0;
// Below this height a water surface is the sea plane (world3d, drawn under
// the terrain), whose water stands at SEA_LEVEL.
const SEA_PLANE_BELOW: f32 = -6.0;
// Reflectance of the bed under shallow water (sand and mud; our choice).
const BED_ALBEDO: vec3<f32> = vec3(0.22, 0.20, 0.15);

struct WaterHere {
    ground: f32,
    scat: vec3<f32>,
    ext: vec3<f32>,
    sea: f32,
    wave_calm: f32,
    has_ctrl: bool,
    ok: bool,
};

// The water maps at world point p (none outside them or before they load).
// t_water_b.a encodes `1 + sea + sea * wave_calm` (0 unloaded, 1 inland/land,
// 2..=3 sea with ocean_wave_control calming 0..=1).
fn water_here(p: vec3<f32>) -> WaterHere {
    var w: WaterHere;
    w.has_ctrl = false;
    w.ok = false;
    w.sea = 1.0;
    w.wave_calm = 1.0;
    let b = S.water5;
    if (b.z <= b.x || b.w <= b.y) { return w; }
    // world (x, up, -y) to the map's x, y
    let uv = vec2((p.x - b.x) / (b.z - b.x), (b.w + p.z) / (b.w - b.y));
    if (any(uv < vec2(0.0)) || any(uv > vec2(1.0))) { return w; }
    let a = textureSampleLevel(t_water_a, lin_clamp, uv, 0.0);
    let e = textureSampleLevel(t_water_b, lin_clamp, uv, 0.0);
    w.ground = a.x;
    w.scat = a.yzw;
    w.ext = e.rgb;
    w.has_ctrl = e.a > 0.5;
    if (w.has_ctrl) {
        w.sea = clamp(e.a - 1.0, 0.0, 1.0);
        w.wave_calm = clamp(e.a - 2.0, 0.0, 1.0);
    }
    // no height (the open sea): the timecycle's water, as before the maps
    w.ok = w.has_ctrl && a.x > -250.0;
    return w;
}

// `surf`: the water surface's height (world y) for the depth over the bed;
// `bed`: the bed's height where the caller knows it (the terrain's 8 m
// heights), else below NO_BED (the water height map's is taken).
const NO_BED: f32 = -9000.0;
// The water's own height over the opaque surface seen through it at this
// pixel (m, from the scene's depth; below 0: not known). Set by the blended
// draws' entry (fs_mesh_blend) for the map's water.
var<private> scene_under: f32 = -1.0;

// Ped glass (Mat.glass[3].w = 1): the share of the colour behind that the
// glass lets through, per channel; set by mesh_colour, written as the second
// blend source by the dual-source glass entry (glass.wgsl).
var<private> glass_t: vec3<f32> = vec3(1.0);
// `edge`: 0 to 1 on the coastline the caller knows (the terrain's land to
// sea cells), where the sea surfs whatever the depth data says.
fn water_shade(p: vec3<f32>, fp: f32, surf: f32, bed: f32, edge: f32, px: vec2<f32>) -> vec3<f32> {
    let o = F.cam_pos.xyz;
    let dist = length(o - p);
    let v = (o - p) / max(dist, 1e-3);
    // Sample the water maps first so waves use the real sea/inland mask
    // (`water_quality_control`) and near-shore calming (`ocean_wave_control`).
    let wh = water_here(p);
    // Elevated water surfaces (lakes, reservoirs, pools) are always inland;
    // at sea level, `wh.sea` distinguishes coastal sea (1) from inland
    // canals/rivers/lagoons (0).
    let sea_w = select(0.0, select(1.0, wh.sea, wh.has_ctrl), surf <= SEA_LEVEL + 1.0);
    let calm = select(1.0, wh.wave_calm, wh.has_ctrl);
    let wscale = mix(INLAND_WAVES, mix(0.42, 1.0, calm), sea_w);
    let slope_k = mix(INLAND_SLOPE, mix(0.42, 1.0, calm), sea_w);
    let sn = sea_normal(p / wscale, fp / wscale);
    var n = normalize(mix(vec3(0.0, 1.0, 0.0), sn.xyz, slope_k));
    if (dot(n, v) < 0.02) { n = normalize(n + v * (0.02 - dot(n, v))); }
    let slope_v = slope_k * slope_k;
    let var_micro = ((1.0 - WAVE_SHARE) * max(S.water1.w, 0.003) + sn.w) * slope_v;
    let a = clamp(sqrt(2.0 * var_micro) + S.water3.w, SEA_MIN_ROUGH, 0.8);
    let ndv = max(dot(n, v), 1e-3);
    var fr = 0.02 + 0.98 * pow(1.0 - ndv, 5.0);
    fr = clamp(fr + clamp(S.water4.x, S.water4.y, S.water4.z), 0.0, 1.0);
    // the sky in the mirror direction (kept above the horizon)
    var r = reflect(-v, n);
    r.y = abs(r.y);
    let refl = environment(r, sqrt(a));
    // the sun's (or moon's) glint
    let l = safe_norm(F.sun_dir.xyz, vec3(0.0, 1.0, 0.0));
    let ndl = max(dot(n, l), 0.0);
    let h = safe_norm(l + v, n);
    let ndh = max(dot(n, h), 0.0);
    let a2 = a * a;
    let dd = ndh * ndh * (a2 - 1.0) + 1.0;
    let D = a2 / (PI * dd * dd);
    let kk = a2 * 0.5;
    let G = (ndl / (ndl * (1.0 - kk) + kk)) * (ndv / (ndv * (1.0 - kk) + kk));
    let fh = 0.02 + 0.98 * pow(1.0 - max(dot(h, v), 0.0), 5.0);
    var sun = vec3(0.0);
    if (l.y > 0.0 || ndl > 0.0) {
        sun = sun_e_n(p, vec3(0.0, 1.0, 0.0), max(l.y, 0.0), px);
    }
    let glint = min(D * G * fh / max(4.0 * ndl * ndv, 1e-3), 8.0) * sun * ndl;
    // the water body: light going down, scattered back up (a third of
    // the single-scattering albedo, the usual ocean-colour rule).
    // `waterfog2` / `water_clip_extinction_*` is absorption, so total
    // extinction is `ext + scat` (20-water.md §20.4).
    var ssa = S.water1.rgb / max(S.water0.rgb + S.water1.rgb, vec3(1e-5));
    let e_down = sun * max(l.y, 0.0) * 0.98 + PI * sky_ambient(vec3(0.0, 1.0, 0.0)) + local_e(p, vec3(0.0, 1.0, 0.0));
    // the place's own water (the fog atlas) and the bed under it (the
    // water height map): light reaching the bed and coming back through
    // the water adds the bed's colour where the water is shallow
    var body = vec3(0.0);
    var foam = 0.0;
    if (wh.ok) {
        let total_ext = wh.ext + wh.scat;
        ssa = wh.scat / max(total_ext, vec3(1e-5));
        let depth = max(surf - select(wh.ground, bed, bed > NO_BED), 0.0);
        // the view ray refracted into the water (n = 1.33)
        let mu = sqrt(max(1.0 - (1.0 - ndv * ndv) / 1.7689, 0.04));
        let t = exp(-total_ext * K_WATER * depth * (1.0 + 1.0 / mu));
        let deep = 0.33 * ssa * e_down / PI * S.water3.rgb;
        body = mix(deep, BED_ALBEDO * e_down / PI, t);
        // surf where the sea turns shallow: bands rolling in towards the
        // shallower water, broken up along the shore (inland water has no surf)
        // the sea's water shows only where the bed is over SURF_HIDDEN deep
        // (shallower, the terrain stands above the sea plane): the surf
        // starts at the water's visible edge
        let shore = 1.0 - smoothstep(0.0, FOAM_DEPTH, max(depth - SURF_HIDDEN, 0.0));
        if (shore > 0.0 && sea_w > 0.01) {
            let tm = S.water4.w;
            let brk = foam_noise(p.xz * 0.35 + vec2(tm * 0.05, 0.0)) * foam_noise(p.xz * 0.09 - vec2(0.0, tm * 0.02));
            let band = pow(0.5 + 0.5 * sin(depth * 4.5 + tm * 1.3 + 6.0 * foam_noise(p.xz * 0.05)), 5.0);
            foam = clamp(sea_w * shore * (0.35 + 0.65 * band) * (0.5 + 1.0 * brk), 0.0, 1.0);
        }
    } else {
        body = 0.33 * ssa * e_down / PI * S.water3.rgb;
    }
    if (edge > 0.0 && sea_w > 0.01) {
        let tm = S.water4.w;
        let brk = foam_noise(p.xz * 0.35 + vec2(tm * 0.05, 0.0)) * foam_noise(p.xz * 0.09 - vec2(0.0, tm * 0.02));
        foam = max(foam, clamp(sea_w * edge * (0.45 + 1.1 * brk), 0.0, 1.0));
    }
    // surf where the water is shallow over the surface drawn under it (a
    // beach mesh running down into the sea plane): measured against the
    // scene's depth, so it follows the visible waterline wherever the land
    // comes from
    if (scene_under >= 0.0 && sea_w > 0.01) {
        let tm = S.water4.w;
        let brk = foam_noise(p.xz * 0.35 + vec2(tm * 0.05, 0.0)) * foam_noise(p.xz * 0.09 - vec2(0.0, tm * 0.02));
        // the sea plane lies just over a gently sloping bed along many
        // beaches, so the foam keeps to the top SCENE_FOAM_DEPTH of water (a
        // few metres from the waterline, not the whole shelf)
        let band = pow(0.5 + 0.5 * sin(scene_under * 12.0 - tm * 1.3 + 6.0 * foam_noise(p.xz * 0.05)), 5.0);
        let s = 1.0 - smoothstep(0.0, SCENE_FOAM_DEPTH, scene_under);
        // a thin line of foam right at the waterline, broken bands farther out
        let line = 1.0 - smoothstep(0.0, 0.08, scene_under);
        foam = max(foam, clamp(sea_w * (0.6 * s * band * (0.4 + 1.0 * brk) + line * (0.3 + 0.5 * brk)), 0.0, 1.0));
    }
    let water = fr * refl + glint + (1.0 - fr) * body;
    return mix(water, FOAM_ALBEDO * e_down / PI, foam * 0.85);
}

// Inland water's waves against the sea's: length and slope (our choice).
const INLAND_WAVES: f32 = 0.15;
const INLAND_SLOPE: f32 = 0.35;

// Depth (m) under which the water foams, and the foam's reflectance (our
// choices).
const FOAM_DEPTH: f32 = 1.6;
// Depth of the sea's water where it first shows past the terrain (m): the
// sea plane lies at SEA_LEVEL - 2.5 and the terrain 1.5 m under its height
// (world3d), so the bed shows above it down to 1 m under the sea's level.
const SURF_HIDDEN: f32 = 1.0;
const FOAM_ALBEDO: f32 = 0.75;
// Depth over the surface seen through the water (m) under which the
// waterline's surf shows (our choice).
const SCENE_FOAM_DEPTH: f32 = 0.5;

fn foam_hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * (q.x + d));
}

// Smooth value noise (0 to 1) for the foam.
fn foam_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(foam_hash(i), foam_hash(i + vec2(1.0, 0.0)), u.x),
               mix(foam_hash(i + vec2(0.0, 1.0)), foam_hash(i + vec2(1.0, 1.0)), u.x), u.y);
}

// The map's frame: aerial perspective (froxel volume), height fog, then
// the exposure; `col0` is the radiance leaving the surface at `p`.
fn map_finish(col0: vec3<f32>, p: vec3<f32>) -> vec3<f32> {
    var col = col0;
    let o = F.cam_pos.xyz;
    let v = p - o;
    let d_km = length(v) * 0.001;
    let c = F.view_proj * vec4(p, 1.0);
    let ndc = c.xy / max(c.w, 1e-6);
    let uv = vec2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    // clouds between the eye and the surface (skip when segment never enters the cloud layer)
    if (S.cloud0.x > 0.01 && max(o.y, p.y) > S.cloud0.y && min(o.y, p.y) < S.cloud0.z) {
        let len_v = length(v);
        let cl = clouds_along(o, v / max(len_v, 1e-3), len_v, CLOUD_STEPS_GROUND, uv * F.frame.yz);
        col = col * cl.a + cl.rgb;
    }
    let z = sqrt(clamp(d_km / max(S.radii.w, 0.001), 0.0, 1.0));
    var ap = textureSampleLevel(t_ap, lin_clamp, vec3(uv, max(z - 0.5 / AP_N, 0.5 / AP_N)), 0.0);
    // nearer than the first slice: fade in from nothing
    let k = clamp(d_km / ap_depth(0.0), 0.0, 1.0);
    ap = mix(vec4(0.0, 0.0, 0.0, 1.0), ap, k);
    col = col * ap.a + ap.rgb;
    let tf = height_fog(p);
    if (tf < 0.9999) {
        let dir = safe_norm(v, vec3(0.0, 0.0, 1.0));
        let g = S.fog0.w;
        let ph = (1.0 - g * g) / (4.0 * PI * pow(max(1.0 + g * g - 2.0 * g * dot(dir, S.sun.xyz), 1e-4), 1.5));
        let lit = S.sun_dir_e.rgb * SCN.v[7].rgb * ph + S.moon_dir_e.rgb * SCN.v[8].rgb / (4.0 * PI)
            + 0.5 * (sky_ambient(vec3(0.0, 1.0, 0.0)) + sky_ambient(vec3(0.0, -1.0, 0.0)));
        col = mix(lit, col, tf);
    }
    return safe_hdr(col * SCN.v[0].x);
}

// Illuminance (lux) of a placed light of intensity 1 at 1 m: our choice,
// tuned by eye against the night timecycle (not decoded).
const LIGHT_K: f32 = 0.85;
// Share of a light's intensity its corona shows towards the camera: a
// street lamp sends most of its light down, and the sprite stands for the
// lamp's glass only (our choice).
const GLOW_K: f32 = 0.12;
// Fixture softening radius (m): avoids singularities on walls/parapets next to lamps.
const LIGHT_NEAR: f32 = 0.65;
// Cap extreme floodlights (up to 100k in lights.bin) to match vs_glow's cap.
const LIGHT_MAX_INTENSITY: f32 = 2500.0;

// Illuminance on a surface at p facing n from the placed lights whose
// range reaches p: inverse square with RAGE `falloffExponent` (`col_fe.w`)
// and smooth zero window at range.
fn local_e(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let cells = LG[3];
    if (cells == 0u) { return vec3(0.0); }
    let o = vec2(bitcast<f32>(LG[0]), bitcast<f32>(LG[1]));
    let cs = bitcast<f32>(LG[2]);
    let g = (p.xz - o) / cs;
    if (any(g < vec2(0.0)) || any(g >= vec2(f32(cells)))) { return vec3(0.0); }
    let c = u32(g.y) * cells + u32(g.x);
    let first = LG[4u + c * 2u];
    let count = LG[4u + c * 2u + 1u];
    let base = 4u + cells * cells * 2u;
    var e = vec3(0.0);
    for (var k = 0u; k < count; k++) {
        let l = LT[LG[base + first + k]];
        let d = l.pos_range.xyz - p;
        let r2 = l.pos_range.w * l.pos_range.w;
        let raw_d2 = dot(d, d);
        if (raw_d2 >= r2) { continue; }
        let q = raw_d2 / r2;
        let win = 1.0 - q * q;
        let fe = clamp(l.col_fe.w, 1.0, 256.0);
        let falloff = (win * win) / (1.0 + fe * q);
        let d2 = raw_d2 + LIGHT_NEAR * LIGHT_NEAR;
        let ndl = max(dot(n, d * inverseSqrt(max(raw_d2, 1e-6))), 0.0);
        let peak = max(l.col_fe.r, max(l.col_fe.g, l.col_fe.b));
        let lc = l.col_fe.rgb * select(1.0, LIGHT_MAX_INTENSITY / peak, peak > LIGHT_MAX_INTENSITY);
        e += lc * (LIGHT_K * falloff * ndl / d2);
    }
    return e;
}

// The map's frame for light added over a surface (the coronas): its
// transmittance through the haze and fog, then the exposure.
fn map_finish_added(col0: vec3<f32>, p: vec3<f32>) -> vec3<f32> {
    let v = p - F.cam_pos.xyz;
    let d_km = length(v) * 0.001;
    let c = F.view_proj * vec4(p, 1.0);
    let ndc = c.xy / max(c.w, 1e-6);
    let uv = vec2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let z = sqrt(clamp(d_km / max(S.radii.w, 0.001), 0.0, 1.0));
    let ap = textureSampleLevel(t_ap, lin_clamp, vec3(uv, max(z - 0.5 / AP_N, 0.5 / AP_N)), 0.0);
    let k = clamp(d_km / ap_depth(0.0), 0.0, 1.0);
    let t = mix(1.0, ap.a, k) * height_fog(p);
    return safe_hdr(col0 * t * SCN.v[0].x);
}

@group(1) @binding(0) var<uniform> M: Mat;
@group(1) @binding(1) var t_base: texture_2d<f32>;
@group(1) @binding(2) var t_nrm: texture_2d<f32>;
@group(1) @binding(3) var t_pk: texture_2d<f32>;
@group(1) @binding(4) var t_em: texture_2d<f32>;
@group(1) @binding(5) var t_tile: texture_2d<f32>;
// vehicle parts: the game's tiling wear mask (flags.w bit 15)
@group(1) @binding(6) var t_wear: texture_2d<f32>;
// vehicle parts: the primer's mask (the wear mask when the model has none)
@group(1) @binding(7) var t_primer: texture_2d<f32>;
// vehicle parts: the game's dust and scratch mask (`dusttexture`, flags.w
// bit 4; the wear mask when the model has none)
@group(1) @binding(8) var t_dust: texture_2d<f32>;


// Ped skin's engine detail (flags.w bit 6): binding 6 = speculartex2 (R
// strength mask, G region), bindings 7 / 8 = the material's 16 region
// tiles of the engine detail-normal and detail-control atlases as 4 x 4
// sheets (region r at column r % 4, row r / 4). As both skin programs read
// them: the region from the min and max of the four nearest G texels (two
// regions are averaged), at UV0 x the material's tiling (strand.yz).
struct SkinDet { n: vec2<f32>, c: f32, mask: f32 };
// The game samples a texture array, so a tile never sees its neighbours. In
// the sheet the filter must stay inside the tile: one isotropic mip level
// (the anisotropic footprint would reach across the edge) and the position
// held half a texel of the coarser of the two blended levels from the edge,
// or every tile repeat draws a line of the neighbouring tile.
fn skin_tile(t: texture_2d<f32>, r: u32, p: vec2<f32>, gx: vec2<f32>, gy: vec2<f32>) -> vec4<f32> {
    let cell = vec2(f32(r & 3u), f32(r >> 2u));
    let lod = clamp(log2(max(max(length(gx), length(gy)) * 256.0, 1e-6)), 0.0, 8.0);
    let h = 0.5 * exp2(ceil(lod)) / 256.0;
    let q = (cell + clamp(fract(p), vec2(h), vec2(1.0 - h))) * 0.25;
    return textureSampleLevel(t, samp, q, lod);
}
// The region is the high nibble of the G byte. The maps store it about six
// steps into its nibble (5, 23, 54 ... 214, 245), so rounding G x 16 put
// the edge one or two steps above the stored value and the block
// compression's noise flipped whole 4 x 4 blocks to the next region.
fn skin_region(g: f32) -> u32 {
    return min(u32(g * 255.0 + 0.5) >> 4u, 15u);
}
fn skin_detail(uv: vec2<f32>, gx: vec2<f32>, gy: vec2<f32>) -> SkinDet {
    let p = uv * M.strand.yz;
    let g = textureGather(1, t_wear, samp, uv);
    let r0 = skin_region(min(min(g.x, g.y), min(g.z, g.w)));
    let r1 = skin_region(max(max(g.x, g.y), max(g.z, g.w)));
    var nn = skin_tile(t_primer, r0, p, gx, gy).rg;
    var cc = skin_tile(t_dust, r0, p, gx, gy).r;
    if (r1 != r0) {
        nn = 0.5 * (nn + skin_tile(t_primer, r1, p, gx, gy).rg);
        cc = 0.5 * (cc + skin_tile(t_dust, r1, p, gx, gy).r);
    }
    var o: SkinDet;
    o.n = nn * 2.0 - 1.0;
    o.c = cc * 2.0 - 1.0;
    o.mask = textureSampleGrad(t_wear, samp, uv, gx / max(M.strand.y, 1e-3), gy / max(M.strand.z, 1e-3)).r;
    return o;
}

// How often the wear mask repeats across a part's UV0 (the age records'
// minTiling / maxTiling are about 4 to 6.5).
const WEAR_TILING: f32 = 5.0;

// The wear mask's green value above which a part with wear amount `a` (0 to
// 1) shows its second layer: the share of the mask shown is 0.45 a^2 (none
// when new, 40 % at the most worn levels), read off the mask's green
// histogram (10 % of its texels are above 0.81, 20 % above 0.58, 30 % above
// 0.43, 40 % above 0.32, 50 % above 0.27). A stand-in: the game's windows
// on the three channels are not decoded to fields.
// A wear mask level raised to the game's exponent 100 / max(0.001,
// 100 g^2) for the gamma byte g (0 to 1).
fn wear_gamma(l: f32, g: f32) -> f32 {
    return pow(l, 100.0 / max(0.001, 100.0 * g * g));
}

// RGB to hue, saturation, value and back, as the game's paint shader does
// for its colour step (epsilon 1e-10).
fn rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    let mx = max(c.r, max(c.g, c.b));
    let mn = min(c.r, min(c.g, c.b));
    let d = mx - mn;
    var h = 0.0;
    if (d > 0.0) {
        if (mx == c.r) { h = (c.g - c.b) / d; } else if (mx == c.g) { h = 2.0 + (c.b - c.r) / d; } else { h = 4.0 + (c.r - c.g) / d; }
        h = fract(h / 6.0 + 1.0);
    }
    return vec3(h, d / (mx + 1.0e-10), mx);
}

fn hsv_to_rgb(c: vec3<f32>) -> vec3<f32> {
    let k = clamp(abs(fract(c.x + vec3(1.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0) - 1.0, vec3(0.0), vec3(1.0));
    return c.z * mix(vec3(1.0), k, c.y);
}

// One window of the game's W2 weight (the first wear layer's palette
// weight): sat((x - start) / width x 255 / divisor), start, width and the
// divisor byte as 0 to 1. A zero width or divisor is the game's infinite
// reciprocal: 1 above the start, else 0.
fn w2_term(x: f32, st: f32, wd: f32, dv: f32) -> f32 {
    let y = x - st;
    if (y <= 0.0) { return 0.0; }
    if (wd <= 0.0 || dv <= 0.0) { return 1.0; }
    return clamp(y / (wd * dv), 0.0, 1.0);
}

// The first wear layer's levels summed (the game's M_R + M_G + M_B): each
// mask channel times the vertex colour's, scaled and biased and raised to
// the gamma, as in the shader's first layer (columns 16 + c, 34 + c, 37 + c
// of the part's coat row `row`).
fn wear_level_sum(m: vec3<f32>, col: vec3<f32>, row: i32) -> f32 {
    var s = 0.0;
    for (var c = 0; c < 3; c++) {
        let sc = textureLoad(t_em, vec2(16 + c, row), 0).a;
        let bi = textureLoad(t_em, vec2(34 + c, row), 0).a;
        s += wear_gamma(clamp(col[c] * (m[c] * sc + bi), 0.0, 1.0), textureLoad(t_em, vec2(37 + c, row), 0).a);
    }
    return s;
}

// The game's edge window on the summed wear level (edgeStart and edgeEnd
// of the part's edge record, columns 70 and 71): sat((x - start) / (end -
// start)); an empty window is a step at its start.
fn wear_edge(x: f32, row: i32) -> f32 {
    let es = textureLoad(t_em, vec2(70, row), 0).a;
    let d = textureLoad(t_em, vec2(71, row), 0).a - es;
    if (d <= 0.0) { return select(0.0, 1.0, x > es); }
    return clamp((x - es) / d, 0.0, 1.0);
}

fn wear_threshold(a: f32) -> f32 {
    let c = 0.45 * a * a;
    if (c < 0.05) { return mix(1.01, 0.98, c / 0.05); }
    if (c < 0.1) { return mix(0.98, 0.81, (c - 0.05) / 0.05); }
    if (c < 0.2) { return mix(0.81, 0.58, (c - 0.1) / 0.1); }
    if (c < 0.3) { return mix(0.58, 0.43, (c - 0.2) / 0.1); }
    if (c < 0.4) { return mix(0.43, 0.32, (c - 0.3) / 0.1); }
    return mix(0.32, 0.27, min((c - 0.4) / 0.1, 1.0));
}

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) nrm: vec3<f32>,
    @location(2) tan: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) col: vec4<f32>,
    @location(6) joints: vec4<u32>,
    @location(7) weights: vec4<f32>,
    @location(8) m0: vec4<f32>,
    @location(9) m1: vec4<f32>,
    @location(10) m2: vec4<f32>,
    @location(11) m3: vec4<f32>,
    @location(12) extra: vec4<f32>, // x skinned, y highlight, z tint code, w unused
    @location(13) tint: vec4<f32>,  // model tint palette colour (linear; white = none)
    @location(14) zone: vec4<u32>,  // x sticker zone, y model of an assembled vehicle
    @location(15) uv23: vec4<f32>,  // third and fourth UV sets (stickers the game's livery layouts place)
    @builtin(vertex_index) vi: u32,
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) nrm: vec3<f32>,
    @location(2) tan: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) col: vec4<f32>,
    @location(6) extra: vec4<f32>,
    @location(7) tint: vec4<f32>,
    // skinned meshes (extra.x >= 0.5): lit vehicle lamp colour in rgb;
    // unskinned meshes (extra.x < 0.5): smoothly interpolated _COLOR1.rgba
    @location(8) lamp: vec4<f32>,
    // sticker zone, model of an assembled vehicle
    @location(9) @interpolate(flat) zone: vec2<u32>,
    // a strand ribbon's own dither seed (a hash of its point), so overlapping strands keep different samples
    @location(10) @interpolate(flat) seed: u32,
    // third and fourth UV sets
    @location(11) uv23: vec4<f32>,
    // place and normal on the model as stored (before joints and
    // instance): what a sticker laid on flat is projected in
    @location(12) rest: vec3<f32>,
    @location(13) rest_n: vec3<f32>,
};

fn skin_matrix(v: VIn) -> mat4x4<f32> {
    if (v.extra.x < 0.5) {
        return mat4x4<f32>(vec4(1.0, 0.0, 0.0, 0.0), vec4(0.0, 1.0, 0.0, 0.0), vec4(0.0, 0.0, 1.0, 0.0), vec4(0.0, 0.0, 0.0, 1.0));
    }
    let n = arrayLength(&J);
    var s = mat4x4<f32>(vec4(0.0), vec4(0.0), vec4(0.0), vec4(0.0));
    var tw = 0.0;
    for (var k = 0u; k < 4u; k++) {
        let w = v.weights[k];
        let j = v.joints[k];
        if (w > 0.0 && j < n) {
            s = s + J[j] * w;
            tw += w;
        }
    }
    if (tw < 0.001) {
        return mat4x4<f32>(vec4(1.0, 0.0, 0.0, 0.0), vec4(0.0, 1.0, 0.0, 0.0), vec4(0.0, 0.0, 1.0, 0.0), vec4(0.0, 0.0, 0.0, 1.0));
    }
    return s * (1.0 / tw);
}

fn mesh_vertex(v: VIn) -> VOut {
    let model = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    // The bottom row of a joint matrix is (0, 0, 0, 1). The viewer puts the
    // light of a lit lamp in its first three entries (lamps hang on their
    // own bones); it is taken out here before the matrix is used.
    var sk = skin_matrix(v);
    let lamp = vec3(sk[0].w, sk[1].w, sk[2].w);
    sk[0].w = 0.0;
    sk[1].w = 0.0;
    sk[2].w = 0.0;
    let m = model * sk;
    let w = m * vec4(v.pos, 1.0);
    var o: VOut;
    o.seed = (v.vi >> 1u) * 0x9e3779b9u;
    o.lamp = select(v.weights, vec4(lamp, 0.0), v.extra.x >= 0.5);
    var wp = w.xyz;
    var edge = v.tan.w;
    var uv1 = v.uv1;
    // a strand ribbon stored closed (|tan.w| = 2 + its half width in mm): opened towards the eye as the
    // game does, to at least its minimum drawn width, with the share of
    // that width the strand really covers kept for the pixel shader (uv1.x) when it is lit as a standard surface
    if (abs(v.tan.w) >= 2.0) {
        let code = abs(v.tan.w) - 2.0;
        let ti = floor(code / 16.0);
        // widened by the share of the piece's strands not drawn (sun shadow pass: its own factor below)
        let r = (code - 16.0 * ti) * 0.001 * select(max(M.strand.x, 1.0), 1.0, F.frame.y > 1.0e8);
        // the game's minimum drawn width: 2 pixels at the strand's distance, capped at 10 mm (read from its
        // strand vertex program by the shader archive work); ti, the piece type, is kept for the strand count rule
        let npx = 2.0;
        edge = sign(v.tan.w);
        let td = normalize((m * vec4(v.tan.xyz, 0.0)).xyz);
        var side = cross(td, normalize(F.cam_pos.xyz - w.xyz));
        side = side / max(length(side), 1e-5);
        let c0 = F.view_proj * w;
        let c1 = F.view_proj * vec4(w.xyz + side, 1.0);
        let ppm = length((c1.xy / c1.w - c0.xy / c0.w) * 0.5 * F.frame.yz);
        let rmin = min(0.5 * npx / max(ppm, 1e-3), 0.005);
        // Standard-BSDF strands carry `1000 + FresnelScale/255` in uv1.y and coverage share in uv1.x.
        // Hair-fibre strands keep their profile in uv1.x and pack both piece-constant `FresnelScale`
        // (`10 + round(fs * 255)`) and coverage (`0.1 + 0.4 * share`, keeping a 0.1 guard band around
        // integer boundaries) into uv1.y.
        if (uv1.y > 500.0) {
            uv1.x = clamp(r / rmin, 0.0, 1.0);
        } else if (uv1.y > 0.5) {
            let fs_bin = round(clamp(uv1.y - 1.0, 0.0, 1.0) * 255.0);
            uv1.y = 10.0 + fs_bin + 0.1 + 0.4 * clamp(r / rmin, 0.0, 1.0);
        }
        wp = w.xyz + side * edge * max(r, rmin);
        // the sun shadow pass (no target size) with a widening factor: the ribbon of the game's ray-traced passes,
        // flat, turned by a random direction per strand (here a hash of the strand's root normal and the
        // accumulation frame in F.frame.w, so a many-frame picture averages the turns the way the game's frames
        // do; the game's own hash is not read) and the factor times its own width
        if (F.frame.y > 1.0e8 && F.frame.x >= 1.0) {
            let hn = v.nrm + vec3(F.frame.w * 0.618034, F.frame.w * 0.414214, F.frame.w * 0.732051);
            let hsh = fract(sin(vec3(dot(hn, vec3(12.9898, 78.233, 37.719)), dot(hn, vec3(39.346, 11.135, 83.155)), dot(hn, vec3(73.156, 52.235, 9.151)))) * 43758.5453) * 2.0 - 1.0;
            var rs = cross(td, normalize(hsh + vec3(1.0e-4, 0.0, 0.0)));
            rs = rs / max(length(rs), 1e-5);
            wp = w.xyz + rs * edge * r * F.frame.x;
        }
    }
    o.clip = F.view_proj * vec4(wp, 1.0);
    o.world = wp;
    o.nrm = (m * vec4(v.nrm, 0.0)).xyz;
    o.tan = vec4((m * vec4(v.tan.xyz, 0.0)).xyz, edge);
    o.uv0 = v.uv0;
    o.uv1 = uv1;
    o.uv23 = v.uv23;
    o.col = v.col;
    o.extra = v.extra;
    // w: -1 on a mirrored instance (right-hand wheels): its triangles wind
    // the other way, so front_facing is reversed there
    let det = determinant(mat3x3<f32>(m[0].xyz, m[1].xyz, m[2].xyz));
    o.extra.w = select(1.0, -1.0, det < 0.0);
    o.tint = v.tint;
    o.zone = v.zone.xy;
    o.rest = v.pos;
    o.rest_n = v.nrm;
    return o;
}

// The ground the surroundings show under the horizon: a plain of asphalt,
// lit by the sun and the sky like a diffuse surface facing up. Kept darker
// than the sky at the horizon (moonlight on it would outshine a night sky),
// so the horizon always reads.
fn ground_col() -> vec3<f32> {
    let sun = F.sun_col.rgb * (F.sun_dir.w * max(normalize(F.sun_dir.xyz).y, 0.0) * 3.0 / 3.14159);
    let g = vec3(0.185, 0.19, 0.20) * (sun + neutral(F.sky_top.rgb, 0.8) * F.misc.w);
    let w = vec3(0.2126, 0.7152, 0.0722);
    return g * min(1.0, 0.6 * dot(F.sky_hor.rgb, w) / max(dot(g, w), 0.00001));
}

// A glow around the sun, pow(s, n) * amp, widened by a reflection lobe of
// width a (roughness squared): the two widths add in quadrature and the
// peak drops by the same factor, so the glow keeps its energy.
fn sun_glow(s: f32, n: f32, amp: f32, a: f32) -> f32 {
    let k = 1.0 / (1.0 + 0.5 * n * a * a);
    return amp * k * pow(s, n * k);
}

// The surroundings along d (unit length): sky from horizon to zenith with
// the glow of the sun, and the ground under the horizon. `blur` is the
// roughness of the surface that reflects them (0 = as seen directly): the
// horizon line, the sky gradient and the glow widen with it. The sun's disc
// is not part of it: the direct specular term is its reflection.
fn environment(d: vec3<f32>, blur: f32) -> vec3<f32> {
    let a = blur * blur;
    if (hdr()) {
        return mix(sky_radiance(d), sky_ambient(d), smoothstep(0.15, 0.85, blur));
    }
    if (viewer_sky()) {
        return viewer_sky_rad(d, blur);
    }
    let y = clamp(d.y, -1.0, 1.0);
    let t = mix(max(y, 0.0), 0.35, min(a * 1.5, 1.0));
    var c = mix(F.sky_hor.rgb, F.sky_top.rgb, pow(t, 0.6));
    let s = max(dot(d, normalize(F.sun_dir.xyz)), 0.0);
    c += F.sun_col.rgb * ((sun_glow(s, 8.0, 0.15, a) + sun_glow(s, 160.0, 0.45, a)) * F.sun_dir.w);
    // the ground pales a little into the haze towards the horizon
    let g = mix(ground_col(), F.sky_hor.rgb, 0.1 * exp(min(y, 0.0) * 12.0) * (1.0 - min(a * 1.5, 1.0)));
    let w = 0.006 + 1.5 * a;
    return mix(g, c, smoothstep(-w, w, y));
}

// The surroundings as the camera sees them: with the sun's disc.
fn sky(d: vec3<f32>) -> vec3<f32> {
    if (hdr()) { return sky_radiance(d) + sky_discs(d); }
    if (viewer_sky()) {
        let sc = viewer_sky_scale();
        return viewer_sky_rad(d, 0.0) + sky_discs(d) * (sc * 0.42 * smoothstep(-0.01, 0.01, d.y));
    }
    let s = max(dot(d, normalize(F.sun_dir.xyz)), 0.0);
    let disc = smoothstep(0.99972, 0.99984, s) * smoothstep(-0.006, 0.006, d.y);
    return environment(d, 0.0) + F.sun_col.rgb * (disc * 40.0 * F.sun_dir.w);
}

// Share of the light on the ground that it sends back: the same ground as
// the map's scene (atmo.rs GROUND_ALBEDO).
const GROUND_ALBEDO: f32 = 0.15;

// The sky's diffuse light on a surface facing n (irradiance / pi), mostly
// desaturated (its full colour tinted every shaded surface blue-white).
fn sky_light(n: vec3<f32>) -> vec3<f32> {
    return mix(neutral(F.sky_hor.rgb, 0.8) * 0.6, neutral(F.sky_top.rgb, 0.8), n.y * 0.5 + 0.5) * F.misc.w;
}

// Diffuse light from the surroundings on a surface facing n (irradiance /
// pi), built as the map's scene builds its ambient cube (atmo.wgsl
// cs_ambient): the sky; a ground of GROUND_ALBEDO lit by the sun and the
// sky, which fills (1 - n.y) / 2 of what the surface sees; and the sun light
// bounced off lit surroundings that reaches it from every side, the
// timecycle's ambient_bounce_intensity (sun_col.w) x the ground's albedo.
// The ground keeps a model lit from behind by a low sun lit on its shaded
// side, as the game does.
fn ambient(n: vec3<f32>) -> vec3<f32> {
    if (hdr()) { return sky_ambient(n); }
    if (viewer_sky()) { return sky_ambient(n) * (viewer_sky_scale() * F.misc.w); }
    let l = normalize(F.sun_dir.xyz);
    // the sun's light on the ground, / pi (sun_e's light on a level surface)
    let e_sun = F.sun_col.rgb * (F.sun_dir.w * 3.0 * max(l.y, 0.0) / PI);
    let ground = GROUND_ALBEDO * (e_sun + sky_light(vec3(0.0, 1.0, 0.0)));
    let below = 0.5 - 0.5 * clamp(n.y, -1.0, 1.0);
    // a surface facing down sees little sky
    let sky = sky_light(n) * (1.0 - 0.8 * smoothstep(0.0, 1.0, -n.y));
    return sky + ground * below + e_sun * (GROUND_ALBEDO * F.sun_col.w);
}

// Retail ACES 1.3 Reference Gamut Compression helper (AP1 channel distance compression,
// verified in `postfx_aces:CS_BakeACESWithGamutCompress*`).
fn aces_rgc_ch(d: f32, lim: f32, thr: f32, pwr: f32) -> f32 {
    if (d <= thr) { return d; }
    let s = (lim - thr) / pow(max(pow((1.0 - thr) / (lim - thr), -pwr) - 1.0, 1e-4), 1.0 / pwr);
    let nd = (d - thr) / max(s, 1e-4);
    return thr + s * nd / pow(1.0 + pow(max(nd, 0.0), pwr), 1.0 / pwr);
}

// Retail Model Viewer ACES 1.3 tonemapper (`postfx_aces`):
// Linear Rec.709 (D65) -> ACES AP1 (D60 Bradford) -> ACES 1.3 Reference Gamut Compression
// -> ACES RRT+ODT filmic curve (1.65x pre-exposure preserves mid-grey parity) -> Linear Rec.709.
fn aces(x: vec3<f32>) -> vec3<f32> {
    let c = max(x, vec3(0.0));
    var ap1 = vec3(
        0.59719 * c.r + 0.35458 * c.g + 0.04823 * c.b,
        0.07600 * c.r + 0.90834 * c.g + 0.01566 * c.b,
        0.02840 * c.r + 0.13383 * c.g + 0.83777 * c.b,
    );
    let ach = max(ap1.r, max(ap1.g, ap1.b));
    if (ach > 1e-5) {
        let inv_ach = 1.0 / ach;
        let dr = aces_rgc_ch((ach - ap1.r) * inv_ach, 1.147, 0.815, 1.2);
        let dg = aces_rgc_ch((ach - ap1.g) * inv_ach, 1.264, 0.803, 1.2);
        let db = aces_rgc_ch((ach - ap1.b) * inv_ach, 1.312, 0.880, 1.2);
        ap1 = vec3(ach - dr * ach, ach - dg * ach, ach - db * ach);
    }
    let v = ap1 * 1.65;
    let a = v * (v + 0.0245786) - 0.000090537;
    let b = v * (0.983729 * v + 0.4329510) + 0.238081;
    let o = a / b;
    let rgb = vec3(
        1.60475 * o.r - 0.53108 * o.g - 0.07367 * o.b,
       -0.10208 * o.r + 1.10813 * o.g - 0.00605 * o.b,
       -0.00327 * o.r - 0.07276 * o.g + 1.07602 * o.b,
    );
    return clamp(rgb, vec3(0.0), vec3(1.0));
}

// Retail CIE 1931 XYZ -> CIE RGB matrix verified in `TL_PS_PBR_MATERIAL_IRIDESCENCE`,
// `TL_PS_PBR_MATERIAL_DIFFRACTION`, and `TL_PS_PBR_MATERIAL_EYE`.
fn cie_xyz_to_rgb(xyz: vec3<f32>) -> vec3<f32> {
    return max(vec3(
        2.37067 * xyz.x - 0.900041 * xyz.y - 0.470634 * xyz.z,
       -0.513885 * xyz.x + 1.4253 * xyz.y + 0.0885814 * xyz.z,
        0.0052982 * xyz.x - 0.0146949 * xyz.y + 1.0094 * xyz.z,
    ), vec3(0.0));
}

// Belcour & Barla (SIGGRAPH 2017) spectral thin-film interference (`TL_PS_PBR_MATERIAL_IRIDESCENCE`
// and `standard_vehicle_iridescence_alpha`): Snell cos_t with wet external IOR `n_ext`, Airy
// Fourier sensitivity in CIE XYZ -> retail CIE RGB.
fn eval_iridescence(cos_theta: f32, d_um: f32, n_film: f32, n_ext: f32, base_f0: vec3<f32>) -> vec3<f32> {
    let nf = max(n_film, 1.01);
    let sin2_t = (n_ext / nf) * (n_ext / nf) * max(1.0 - cos_theta * cos_theta, 0.0);
    let cos_t = sqrt(max(1.0 - sin2_t, 0.001));
    let opd = 2.0 * nf * d_um * cos_t; // optical path difference in micrometres
    let r12 = (nf - n_ext) / (nf + n_ext);
    let f12 = r12 * r12;
    let phi = 6.2831853 * opd;
    // CIE XYZ Fourier sensitivity peaks (1/lambda in um^-1: 1.75, 1.92, 2.25) with Gaussian damping
    let env1 = exp(-0.18 * opd * opd);
    let env2 = exp(-0.72 * opd * opd);
    let xyz = vec3(
        1.0 + env1 * cos(phi * 1.75) + 0.35 * env2 * cos(2.0 * phi * 1.75),
        1.0 + env1 * cos(phi * 1.92) + 0.35 * env2 * cos(2.0 * phi * 1.92),
        1.0 + env1 * cos(phi * 2.25) + 0.35 * env2 * cos(2.0 * phi * 2.25),
    ) * 0.5;
    let rgb = cie_xyz_to_rgb(xyz);
    let norm_tint = rgb / max(dot(rgb, vec3(0.333333)), 0.1);
    return mix(base_f0, base_f0 * norm_tint, clamp(sqrt(f12) * 2.4, 0.0, 1.0));
}

// Estevez & Kulla (SIGGRAPH 2017) "Charlie" Production Microfiber Sheen BRDF
// (exact constants verified in `TL_PS_PBR_MATERIAL_SHEEN`).
fn charlie_l(x: f32, r: f32) -> f32 {
    let t = (1.0 - r) * (1.0 - r);
    let a = 25.3245 - 3.7772 * t;
    let b = 3.32435 + 0.50552 * t;
    let c = 0.16801 + 0.03022 * t;
    let d = -1.27393 - 0.70367 * t;
    let e = -4.85967 + 0.53913 * t;
    return a / (1.0 + b * pow(max(x, 1e-4), c)) + d * x + e;
}

fn charlie_lambda(c: f32, r: f32) -> f32 {
    if (c < 0.5) { return exp(charlie_l(c, r)); }
    return exp(2.0 * charlie_l(0.5, r) - charlie_l(1.0 - c, r));
}

fn charlie_d(alpha: f32, ndh: f32) -> f32 {
    let inv_a = 1.0 / max(alpha, 0.04);
    let sin2h = max(1.0 - ndh * ndh, 0.0078125);
    return (2.0 + inv_a) * pow(sin2h, 0.5 * inv_a) / 6.2831853;
}

// Wyman, Sloan & Shirley (JCGT 2013) Analytical CIE 1931 XYZ Spectral Fit
// (exact peak wavelengths & widths verified in `TL_PS_PBR_MATERIAL_DIFFRACTION`).
fn cie_spectral_xyz(wl: f32) -> vec3<f32> {
    let t1 = (wl - 442.0) * select(0.0374, 0.0624, wl < 442.0);
    let t2 = (wl - 599.8) * select(0.0323, 0.0264, wl < 599.8);
    let t3 = (wl - 501.1) * select(0.0382, 0.0490, wl < 501.1);
    let x = 0.362 * exp(-0.5 * t1 * t1) + 1.056 * exp(-0.5 * t2 * t2) - 0.065 * exp(-0.5 * t3 * t3);
    let u1 = (wl - 568.8) * select(0.0247, 0.0213, wl < 568.8);
    let u2 = (wl - 530.9) * select(0.0322, 0.0613, wl < 530.9);
    let y = 0.821 * exp(-0.5 * u1 * u1) + 0.286 * exp(-0.5 * u2 * u2);
    let v1 = (wl - 437.0) * select(0.0278, 0.0845, wl < 437.0);
    let v2 = (wl - 459.0) * select(0.0725, 0.0385, wl < 459.0);
    let z = 1.217 * exp(-0.5 * v1 * v1) + 0.681 * exp(-0.5 * v2 * v2);
    return max(vec3(x, y, z), vec3(0.0));
}

// pull a colour towards its own luminance by k (0 = unchanged, 1 = grey)
fn neutral(c: vec3<f32>, k: f32) -> vec3<f32> {
    return mix(c, vec3(dot(c, vec3(0.2126, 0.7152, 0.0722))), k);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

fn checker(uv: vec2<f32>) -> f32 {
    let c = floor(uv * 8.0);
    return select(0.35, 0.9, (i32(c.x) + i32(c.y)) % 2 == 0);
}

fn gap_tint(g: u32) -> vec3<f32> {
    if (g == 2u) { return vec3(0.95, 0.08, 0.05); }
    if (g == 1u) { return vec3(0.95, 0.75, 0.05); }
    return vec3(0.15, 0.75, 0.25);
}

// Brightness the clothing gradient map gives a colour at the tile's grey
// value g, relative to the colour itself: the dark half is exact (0.1 x the
// colour at g = 0, the colour at 0.5); the light half, which also
// desaturates in the game, is kept as a gentle brightening.
fn weave_gain(g: f32) -> f32 {
    if (g < 0.5) { return 0.1 + 1.8 * g; }
    return 1.0 + 0.5 * (g - 0.5);
}


// Hair and fur strands (material class 12): a three-lobe fibre model.
// R, TT and TRT lobes with a Gaussian along the strand and the published
// fits around it (Karis, "Physically Based Hair Shading in Unreal"), plus
// its multiple-scattering term. What is taken from the game's own hair
// lighting program: the index of refraction (F0 = 0.046461) and the
// absorption of the base colour, sigma = 0.0478501 ln(colour)^2 per
// channel. The game weights its lobes with four lookup tables; those are
// not used here yet, so the lobe shapes are the published fits.
fn hair_g(b: f32, theta: f32) -> f32 {
    return exp(-0.5 * theta * theta / (b * b)) / (2.5066283 * b);
}

fn hair_f(c: f32) -> f32 {
    let f0 = 0.046461;
    return f0 + (1.0 - f0) * pow(1.0 - c, 5.0);
}

// Transmittance of the fibre for a path of `p` fibre widths.
fn hair_t(colour: vec3<f32>, p: f32) -> vec3<f32> {
    let lc = log(max(colour, vec3(0.0001)));
    return exp(-0.0478501 * lc * lc * p);
}

fn hair_light(colour: vec3<f32>, t: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, scatter: f32) -> vec3<f32> {
    let vol = dot(v, l);
    let sin_l = clamp(dot(t, l), -1.0, 1.0);
    let sin_v = clamp(dot(t, v), -1.0, 1.0);
    let cos_d = cos(0.5 * abs(asin(sin_v) - asin(sin_l)));
    let lp = l - sin_l * t;
    let vp = v - sin_v * t;
    let cos_phi = dot(lp, vp) * inverseSqrt(dot(lp, lp) * dot(vp, vp) + 0.0001);
    let cos_half = sqrt(clamp(0.5 + 0.5 * cos_phi, 0.0, 1.0));
    let n_p = 1.19 / cos_d + 0.36 * cos_d;
    let shift = 0.035;
    let r2 = rough * rough;
    var s = vec3(0.0);
    // R: light reflected off the surface of the fibre
    let m_r = hair_g(r2 * 1.4142135 * cos_half + 0.02, sin_l + sin_v + 2.0 * shift);
    s += vec3(m_r * 0.25 * cos_half * hair_f(sqrt(clamp(0.5 + 0.5 * vol, 0.0, 1.0))));
    // TT: light passing through the fibre
    let a = 1.0 / n_p;
    let h = cos_half * (1.0 + a * (0.6 - 0.8 * cos_phi));
    let f_tt = hair_f(cos_d * sqrt(clamp(1.0 - h * h, 0.0, 1.0)));
    let m_tt = hair_g(r2 * 0.5 + 0.02, sin_l + sin_v - shift);
    let t_tt = hair_t(colour, 0.5 * sqrt(max(1.0 - h * h * a * a, 0.0)) / cos_d * 2.0);
    s += m_tt * exp(-3.65 * cos_phi - 3.98) * (1.0 - f_tt) * (1.0 - f_tt) * t_tt;
    // TRT: light reflected once inside the fibre
    let f_trt = hair_f(cos_d * 0.5);
    let m_trt = hair_g(r2 * 2.0 + 0.02, sin_l + sin_v - 4.0 * shift);
    let t_trt = hair_t(colour, 0.8 / cos_d * 2.0);
    s += m_trt * exp(17.0 * cos_phi - 16.78) * (1.0 - f_trt) * (1.0 - f_trt) * f_trt * t_trt;
    // many fibres: light scattered between strands
    let kajiya = 1.0 - abs(sin_l);
    let fake_n = normalize(v - t * sin_v);
    let ndl = clamp((dot(fake_n, l) + 1.0) * 0.25, 0.0, 1.0);
    // (in full light the published model adds no tint to this term)
    s += sqrt(colour) * (mix(ndl, kajiya, 0.33) * scatter / 3.14159);
    return max(s, vec3(0.0));
}

// The light sum of the game's hair lighting program for one light,
// transcribed from the compiled code (block 02564-027a8 of
// TL_PS_PBR_MATERIAL_HAIR; read once by hand, medium confidence), with its
// four lookup tables. Returns the light leaving towards the viewer per unit
// of light colour. `t` strand direction, `n` the tube normal (perpendicular
// to the strand), `v` to the eye, `l` to the light, `g0` and `y` the two
// per-material values the game bakes (not decoded: fixed here).
fn hair_game(colour: vec3<f32>, t: vec3<f32>, n: vec3<f32>, root: vec3<f32>, v: vec3<f32>, l: vec3<f32>, g0: f32, y: f32, e: f32) -> vec3<f32> {
    let c = normalize(cross(n, t));
    // (the view vector here points to the eye; the tables put the surface
    // reflection where light and eye are on the same side of the strand)
    let sin_o = clamp(dot(v, t), -1.0, 1.0);
    let sin_i = clamp(dot(l, t), -1.0, 1.0);
    let ln = dot(l, n);
    let lc = dot(l, c);
    let vn = dot(v, n);
    let vc = dot(v, c);
    let cos_phi = clamp((ln * vn + lc * vc) / sqrt(max((vn * vn + vc * vc) * (ln * ln + lc * lc), 0.000001)), -1.0, 1.0);
    let h = clamp(vc / sqrt(max(0.000001, 1.0 - sin_o * sin_o)), -1.0, 1.0);
    // reflectance and path length; absorption of the colour
    let a = textureSampleLevel(t_hair_a, samp_clamp, vec2(clamp(sin_o * sin_o, 0.0, 1.0), 0.5), 0.0); // between its two rows: their mean
    let f = a.r;
    let lcol = log(max(colour, vec3(0.0000001)));
    let tt0 = exp(-0.0478501 * lcol * lcol * a.a);
    let tt = (1.0 - f) * (1.0 - f) * tt0;
    let trt = (f * tt0) * tt;
    let res = (f * tt0) * trt / max(vec3(0.0001), vec3(1.0) - f * tt0);
    let pz = 1.0 - g0;
    let pc = vec3(
        textureSampleLevel(t_hair_p, samp_clamp, vec3(colour.r, y, pz), 0.0).r,
        textureSampleLevel(t_hair_p, samp_clamp, vec3(colour.g, y, pz), 0.0).r,
        textureSampleLevel(t_hair_p, samp_clamp, vec3(colour.b, y, pz), 0.0).r);
    // roughness slice: z0 = k g0 + (1 - g0) with k the light's source term;
    // the table is flat at z = 1, so a distant light takes k = 0
    let z0 = 1.0 - g0;
    let zb = 0.375 + 0.25 * z0;
    let zc = 0.25 + 0.5 * z0;
    let muv = vec2(0.5 + 0.5 * sin_i, 0.5 + 0.5 * sin_o);
    let m0 = textureSampleLevel(t_hair_m, samp_clamp, vec3(muv, z0), 0.0);
    let mb = textureSampleLevel(t_hair_m, samp_clamp, vec3(muv, zb), 0.0);
    let mc = textureSampleLevel(t_hair_m, samp_clamp, vec3(muv, zc), 0.0);
    let tphi = 0.5 + 0.5 * cos_phi;
    let nx = clamp(abs(sin_o) * abs(sin_o) * abs(sin_o), 0.0, 1.0);
    let n1 = textureSampleLevel(t_hair_n, samp_clamp, vec3(nx, 0.515873 + 0.484127 * tphi, 0.5 + 0.5 * h), 0.0).rgb;
    let n2 = textureSampleLevel(t_hair_n, samp_clamp, vec3(nx, 0.484127 * tphi, 0.5 + 0.5 * h), 0.0).rgb;
    let cos_i = sqrt(clamp(1.0 - sin_i * sin_i, 0.0, 1.0));
    let nr = mix(n1.r, cos_i / 3.14159265, 0.333);
    let ntrt = mix(n1.b, cos_i, 0.25);
    let nr2 = mix(n2.r, nr, 0.333);
    let ng2 = mix(n2.g, n1.g, 0.333);
    let nb2 = mix(n2.b, ntrt, 0.25);
    let q = tt * y;
    let inv2pi = 0.15915494;
    let s0 = tt * ng2 * m0.g + trt * nb2 * m0.b + res * m0.a * inv2pi;
    let sc = vec3(f * nr * mc.r) + tt * n1.g * mc.g + trt * ntrt * mc.b + res * mc.a * inv2pi;
    let sb = q * q * cos_i * inv2pi + (vec3(f * mb.r) + tt * mb.g + trt * mb.b + res * mb.a) * inv2pi;
    // the program divides by the colour here and multiplies it back later
    let coloured = pc * (s0 + q * sc + q * q * sb);
    // the light's size factor a / (a + 0.25 s (3 (0.1 + m) + s)) scales both
    // parts; s is the source size from the light's record, near 0 for the
    // sun, so the factor is 1
    let area = 1.0;
    // visibility: the side of the head the light is on (the root normal)
    // times the azimuth term sat(1 + cos phi), and a factor 1.5 - 0.5 e:
    // W = ((1 - e) D A + e)(1.5 - 0.5 e) (read once from the program, medium
    // confidence). The fill e of the unlit side is a stored alpha times a
    // fade by depth and light (run-time values, not read); here the
    // parameter ramp's blue value with the fade taken as 1
    let w = (clamp(dot(root, l), 0.0, 1.0) * clamp(1.0 + cos_phi, 0.0, 1.0) * (1.0 - e) + e) * (1.5 - 0.5 * e);
    return max(w * (coloured * colour / max(colour, vec3(0.000001)) + vec3(f * m0.r * nr2 * area)), vec3(0.0));
}

// The ambient part of the game's hair lighting (read once from the same
// program, medium confidence): ambient light x base colour x this factor.
// `o` (0..1) comes from the strand's profile value and a depth the program
// reads; 1 is the outer hair. The environment reflection it also subtracts
// and adds is left out (small).
fn hair_ambient(t: vec3<f32>, v: vec3<f32>, g0: f32, o: f32) -> f32 {
    let sin_o = clamp(dot(v, t), -1.0, 1.0);
    let cos_o = sqrt(max(1.0 - sin_o * sin_o, 0.0));
    let f = textureSampleLevel(t_hair_a, samp_clamp, vec2(clamp(sin_o * sin_o, 0.0, 1.0), 0.5), 0.0).r;
    return (0.31831 + 0.68169 * exp(-7.21348 * g0 * (1.0 - 0.5 * ((1.0 - f) + cos_o)))) * (0.195 + 0.91 * o);
}

// The game's environment table (generated by the game at start-up, as read
// by the shader archive work; recomputed here from its definition at 16 x 16
// texel centres): x = N.V, y = perceptual roughness; r = the part weighted
// by (F90 - F0), g = the total reflectance (scale + bias).
const ENV_N: i32 = 16;
const ENV_TAB: array<vec2<f32>, 256> = array<vec2<f32>, 256>(
    vec2(0.8523, 0.9995), vec2(0.6112, 1.0000), vec2(0.4276, 1.0000), vec2(0.2910, 1.0000), vec2(0.1918, 1.0000), vec2(0.1217, 1.0000), vec2(0.0738, 1.0000), vec2(0.0423, 1.0000), vec2(0.0226, 1.0000), vec2(0.0111, 1.0000), vec2(0.0048, 1.0000), vec2(0.0018, 1.0000), vec2(0.0005, 1.0000), vec2(0.0001, 1.0000), vec2(0.0000, 1.0000), vec2(0.0000, 1.0000),
    vec2(0.7874, 0.9554), vec2(0.6006, 0.9946), vec2(0.4239, 0.9981), vec2(0.2898, 0.9995), vec2(0.1913, 0.9995), vec2(0.1215, 0.9995), vec2(0.0739, 1.0000), vec2(0.0425, 1.0000), vec2(0.0228, 1.0000), vec2(0.0112, 1.0000), vec2(0.0049, 1.0000), vec2(0.0018, 1.0000), vec2(0.0005, 1.0000), vec2(0.0001, 1.0000), vec2(0.0000, 1.0000), vec2(0.0000, 1.0000),
    vec2(0.6385, 0.8877), vec2(0.5464, 0.9605), vec2(0.4035, 0.9840), vec2(0.2820, 0.9932), vec2(0.1885, 0.9961), vec2(0.1206, 0.9967), vec2(0.0739, 0.9977), vec2(0.0430, 0.9992), vec2(0.0233, 0.9995), vec2(0.0115, 0.9995), vec2(0.0051, 0.9995), vec2(0.0019, 0.9995), vec2(0.0006, 0.9995), vec2(0.0001, 0.9994), vec2(0.0000, 1.0000), vec2(0.0000, 1.0000),
    vec2(0.5192, 0.8964), vec2(0.4482, 0.9074), vec2(0.3549, 0.9482), vec2(0.2589, 0.9704), vec2(0.1784, 0.9815), vec2(0.1169, 0.9870), vec2(0.0734, 0.9916), vec2(0.0434, 0.9938), vec2(0.0241, 0.9959), vec2(0.0123, 0.9964), vec2(0.0056, 0.9970), vec2(0.0023, 0.9975), vec2(0.0008, 0.9981), vec2(0.0002, 0.9991), vec2(0.0000, 0.9987), vec2(0.0000, 0.9979),
    vec2(0.4148, 0.9194), vec2(0.3520, 0.8836), vec2(0.2877, 0.9062), vec2(0.2201, 0.9328), vec2(0.1584, 0.9524), vec2(0.1081, 0.9660), vec2(0.0697, 0.9741), vec2(0.0426, 0.9802), vec2(0.0244, 0.9839), vec2(0.0130, 0.9862), vec2(0.0063, 0.9879), vec2(0.0027, 0.9873), vec2(0.0010, 0.9897), vec2(0.0003, 0.9911), vec2(0.0001, 0.9923), vec2(0.0000, 0.9929),
    vec2(0.3255, 0.9367), vec2(0.2733, 0.8865), vec2(0.2245, 0.8835), vec2(0.1766, 0.8992), vec2(0.1321, 0.9181), vec2(0.0937, 0.9344), vec2(0.0630, 0.9462), vec2(0.0403, 0.9541), vec2(0.0242, 0.9599), vec2(0.0135, 0.9663), vec2(0.0070, 0.9718), vec2(0.0033, 0.9757), vec2(0.0013, 0.9774), vec2(0.0005, 0.9802), vec2(0.0001, 0.9818), vec2(0.0000, 0.9830),
    vec2(0.2532, 0.9474), vec2(0.2112, 0.8970), vec2(0.1727, 0.8770), vec2(0.1371, 0.8760), vec2(0.1052, 0.8845), vec2(0.0771, 0.8927), vec2(0.0539, 0.9042), vec2(0.0359, 0.9175), vec2(0.0226, 0.9281), vec2(0.0132, 0.9350), vec2(0.0073, 0.9425), vec2(0.0037, 0.9479), vec2(0.0016, 0.9533), vec2(0.0006, 0.9575), vec2(0.0002, 0.9624), vec2(0.0000, 0.9643),
    vec2(0.1969, 0.9531), vec2(0.1627, 0.9039), vec2(0.1323, 0.8734), vec2(0.1052, 0.8564), vec2(0.0814, 0.8468), vec2(0.0608, 0.8539), vec2(0.0438, 0.8628), vec2(0.0301, 0.8718), vec2(0.0197, 0.8831), vec2(0.0123, 0.8936), vec2(0.0071, 0.9036), vec2(0.0038, 0.9119), vec2(0.0019, 0.9192), vec2(0.0008, 0.9251), vec2(0.0003, 0.9303), vec2(0.0001, 0.9350),
    vec2(0.1538, 0.9548), vec2(0.1257, 0.9040), vec2(0.1013, 0.8636), vec2(0.0802, 0.8312), vec2(0.0621, 0.8227), vec2(0.0470, 0.8192), vec2(0.0344, 0.8234), vec2(0.0243, 0.8300), vec2(0.0165, 0.8382), vec2(0.0107, 0.8461), vec2(0.0065, 0.8546), vec2(0.0037, 0.8614), vec2(0.0019, 0.8686), vec2(0.0009, 0.8766), vec2(0.0003, 0.8830), vec2(0.0001, 0.8895),
    vec2(0.1212, 0.9533), vec2(0.0977, 0.8966), vec2(0.0777, 0.8456), vec2(0.0610, 0.8151), vec2(0.0472, 0.7979), vec2(0.0360, 0.7907), vec2(0.0266, 0.7875), vec2(0.0192, 0.7864), vec2(0.0133, 0.7891), vec2(0.0088, 0.7921), vec2(0.0056, 0.7965), vec2(0.0033, 0.8032), vec2(0.0018, 0.8096), vec2(0.0009, 0.8161), vec2(0.0004, 0.8223), vec2(0.0001, 0.8291),
    vec2(0.0968, 0.9495), vec2(0.0766, 0.8830), vec2(0.0600, 0.8253), vec2(0.0468, 0.7947), vec2(0.0362, 0.7746), vec2(0.0275, 0.7598), vec2(0.0205, 0.7486), vec2(0.0148, 0.7417), vec2(0.0105, 0.7363), vec2(0.0071, 0.7353), vec2(0.0046, 0.7371), vec2(0.0028, 0.7383), vec2(0.0016, 0.7417), vec2(0.0008, 0.7456), vec2(0.0004, 0.7497), vec2(0.0001, 0.7547),
    vec2(0.0784, 0.9437), vec2(0.0605, 0.8640), vec2(0.0468, 0.8066), vec2(0.0363, 0.7724), vec2(0.0278, 0.7460), vec2(0.0211, 0.7244), vec2(0.0157, 0.7076), vec2(0.0114, 0.6930), vec2(0.0082, 0.6854), vec2(0.0056, 0.6782), vec2(0.0037, 0.6729), vec2(0.0023, 0.6696), vec2(0.0014, 0.6687), vec2(0.0007, 0.6685), vec2(0.0003, 0.6695), vec2(0.0001, 0.6708),
    vec2(0.0645, 0.9361), vec2(0.0485, 0.8407), vec2(0.0370, 0.7836), vec2(0.0283, 0.7447), vec2(0.0215, 0.7119), vec2(0.0162, 0.6853), vec2(0.0120, 0.6617), vec2(0.0088, 0.6459), vec2(0.0063, 0.6301), vec2(0.0043, 0.6179), vec2(0.0029, 0.6084), vec2(0.0019, 0.6008), vec2(0.0011, 0.5945), vec2(0.0006, 0.5895), vec2(0.0003, 0.5861), vec2(0.0001, 0.5835),
    vec2(0.0539, 0.9270), vec2(0.0394, 0.8180), vec2(0.0296, 0.7591), vec2(0.0223, 0.7134), vec2(0.0168, 0.6754), vec2(0.0125, 0.6421), vec2(0.0093, 0.6175), vec2(0.0068, 0.5937), vec2(0.0048, 0.5746), vec2(0.0034, 0.5590), vec2(0.0023, 0.5442), vec2(0.0015, 0.5317), vec2(0.0009, 0.5215), vec2(0.0005, 0.5121), vec2(0.0003, 0.5044), vec2(0.0001, 0.4975),
    vec2(0.0457, 0.9166), vec2(0.0324, 0.7979), vec2(0.0239, 0.7313), vec2(0.0178, 0.6790), vec2(0.0132, 0.6347), vec2(0.0098, 0.5997), vec2(0.0071, 0.5679), vec2(0.0052, 0.5417), vec2(0.0037, 0.5199), vec2(0.0026, 0.4989), vec2(0.0018, 0.4812), vec2(0.0012, 0.4658), vec2(0.0007, 0.4514), vec2(0.0004, 0.4391), vec2(0.0002, 0.4276), vec2(0.0001, 0.4174),
    vec2(0.0393, 0.9050), vec2(0.0269, 0.7754), vec2(0.0194, 0.7023), vec2(0.0142, 0.6430), vec2(0.0104, 0.5938), vec2(0.0076, 0.5540), vec2(0.0056, 0.5196), vec2(0.0040, 0.4909), vec2(0.0029, 0.4641), vec2(0.0020, 0.4416), vec2(0.0014, 0.4215), vec2(0.0009, 0.4031), vec2(0.0006, 0.3867), vec2(0.0003, 0.3719), vec2(0.0002, 0.3580), vec2(0.0001, 0.3458)
);

fn env_tab(nv: f32, y: f32) -> vec2<f32> {
    let n = f32(ENV_N);
    let px = clamp(nv * n - 0.5, 0.0, n - 1.0);
    let py = clamp(y * n - 0.5, 0.0, n - 1.0);
    let x0 = i32(floor(px));
    let y0 = i32(floor(py));
    let x1 = min(x0 + 1, ENV_N - 1);
    let y1 = min(y0 + 1, ENV_N - 1);
    let fx = px - f32(x0);
    let fy = py - f32(y0);
    let a = mix(ENV_TAB[y0 * ENV_N + x0], ENV_TAB[y0 * ENV_N + x1], fx);
    let b = mix(ENV_TAB[y1 * ENV_N + x0], ENV_TAB[y1 * ENV_N + x1], fx);
    return mix(a, b, fy);
}

struct MeshOut {
    @location(0) col: vec4<f32>,
    @builtin(sample_mask) mask: u32,
};

// interleaved gradient noise, as the game's strand visibility pass uses it
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829 * fract(0.0671106 * p.x + 0.00583715 * p.y));
}

// Share of the sun's light that reaches a point, from the sun shadow map (1 where there is none): 3 x 3 taps
// of a linear comparison. A stand-in for the game's shadow filtering, which is not read.
// The camera depth pre-pass at a pixel (reversed: nearer is larger; 0: nothing drawn).
fn eye_depth(p: vec2<i32>) -> f32 {
    let lim = vec2<i32>(F.frame.yz) - 1;
    return textureLoad(t_cam_depth, clamp(p, vec2(0), lim), 0);
}

// The game's openness of a strand pixel (read from its hair lighting program
// by the shader archive work): over 16 neighbours at (dx, dy), dx and dy in
// -2, -1, 1, 2, the weighted share that is not in front of the pixel, by
// depth. 1: the nearest thing in its block of pixels; towards 0: seen
// through a gap.
fn strand_openness(clip: vec4<f32>) -> f32 {
    if (F.light_vp[3][3] == 0.0) { return 1.0; }
    let p = vec2<i32>(clip.xy);
    let z = clip.z * 1.0001 + 1.0e-7;
    var s = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            if (x == 0 || y == 0) { continue; }
            let far = abs(x) + abs(y);
            let w = select(select(0.376603, 0.209611, far == 4), 0.676634, far == 2);
            if (eye_depth(p + vec2(x, y)) <= z) { s += w; }
        }
    }
    return clamp(0.15249 * s, 0.0, 1.0);
}

// Share of a hair pixel's diffuse ambient that the game's screen-space ray march finds open (1 = all open).
// The game's diffuse ambient is its screen-probe light: probes sit on the drawn pixels, hair probes
// turned by the strand tangent; each probe ray is first marched on screen through the depth buffer, and
// only a ray the march does not stop goes on into the ray-tracing structure; the pixel then takes a
// cosine lobe around the tangent from its probes. Ported here: the screen march, as read from the
// game's ray request pass (high confidence on the march, medium on the parameters): the ray runs from
// the pixel for L = the view depth, at most 1 m at character range (the game's cap past 1 m reads a
// frame value not traced); 8 depth taps at (k + 1 + r) / 8 of the way on screen (r random per ray), with
// depth interpolated on screen; the first tap behind the drawn depth stops the march, the crossing is
// refined between that tap and the one before it, and it counts as a hit only within half of one step's
// depth change (in device depth). A ray that leaves the screen, never crosses or crosses too deep
// is open here: the game traces it on into the world, where the viewer has only its sky. Rays are drawn
// cosine-weighted about t (4 per frame; the frame accumulation averages them).
fn hair_gi_open(clip: vec4<f32>, wp: vec3<f32>, t: vec3<f32>) -> f32 {
    if (F.light_vp[3][3] == 0.0) { return 1.0; }
    let size = F.frame.yz;
    let c0 = F.view_proj * vec4(wp, 1.0);
    if (c0.w <= 1.0e-4) { return 1.0; }
    let s0 = vec3(c0.xy / c0.w, c0.z / c0.w);
    let len = min(c0.w, 1.0);
    let tb = select(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), abs(t.x) > 0.9);
    let b1 = normalize(cross(t, tb));
    let b2 = cross(t, b1);
    let fr = F.frame.x;
    var open = 0.0;
    for (var k = 0; k < 4; k++) {
        let fk = f32(k);
        let u1 = ign(clip.xy + vec2(fr * 5.71 + fk * 13.1, fr * 2.33 + fk * 7.7));
        let u2 = ign(clip.xy * 1.31 + vec2(fr * 3.13 + fk * 4.9, fk * 17.3 + 11.0));
        let r = ign(clip.xy * 0.77 + vec2(fr * 1.97 + fk * 9.3, fk * 3.1 + 23.0));
        let ph = 6.2831853 * u2;
        let st = sqrt(u1);
        let dir = t * sqrt(max(1.0 - u1, 0.0)) + (b1 * cos(ph) + b2 * sin(ph)) * st;
        let c1 = F.view_proj * vec4(wp + dir * len, 1.0);
        if (c1.w <= 1.0e-4) { open += 1.0; continue; }
        var d = vec3(c1.xy / c1.w, c1.z / c1.w) - s0;
        // keep the ray on screen
        if (max(abs(s0.x + d.x), abs(s0.y + d.y)) > 1.0) {
            let ex = select((sign(d.x) - s0.x) / d.x, 1.0e9, abs(d.x) < 1.0e-6);
            let ey = select((sign(d.y) - s0.y) / d.y, 1.0e9, abs(d.y) < 1.0e-6);
            d = d * clamp(min(ex, ey), 0.0, 1.0);
        }
        let thick = 0.5 * abs(d.z) / 8.0;
        var hit = false;
        var prev = 0.0;
        for (var i = 0; i < 8; i++) {
            let ti = (f32(i) + 1.0 + r) / 8.0;
            let p = s0 + d * ti;
            let q = vec2((p.x * 0.5 + 0.5) * size.x, (0.5 - p.y * 0.5) * size.y);
            if (q.x < 0.0 || q.y < 0.0 || q.x >= size.x || q.y >= size.y) { break; }
            let diff = p.z - eye_depth(vec2<i32>(q));
            if (diff < 0.0) {
                // refine between this tap and the one before it, then test the thickness there
                let f = clamp(-diff / max(prev - diff, 1.0e-4), 0.0, 1.0);
                let ph2 = s0 + d * (ti - f / 8.0);
                let q2 = vec2((ph2.x * 0.5 + 0.5) * size.x, (0.5 - ph2.y * 0.5) * size.y);
                hit = abs(ph2.z - eye_depth(vec2<i32>(q2))) < thick;
                break;
            }
            prev = diff;
        }
        if (!hit) { open += 1.0; }
    }
    return open * 0.25;
}

// Screen-space occlusion of the ambient light on an opaque surface, from the
// camera depth pre-pass: the game's horizon occlusion pass (read in full from
// its shader archive by the shader archive work). Two perpendicular slices
// through the pixel at a random turn; on each side of a slice two depth taps
// at (j/2)^2 R + 1.3 and ((1 + j)/2)^2 R + 1.3 pixels (j random, 0..1); R in pixels,
// 0.625 x the target height, held to 64 near the eye. A tap's horizon is
// blended towards the surface's own tangent plane by its depth difference in
// pixel units ((0.15 dz)^2, so a tap 6.7 pixels or more away in depth counts
// for nothing): the pass only sees fine contact occlusion. The larger
// horizon per side is clamped to the normal's hemisphere and integrated the
// usual way. The game's noise comes from a texture and temporal passes
// follow; here the noise is a hash and the viewer's frame accumulation
// averages it. The game's standard lighting programs (not its hair programs)
// use the result on the specular ambient only, through a cone test against
// the reflection vector; the viewer keeps no bent direction and uses the
// plain visibility in place of that test's result (an approximation), with
// the game's strength by roughness.
// The game's diffuse ambient is darkened by its traced probe lighting, which
// the viewer does not have.
// Whether the mirror direction r from wp runs into the drawn scene within a short reach, by a march
// through the camera depth pre-pass: 1 blocked, 0 open. The game's specular ambient is its traced
// reflections, which see the body itself where a ray from the skin meets it (under the jaw, the neck);
// the viewer's surroundings are a plain sky and ground with nothing of the model in them. The march
// stands in for that trace on screen, with what lies behind the drawn surfaces taken as 2 to 8 cm
// thick. The first step and the thickness are random per pixel and frame, so that the frame
// accumulation turns the edges of what one march finds into gradual ones (a fixed march left
// hard-edged patches, such as on the collarbone from rays reaching the chin).
fn reflection_blocked(clip: vec4<f32>, wp: vec3<f32>, r: vec3<f32>) -> f32 {
    if (F.light_vp[3][3] == 0.0) { return 0.0; }
    let size = F.frame.yz;
    let j0 = ign(clip.xy + vec2(F.frame.x * 5.23, F.frame.x * 1.91));
    let j1 = ign(clip.xy * 0.73 + vec2(F.frame.x * 3.37, 29.0));
    let thick = 0.02 + 0.06 * j1;
    var t = 0.006 + 0.008 * j0;
    for (var k = 0; k < 14; k++) {
        let p = wp + r * t;
        let c = F.view_proj * vec4(p, 1.0);
        if (c.w <= 1.0e-4) { return 0.0; }
        let ndc = c.xyz / c.w;
        let q = vec2((ndc.x * 0.5 + 0.5) * size.x, (0.5 - ndc.y * 0.5) * size.y);
        if (q.x < 0.0 || q.y < 0.0 || q.x >= size.x || q.y >= size.y) { return 0.0; }
        let dep = eye_depth(vec2<i32>(q));
        if (dep > 0.0) {
            let w4 = F.inv_view_proj * vec4(ndc.xy, dep, 1.0);
            let front = (F.view_proj * vec4(w4.xyz / w4.w, 1.0)).w;
            let behind = c.w - front;
            if (behind > 0.0 && behind < thick) { return 1.0; }
        }
        t = t * 1.3;
    }
    return 0.0;
}

fn screen_occlusion(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>) -> f32 {
    if (F.light_vp[3][3] == 0.0) { return 1.0; }
    let size = F.frame.yz;
    let toeye = F.cam_pos.xyz - wp;
    let v = toeye / max(length(toeye), 1.0e-6);
    let c0 = F.view_proj * vec4(wp, 1.0);
    let z = max(c0.w, 1.0e-4);
    // pixels a metre covers at the pixel's depth: 0.5 H / tan(fov_y / 2) / z
    var up = cross(v, cross(vec3(0.0, 1.0, 0.0), v));
    up = up / max(length(up), 1.0e-5);
    let c1 = F.view_proj * vec4(wp + up * 0.01, 1.0);
    let ppm = length((c1.xy / c1.w - c0.xy / c0.w) * 0.5 * size) * 100.0;
    let r0 = 0.625 * size.y;
    let th = tanh(min(0.02 * z, 10.0));
    let rad = mix(clamp(r0, 1.0, 64.0), r0, th * th);
    let phi = ign(clip.xy + vec2(F.frame.x * 7.31, F.frame.x * 3.17)) * 1.5708;
    let jit = ign(clip.xy * 1.37 + vec2(F.frame.x * 2.11, 17.0));
    let ndc0 = c0.xy / c0.w;
    var sum = 0.0;
    for (var sl = 0; sl < 2; sl++) {
        let ang = phi + f32(sl) * 1.5708;
        let dir = vec2(cos(ang), sin(ang));
        // the slice's direction in the world, at right angles to the view
        let w1 = F.inv_view_proj * vec4(ndc0 + vec2(dir.x, -dir.y) * 0.01, c0.z / c0.w, 1.0);
        var t = w1.xyz / w1.w - wp;
        t = t - v * dot(t, v);
        t = t / max(length(t), 1.0e-9);
        let axis = cross(t, v);
        let pn = n - axis * dot(n, axis);
        let pl = length(pn);
        let na = select(-1.0, 1.0, dot(pn, t) >= 0.0) * acos(clamp(dot(pn, v) / max(pl, 1.0e-5), -1.0, 1.0));
        var hc = vec2(-1.0, -1.0);
        for (var sd = 0; sd < 2; sd++) {
            let sg = f32(sd) * 2.0 - 1.0;
            // the tangent plane's own horizon on this side
            let flat = -sg * sin(na);
            var best = -1.0;
            for (var k = 0; k < 2; k++) {
                let d = 0.25 * (f32(k) + jit) * (f32(k) + jit) * rad + 1.3;
                let q = floor(clip.xy) + round(dir * sg * d) + 0.5;
                var h = flat;
                if (q.x >= 0.0 && q.y >= 0.0 && q.x < size.x && q.y < size.y) {
                    let dep = eye_depth(vec2<i32>(q));
                    if (dep > 0.0) {
                        let w4 = F.inv_view_proj * vec4(q.x / size.x * 2.0 - 1.0, 1.0 - q.y / size.y * 2.0, dep, 1.0);
                        let pt = w4.xyz / w4.w;
                        let dv = pt - wp;
                        let zt = (F.view_proj * vec4(pt, 1.0)).w;
                        let dz = abs(zt - z) * ppm;
                        let w = clamp(0.0225 * dz * dz, 0.0, 1.0);
                        h = mix(dot(dv, v) / max(length(dv), 1.0e-6), flat, w);
                    }
                }
                best = max(best, h);
            }
            if (sd == 0) { hc.x = best; } else { hc.y = best; }
        }
        let h0 = na + max(-acos(clamp(hc.x, -1.0, 1.0)) - na, -1.5708);
        let h1 = na + min(acos(clamp(hc.y, -1.0, 1.0)) - na, 1.5708);
        let lw = pl + 0.15 * (1.0 - pl);
        sum += lw * ((cos(na) + 2.0 * h0 * sin(na) - cos(2.0 * h0 - na)) + (cos(na) + 2.0 * h1 * sin(na) - cos(2.0 * h1 - na)));
    }
    return clamp(max(0.01, 0.125 * sum), 0.0, 1.0);
}

// One tap of the sun shadow map at a world position (1 outside the map).
fn sun_shadow_tap(wp: vec3<f32>, r: i32) -> f32 {
    let c = F.light_vp * vec4(wp, 1.0);
    let uv = c.xy * vec2(0.5, -0.5) + 0.5;
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || c.z > 1.0) { return 1.0; }
    let px = 1.0 / f32(textureDimensions(t_sun_map).x);
    var s = 0.0;
    for (var y = -r; y <= r; y++) {
        for (var x = -r; x <= r; x++) {
            s += textureSampleCompareLevel(t_sun_map, samp_sun_map, uv + vec2(f32(x), f32(y)) * px, c.z - 0.0012);
        }
    }
    let n = f32(2 * r + 1);
    return s / (n * n);
}

// The sun's visibility at a pixel. The game's lighting programs average its
// screen-space shadow buffer over 13 pixels (read from its hair and standard
// lighting programs by the shader archive work): the pixel, its four
// diagonal neighbours, and the pixels 2 and 4 to each side and above and
// below, a neighbour counting only when its depth is within 0.275 % of the
// pixel's. The viewer has no such buffer: each neighbour is taken on the
// pixel's own surface (the world position moved by its screen derivatives
// `dx`, `dy`), which is where a neighbour of nearly the same depth lies, and
// read from the shadow map. The 3 x 3 map filter of the centre stands in for
// whatever filters the game's buffer before this step (not read).
fn model_sun_shadow(wp: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>) -> f32 {
    if (F.light_vp[3][3] == 0.0) { return 1.0; }
    var s = sun_shadow_tap(wp, 1);
    for (var k = 0; k < 4; k++) {
        let a = f32(k & 1) * 2.0 - 1.0;
        let b = f32(k >> 1u) * 2.0 - 1.0;
        s += sun_shadow_tap(wp + dx * a + dy * b, 0);
        // the cross: 2 and 4 pixels along x (k = 0, 1) and along y (k = 2, 3)
        let d = select(dy, dx, k < 2) * a;
        s += sun_shadow_tap(wp + d * 2.0, 0) + sun_shadow_tap(wp + d * 4.0, 0);
    }
    return s / 13.0;
}

// Model-viewer sun visibility on surfaces (patched by gpu_rt.rs on RT GPUs).
fn model_sun_shadow_n(wp: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>, dx: vec3<f32>, dy: vec3<f32>) -> f32 {
    return model_sun_shadow(wp, dx, dy);
}

// Model-viewer cast sun shadow on the ground plane (patched by gpu_rt.rs on RT GPUs).
fn model_ground_shadow(wp: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>, px: vec2<f32>) -> f32 {
    return model_sun_shadow(wp, dx, dy);
}

// Model-viewer opaque-body shadow cast onto hair/fur strands (patched by gpu_rt.rs on RT GPUs).
fn model_hair_body_shadow(wp: vec3<f32>, px: vec2<f32>) -> f32 {
    return 1.0;
}

// Model-viewer environment reflection with self-reflection bounce (patched by gpu_rt.rs on RT GPUs).
fn model_rt_env(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>, gn: vec3<f32>, r: vec3<f32>, env: vec3<f32>, albedo: vec3<f32>, amb_d: vec3<f32>, rough: f32) -> vec3<f32> {
    let occ_w = smoothstep(0.25, 0.55, rough);
    if (occ_w > 0.0) {
        return mix(env, albedo * amb_d, reflection_blocked(clip, wp + n * 0.002, r) * occ_w);
    }
    return env;
}

// The scene's depth for the blended draws (the opaque pass's, multisampled).
@group(2) @binding(0) var t_scene_depth: texture_depth_multisampled_2d;

// The height of a water fragment over the opaque surface seen through it
// (m), from the scene's depth at the pixel (its first sample); -1 where
// nothing lies behind it, or where that sample holds something in front of
// the water (an edge of a nearer object).
fn scene_under_at(clip: vec4<f32>, wy: f32) -> f32 {
    let sz = vec2<i32>(textureDimensions(t_scene_depth)) - 1;
    let d = textureLoad(t_scene_depth, clamp(vec2<i32>(clip.xy), vec2(0), sz), 0);
    if (d <= 0.0 || d > clip.z) { return -1.0; }
    let uv = clip.xy / vec2<f32>(textureDimensions(t_scene_depth));
    let q = F.inv_view_proj * vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    return max(wy - q.y / q.w, 0.0);
}

// The blended draws: as fs_mesh, the map's water also knowing its depth
// over the scene under it.
@fragment
fn fs_mesh_blend(i: VOut, @builtin(front_facing) ff: bool) -> MeshOut {
    if (hdr() && M.flags.y == 8u && F.mode.x == 0u) {
        scene_under = scene_under_at(i.clip, i.world.y);
    }
    return mesh_out(i, ff);
}

@fragment
fn fs_mesh(i: VOut, @builtin(front_facing) ff: bool) -> MeshOut {
    return mesh_out(i, ff);
}

fn mesh_out(i: VOut, ff: bool) -> MeshOut {
    var o: MeshOut;
    o.col = mesh_colour(i, ff);
    o.mask = 0xffffffffu;
    // a strand thinner than its drawn width: the game keeps a pixel with a probability equal to the
    // covered share (a dither it averages over frames); here each sample of the pixel is kept or not
    let cov = select(clamp((i.uv1.y - floor(i.uv1.y) - 0.1) * 2.5, 0.0, 1.0), i.uv1.x, i.uv1.y > 500.0);
    if (M.flags.y == 12u && i.uv1.y > 0.5 && cov < 0.999) {
        // the game's offset: 5.58824 x ((strand id + frame + 37) & 63), its strand id from the strand's own bits;
        // here a hash of the ribbon's point (one pattern for every strand would keep the same samples wherever
        // strands overlap, so a crowd of thin strands never covered more than one of them does)
        let j = 5.588238 * f32(((i.seed >> 26u) + u32(F.frame.x) + 37u) & 63u);
        var mk = 0u;
        for (var s = 0u; s < 4u; s++) {
            if (cov >= ign(i.clip.xy + vec2(j + f32(s) * 5.588, j + f32(s) * 9.123))) { mk |= 1u << s; }
        }
        if (mk == 0u) { discard; }
        o.mask = mk;
    }
    return o;
}

fn unpack_nrm_xy(rg: vec2<f32>) -> vec3<f32> {
    let xy = rg * 2.0 - 1.0;
    return vec3(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

fn pick_uv3(sel: f32, u0: vec2<f32>, u1: vec2<f32>, u2: vec2<f32>) -> vec2<f32> {
    if (sel < 0.5) { return u0; }
    if (sel < 1.5) { return u1; }
    return u2;
}

// Map a 3D direction onto a 6x1 horizontal cubemap strip (+X, -X, +Y, -Y, +Z, -Z)
// with per-face UV clamping so mip filtering never bleeds across face boundaries.
fn cube_strip_uv(dir: vec3<f32>) -> vec2<f32> {
    let ad = abs(dir);
    var face = 0u;
    var sc = 0.0;
    var tc = 0.0;
    var ma = 1.0;
    if (ad.x >= ad.y && ad.x >= ad.z) {
        ma = max(ad.x, 1.0e-4);
        if (dir.x >= 0.0) { face = 0u; sc = -dir.z; tc = -dir.y; }
        else              { face = 1u; sc =  dir.z; tc = -dir.y; }
    } else if (ad.y >= ad.z) {
        ma = max(ad.y, 1.0e-4);
        if (dir.y >= 0.0) { face = 2u; sc = dir.x; tc =  dir.z; }
        else              { face = 3u; sc = dir.x; tc = -dir.z; }
    } else {
        ma = max(ad.z, 1.0e-4);
        if (dir.z >= 0.0) { face = 4u; sc =  dir.x; tc = -dir.y; }
        else              { face = 5u; sc = -dir.x; tc = -dir.y; }
    }
    let u = clamp(0.5 * (sc / ma + 1.0), 0.008, 0.992);
    let v = clamp(0.5 * (tc / ma + 1.0), 0.008, 0.992);
    return vec2((f32(face) + u) / 6.0, v);
}

struct InteriorHit {
    albedo: vec3<f32>,
    emissive: vec3<f32>,
};

// Retail 6-face ray-OBB fake-interior building window parallax (`standard_*interior*`):
// casts the tangent-space view ray into a unit room box with deterministic per-room
// 90-degree horizontal rotation, optional mid-plane 2x2 curtain atlas (`t_primer`),
// lit-room mask cubemap (`t_dust`), and quadratic depth falloff `mix(0.025, 1, (1-d)^2)`.
fn eval_fake_interior(
    uv0: vec2<f32>,
    view_dir: vec3<f32>,
    n: vec3<f32>,
    tang: vec3<f32>,
    bitang: vec3<f32>,
    has: u32,
    lod: f32,
    emis_boost: f32,
) -> InteriorHit {
    let cell = fract(uv0);
    let room_id = floor(uv0);
    let h = fract(sin(dot(room_id, vec2(127.1, 311.7))) * 43758.5453);
    let rot = u32(floor(h * 4.0)) & 3u;
    let lit_prob = select(0.18, 1.0, fract(h * 17.31) > 0.35);

    let rx = dot(-view_dir, tang);
    let ry = dot(-view_dir, bitang);
    let rz = min(-abs(dot(view_dir, n)), -0.05);
    let p0 = vec3(cell.x * 2.0 - 1.0, cell.y * 2.0 - 1.0, 0.0);
    let srx = select(rx, select(-1.0e-4, 1.0e-4, rx >= 0.0), abs(rx) < 1.0e-4);
    let sry = select(ry, select(-1.0e-4, 1.0e-4, ry >= 0.0), abs(ry) < 1.0e-4);
    let tx = select((select(-1.0, 1.0, rx >= 0.0) - p0.x) / srx, 1.0e6, abs(rx) < 1.0e-4);
    let ty = select((select(-1.0, 1.0, ry >= 0.0) - p0.y) / sry, 1.0e6, abs(ry) < 1.0e-4);
    let room_depth = 1.25;
    let tz = -room_depth / rz;
    let t_hit = max(min(tx, min(ty, tz)), 0.0);
    let p_hit = p0 + vec3(rx, ry, rz) * t_hit;

    let d0 = vec3(p_hit.x, -p_hit.y, p_hit.z + 0.5 * room_depth);
    var d_rot = d0;
    if (rot == 1u) { d_rot = vec3(d0.z, d0.y, -d0.x); }
    else if (rot == 2u) { d_rot = vec3(-d0.x, d0.y, -d0.z); }
    else if (rot == 3u) { d_rot = vec3(-d0.z, d0.y, d0.x); }

    let cube_uv = cube_strip_uv(d_rot);
    var room_col = textureSampleLevel(t_wear, samp, cube_uv, lod).rgb;
    let depth = clamp(-p_hit.z / room_depth, 0.0, 1.0);
    let falloff = mix(0.025, 1.0, (1.0 - depth) * (1.0 - depth));

    var room_emis = vec3(0.0);
    if ((has & 32768u) != 0u) {
        let lit_mask = textureSampleLevel(t_dust, samp, cube_uv, lod).rgb;
        room_emis = room_col * lit_mask * (lit_prob * falloff * emis_boost);
    } else {
        room_emis = room_col * (lit_prob * 0.35 * falloff * emis_boost);
    }

    if ((has & 16384u) != 0u) {
        let t_curt = -0.18 / rz;
        if (t_curt < t_hit) {
            let pc = p0.xy + vec2(rx, ry) * t_curt;
            if (abs(pc.x) <= 1.0 && abs(pc.y) <= 1.0) {
                let c_uv = clamp(pc * 0.5 + 0.5, vec2(0.01), vec2(0.99));
                let q = vec2(f32(rot & 1u), f32((rot >> 1u) & 1u));
                let curt = textureSampleLevel(t_primer, samp, (q + c_uv) * 0.5, lod);
                room_col = mix(room_col, curt.rgb, curt.a);
                room_emis = room_emis * (1.0 - curt.a * 0.65);
            }
        }
    }

    var out: InteriorHit;
    out.albedo = room_col * (0.25 + 0.75 * falloff);
    out.emissive = room_emis;
    return out;
}

fn mesh_colour(i: VOut, ff: bool) -> vec4<f32> {
    let fp = footprint(i.world);
    let uv0_dx = dpdx(i.uv0);
    let uv0_dy = dpdy(i.uv0);
    let uv1_dx = dpdx(i.uv1);
    let uv1_dy = dpdy(i.uv1);
    let uv2_dx = dpdx(i.uv23.xy);
    let uv2_dy = dpdy(i.uv23.xy);
    let uv3_dx = dpdx(i.uv23.zw);
    let uv3_dy = dpdy(i.uv23.zw);
    let uv0_grad = max(length(uv0_dx), length(uv0_dy));
    let has = M.flags.x;
    let cls = M.flags.y;
    let is_ramp = M.tile.w > 1.5 && M.tile.w < 2.5;
    let is_ml2 = M.tile.w > 2.5 && M.tile.w < 3.5;
    let is_ml4 = M.tile.w > 3.5 && M.tile.w < 4.5;
    let col1 = select(vec4(0.0), i.lamp, i.extra.x < 0.5);

    var n = safe_norm(i.nrm, vec3(0.0, 1.0, 0.0));
    if (ff == (i.extra.w < 0.0)) { n = -n; }
    let tl = length(i.tan.xyz);
    var tang = vec3(1.0, 0.0, 0.0);
    var bitang = vec3(0.0, 1.0, 0.0);
    if (tl > 0.1) {
        let ortho = i.tan.xyz - n * dot(n, i.tan.xyz);
        if (dot(ortho, ortho) > 1e-8) {
            tang = normalize(ortho);
            bitang = cross(n, tang) * select(1.0, -1.0, i.tan.w < 0.0);
        }
    }

    // Distance-adaptive retail POM (`standard_*pxm*`, `speculartex2.b` in `t_wear`):
    // full depth inside 3 m, linear fade 3..18 m (`1/15`), adaptive step count
    // `floor(15 - 14 * saturate(0.8 * dist_norm + 0.2 * |N.V|))`, IGN temporal
    // jitter, and linear intersection refinement.
    let cam_vec = F.cam_pos.xyz - i.world;
    let cam_dist = length(cam_vec);
    let view_dir = safe_norm(cam_vec, vec3(0.0, 1.0, 0.0));
    var uv_surf = i.uv0;
    if (!is_ml2 && !is_ml4 && (has & 1024u) != 0u && M.pbr3.z > 0.0 && tl > 0.1) {
        let pom_dist_norm = clamp((cam_dist - 3.0) * 0.0666667, 0.0, 1.0);
        let pom_fade = clamp(1.0 - pom_dist_norm, 0.0, 1.0);
        if (pom_fade > 0.001) {
            let v_ts = vec3(dot(view_dir, tang), dot(view_dir, bitang), clamp(abs(dot(view_dir, n)), 0.1, 1.0));
            let n_steps = clamp(i32(floor(15.0 - 14.0 * clamp(0.8 * pom_dist_norm + 0.2 * v_ts.z, 0.0, 1.0))), 2, 15);
            let step_d = 1.0 / f32(n_steps);
            let max_off = (v_ts.xy / v_ts.z) * (M.pbr3.z * pom_fade);
            let uv_step = max_off * step_d;
            let j_off = 5.588238 * f32(u32(F.frame.x) & 63u);
            let jitter = ign(i.clip.xy + vec2(j_off, j_off)) * step_d;
            var cur_d = jitter;
            var cur_uv = i.uv0 - max_off * jitter;
            var prev_d = 0.0;
            var prev_h = textureSampleGrad(t_wear, samp, i.uv0, uv0_dx, uv0_dy).b;
            var hit_uv = cur_uv;
            for (var s = 0; s < 15; s++) {
                if (s >= n_steps) { break; }
                let h_val = textureSampleGrad(t_wear, samp, cur_uv, uv0_dx, uv0_dy).b;
                if (cur_d >= 1.0 - h_val) {
                    let after_err = (1.0 - h_val) - cur_d;
                    let before_err = (1.0 - prev_h) - prev_d;
                    let w_lin = clamp(before_err / max(before_err - after_err, 1.0e-4), 0.0, 1.0);
                    hit_uv = mix(cur_uv + uv_step, cur_uv, w_lin);
                    break;
                }
                prev_d = cur_d;
                prev_h = h_val;
                cur_d += step_d;
                cur_uv -= uv_step;
                hit_uv = cur_uv;
            }
            uv_surf = hit_uv;
        }
    }

    var base = M.base;
    // Two-layer world shaders (`is_ml2`) carry per-layer UV set selectors in `M.glass[3].xy`.
    let ml2_uv0 = pick_uv3(M.glass[3].x, i.uv0, i.uv1, i.uv23.xy);
    let ml2_dx0 = pick_uv3(M.glass[3].x, uv0_dx, uv1_dx, uv2_dx);
    let ml2_dy0 = pick_uv3(M.glass[3].x, uv0_dy, uv1_dy, uv2_dy);
    // clothing with a fabric detail tile: the base texture's alpha marks the
    // texels of the sub-material the tile belongs to
    var weave_w = 0.0;
    if (!is_ml4 && (has & 1u) != 0u) {
        // an upper body with its decorations is laid out in its second UV
        // set (both arms apart; UV0 is mirrored); bit 6 picks the fourth
        var base_uv = select(select(uv_surf, i.uv23.zw, (has & 64u) != 0u), i.uv1, (has & 128u) != 0u);
        var base_dx = select(select(uv0_dx, uv3_dx, (has & 64u) != 0u), uv1_dx, (has & 128u) != 0u);
        var base_dy = select(select(uv0_dy, uv3_dy, (has & 64u) != 0u), uv1_dy, (has & 128u) != 0u);
        if (is_ml2) {
            base_uv = ml2_uv0;
            base_dx = ml2_dx0;
            base_dy = ml2_dy0;
        }
        var bt = textureSampleGrad(t_base, samp, base_uv, base_dx, base_dy);
        // tint mask (animal coats): only the green channel (shading) is a picture
        if ((M.flags.w & 512u) != 0u) { bt = vec4(vec3(bt.g), 1.0); }
        if (M.tile.w > 0.5 && M.tile.w < 1.5) { weave_w = bt.a; bt.a = 1.0; }
        base = base * bt;
    }
    // Vehicle windows (`standard_vehicle_glass`, `fa9cc069`): `_COLOR1.b` (carried in
    // `i.tint.a` so skinned meshes work too) blends `diffusetex2` (`1ab4ab97`, bound in
    // `t_wear` — rear-window copper defroster grid on clear glass) over `diffusetex` (`c8e8c282`).
    if (M.glass[3].w > 0.5 && (has & 512u) != 0u) {
        let g2 = textureSampleGrad(t_wear, samp, uv_surf, uv0_dx, uv0_dy);
        base = mix(base, M.base * g2, i.tint.a);
    }
    // Retail vehicle glass visual wear (`f151c063` wiper-arc mud/splatter in `t_primer` bit 16,
    // `815bad47` / `84d22f74` micro-scratches & dust haze in `t_dust` bit 17; driven by
    // `F.mode.y` bits 16..23 and 24..31). Visual wear only — zero mesh deformation.
    var vglass_rough_add = 0.0;
    if (M.glass[3].w > 0.5 && (has & (65536u | 131072u)) != 0u) {
        let glass_dirt = f32((F.mode.y >> 16u) & 255u) / 255.0;
        let glass_scratch = f32((F.mode.y >> 24u) & 255u) / 255.0;
        if ((has & 65536u) != 0u && glass_dirt > 0.001) {
            // Front windshield occupies the upper-left quadrant of `TEXCOORD_3`
            // (`u3 < 0.50, v3 < 0.30`) and maps onto the top twin-wiper-arc half of
            // `f151c063` (`V = 0..0.48`); side & rear glass map to the bottom road-spray half.
            let ws_win = i.uv23.z < 0.50 && i.uv23.w < 0.30;
            let dirt_uv = select(
                vec2(fract(i.uv23.z * 2.0), 0.50 + fract(i.uv23.w * 2.0) * 0.48),
                clamp(vec2(i.uv23.z * 2.0, i.uv23.w * 1.92), vec2(0.0), vec2(1.0, 0.48)),
                ws_win,
            );
            let gd = textureSampleGrad(t_primer, samp, dirt_uv, uv3_dx * 2.0, uv3_dy * 2.0).rgb;
            let mud_w = clamp((gd.r * 1.55 + gd.b * 0.65 + gd.g * 0.35) * glass_dirt, 0.0, 1.0);
            let mud_col = mix(vec3(0.24, 0.19, 0.13), vec3(0.14, 0.10, 0.06), clamp(gd.b * 1.3, 0.0, 1.0));
            base = vec4(
                mix(base.rgb, mud_col, clamp(mud_w * 0.92, 0.0, 0.95)),
                mix(base.a, 0.96, mud_w * 0.88),
            );
            vglass_rough_add = max(vglass_rough_add, mud_w * 0.78);
        }
        if ((has & 131072u) != 0u && glass_scratch > 0.001) {
            let gs = textureSampleGrad(t_dust, samp, i.uv23.zw * 6.0, uv3_dx * 6.0, uv3_dy * 6.0).rgb;
            let scr_k = clamp((gs.r * 0.90 + gs.b * 0.60) * glass_scratch, 0.0, 1.0);
            let haze_k = clamp(gs.g * 0.50 * glass_scratch, 0.0, 0.55);
            let frosted = clamp(scr_k * 0.70 + haze_k * 0.55, 0.0, 0.85);
            base = vec4(
                mix(base.rgb, vec3(0.58, 0.56, 0.52), frosted * 0.65),
                mix(base.a, 0.88, frosted * 0.62),
            );
            vglass_rough_add = max(vglass_rough_add, frosted * 0.55);
        }
    }
    if (!is_ml4 && M.flags.z == 1u) {
        // gently lower the alpha cutoff at coarser mip levels in the 3D map so distant
        // tree canopies and foliage keep their coverage instead of thinning into sticks;
        // floor stays well above 0 so M.base.a == 0 hidden placeholders still discard
        var cut = 0.5;
        if (hdr() && (has & 1u) != 0u) {
            let mip_est = clamp(log2(max(uv0_grad * 256.0, 1.0)), 0.0, 4.0);
            cut = clamp(0.5 - 0.04 * mip_est, 0.34, 0.5);
        }
        if (base.a < cut) {
            discard;
        }
    }
    // Ped eye cornea Snell refraction (`ped_standard_eye`, `eta = 1/1.33`,
    // iris parallax offset active where cornea dome mask `base.a > 0.05`).
    if (M.pbr2.w > 0.5 && !is_ml4 && (has & 1u) != 0u && base.a > 0.05) {
        let eye_v = safe_norm(F.cam_pos.xyz - i.world, vec3(0.0, 0.0, 1.0));
        let v_ts = vec3(dot(eye_v, tang), dot(eye_v, bitang), max(dot(eye_v, n), 0.05));
        let eta = 0.7518797;
        let sin2_t = eta * eta * max(1.0 - v_ts.z * v_ts.z, 0.0);
        let cos_t = sqrt(max(1.0 - sin2_t, 0.05));
        let refract_xy = -(eta * v_ts.xy) / cos_t;
        let iris_h = clamp((base.a - 0.05) * 1.05263, 0.0, 1.0);
        let iris_uv = uv_surf + refract_xy * (0.045 * iris_h);
        let bt_iris = textureSampleGrad(t_base, samp, iris_uv, uv0_dx, uv0_dy);
        base = vec4(mix(base.rgb, (M.base * bt_iris).rgb, clamp(base.a * 2.0, 0.0, 1.0)), 1.0);
    }
    // ped skin's engine detail (both skin programs; the two per-ped scales
    // on it are 1 up close, which the viewer takes: the strength fades out
    // from 6 to 9 m from the camera; the per-tile roughness term as 0)
    let skin_det_on = !is_ml2 && !is_ml4 && (M.flags.w & 64u) != 0u && (M.flags.w & 256u) == 0u && (F.mode.y & 256u) == 0u;
    let det_gx = dpdx(i.uv0 * M.strand.yz);
    let det_gy = dpdy(i.uv0 * M.strand.yz);
    var sd: SkinDet;
    sd.n = vec2(0.0);
    sd.c = 0.0;
    sd.mask = 0.0;
    if (skin_det_on) { sd = skin_detail(uv_surf, det_gx, det_gy); }
    if (!is_ml2 && !is_ml4 && (has & 2u) != 0u && tl > 0.1) {
        var tn = textureSampleGrad(t_nrm, samp, uv_surf, uv0_dx, uv0_dy).xyz * 2.0 - 1.0;
        if (skin_det_on) { tn = vec3(tn.xy + M.tile.y * sd.mask * sd.n, tn.z); }
        tn.z = sqrt(max(1.0 - tn.x * tn.x - tn.y * tn.y, 0.0));
        n = normalize(tang * tn.x + bitang * tn.y + n * tn.z);
    }
    var rough = 0.75;
    var metal = 0.0;
    var ao = 1.0;
    if ((M.flags.w & 256u) != 0u) {
        // stand-in surface (tyre rubber, lamp-reflector chrome)
        metal = f32((M.flags.w >> 16u) & 255u) / 255.0;
        rough = clamp(f32(M.flags.w >> 24u) / 255.0, 0.04, 1.0);
    }
    // a vehicle layer's material map: blue is occlusion, on the direct
    // light as well (the game multiplies its diffuse and specular sides)
    var ao_direct = 1.0;
    // its red and green: where a part's metalness and roughness lie between
    // the low and the high of its surface
    var mat_blend = vec2(0.5);
    var sss_t = 0.0;
    let pk_uv = select(uv_surf, ml2_uv0, is_ml2);
    let pk_dx = select(uv0_dx, ml2_dx0, is_ml2);
    let pk_dy = select(uv0_dy, ml2_dy0, is_ml2);
    if (!is_ml4 && (has & 4u) != 0u && (M.flags.w & 8192u) != 0u) {
        let mm = textureSampleGrad(t_pk, samp, pk_uv, pk_dx, pk_dy);
        if ((M.flags.w & 1024u) != 0u) {
            // vehicle / weapon parts material map (`lyr0materialatex`): RG blends per-part
            // metallic/roughness bounds, B is occlusion on direct and ambient light
            mat_blend = mm.rg;
            ao = mm.b;
            ao_direct = ao;
        } else {
            // non-vehicle world two-layer material map (`standard_2lyr` / `prop_2lyr_batch`
            // `lyr0materialatex`): R = metallic, G = roughness; B/A are unread by world shaders
            metal = mm.r;
            rough = clamp(mm.g, 0.04, 1.0);
        }
    } else if (!is_ml4 && (has & 4u) != 0u && (M.flags.w & 4u) != 0u) {
        // verified RG metallic/roughness map (`standard` `speculartex`, 2-layer `lyr0materialatex`):
        // R = metallic, G = roughness; B/A are unread by the game's world shaders
        let p = textureSampleGrad(t_pk, samp, pk_uv, pk_dx, pk_dy);
        metal = p.r;
        rough = clamp(p.g, 0.04, 1.0);
    } else if (!is_ml4 && (has & 4u) != 0u && (M.flags.w & 32u) != 0u) {
        // ped skin's spec map (`speculartex`): green is roughness, no metal,
        // as the game's studio skin program reads it (GGX alpha = roughness
        // squared). Red is the translucency (below), blue the occlusion.
        let sp = textureSampleGrad(t_pk, samp, uv_surf, uv0_dx, uv0_dy);
        rough = clamp(sp.g, 0.04, 1.0);
        metal = 0.0;
        // translucency: saturate(R - bias), tile.z = 1 + bias
        if (M.tile.z > 0.5) { sss_t = clamp(sp.r - (M.tile.z - 1.0), 0.0, 1.0); }
        // occlusion: lerp(1, B, the material's strength); diffuse ambient x
        // it, specular ambient x its fourth root (below), direct light not
        if ((M.flags.w & 128u) != 0u) { ao = mix(1.0, sp.b, clamp(M.tile.x, 0.0, 1.0)); }
    } else if (!is_ml4 && (has & 4u) != 0u && (F.mode.y & 255u) < 3u) {
        let p = textureSampleGrad(t_pk, samp, uv_surf, uv0_dx, uv0_dy);
        // 2-channel BC5 `speculartex` maps leave B = 0; treat near-zero B as
        // missing AO (`1.0`) so manual `packed RMA order` never blacks out ambient light.
        let ao_b = select(p.b, 1.0, p.b < 0.004);
        if ((F.mode.y & 255u) == 0u) { rough = p.r; metal = p.g; ao = ao_b; }
        else if ((F.mode.y & 255u) == 1u) { ao = p.r; rough = p.g; metal = p.b; }
        else { metal = p.r; rough = p.g; ao = ao_b; }
        rough = clamp(rough, 0.04, 1.0);
    }
    var albedo = base.rgb;
    // Two-layer world shaders (`standard_2lyr*`, `prop_2lyr_batch`, tile.w == 3):
    // blends layer 0 (UV from `M.glass[3].x`) and layer 1 (UV from `M.glass[3].y`)
    // by _COLOR1.r + controltexturetex, normal blend by max(0, w - _COLOR1.g),
    // then dirtdiffusetex overlay by alpha * _COLOR0.a.
    if (is_ml2) {
        let pm = u32(M.glass[2].w + 0.5);
        let ml2_uv1 = pick_uv3(M.glass[3].y, i.uv0, i.uv1, i.uv23.xy);
        let ml2_dx1 = pick_uv3(M.glass[3].y, uv0_dx, uv1_dx, uv2_dx);
        let ml2_dy1 = pick_uv3(M.glass[3].y, uv0_dy, uv1_dy, uv2_dy);
        var h = 0.0;
        if ((pm & 8u) != 0u) {
            let m_uv = select(i.uv0, i.uv1, M.glass[2].y >= 0.5);
            let m_dx = select(uv0_dx, uv1_dx, M.glass[2].y >= 0.5);
            let m_dy = select(uv0_dy, uv1_dy, M.glass[2].y >= 0.5);
            let ctrl = textureSampleGrad(t_primer, samp, m_uv, m_dx, m_dy);
            h = dot(ctrl, M.glass[1]);
            if (M.glass[2].x > 0.5) { h = 1.0 - h; }
        }
        let t_w = clamp(col1.r * (1.0 + h), 0.0, 1.0);
        let k_w = 1.0 / max(0.001, M.glass[0].x * M.glass[0].x);
        let s_w = clamp(t_w / max(0.01, t_w + k_w * (1.0 - t_w)), 0.0, 1.0);
        var w = clamp(s_w * M.glass[0].y + M.glass[0].z, 0.0, 1.0);
        if ((pm & 1u) != 0u) {
            let l1 = textureSampleGrad(t_em, samp, ml2_uv1, ml2_dx1, ml2_dy1);
            if (M.glass[0].w > 0.5) { w = w * l1.a; }
            albedo = mix(albedo, l1.rgb * M.base.rgb, w);
            base.a = mix(base.a, l1.a * M.base.a, w);
        }
        if ((pm & 4u) != 0u) {
            let ma1 = textureSampleGrad(t_wear, samp, ml2_uv1, ml2_dx1, ml2_dy1);
            metal = mix(metal, ma1.r, w);
            rough = clamp(mix(rough, ma1.g, w), 0.04, 1.0);
        }
        if (tl > 0.1) {
            var tn0 = vec3(0.0, 0.0, 1.0);
            if ((has & 2u) != 0u) { tn0 = unpack_nrm_xy(textureSampleGrad(t_nrm, samp, ml2_uv0, ml2_dx0, ml2_dy0).rg); }
            var tn = tn0;
            if ((pm & 2u) != 0u) {
                let tn1 = unpack_nrm_xy(textureSampleGrad(t_tile, samp, ml2_uv1, ml2_dx1, ml2_dy1).rg);
                tn = normalize(mix(tn0, tn1, max(0.0, w - col1.g)));
            }
            if ((has & 2u) != 0u || (pm & 2u) != 0u) {
                n = normalize(tang * tn.x + bitang * tn.y + n * tn.z);
            }
        }
        if ((pm & 16u) != 0u) {
            let d_uv = pick_uv3(M.glass[2].z, i.uv0, i.uv1, i.uv23.xy);
            let d_dx = pick_uv3(M.glass[2].z, uv0_dx, uv1_dx, uv2_dx);
            let d_dy = pick_uv3(M.glass[2].z, uv0_dy, uv1_dy, uv2_dy);
            let dirt = textureSampleGrad(t_dust, samp, d_uv, d_dx, d_dy);
            albedo = mix(albedo, dirt.rgb, clamp(dirt.a * i.col.a, 0.0, 1.0));
        }
    }
    // Four-layer ground shaders (`standard_uber_4lyr*`, tile.w == 4):
    // blends 4 scaled detail layers by section `lookuptexture` (R/G/B/remainder,
    // overridden by _COLOR1 when _COLOR1.a > 0), plus macro tint & macro normal.
    if (is_ml4) {
        let pm = u32(M.glass[3].z + 0.5);
        let s0 = select(M.glass[0].xy, vec2(128.0), dot(M.glass[0].xy, M.glass[0].xy) < 1e-6);
        let s1 = select(M.glass[1].xy, vec2(1.0), dot(M.glass[1].xy, M.glass[1].xy) < 1e-6);
        let u0_s = i.uv0 * s0 + M.glass[0].zw;
        let dx0_s = uv0_dx * s0;
        let dy0_s = uv0_dy * s0;
        let u1_s = i.uv1 * s1 + M.glass[1].zw;
        let dx1_s = uv1_dx * s1;
        let dy1_s = uv1_dy * s1;
        var w = vec4(1.0, 0.0, 0.0, 0.0);
        if ((pm & 1u) != 0u) {
            let l_uv = pick_uv3(M.glass[3].x, i.uv0, i.uv1, i.uv23.xy);
            let l_dx = pick_uv3(M.glass[3].x, uv0_dx, uv1_dx, uv2_dx);
            let l_dy = pick_uv3(M.glass[3].x, uv0_dy, uv1_dy, uv2_dy);
            let lk = textureSampleGrad(t_pk, samp, l_uv, l_dx, l_dy).rgb;
            w = vec4(lk.r, lk.g, lk.b, clamp(1.0 - lk.r - lk.g - lk.b, 0.0, 1.0));
        }
        if (col1.a > 0.001) {
            let vw = vec4(col1.r, col1.g, col1.b, clamp(1.0 - col1.r - col1.g - col1.b, 0.0, 1.0));
            w = mix(w, vw, col1.a);
        }
        if ((has & 1u) == 0u) { w.x = 0.0; }
        if ((pm & 2u) == 0u) { w.y = 0.0; }
        if ((pm & 4u) == 0u) { w.z = 0.0; }
        if ((pm & 8u) == 0u) { w.w = 0.0; }
        let wsum = w.x + w.y + w.z + w.w;
        if (wsum > 1e-4) {
            w = w / wsum;
        } else {
            w = vec4(1.0, 0.0, 0.0, 0.0);
        }
        var c_sum = vec3(0.0);
        if (w.x > 0.001 && (has & 1u) != 0u) {
            let u = select(u0_s, u1_s, M.glass[2].x >= 0.5);
            let gx = select(dx0_s, dx1_s, M.glass[2].x >= 0.5);
            let gy = select(dy0_s, dy1_s, M.glass[2].x >= 0.5);
            c_sum += textureSampleGrad(t_base, samp, u, gx, gy).rgb * w.x;
        }
        if (w.y > 0.001 && (pm & 2u) != 0u) {
            let u = select(u0_s, u1_s, M.glass[2].y >= 0.5);
            let gx = select(dx0_s, dx1_s, M.glass[2].y >= 0.5);
            let gy = select(dy0_s, dy1_s, M.glass[2].y >= 0.5);
            c_sum += textureSampleGrad(t_em, samp, u, gx, gy).rgb * w.y;
        }
        if (w.z > 0.001 && (pm & 4u) != 0u) {
            let u = select(u0_s, u1_s, M.glass[2].z >= 0.5);
            let gx = select(dx0_s, dx1_s, M.glass[2].z >= 0.5);
            let gy = select(dy0_s, dy1_s, M.glass[2].z >= 0.5);
            c_sum += textureSampleGrad(t_tile, samp, u, gx, gy).rgb * w.z;
        }
        if (w.w > 0.001 && (pm & 8u) != 0u) {
            let u = select(u0_s, u1_s, M.glass[2].w >= 0.5);
            let gx = select(dx0_s, dx1_s, M.glass[2].w >= 0.5);
            let gy = select(dy0_s, dy1_s, M.glass[2].w >= 0.5);
            c_sum += textureSampleGrad(t_wear, samp, u, gx, gy).rgb * w.w;
        }
        albedo = M.base.rgb * select(c_sum, vec3(1.0), wsum <= 1e-4);
        let t_uv = pick_uv3(M.glass[3].y, i.uv0, i.uv1, i.uv23.xy);
        let t_dx = pick_uv3(M.glass[3].y, uv0_dx, uv1_dx, uv2_dx);
        let t_dy = pick_uv3(M.glass[3].y, uv0_dy, uv1_dy, uv2_dy);
        if ((pm & 16u) != 0u) {
            // section-wide macro tint preserves 4 m detail luminance while adding large-scale variation
            let mt = textureSampleGrad(t_primer, samp, t_uv, t_dx, t_dy).rgb;
            let lum = dot(albedo, vec3(0.2125, 0.7154, 0.0721));
            let tinted = mt * clamp(lum / 0.22, 0.35, 1.8);
            albedo = mix(albedo, tinted, 0.38);
        }
        if (tl > 0.1) {
            var tn = vec3(0.0, 0.0, 1.0);
            if ((has & 2u) != 0u && w.x > 0.001) {
                let u = select(u0_s, u1_s, M.glass[2].x >= 0.5);
                let gx = select(dx0_s, dx1_s, M.glass[2].x >= 0.5);
                let gy = select(dy0_s, dy1_s, M.glass[2].x >= 0.5);
                let n0 = unpack_nrm_xy(textureSampleGrad(t_nrm, samp, u, gx, gy).rg);
                tn = normalize(mix(tn, n0, w.x));
            }
            if ((pm & 32u) != 0u) {
                let mn = unpack_nrm_xy(textureSampleGrad(t_dust, samp, t_uv, t_dx, t_dy).rg);
                tn = normalize(vec3(tn.xy + mn.xy * 0.5, max(tn.z * mn.z, 0.1)));
            }
            if ((has & 2u) != 0u || (pm & 32u) != 0u) {
                n = normalize(tang * tn.x + bitang * tn.y + n * tn.z);
            }
        }
        rough = 0.85;
        metal = 0.0;
    }
    // the model's tint palette entry multiplies the base colour (bypassed when
    // bit 8 marks a composited texture such as a live license plate)
    if (F.misc3.x > 0.5 && (has & 256u) == 0u) { albedo = albedo * i.tint.rgb; }
    // ped skin's detail control (it can only darken)
    if (skin_det_on) { albedo = albedo * clamp(1.0 + M.strand.w * sd.mask * sd.c, 0.0, 1.0); }
    // close-up fabric weave: the baked colour was made at the tile's mean
    // grey value; the tile itself, sampled per pixel on the second UV set,
    // moves it to the value at this pixel (its mips bring it back to the
    // mean with distance)
    // vehicle parts: the colour of a part is a row of the material palette,
    // read at the column the layer detail texture's green gives at this
    // pixel (the vertex tint holds the row at that texture's mean). The
    // rows come as an image with one row per part id (vertex colour alpha).
    if (is_ramp) {
        let g = textureSample(t_tile, samp, i.uv0).g;
        let id = floor(i.col.a * 255.0 + 0.5);
        albedo = base.rgb * textureSampleLevel(t_em, samp, vec2(clamp(g, 0.004, 0.996), (id + 0.5) / RAMP_ROWS), 0.0).rgb;
    }
    if (M.tile.w > 0.5 && M.tile.w < 1.5) {
        let c = cos(M.tile.y);
        let s = sin(M.tile.y);
        let p = i.uv1 * M.tile.x;
        let g = textureSample(t_tile, samp, vec2(p.x * c - p.y * s, p.x * s + p.y * c)).g;
        albedo = albedo * mix(1.0, weave_gain(g) / weave_gain(M.tile.z), weave_w);
    }
    var alpha = base.a;
    var emissive = vec3(0.0);
    var pearl = vec3(0.0);
    // classes: 1 opaque 2 alpha 3 cutout 4 decal 5 glass 6 window 7 emissive 8 water 9 terrain 10 car_paint
    // vehicle parts coloured per vertex: tint alpha 254 marks the primary
    // body paint, other values carry the part's metalness and roughness
    var painted = cls == 10u;
    if ((M.flags.w & 1024u) != 0u) {
        let ta = i.tint.a * 255.0;
        if (ta > 253.5 && ta < 254.5) { painted = true; }
        else if (ta < 199.5) {
            // metalness in four steps x 50 + roughness in 50 steps
            let code = floor(ta + 0.5);
            metal = floor(code / 50.0) / 3.0;
            rough = clamp((code - floor(code / 50.0) * 50.0) / 49.0, 0.04, 1.0);
            // With the material map and the parts' surfaces at hand
            // (rows 512.. of the part ramp image: metalness low and high,
            // roughness low and high in the alpha of columns 0 to 3 of the
            // part id's row), the blend is done here per pixel, as the
            // game's paint shader does; the code above is the same blend
            // at the map's mean. The body paint keeps its own finish.
            if ((M.flags.w & 24576u) == 24576u && (has & 4u) != 0u) {
                let row = 512 + i32(floor(i.col.a * 255.0 + 0.5));
                let m_lo = textureLoad(t_em, vec2(0, row), 0).a;
                let m_hi = textureLoad(t_em, vec2(1, row), 0).a;
                let r_lo = textureLoad(t_em, vec2(2, row), 0).a;
                let r_hi = textureLoad(t_em, vec2(3, row), 0).a;
                metal = clamp(mix(m_lo, m_hi, mat_blend.x), 0.0, 1.0);
                rough = clamp(mix(r_lo, r_hi, mat_blend.y), 0.04, 1.0);
            }
        }
    }
    // the body paint's coat record (the vehicle's own finish only): clear
    // coat intensity and roughness, flake orientation
    var coat = vec3(0.0);
    var fin = vec3(0.0);
    var fin2 = vec3(0.0);
    if (painted) {
        albedo = F.paint1.rgb;
        if ((has & 16u) != 0u) { albedo = F.misc2.yzw; }
        if (F.mode.z == 0u) { metal = 0.6; rough = 0.28; }
        else if (F.mode.z == 1u) { metal = 0.0; rough = 0.8; }
        else if (F.mode.z == 2u) { metal = 1.0; rough = 0.04; albedo = mix(vec3(0.95), albedo, 0.25); }
        else if (F.mode.z == 4u) { metal = F.misc3.w; rough = clamp(F.paint1.w, 0.04, 1.0); coat = F.jitter.xyz; }
        else if (F.mode.z == 5u) {
            // Chameleon / iridescent finish: Belcour-Barla spectral thin-film interference + deep clearcoat
            metal = 0.72; rough = 0.16;
            coat = vec3(1.0, 0.06, 0.02);
            fin.z = 0.52;
            fin2.z = 1.48;
        }
        else if (F.mode.z == 6u) {
            // Satin metallic finish: softened clearcoat and medium-low roughness
            metal = 0.35; rough = 0.34;
            coat = vec3(0.45, 0.26, 0.0);
        }
        else { metal = 0.0; rough = 0.12; }
        pearl = F.paint2.rgb * F.paint2.w;
    }
    // The coat record of a part (rows 768.. of the part ramp image, by part
    // id) or of the body paint (row 1024, with the vehicle's own finish):
    // its values are in the alpha of the row's first columns. fin: x
    // anisotropy, y sheen intensity, z film thickness; fin2: x sheen fade,
    // y sheen reflectance, z film IOR.
    var flake_size = F.sky_top.w;
    var coat_row = -1;
    if ((M.flags.w & 16384u) != 0u) {
        if (painted) {
            if (F.mode.z == 4u) { coat_row = 1024; }
        } else if ((M.flags.w & 1024u) != 0u) {
            coat_row = 768 + i32(floor(i.col.a * 255.0 + 0.5));
        }
    }
    if (coat_row >= 0) {
        coat = vec3(textureLoad(t_em, vec2(0, coat_row), 0).a, textureLoad(t_em, vec2(1, coat_row), 0).a, textureLoad(t_em, vec2(2, coat_row), 0).a * 0.25);
        flake_size = textureLoad(t_em, vec2(3, coat_row), 0).a * 0.25;
        // the record's base coat roughness: on the body paint only; other
        // parts keep the roughness of their own surface (whether the game
        // lets the coat override it there is not known)
        let own = textureLoad(t_em, vec2(4, coat_row), 0).a;
        if (own > 0.0 && painted) { rough = clamp(own, 0.04, 1.0); }
        fin = vec3(textureLoad(t_em, vec2(5, coat_row), 0).a, textureLoad(t_em, vec2(6, coat_row), 0).a, textureLoad(t_em, vec2(10, coat_row), 0).a);
        fin2 = vec3(textureLoad(t_em, vec2(7, coat_row), 0).a, textureLoad(t_em, vec2(8, coat_row), 0).a * 0.25, textureLoad(t_em, vec2(9, coat_row), 0).a * 4.0);
    }
    // Stickers placed on the vehicle (custom liveries). Like the game's
    // two-layer vehicle shader: a sticker lies on the sticker zones it
    // lists and is drawn where the mesh UV, taken through its 2x2 matrix
    // and offset, is between 0 and 1. A colour mask's red, green and blue
    // are the cover of three colours; other pictures bring their own
    // colours and alpha. Later stickers lie on top. The list is short
    // (`livery::MAX_STICKERS`), so every pixel walks it.
    var st_hl = 0.0;
    var st_edge = 0.0;
    let st_n = min(ST[0].flags.x, arrayLength(&ST) - 1u);
    if (st_n > 0u) {
        let dx0 = dpdx(i.uv0);
        let dy0 = dpdy(i.uv0);
        let dx1 = dpdx(i.uv1);
        let dy1 = dpdy(i.uv1);
        let dx23 = dpdx(i.uv23);
        let dy23 = dpdy(i.uv23);
        let dxr = dpdx(i.rest);
        let dyr = dpdy(i.rest);
        let rest_n = i.rest_n / max(length(i.rest_n), 0.000001);
        let zb = i.zone.x & 255u;
        for (var k = 1u; k <= st_n; k++) {
            let fl = ST[k].flags;
            if ((fl.x & 1u) == 0u || fl.y != i.zone.y) { continue; }
            if (((ST[k].zones[zb >> 5u] >> (zb & 31u)) & 1u) == 0u) { continue; }
            if ((fl.x & 4u) != 0u) { st_hl = max(st_hl, select(0.22, 0.5, fl.w == 1u)); }
            let o = ST[k].o;
            if (o.w < 0.0 && (fl.x & 8u) == 0u) { continue; }
            let m = ST[k].m;
            var uv = i.uv0;
            var dx = dx0;
            var dy = dy0;
            if (fl.z == 1u) { uv = i.uv1; dx = dx1; dy = dy1; }
            else if (fl.z == 2u) { uv = i.uv23.xy; dx = dx23.xy; dy = dy23.xy; }
            else if (fl.z == 3u) { uv = i.uv23.zw; dx = dx23.zw; dy = dy23.zw; }
            var p = vec2(dot(m.xy, uv), dot(m.zw, uv)) + o.xy;
            var gx = vec2(dot(m.xy, dx), dot(m.zw, dx));
            var gy = vec2(dot(m.xy, dy), dot(m.zw, dy));
            if ((fl.x & 16u) != 0u) {
                // laid on flat: only faces that look the sticker's way
                // (not the far side of the vehicle, not a panel's edges)
                if (dot(rest_n, ST[k].pn.xyz) < 0.25) { continue; }
                let pa = ST[k].pa.xyz;
                let pb = ST[k].pb.xyz;
                p = vec2(dot(pa, i.rest), dot(pb, i.rest)) + o.xy;
                gx = vec2(dot(pa, dxr), dot(pb, dxr));
                gy = vec2(dot(pa, dyr), dot(pb, dyr));
            }
            if (p.x < 0.0 || p.x > 1.0 || p.y < 0.0 || p.y > 1.0) { continue; }
            if (o.w >= 0.0) {
                let t = textureSampleGrad(t_stick, samp_clamp, p, i32(o.w + 0.5), gx, gy);
                var c = srgb_to_linear(t.rgb) * ST[k].c0.rgb;
                var a = t.a;
                if ((fl.x & 2u) != 0u) {
                    let sum = t.r + t.g + t.b;
                    a = clamp(sum, 0.0, 1.0);
                    c = (ST[k].c0.rgb * t.r + ST[k].c1.rgb * t.g + ST[k].c2.rgb * t.b) / max(sum, 0.0001);
                }
                let on_glass = cls == 5u || cls == 6u;
                a = a * o.z * select(1.0, ST[k].pa.w, on_glass);
                albedo = mix(albedo, c, a);
                metal = metal * (1.0 - a);
                rough = mix(rough, 0.45, a);
                pearl = pearl * (1.0 - a);
                if (on_glass) {
                    alpha = mix(alpha, 1.0, a);
                }
                let em_s = select(
                    max(ST[k].c0.w, max(ST[k].c1.w, ST[k].c2.w)),
                    (ST[k].c0.w * t.r + ST[k].c1.w * t.g + ST[k].c2.w * t.b) / max(t.r + t.g + t.b, 0.0001),
                    (fl.x & 2u) != 0u
                );
                if (em_s > 0.0) {
                    emissive += c * (em_s * a * 2.5);
                }
            }
            if ((fl.x & 8u) != 0u) {
                // the selected sticker's border, about two pixels wide
                let w = abs(gx) + abs(gy);
                let e = min(min(p.x, 1.0 - p.x) / max(w.x, 0.000001), min(p.y, 1.0 - p.y) / max(w.y, 0.000001));
                if (e < 2.0) { st_edge = 1.0; }
            }
        }
    }
    // vehicle parts, second layer of the surface (rust under paint, grey
    // under bare metal): rows 256..512 of the part ramp image hold its colour
    // and roughness (alpha); its metalness is the alpha of the first rows.
    // Shown where the layer detail texture's blue is high (taken as the
    // wear mask), by the amount the user sets, or by each part's own amount
    // from the vehicle's configuration (its wear level).
    // With the game's wear mask bound, the second layer shows where the
    // mask's green is above the part's threshold (`wear_threshold`), in
    // patches; the detail texture then only gives the palette column.
    // the wear mask's UV and its screen derivatives (taken here, in uniform
    // control flow), for the edge bump's extra samples
    let wear_uv = i.uv0 * WEAR_TILING;
    let wear_dx = dpdx(wear_uv);
    let wear_dy = dpdy(wear_uv);
    var wear_amt = F.jitter.w;
    let wear_mask = (M.flags.w & 0x8000u) != 0u;
    let wear_on = is_ramp || wear_mask;
    if (wear_on && wear_amt < 0.0) {
        wear_amt = textureLoad(t_em, vec2(11, 768 + i32(floor(i.col.a * 255.0 + 0.5))), 0).a;
    }
    if (wear_on && wear_amt > 0.0) {
        var u = 0.5;
        var k = 0.0;
        // the layer detail texture (lyr0diffusetex): the game reads the
        // first wear layer's palette column from its red (the base paint's
        // from its green) and the 4th wear channel from its blue
        var dt = vec4(0.0);
        if (is_ramp) {
            dt = textureSample(t_tile, samp, i.uv0);
            u = clamp(dt.r, 0.004, 0.996);
            k = clamp(dt.b * wear_amt * 2.0, 0.0, 1.0);
        }
        // the first wear layer's palette weight W2 (1: its palette colour,
        // 0: its tint) and its tint, linear (columns 65 to 67)
        var w2 = 1.0;
        var tint = vec3(0.0);
        // the dust and scratch mask's added roughness (k3) and clear-coat
        // loss (k1), and its gains per layer (base, primer, first wear
        // layer), applied once the layers' weights are known
        var dust_k1 = 0.0;
        var dust_k3 = 0.0;
        var dust_g = vec3(0.0);
        // the dust mask's bleach driver (-1 to 1) and whether the game's
        // colour step runs (the part's own wear data)
        var dust_sgn = 0.0;
        var tone_on = false;
        let id = floor(i.col.a * 255.0 + 0.5);
        // the primer's weight (layer B) and its roughness and metalness
        var w3 = 0.0;
        // the primer's colour: its palette row (rows 1025..1281 of the part
        // ramp image) at the column of its summed mask through the preset's
        // gradient window (columns 46, 47 of the coat row)
        var p_col = vec3(0.2);
        var p_rough = 0.6;
        var p_metal = 0.0;
        if (wear_mask) {
            let m = textureSample(t_wear, samp, i.uv0 * WEAR_TILING).rgb;
            let pm = textureSample(t_primer, samp, i.uv0 * WEAR_TILING).rgb;
            if (F.jitter.w < 0.0) {
                // the game's first wear layer: each mask channel scaled by
                // the part's control term, then windowed (start, width), the
                // windows summed (columns 16 to 24 of the part's coat row)
                let row = 768 + i32(id);
                var s = 0.0;
                var ml = vec3(0.0);
                for (var c = 0; c < 3; c++) {
                    let sc = textureLoad(t_em, vec2(16 + c, row), 0).a;
                    let st = textureLoad(t_em, vec2(19 + c, row), 0).a;
                    let wd = max(textureLoad(t_em, vec2(22 + c, row), 0).a, 1.0 / 255.0);
                    // bias (column 34 + c) and gamma (37 + c): the level is
                    // the vertex colour's channel (the game's per-vertex wear
                    // multipliers, GLB _COLOR0 rgb) times (scale x mask +
                    // bias), raised to (1 / gamma)^2, as the game does
                    let bi = textureLoad(t_em, vec2(34 + c, row), 0).a;
                    let lv = wear_gamma(clamp(i.col[c] * (m[c] * sc + bi), 0.0, 1.0), textureLoad(t_em, vec2(37 + c, row), 0).a);
                    ml[c] = lv;
                    s += clamp((lv - st) / wd, 0.0, 1.0);
                }
                // the 4th channel D4: the part's scale (column 62) times
                // the detail texture's blue, not levelled; its window
                // (columns 63, 64) adds to the first layer's weight
                let d4 = textureLoad(t_em, vec2(62, row), 0).a * dt.b;
                let d4w = max(textureLoad(t_em, vec2(64, row), 0).a, 1.0 / 255.0);
                s += clamp((d4 - textureLoad(t_em, vec2(63, row), 0).a) / d4w, 0.0, 1.0);
                k = clamp(s, 0.0, 1.0);
                // W2: per channel R, G, B a window (start 50 + c, width
                // 54 + c, divisor 58 + c) on the same levels, summed, and
                // the larger of that and D4's window; 0 where the part has
                // no tint and palette row (column 68)
                var w2s = 0.0;
                for (var c = 0; c < 3; c++) {
                    w2s += w2_term(ml[c], textureLoad(t_em, vec2(50 + c, row), 0).a, textureLoad(t_em, vec2(54 + c, row), 0).a, textureLoad(t_em, vec2(58 + c, row), 0).a);
                }
                let w2d = w2_term(d4, textureLoad(t_em, vec2(53, row), 0).a, textureLoad(t_em, vec2(57, row), 0).a, textureLoad(t_em, vec2(61, row), 0).a);
                w2 = select(0.0, max(clamp(w2s, 0.0, 1.0), w2d), textureLoad(t_em, vec2(68, row), 0).a > 0.5);
                // The game's edge term (its part flag bit 17 is never set,
                // so always the bump): where the levels sum above 0, the
                // mask is sampled again one screen footprint L along each
                // wear UV axis, the edge window of each summed level taken,
                // and 0.01 x (edge there - edge here) / (L + 1e-4) x the
                // edge intensity (column 69) added to the tangent-space
                // normal: the worn patches sit lower than the paint.
                let ei = textureLoad(t_em, vec2(69, row), 0).a;
                if (ei > 0.0 && ml.x + ml.y + ml.z > 0.0 && tl > 0.1) {
                    let fl = max(length(wear_dx), length(wear_dy));
                    let mx = textureSampleGrad(t_wear, samp, wear_uv + vec2(fl, 0.0), wear_dx, wear_dy).rgb;
                    let my = textureSampleGrad(t_wear, samp, wear_uv + vec2(0.0, fl), wear_dx, wear_dy).rgb;
                    let e0 = wear_edge(clamp(ml.x + ml.y + ml.z, 0.0, 1.0), row);
                    let ex = wear_edge(clamp(wear_level_sum(mx, i.col.rgb, row), 0.0, 1.0), row);
                    let ey = wear_edge(clamp(wear_level_sum(my, i.col.rgb, row), 0.0, 1.0), row);
                    let g = 0.01 * vec2(ex - e0, ey - e0) / (fl + 1.0e-4) * ei;
                    let et = normalize(i.tan.xyz - n * dot(n, i.tan.xyz));
                    let eb = cross(n, et) * select(1.0, -1.0, i.tan.w < 0.0);
                    n = normalize(n + et * g.x + eb * g.y);
                }
                tint = vec3(textureLoad(t_em, vec2(65, row), 0).a, textureLoad(t_em, vec2(66, row), 0).a, textureLoad(t_em, vec2(67, row), 0).a);
                // The game's second wear layer, the primer (columns 25 to
                // 33): its mask (or the wear mask, column 31) per channel
                // scaled, the first channel less the other two by the cross
                // byte (the vertex colours, as for the first layer), summed,
                // windowed, and
                // only where the first layer is not.
                // (only when the user sets an amount a > 0: F.jitter.w = -1 - a)
                let t = select(pm, m, textureLoad(t_em, vec2(31, row), 0).a > 0.5);
                let cross = textureLoad(t_em, vec2(28, row), 0).a;
                // scale (25 + c), bias (40 + c), gamma (43 + c)
                let pl = vec3(clamp(i.col.r - (i.col.g + i.col.b) * cross, 0.0, 1.0), i.col.g, i.col.b);
                var lv = vec3(0.0);
                for (var c = 0; c < 3; c++) {
                    let sc = textureLoad(t_em, vec2(25 + c, row), 0).a;
                    let bi = textureLoad(t_em, vec2(40 + c, row), 0).a;
                    lv[c] = wear_gamma(clamp(pl[c] * (sc * t[c] + bi), 0.0, 1.0), textureLoad(t_em, vec2(43 + c, row), 0).a);
                }
                let lr = lv.x;
                let lg = lv.y;
                let lb = lv.z;
                // the summed level times the primer amount (the game's
                // per-vehicle amount, I[0x224], which is runtime data)
                let p_amt = clamp(-F.jitter.w - 1.0, 0.0, 1.0);
                let pb = clamp((lr + lg + lb) * p_amt, 0.0, 1.0);
                let ps = textureLoad(t_em, vec2(29, row), 0).a;
                let pw = max(textureLoad(t_em, vec2(30, row), 0).a, 1.0 / 255.0);
                w3 = select(0.0, (1.0 - k) * clamp((pb - ps) / pw, 0.0, 1.0), p_amt > 0.0);
                let gs = textureLoad(t_em, vec2(46, row), 0).a;
                let gw = max(textureLoad(t_em, vec2(47, row), 0).a, 1.0 / 255.0);
                let pu = clamp((clamp(lr + lg + lb, 0.0, 1.0) - gs) / gw, 0.004, 0.996);
                p_col = textureSampleLevel(t_em, samp, vec2(pu, (id + 1025.5) / RAMP_ROWS), 0.0).rgb;
                // its metalness and roughness, low and high (columns 32,
                // 33 and 48, 49), blended by the material map as the
                // first layer's are
                p_metal = mix(textureLoad(t_em, vec2(32, row), 0).a, textureLoad(t_em, vec2(33, row), 0).a, mat_blend.x);
                p_rough = mix(textureLoad(t_em, vec2(48, row), 0).a, textureLoad(t_em, vec2(49, row), 0).a, mat_blend.y);
                // the clear coat worn off with the paint: each wear layer
                // takes 10 x byte / 255 of it per unit of weight (column
                // 72: the age record's aa7d4fbd x 25.5, truncated)
                coat.x = max(coat.x - (k + w3) * 10.0 * textureLoad(t_em, vec2(72, row), 0).a, 0.0);
                // The game's dust and scratch mask (columns 73 to 88): the
                // mask at the part's tiling, its red and blue (scratches)
                // times the red and blue curves, its green (dust) times the
                // vertex colour's green, scaled and biased. The flag bits
                // pick which of them take off clear coat (bits 18, 21, and
                // the dust always: the shader tests bit 0, which is set
                // whenever wear is on) and add roughness (bits 20, 23, 26).
                // The game's per-vehicle contrast and offset of the mask
                // (I[0x2c], I[0x30], I[0x4c], I[0x50]) are runtime state:
                // 1, 1, 0, 0 here.
                if ((M.flags.w & 16u) != 0u) {
                    // the tiling: byte x 50 / 255 (column value x 50)
                    let til = textureLoad(t_em, vec2(73, row), 0).a * 50.0;
                    let dk = til / WEAR_TILING;
                    let t = textureSampleGrad(t_dust, samp, i.uv0 * til, wear_dx * dk, wear_dy * dk).rgb;
                    let dr = t.r * textureLoad(t_em, vec2(74, row), 0).a;
                    let db = t.b * textureLoad(t_em, vec2(75, row), 0).a;
                    let dg = clamp((textureLoad(t_em, vec2(78, row), 0).a * i.col.g + textureLoad(t_em, vec2(79, row), 0).a) * t.g, 0.0, 1.0);
                    let lo = u32(textureLoad(t_em, vec2(87, row), 0).a * 255.0 + 0.5);
                    let hi = u32(textureLoad(t_em, vec2(88, row), 0).a * 255.0 + 0.5);
                    dust_k1 = clamp(f32((lo >> 0u) & 1u) * dr + f32((lo >> 3u) & 1u) * db + dg, 0.0, 1.0) * 10.0 * textureLoad(t_em, vec2(83, row), 0).a;
                    dust_k3 = clamp(f32((lo >> 2u) & 1u) * dr + f32((lo >> 5u) & 1u) * db + f32((hi >> 2u) & 1u) * dg, 0.0, 1.0);
                    dust_g = vec3(textureLoad(t_em, vec2(80, row), 0).a, textureLoad(t_em, vec2(81, row), 0).a, textureLoad(t_em, vec2(82, row), 0).a);
                    // the bleach driver: the scratch channels with signed
                    // gains (columns 84, 86) and the dust, not saturated
                    let ga = (textureLoad(t_em, vec2(76, row), 0).a * i.col.g + textureLoad(t_em, vec2(77, row), 0).a) * t.g;
                    dust_sgn = clamp((2.0 * textureLoad(t_em, vec2(84, row), 0).a - 1.0) * dr + ga + (2.0 * textureLoad(t_em, vec2(86, row), 0).a - 1.0) * db, -1.0, 1.0);
                }
                tone_on = is_ramp;
            } else {
                let t = wear_threshold(wear_amt);
                k = smoothstep(t, t + 0.08, m.g);
            }
        }
        let w1 = textureSampleLevel(t_em, samp, vec2(u, (id + 256.5) / RAMP_ROWS), 0.0);
        let m1 = textureSampleLevel(t_em, samp, vec2(u, (id + 0.5) / RAMP_ROWS), 0.0).a;
        let w0 = 1.0 - k - w3;
        // the game's first layer colour: its tint blended to its palette
        // colour by W2
        albedo = albedo * w0 + mix(tint, w1.rgb, w2) * k + p_col * w3;
        rough = clamp(rough * w0 + w1.a * k + p_rough * w3, 0.04, 1.0);
        // the dust and scratch mask: roughness added by each layer's gain
        // and weight, clear coat taken off the base paint
        rough = clamp(rough + dust_k3 * dot(dust_g, vec3(w0, w3, k)), 0.04, 1.0);
        coat.x = clamp(coat.x - dust_k1 * w0 * dust_g.x, 0.0, 1.0);
        // The game's colour step: where the colour does not come from a
        // palette row (1 - its palette weight: the first wear layer's W2,
        // the primer, the base when it has a row, column 95), the layer
        // detail texture's green below 0.5 darkens it by the albedo
        // multiply and above 0.5 lightens it by the albedo screen, in HSV;
        // the dust mask's bleach driver then screens it toward white by
        // the sun bleach screen. The amounts are the surface's first layer's
        // (columns 89 to 91, for the base and the primer) and second layer's
        // (92 to 94, for the first wear layer), by weight. The game adds a
        // detail term to the green's offset; it is not added here.
        if (tone_on) {
            let row = 768 + i32(id);
            let a0 = vec3(textureLoad(t_em, vec2(89, row), 0).a, textureLoad(t_em, vec2(90, row), 0).a, textureLoad(t_em, vec2(91, row), 0).a);
            let a2 = vec3(textureLoad(t_em, vec2(92, row), 0).a, textureLoad(t_em, vec2(93, row), 0).a, textureLoad(t_em, vec2(94, row), 0).a);
            let amt = a2 * k + a0 * (w3 + w0);
            let pal_w = clamp(k * w2 + w3 + w0 * textureLoad(t_em, vec2(95, row), 0).a, 0.0, 1.0);
            let gr = (1.0 - pal_w) * 2.0 * (dt.g - 0.5);
            var hsv = rgb_to_hsv(max(albedo, vec3(0.0)));
            if (gr < 0.0) {
                let f = 1.0 + gr * amt.y;
                hsv.z *= f;
                hsv.y = 1.0 - f * (1.0 - hsv.y);
            } else if (gr > 0.0) {
                let f = 1.0 - gr * amt.z;
                hsv.z = 1.0 - (1.0 - hsv.z) * f;
                hsv.y *= f;
            }
            if (dust_sgn != 0.0) {
                let q = dust_sgn * dot(dust_g, vec3(w0, w3, k)) * amt.x;
                hsv.z = 1.0 - (1.0 - q) * (1.0 - hsv.z);
                hsv.y *= 1.0 - q;
            }
            albedo = hsv_to_rgb(clamp(hsv, vec3(0.0), vec3(1.0)));
        }
        metal = metal * w0 + m1 * k + p_metal * w3;
        pearl = pearl * w0;
    }
    if (cls == 5u || cls == 6u) {
        rough = 0.05; metal = 0.0;
        if (M.glass[3].w < 0.5) {
            alpha = min(alpha, 0.45);
        }
        if (F.misc3.z > 0.5) {
            // map: building glass reads as architectural low-E reflective glass
            // (keeps subtle mullion/facade tone instead of crushing head-on towers to black)
            albedo = albedo * 0.22 + vec3(0.045, 0.055, 0.07);
            alpha = 0.9;
        }
    } else if (cls == 8u) {
        albedo = vec3(0.04, 0.12, 0.16); rough = 0.05; alpha = 0.7;
    }
    // class 7, or an emissive shader of another class (flags.w bit 12:
    // a bulb's emissive layer, a neon tube), which lights by its emissive map
    if (!is_ml2 && !is_ml4 && (cls == 7u || ((M.flags.w & 4096u) != 0u && (has & 8u) != 0u))) {
        var e = albedo;
        if ((has & 8u) != 0u) {
            var uv_em = uv_surf;
            let t_now = F.misc.z;
            if (M.pbr3.w > 1.5 && M.pbr3.w < 2.5 && (has & 2048u) != 0u) {
                // `standard_emissive_animated_distortion`: linear RG UV distortion (`6f5ab90c`)
                let d_uv = uv_surf + vec2(0.0, -t_now * 0.22);
                let dist = textureSampleGrad(t_wear, samp, d_uv, uv0_dx, uv0_dy).rg * 2.0 - 1.0;
                uv_em = uv_surf + dist * 0.045;
                e = textureSampleGrad(t_em, samp, uv_em, uv0_dx, uv0_dy).rgb;
            } else if (M.pbr3.w > 2.5) {
                // `standard_emissive_animated_3lyr`: base `emissivetex` + scrolling layer 2 + layer 3
                e = textureSampleGrad(t_em, samp, uv_surf, uv0_dx, uv0_dy).rgb;
                if ((has & 2048u) != 0u) {
                    let l2 = textureSampleGrad(t_wear, samp, uv_surf + vec2(t_now * 0.14, 0.0), uv0_dx, uv0_dy);
                    e = mix(e, l2.rgb, l2.a);
                }
                if ((has & 4096u) != 0u) {
                    let l3 = textureSampleGrad(t_primer, samp, uv_surf - vec2(0.0, t_now * 0.09), uv0_dx, uv0_dy);
                    e = e + l3.rgb * l3.a;
                }
            } else if (M.pbr3.w > 0.5) {
                // `standard_emissive_animated*`: live UV-scroll + subtle pulse
                uv_em = uv_surf + vec2(t_now * 0.12, 0.0);
                e = textureSampleGrad(t_em, samp, uv_em, uv0_dx, uv0_dy).rgb * (0.9 + 0.1 * sin(t_now * 3.14159));
            } else {
                e = textureSampleGrad(t_em, samp, uv_em, uv0_dx, uv0_dy).rgb;
            }
        }
        emissive = e * M.emis.yzw * F.misc.y * M.emis.x;
        // A coloured light (neon) far above white washes out to white in
        // the tone map; its brightest channel is capped at 1.2 after
        // exposure, all channels in proportion, so it keeps its colour.
        // White lights are not capped.
        let sat = 1.0 - min(M.emis.y, min(M.emis.z, M.emis.w)) / max(max(M.emis.y, max(M.emis.z, M.emis.w)), 1.0e-4);
        let peak = max(emissive.r, max(emissive.g, emissive.b)) * F.sky_hor.w;
        let cap = mix(1.0e4, 1.2, smoothstep(0.05, 0.3, sat));
        if (peak > cap) { emissive = emissive * (cap / peak); }
    }
    // Fake-interior building window parallax (`standard_*interior*`, `has` bit 13):
    // blends the 6-face ray-OBB room interior behind reflective architectural glazing.
    if (!is_ml2 && !is_ml4 && (has & 8192u) != 0u && tl > 0.1) {
        let int_lod = clamp(log2(max(uv0_grad * 128.0, 1.0)), 0.0, 3.0);
        let hit = eval_fake_interior(i.uv0, view_dir, n, tang, bitang, has, int_lod, F.misc.y);
        let win_ndv = max(abs(dot(view_dir, n)), 0.05);
        let win_fres = 0.04 + 0.96 * pow(1.0 - win_ndv, 5.0);
        let win_vis = (1.0 - win_fres) * 0.85;
        albedo = mix(albedo, hit.albedo, win_vis);
        emissive = emissive + hit.emissive * win_vis;
        rough = min(rough, 0.08);
    }
    // vehicle lamps: a lamp's own emissive mesh (bit 11) is lit only while
    // its bone is; reflectors and lenses on a lit lamp bone glow in its colour
    // (only skinned meshes carry lamp glow in i.lamp; unskinned carry _COLOR1)
    let lamp_rgb = select(vec3(0.0), i.lamp.rgb, i.extra.x >= 0.5);
    let lamp_i = max(lamp_rgb.r, max(lamp_rgb.g, lamp_rgb.b));
    if ((M.flags.w & 2048u) != 0u) {
        emissive = emissive * min(lamp_i, 1.5);
    } else if (lamp_i > 0.001) {
        emissive = emissive + lamp_rgb * F.misc.y;
        if (cls == 5u || cls == 6u) { alpha = max(alpha, min(lamp_i, 1.0) * 0.85); }
    }
    // brake heat (instance extra.z < 0, set on brake discs): a hot disc
    // glows from dull red to orange
    if (i.extra.z < -0.001) {
        let heat = min(-i.extra.z, 1.0);
        emissive = emissive + mix(vec3(0.5, 0.015, 0.0), vec3(1.5, 0.32, 0.03), heat) * heat * heat * F.misc.y;
        albedo = albedo * (1.0 - 0.6 * heat);
    }
    // Retail wetness (standard_pxm:PS_DeferredTextured): upward-facing rain slope
    // saturate(1.53846 * (n.y - 0.35)), dielectric porosity darkening (porous rough
    // surfaces darken while smooth metals & clearcoats stay vivid), water-film
    // roughness drop, and upward-facing puddle normal flattening.
    let wet_amt = clamp(F.misc.x, 0.0, 1.0);
    let wet_slope = clamp(1.53846 * (n.y - 0.35), 0.0, 1.0);
    let wet = wet_amt * wet_slope;
    let wet_porosity = (1.0 - metal) * smoothstep(0.15, 0.65, rough);
    let puddle_w = clamp((wet_amt - 0.5) * 2.0, 0.0, 1.0) * smoothstep(0.82, 0.96, n.y) * (1.0 - metal);
    if (wet_amt > 0.0) {
        albedo = albedo * mix(1.0, 0.48, wet_amt * (0.25 + 0.75 * wet_porosity));
        rough = mix(rough, 0.05, max(wet, puddle_w));
        if (puddle_w > 0.0) {
            n = safe_norm(mix(n, vec3(0.0, 1.0, 0.0), puddle_w * 0.85), n);
        }
    }

    let v = safe_norm(F.cam_pos.xyz - i.world, vec3(0.0, 1.0, 0.0));
    let l = safe_norm(F.sun_dir.xyz, vec3(0.0, 1.0, 0.0));
    let h = safe_norm(v + l, n);
    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 0.001);
    // Geometric specular anti-aliasing (Tokuyoshi & Kaplanyan, verified in retail
    // PS_DeferredTextured): widens GGX roughness across high-curvature / sub-pixel
    // normal variance so distant glass, metals, and micro-detail don't sparkle.
    let n_dx = dpdx(n);
    let n_dy = dpdy(n);
    if (vglass_rough_add > 0.0) {
        rough = clamp(rough + vglass_rough_add, 0.04, 1.0);
    }
    var rough_spec = rough;
    if (hdr()) {
        let spec_var = min(0.5 * (dot(n_dx, n_dx) + dot(n_dy, n_dy)), 0.18);
        rough_spec = sqrt(clamp(rough * rough + spec_var, 0.0025, 1.0));
    } else {
        let spec_var = min(0.15915494 * (dot(n_dx, n_dx) + dot(n_dy, n_dy)), 0.18);
        rough_spec = clamp(rough + sqrt(spec_var), 0.04, 1.0);
    }
    // Metal flakes in the base coat: each flake (a cell of a grid in space,
    // its size from the coat record) tilts the base coat's highlight by the
    // record's orientation spread. Flakes smaller than a pixel widen the
    // highlight instead of sparkling.
    var nb = n;
    if (coat.z > 0.0 && cls != 11u) {
        let p = i.world / (0.0006 + 0.02 * flake_size);
        let seen = clamp(1.5 - max(length(dpdx(p)), length(dpdy(p))), 0.0, 1.0);
        let c = floor(p);
        let q = fract(sin(vec3(dot(c, vec3(127.1, 311.7, 74.7)), dot(c, vec3(269.5, 183.3, 246.1)), dot(c, vec3(113.5, 271.9, 124.6)))) * 43758.5453) - 0.5;
        let spread = coat.z * 6.0;
        nb = safe_norm(n + q * (2.0 * spread * seen), n);
        rough = clamp(sqrt(rough * rough + spread * spread * (1.0 - seen)), 0.04, 1.0);
        rough_spec = max(rough_spec, rough);
    }
    let ndh = max(dot(nb, h), 0.0);
    let a2 = rough_spec * rough_spec * rough_spec * rough_spec;
    let dd = ndh * ndh * (a2 - 1.0) + 1.0;
    var D = a2 / (3.14159 * dd * dd);
    // Anisotropy (brushed metal, carbon weave, bird feather barbs): the highlight
    // is stretched across the surface's tangent and narrowed along it, and the
    // mirror image of the surroundings is bent the same way.
    var n_env = n;
    let tan_len = length(i.tan.xyz);
    let aniso = clamp(max(fin.x, M.pbr4.x), 0.0, 0.95);
    if (aniso > 0.0 && tan_len > 0.001) {
        let t = safe_norm(i.tan.xyz - nb * dot(nb, i.tan.xyz), tang);
        let b = cross(nb, t);
        let a = rough_spec * rough_spec;
        let at = max(a * (1.0 + aniso), 0.002);
        let ab = max(a * (1.0 - aniso), 0.002);
        let th = dot(t, h) / at;
        let bh = dot(b, h) / ab;
        let ad = th * th + bh * bh + ndh * ndh;
        D = 1.0 / (3.14159 * at * ab * ad * ad);
        n_env = safe_norm(mix(n, cross(cross(b, v), b), aniso), n);
    }
    let k = (rough_spec + 1.0) * (rough_spec + 1.0) / 8.0;
    let G = (ndl / (ndl * (1.0 - k) + k)) * (ndv / (ndv * (1.0 - k) + k));
    var f0 = mix(vec3(0.04), albedo, metal);
    // Custom dielectric F0 from retail shader model (`ped_standard_eye` cornea F0 = 0.02504)
    if (M.pbr2.z > 0.0 && (M.flags.w & 32u) == 0u) {
        f0 = mix(vec3(M.pbr2.z), albedo, metal);
    }
    // Wet water-puddle air-water interface F0 = 0.02 (IOR 1.333) on flat upward dielectrics
    if (puddle_w > 0.0) {
        f0 = mix(f0, vec3(0.02), puddle_w);
    }
    // map architectural glazing: low-E coated skyscraper glass reflects ~10% even head-on
    if (hdr() && F.misc3.z > 0.5 && (cls == 5u || cls == 6u)) {
        f0 = vec3(0.10);
    }
    // ped skin: the game's F0 = 0.04 x (1 + fresnel), the material's specular
    // factor x 100 in bits 16-23
    if ((M.flags.w & 32u) != 0u && (M.flags.w & 256u) == 0u) {
        f0 = vec3(0.04 * f32((M.flags.w >> 16u) & 255u) / 100.0);
        // the engine's per-frame albedo window: skin darker than sRGB 5..20
        // (linear 0.0015176..0.0069954) loses its specular, brighter keeps it
        let amax = max(albedo.r, max(albedo.g, albedo.b));
        f0 = f0 * clamp((amax - 0.0015176) / (0.0069954 - 0.0015176), 0.0, 1.0);
    }
    // Thin-film iridescence (`TL_PS_PBR_MATERIAL_IRIDESCENCE`, vehicle pearlescent coats,
    // and subtle cornea tear-film interference in `TL_PS_PBR_MATERIAL_EYE`): Belcour-Barla
    // spectral Airy interference with wet external IOR `n_ext = mix(1.0, 1.33, wetness)`.
    let irid_d = select(select(0.0, 0.22, M.pbr2.w > 0.5), select(M.pbr1.z, fin.z, fin.z > 0.0), fin.z > 0.0 || M.pbr1.z > 0.0);
    let irid_ior = select(select(1.33, M.pbr1.w, M.pbr1.z > 0.0), fin2.z, fin.z > 0.0);
    if (irid_d > 0.0) {
        let n_ext = mix(1.0, 1.33, clamp(F.misc.x, 0.0, 1.0));
        let irid_f0 = eval_iridescence(ndv, irid_d, max(irid_ior, 1.05), n_ext, f0);
        let irid_w = select(1.0, 0.25, fin.z <= 0.0 && M.pbr1.z <= 0.0);
        f0 = mix(f0, irid_f0, irid_w);
    }
    let Fr = f0 + (1.0 - f0) * pow(1.0 - max(dot(h, v), 0.0), 5.0);
    var spec = D * G * Fr / max(4.0 * ndl * ndv, 0.001);
    // Spectral diffraction grating (`TL_PS_PBR_MATERIAL_DIFFRACTION`, Wyman-Sloan-Shirley CIE 1931)
    if (M.pbr2.y > 0.0 && tl > 0.1) {
        let dg = abs(dot(tang, l + v));
        let wl1 = dg * 1200.0;
        let wl2 = dg * 600.0;
        let d_col = cie_xyz_to_rgb(cie_spectral_xyz(wl1) + 0.5 * cie_spectral_xyz(wl2));
        spec = spec + d_col * (M.pbr2.y * 0.35 * G / max(4.0 * ndl * ndv, 0.05));
    }
    if (hdr()) { spec = min(spec, vec3(24.0)); }
    let kd = (1.0 - Fr) * (1.0 - metal);
    // Terrain tiles (cls == 11), strands (cls == 12), and HDR water (cls == 8)
    // replace `col` below: skip the redundant standard shadow + local-light pass
    // for them, and skip directional shadow lookup when N.L == 0 (unless skin
    // translucency needs the back-lit sun term).
    let skip_std_lit = cls == 11u || cls == 12u || (hdr() && cls == 8u && F.mode.x == 0u);
    let is_foliage = cls == 3u && albedo.g > albedo.r * 0.92 && albedo.g > albedo.b * 1.10;
    let leaf_trans = max(M.pbr3.x, select(0.0, 0.45, is_foliage));
    let back_ndl = select(0.0, max(dot(-n, l), 0.0), leaf_trans > 0.0);
    var sun_lit = vec3(0.0);
    if (!skip_std_lit && (ndl > 0.0 || sss_t > 0.0 || back_ndl > 0.0 || leaf_trans > 0.0)) {
        sun_lit = sun_e_n(i.world, n, max(ndl, max(back_ndl * 0.5, leaf_trans * 0.25)), i.clip.xy);
    }
    var loc_lit = vec3(0.0);
    if (!skip_std_lit) {
        loc_lit = local_e(i.world, n);
    }
    // Retail TL_PS_PBR_MATERIAL_TRANSLUCENCY (ID 5): front-diffuse energy conservation
    // (1 - 0.6 * t) plus Henyey-Greenstein backlit forward-scattering phase lobe.
    let kd_front = kd * (1.0 - 0.6 * leaf_trans);
    var direct = (kd_front * albedo / 3.14159 + spec) * sun_lit * ndl + kd_front * albedo / 3.14159 * loc_lit;
    if (leaf_trans > 0.0) {
        let g_aniso = select(0.55, M.pbr3.y, M.pbr3.y > 0.0);
        let g = 0.9 * g_aniso;
        let g2 = g * g;
        let hg_denom = pow(max(1.0 + g2 + 1.8 * g_aniso * dot(v, l), 0.01), 1.5);
        let hg_phase = 2.0 + (1.0 - g2) / hg_denom;
        let trans_lobe = (1.0 / 3.14159265) * leaf_trans * (1.0 - 0.82838 * g_aniso) * hg_phase;
        direct = direct + (kd * albedo) * sun_lit * (trans_lobe * (0.25 + 0.75 * back_ndl));
    }
    // ped skin translucency, as the game's skin lighting adds it per light
    // (here the sun) to the diffuse light, with no N.L: 0.17182 T (2 + 0.75 /
    // (1.25 + L.V)^1.5), T = (e^3 + 3e) / 4, e = exp(-0.480898 s / d) per
    // channel, thickness s = lo + (hi - lo)(1 - t)^p. Profile skin_default:
    // d = 1.5, 0.0251, 0.0039 mm, lo 0.5 mm, hi 40 mm, p 1.3 (the one the
    // export records; which profile a ped draws with is picked at run time).
    if (sss_t > 0.0) {
        let s_mm = 0.5 + 39.5 * pow(1.0 - sss_t, 1.3);
        let e = exp(-0.480898 * s_mm / vec3(1.5, 1.5 * 0.0167474, 1.5 * 0.0025990));
        let tr = 0.25 * (e * e * e + 3.0 * e);
        let ph = 2.0 + 0.75 / pow(1.25 + dot(l, v), 1.5);
        direct = direct + kd * albedo * (0.17182 * ph) * tr * sun_lit;
    }
    let amb_d = ambient(n);
    // The share of the surroundings a surface mirrors, as the game's standard lighting takes it: its
    // environment table at (N.V, roughness), r (F90 - F0) + g F0 with F90 = 1, times the multi-scatter
    // gain 1 + (1 / g - 1) F0. (A rough-Fresnel estimate stood here before; on rough surfaces seen edge-on,
    // such as skin under the jaw, it gave about two and a half times the table's value: a pale rim.)
    let et = env_tab(ndv, rough_spec);
    let fr_v = (et.x * (1.0 - f0) + et.y * f0) * (1.0 + (1.0 / max(et.y, 0.001) - 1.0) * f0);
    let r = reflect(-v, n);
    var r_env = reflect(-v, n_env);
    if (hdr() && F.misc3.z > 0.5 && (cls == 5u || cls == 6u)) {
        // building glass seen from above reflects downward rays into the ground stand-in;
        // lift downward reflections toward the sky/horizon so glass towers catch sky light
        r_env = normalize(vec3(r_env.x, max(r_env.y, 0.05 + 0.16 * abs(r_env.y)), r_env.z));
    } else if (hdr() && F.misc3.z > 0.5 && metal > 0.3 && abs(n.y) < 0.5) {
        // vertical metallic skyscraper cladding reflects neighboring horizon/sky, not void
        r_env = normalize(vec3(r_env.x, max(r_env.y, -0.12), r_env.z));
    }
    let env = environment(r_env, rough_spec) * F.misc.w;
    // a strand's ribbon faces the camera, so its derivatives are screen pixel steps; the game temporally
    // accumulates and spatially denoises its hair shadow buffer before this read (kernels not read): here the
    // 13 taps reach three times as far on strands (12 pixels), which with the many-frame accumulation of the
    // turned shadow ribbons stands in for that denoise
    let wp_dx = dpdx(i.world);
    let wp_dy = dpdy(i.world);
    let gn_raw = cross(wp_dx, wp_dy);
    let gn_ok = dot(gn_raw, gn_raw) > 1.0e-18 && all(gn_raw == gn_raw);
    let gn_u = select(n, normalize(gn_raw), gn_ok);
    let gn = select(-gn_u, gn_u, dot(gn_u, n) >= 0.0);
    var sh = 1.0;
    if (cls == 12u && i.uv1.y > 0.5) {
        sh = min(model_sun_shadow(i.world, wp_dx * 3.0, wp_dy * 3.0), model_hair_body_shadow(i.world, i.clip.xy));
    } else {
        sh = model_sun_shadow_n(i.world, n, ndl, i.clip.xy, wp_dx, wp_dy);
    }
    // ped skin with occlusion: the specular ambient takes its fourth root
    let is_skin = (M.flags.w & 160u) == 160u;
    var ao_s = select(ao, sqrt(sqrt(ao)), is_skin);
    // strength = max(0, I - 2 x roughness), I = 1 (the game's value in every weather and hour): no effect from
    // roughness 0.5 upward, so next to none on skin
    let occ_k = max(0.0, 1.0 - 2.0 * rough);
    if (cls != 12u) {
        if (!hdr() && SH.params.x > 1.5) {
            let rt_ao = screen_occlusion(i.clip, i.world, gn);
            if (occ_k > 0.0) { ao_s = ao_s * (1.0 + occ_k * (rt_ao - 1.0)); }
            if (!is_skin) { ao = ao * mix(1.0, rt_ao, 0.35); }
        } else if (occ_k > 0.0) {
            ao_s = ao_s * (1.0 + occ_k * (screen_occlusion(i.clip, i.world, n) - 1.0));
        }
    }
    // Self-reflection occlusion & colored hardware RT bounce (all roughnesses on RT GPUs;
    // screen-space march on rough surfaces >= 0.5 when RT is off).
    var env_s = env;
    if (cls != 12u) {
        env_s = model_rt_env(i.clip, i.world, n, gn, r, env, albedo, amb_d, rough_spec);
    }
    // the game applies its horizon occlusion to the specular ambient only (never to diffuse ambient, never to hair)
    var col = direct * sh * ao_direct + kd * albedo * amb_d * ao + env_s * fr_v * ao_s + emissive;
    // Ped glass (`ped_standard_muv_alpha`, the lens programs; shared notes 42es
    // and its follow-ups). The game blends dual-source, dst' = RT0 + dst x RT1,
    // with its material record (Mat.glass):
    //   a0 = the tile's material map alpha x speculartex alpha (baked into the
    //   base texture's alpha), alpha = sat(a0 / k), opaque o = sat((a0 - t) / (1 - t));
    //   absorption s_c = sA_c (1 - b_c wA) + sB_c (1 + (b_c - 1) wB), b the base colour;
    //   view path d1 = max(0, d_base + m d_mask), d0 = d1 (h0 < 0) or lerp(h0, d1, _COLOR0.a),
    //   r = 1 / c (p > 0) or c, c = max(1e-4, |N.V|),
    //   d = max(0, d0 + |p| (min(d_max, r d0) - d0)), T = exp(-s d);
    //   RT1 = (1 - o)(1 - alpha + alpha T (1 - alpha F)), F the split-sum Fresnel;
    //   RT0 = o x (the diffuse light) + alpha x (the specular light).
    // Not traced, so left out: the fade factor (fully shown), the mask m
    // (taken as 0; the lens's d_mask is 0), the light carried through in RT0 and the
    // refraction pass. F and the light are the viewer's own (its F0 and its
    // environment table, which has the game's split-sum form).
    if (M.glass[3].w > 0.5) {
        let g0 = M.glass[0];
        let g1 = M.glass[1];
        let g2 = M.glass[2];
        let g3 = M.glass[3];
        let a0 = base.a;
        let ga = clamp(a0 / max(g3.x, 1e-4), 0.0, 1.0);
        let go = clamp((a0 - g3.y) / max(1.0 - g3.y, 1e-4), 0.0, 1.0);
        let sig = g0.xyz * (1.0 - albedo * g0.w) + g1.xyz * (1.0 + (albedo - 1.0) * g1.w);
        let d1 = max(0.0, g2.x);
        // h0 >= 0: lerp(h0, d1, the vertex colour's alpha) (follow-up 4: the
        // shader's TC1.w is _COLOR0.a)
        let d0 = select(mix(g2.w, d1, i.col.a), d1, g2.w < 0.0);
        let c = max(1e-4, abs(dot(n, v)));
        let rr = select(c, 1.0 / c, g2.z > 0.0);
        let d = max(0.0, d0 + abs(g2.z) * (min(g2.y, rr * d0) - d0));
        let tr = exp(-sig * d);
        glass_t = (1.0 - go) * (1.0 - ga + ga * tr * (1.0 - ga * fr_v));
        let diffuse = (kd * albedo / 3.14159 * sun_lit * ndl + kd * albedo / 3.14159 * loc_lit) * sh * ao_direct + kd * albedo * amb_d * ao;
        let specular = spec * sun_lit * ndl * sh * ao_direct + env_s * fr_v * ao_s;
        col = go * diffuse + ga * specular + emissive;
        alpha = clamp(1.0 - (glass_t.r + glass_t.g + glass_t.b) / 3.0, 0.08, 1.0);
    }
    // Retro-reflection (`TL_PS_PBR_MATERIAL_RETROREFLECTION` & `EYE_RETROREFLECTION`):
    // license plates, road signs, reflectors, and animal tapetum lucidum eyeshine return
    // incident light cleanly back along the view vector (`L ≈ V`, constants 0.96 & -4/9).
    if (M.pbr2.x > 0.0 && ndl > 0.0) {
        let vdl = max(dot(v, l), 0.0);
        let cone = pow(vdl, 12.0) * (1.0 - 0.444444 * (1.0 - ndl)) * 0.96;
        col += albedo * (M.pbr2.x * cone * ndl) * sun_lit * sh * ao_direct;
    }
    // Sheen (`TL_PS_PBR_MATERIAL_SHEEN`, Estevez & Kulla SIGGRAPH 2017 Charlie BRDF):
    // fires for retail cloth/fabric shaders (`M.pbr0`) and vehicle velvet/suede coats (`fin.y`).
    if (fin.y > 0.0 || M.pbr0.w > 0.0) {
        let s_col = select(M.pbr0.rgb, vec3(fin.y), fin.y > 0.0);
        let s_rough = clamp(select(M.pbr0.w, 1.0 - 0.7 * fin2.x, fin.y > 0.0), 0.08, 1.0);
        let s_alpha = s_rough * s_rough;
        let s_d = charlie_d(s_alpha, max(dot(n, h), 0.0));
        let s_v = 1.0 / (1.0 + charlie_lambda(ndl, s_rough) + charlie_lambda(ndv, s_rough));
        let s_dir = s_col * (s_d * s_v / max(4.0 * ndl * ndv, 0.02)) * sun_lit * ndl * sh * ao_direct;
        let s_amb = s_col * (0.2 + 0.8 * pow(1.0 - ndv, 3.0)) * amb_d * ao * 0.5;
        let s_max = max(s_col.r, max(s_col.g, s_col.b));
        col = col * (1.0 - 0.25 * clamp(s_max, 0.0, 1.0)) + s_dir + s_amb;
    }
    // Clear coat: a second, glossy layer over the base coat (a dielectric,
    // 4 % at normal incidence). Merges vehicle coat rows with retail `standard_clearcoat*` (`M.pbr1.xy`).
    if (coat.x <= 0.0 && M.pbr1.x > 0.0) {
        coat.x = M.pbr1.x;
        coat.y = M.pbr1.y;
    }
    if (coat.x > 0.0) {
        let cr = clamp(coat.y, 0.03, 1.0);
        let ca2 = cr * cr * cr * cr;
        let cnh = max(dot(n, h), 0.0);
        let cdd = cnh * cnh * (ca2 - 1.0) + 1.0;
        let ck = (cr + 1.0) * (cr + 1.0) / 8.0;
        let cG = (ndl / (ndl * (1.0 - ck) + ck)) * (ndv / (ndv * (1.0 - ck) + ck));
        let cF = 0.04 + 0.96 * pow(1.0 - max(dot(h, v), 0.0), 5.0);
        let cspec = ca2 / (3.14159 * cdd * cdd) * cG * cF / max(4.0 * ndl * ndv, 0.001);
        let cfv = 0.04 + (max(1.0 - cr, 0.04) - 0.04) * pow(1.0 - ndv, 5.0);
        let coat_env = model_rt_env(i.clip, i.world, n, gn, r, environment(r, cr) * F.misc.w, albedo, amb_d, cr);
        col = (col - emissive) * (1.0 - coat.x * cfv) + emissive
            + coat.x * (cspec * sun_lit * ndl * sh * ao_direct + coat_env * cfv * ao_s);
    }
    col += pearl * pow(1.0 - ndv, 2.0) * 0.6;
    if (cls == 12u) {
        // strands: the fibre model on the strand's direction (the tangent)
        let tdir = normalize(i.tan.xyz);
        let sun = F.sun_col.rgb * F.sun_dir.w * 3.0;
        let ramped_fb = i.uv1.y > 0.5 && i.uv1.y <= 500.0;
        let rough_fb = select(0.33, clamp(1.0 - i.uv0.x, 0.12, 0.85), ramped_fb);
        let fill_fb = select(0.5, clamp(i.uv0.y, 0.15, 0.9), ramped_fb);
        let depth_ao_fb = select(1.0, 0.65 + 0.35 * clamp(i.uv1.x, 0.0, 1.0), ramped_fb);
        let amb_h = sqrt(albedo) * 0.5 * (neutral(F.sky_top.rgb, 0.8) + neutral(F.sky_hor.rgb, 0.8) * 0.6) * 0.5 * F.misc.w * depth_ao_fb;
        col = hair_light(albedo, tdir, v, l, rough_fb, fill_fb) * sun * sh * ao_direct + amb_h * ao;
        // with the game's tables: its own light sum
        let dims = textureDimensions(t_hair_m);
        if (dims.x > 1u) {
            // the tube normal as the game builds it: a side vector S across the
            // strand as seen from the eye, and the normal rounded across the
            // ribbon by the position u (-1 .. 1, the tangent's w) between its edges
            let side = normalize(cross(tdir, v));
            // the position u across the tube, as the game's tiled G-buffer resolve takes it: interleaved gradient
            // noise at the pixel with a per-frame offset 5.58824 (frame & 63), whatever the pixel's place in the
            // drawn ribbon (high confidence, read from that program by the shader archive work); the game's
            // temporal anti-aliasing averages it over the tube, here the shot's accumulation frames do. (Its
            // pixel-shader G-buffer path takes the raster position across the ribbon instead; which pieces use
            // that path is not known.)
            let j_h = 5.58824 * f32(u32(F.frame.x) & 63u);
            let u_h = 2.0 * ign(floor(i.clip.xy) + vec2(j_h)) - 1.0;
            let tube = normalize(side * u_h + cross(side, tdir) * sqrt(max(1.0 - u_h * u_h, 0.0)));
            // large-scale light and dark side from the head: the root normal
            let root = normalize(i.nrm);
            // the parameter ramp's values at this point of the strand, when the
            // ribbon carries them (uv1.y = 1); else fixed stand-ins
            let ramped = i.uv1.y > 0.5;
            let g0h = select(0.33, clamp(i.uv0.x, 0.0, 1.0), ramped);
            let eh = select(0.5, clamp(i.uv0.y, 0.0, 1.0), ramped);
            // profile4 = 15 x (ramp profile x the strand's own profile, taken as 1); y = 0.5 + 0.0266667 profile4
            let yh = select(0.6067, 0.5 + 0.4 * clamp(i.uv1.x, 0.0, 1.0), ramped);
            let direct_h = hair_game(albedo, tdir, tube, root, v, l, g0h, yh, eh) * sun;
            // ambient: the game's diffuse probe light for hair is a plain cosine (Lambert) lobe with the strand
            // tangent in place of the normal (its final-gather pass; medium-high confidence). Here: the viewer's
            // diffuse ambient around the tangent, with the game's factor
            // diffuse ambient around the tangent; rays the game's screen march stops on take one bounce off
            // the hair (albedo x the open light) in place of the game's previous-frame radiance
            let g_h = hair_gi_open(i.clip, i.world, tdir);
            let sky_h = ambient(tdir) * (g_h + (1.0 - g_h) * albedo);
            // o = sqrt(profile4 / 15 x openness) (profile4: the ramp's profile value in 15 steps)
            let o_h = sqrt(select(1.0, round(15.0 * clamp(i.uv1.x, 0.0, 1.0)) / 15.0, ramped) * strand_openness(i.clip));
            // the reflection part of the game's hair ambient (read from its hair program, medium confidence):
            // its reflection buffer x Fenv x an energy term, Fenv = (0.3 + 1.4 o) x a roughness factor x the
            // environment table's Fresnel; the diffuse part keeps 1 - Fenv. Stand-ins here: the viewer's sky along
            // the reflection about the tube normal for the game's traced reflection buffer, and a reflectance
            // scale of 1.
            let m_h = max(0.001, (1.0 - g0h) * (1.0 - g0h));
            let nv_h = max(abs(dot(v, tube)), 0.0001);
            let rg_h = 1.0 - g0h;
            // the game reads its table at roughness 0.5 + 0.5 (1 - g0): the upper half of the axis
            let e_h = env_tab(nv_h, 0.5 + 0.5 * rg_h);
            let e_r = e_h.x;
            let e_g = max(e_h.y, 0.001);
            let fscale_h = select(1.0, clamp((floor(i.uv1.y) - 10.0) / 255.0, 0.0, 1.0), ramped && i.uv1.y <= 500.0);
            let f0_h = 0.046461 * max(0.5, fscale_h);
            let fenv = clamp((0.3 + 1.4 * o_h) * mix(0.55 + 0.65 * m_h, 1.4 + 0.16 * m_h, m_h) * (e_r * (1.0 - f0_h) + e_g * f0_h), 0.0, 1.0);
            let refl_h = environment(reflect(-v, tube), clamp(rg_h, 0.0, 1.0)) * F.misc.w;
            let spec_g = refl_h * fenv * (1.0 + (1.0 / e_g - 1.0) * f0_h);
            let amb_g = sky_h * albedo * hair_ambient(tdir, v, g0h, o_h) * (1.0 - fenv) + spec_g;
            // the game multiplies its light sum by the light's shadow (1 here without the sun shadow map)
            col = direct_h * sh * ao_direct + amb_g * ao;
            // a set with UseStandardBsdf (uv1.y = 1000 + FresnelScale / 255): the game writes
            // F0 = 0.046461 * (FresnelScale / 255) unclamped into GBuffer2 and lights the strand
            // by its standard PBR BSDF (lighting type 0), with the atlas colour as base colour,
            // the ramp's roughness, and the tube normal.
            if (i.uv1.y > 500.0) {
                let rs = clamp(g0h, 0.05, 1.0);
                let f0s = vec3(0.046461 * clamp(i.uv1.y - 1000.0, 0.0, 1.0));
                let nls = max(dot(tube, l), 0.0);
                let nvs = max(dot(tube, v), 0.001);
                let hs = normalize(v + l);
                let nhs = max(dot(tube, hs), 0.0);
                let a2s = rs * rs * rs * rs;
                let dds = nhs * nhs * (a2s - 1.0) + 1.0;
                let ks = (rs + 1.0) * (rs + 1.0) / 8.0;
                let gs = (nls / (nls * (1.0 - ks) + ks)) * (nvs / (nvs * (1.0 - ks) + ks));
                let frs = f0s + (1.0 - f0s) * pow(1.0 - max(dot(hs, v), 0.0), 5.0);
                let specs = a2s / (3.14159 * dds * dds) * gs * frs / max(4.0 * nls * nvs, 0.001);
                // stand-in for the shadow the rest of the hair casts: the side of the head turned from the light
                // (with the sun shadow map: its shadow instead)
                let shade = select(smoothstep(-0.35, 0.35, dot(root, l)), sh, F.light_vp[3][3] != 0.0);
                col = ((1.0 - frs) * albedo / 3.14159 + specs) * sun * nls * shade * ao_direct + sky_h * (albedo + f0s) * ao;
            }
        }
    }
    if (cls == 11u) {
        // baked map tiles (already hill-shaded): soft diffuse, no sky reflection
        if (hdr()) {
            // the tiles' painted water (the map's water and no-data colour)
            // is shaded as the game's water on sea cells (no height, or deeper
            // than the beaches: vertex alpha 0, blending over a shore cell); on cells with a
            // height the same paint marks wet sand and land, which stay ground.
            // Gate by height so steep coastal roof-to-sea slopes never paint
            // sea-level water high up on skyscraper silhouettes.
            let tbed = i.world.y + TILE_SINK;
            let painted = 1.0 - smoothstep(0.02, 0.07, length(base.rgb - TILE_SEA));
            let sea_h = 1.0 - smoothstep(0.5, 4.0, tbed);
            let wet = painted * (1.0 - i.col.a) * sea_h;
            col = vec3(0.0);
            if (wet < 0.999) {
                // the terrain is drawn sunk under the placed ground meshes and
                // shows where it rises through them; its shadow is looked up at
                // its own height (and a little towards the light), so the meshes
                // just under it don't blotch it at a low sun
                let lsh = normalize(F.sun_dir.xyz);
                var tsun = vec3(0.0);
                if (ndl > 0.0) {
                    let tsh = sun_shadow_n(i.world + vec3(0.0, TILE_SINK, 0.0) + lsh * 0.5, n, ndl, i.clip.xy);
                    tsun = sun_e_shadowed(i.world, tsh) * ndl;
                }
                // the baked tiles hold only a colour by height and their own hill
                // shading (mapbake's terrain layer), and filled cells a flat
                // green: the land is drawn as a ground made up from height, slope
                // and noise instead, lit by the scene (the tiles' paint still
                // marks the sea below)
                let g = filled_ground(i.world + vec3(0.0, TILE_SINK, 0.0), n);
                // the tiles' hill shading holds relief finer than the terrain
                // mesh (embankments, pads): its share of the tile's brightness
                // over the bake's colour for this height, at half strength
                // (cells filled from the height map have no tile: none)
                let rel = select(1.0, tile_relief(base.rgb, tbed), (M.flags.x & 1u) != 0u);
                col = g * rel * ((tsun + local_e(i.world, n)) / 3.14159 + amb_d);
            }
            if (wet > 0.0) {
                // the coastline: the cells' land-to-sea blend (vertex alpha
                // 1 on land, 0 on sea) surfs on its sea side
                let edge = smoothstep(0.0, 0.35, i.col.a) * (1.0 - smoothstep(0.35, 0.85, i.col.a));
                let wcol = water_shade(i.world, fp, SEA_LEVEL, select(NO_BED - 1.0, tbed, tbed < TILE_NO_HEIGHT), edge, i.clip.xy);
                col = select(mix(col, wcol, wet), wcol, wet >= 0.999);
            }
        } else {
            col = albedo * (0.55 * F.sun_col.rgb * F.sun_dir.w * (0.35 + 0.65 * ndl) + 0.7 * amb_d);
        }
    }

    if (hdr() && cls == 8u && F.mode.x == 0u) {
        // the map's water (the sea plane is opaque)
        col = water_shade(i.world, fp, select(i.world.y, SEA_LEVEL, i.world.y < SEA_PLANE_BELOW), NO_BED - 1.0, 0.0, i.clip.xy);
        alpha = select(0.92, 1.0, M.flags.z == 0u);
    }
    let mode = F.mode.x;
    if (mode == 1u) { col = albedo; }
    else if (mode == 2u) { return vec4(n * 0.5 + 0.5, 1.0); }
    else if (mode == 3u) { col = vec3(checker(i.uv0)) * vec3(fract(i.uv0.x), fract(i.uv0.y), 0.6) * 1.3; }
    else if (mode == 4u) {
        let s = F.mode.w;
        var t = vec4(0.5, 0.5, 0.5, 1.0);
        var bit = 1u;
        if (s == 0u) { t = textureSample(t_base, samp, i.uv0); bit = 1u; }
        else if (s == 1u) {
            t = textureSample(t_nrm, samp, i.uv0);
            // native BC5 normal maps leave B = 0; reconstruct Z for the slot inspector
            if (t.z < 0.01) {
                let xy = t.xy * 2.0 - 1.0;
                t.z = sqrt(max(1.0 - dot(xy, xy), 0.0)) * 0.5 + 0.5;
            }
            bit = 2u;
        }
        else if (s == 2u) { t = textureSample(t_pk, samp, i.uv0); bit = 4u; }
        else { t = textureSample(t_em, samp, i.uv0); bit = 8u; }
        if ((has & bit) == 0u) { t = vec4(vec3(checker(i.uv0 * 0.25)) * vec3(0.6, 0.2, 0.6), 1.0); }
        return vec4(t.rgb, 1.0);
    }
    else if (mode == 5u) {
        let shade = 0.35 + 0.65 * ndl + 0.25 * (n.y * 0.5 + 0.5);
        col = gap_tint(M.flags.w & 3u) * shade * 0.6;
    }
    else if (mode == 6u) { col = i.col.rgb; }
    else if (mode == 7u) {
        let w = vec3(0.8);
        var s = sun_lit;
        if (skip_std_lit && ndl > 0.0) {
            s = sun_e_n(i.world, n, ndl, i.clip.xy);
        }
        col = w / 3.14159 * s * ndl + w * amb_d;
    }
    // map tint (instance extra.z): 1 = selected, 2.. = gap heat
    if (i.extra.y > 0.5) { col = mix(col, vec3(1.0, 0.55, 0.1), 0.45); }
    if (i.extra.z > 0.5) { col = mix(col, gap_tint(u32(i.extra.z + 0.5) - 1u), 0.6); }
    // livery editor: the chosen sticker's zones and its border
    if (st_hl > 0.0) { col = mix(col, vec3(0.1, 0.55, 1.0), st_hl); }
    if (st_edge > 0.0) { col = mix(col, vec3(1.0, 0.85, 0.1), 0.9); }
    if (hdr() && (mode == 0u || mode == 7u)) {
        col = map_finish(col, i.world);
    } else if (!hdr()) {
        // distance fog
        let dist = length(F.cam_pos.xyz - i.world);
        let fog = 1.0 - exp(-dist * F.misc2.x);
        col = mix(col, neutral(sky(-v), 0.5) * 0.9, fog);
        if (mode != 1u && mode != 3u && mode != 6u) {
            let out_c = col * F.sky_hor.w;
            col = select(aces(out_c), safe_hdr(out_c), viewer_postfx());
        }
    }
    if (M.flags.z != 2u && cls != 5u && cls != 6u && cls != 8u) { alpha = 1.0; }
    return vec4(col, alpha);
}

@vertex
fn vs_mesh(v: VIn) -> VOut {
    return mesh_vertex(v);
}

// wireframe: same vertex path, flat colour, pulled towards the camera
// Shadow casters: depth only, alpha-tested cut-outs (leaves, fences).
@fragment
fn fs_shadow(i: VOut) {
    let a = M.base.a * select(1.0, textureSample(t_base, samp, i.uv0).a, (M.flags.x & 1u) != 0u);
    if (M.flags.z == 1u && a < 0.5) {
        discard;
    }
}

@vertex
fn vs_wire(v: VIn) -> VOut {
    var o = mesh_vertex(v);
    // reversed Z: larger depth is nearer; a relative nudge works at any distance
    o.clip.z = o.clip.z * 1.002;
    return o;
}

@fragment
fn fs_wire(i: VOut) -> @location(0) vec4<f32> {
    return vec4(0.02, 0.02, 0.05, 0.45);
}

// debug lines (skeleton, bboxes, overlays)
struct LIn {
    @location(0) pos: vec3<f32>,
    @location(1) col: vec4<f32>,
};
struct LOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) col: vec4<f32>,
};

@vertex
fn vs_line(v: LIn) -> LOut {
    var o: LOut;
    o.clip = F.view_proj * vec4(v.pos, 1.0);
    o.col = v.col;
    return o;
}

@fragment
fn fs_line(i: LOut) -> @location(0) vec4<f32> {
    return i.col;
}

// sky: full-screen triangle
struct SOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> SOut {
    let p = vec2(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: SOut;
    // reversed Z: 0.0 is the cleared far plane, so Equal depth-testing skips
    // every pixel and MSAA sample already covered by opaque geometry
    o.clip = vec4(p, 0.0, 1.0);
    o.ndc = p;
    return o;
}

@fragment
fn fs_sky(i: SOut) -> @location(0) vec4<f32> {
    // reversed Z: ndc z 1 is the near plane, 0 the far plane
    let a = F.inv_view_proj * vec4(i.ndc, 1.0, 1.0);
    let b = F.inv_view_proj * vec4(i.ndc, 0.0, 1.0);
    let d = normalize(b.xyz / b.w - a.xyz / a.w);
    if (hdr()) {
        // the sun disc can pass the HDR target's range
        let cl = clouds_along(F.cam_pos.xyz, d, 1e9, CLOUD_STEPS, i.clip.xy);
        return vec4(safe_hdr((sky(d) * cl.a + cl.rgb) * SCN.v[0].x), 1.0);
    }
    // Studio floor local-light bounce in Model Viewer (headlight beams, brake pools, flashing sirens).
    var floor_lit = vec3(0.0);
    if (d.y < -0.002 && LG[3] > 0u) {
        let t_fl = (F.cam_pos.w - F.cam_pos.y) / d.y;
        if (t_fl > 0.0 && t_fl < 60.0) {
            let p_fl = F.cam_pos.xyz + d * t_fl;
            floor_lit = local_e(p_fl, vec3(0.0, 1.0, 0.0)) * 0.26;
        }
    }
    if (viewer_sky()) {
        let sc = viewer_sky_scale();
        var c = viewer_sky_rad(d, 0.0) + floor_lit;
        if (d.y > -0.01) {
            let cl = clouds_along(vec3(0.0, 2.0, 0.0), d, 1e9, 24, i.clip.xy);
            let upper = (sky_radiance(d) + sky_discs(d)) * cl.a + cl.rgb;
            let k = smoothstep(-0.01, 0.015, d.y);
            c = mix(c, upper * (sc * 0.42), k);
        }
        let out_c = c * F.sky_hor.w;
        return vec4(select(aces(out_c), safe_hdr(out_c), viewer_postfx()), 1.0);
    }
    let out_c = (sky(d) + floor_lit) * F.sky_hor.w;
    return vec4(select(aces(out_c), safe_hdr(out_c), viewer_postfx()), 1.0);
}

// ground shadow: real cast sun shadow (RT or shadow map) plus a subtle
// soft contact-occlusion blob right under tires/feet (see `GroundShadow`)
struct GIn {
    @location(0) pos: vec3<f32>,
    @location(1) box: vec4<f32>,  // xy place in the quad (m from its centre), zw its half size
    @location(2) k: vec2<f32>,    // softness (m), darkness (>0: contact AO blob, <0: cast shadow catcher)
};
struct GOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) box: vec4<f32>,
    @location(1) k: vec2<f32>,
    @location(2) world: vec3<f32>,
};

@vertex
fn vs_ground(v: GIn) -> GOut {
    var o: GOut;
    o.clip = F.view_proj * vec4(v.pos, 1.0);
    o.box = v.box;
    o.k = v.k;
    o.world = v.pos;
    return o;
}

@fragment
fn fs_ground(i: GOut) -> @location(0) vec4<f32> {
    let wp_dx = dpdx(i.world);
    let wp_dy = dpdy(i.world);
    // signed distance to the rounded box, then a smooth step across its edge
    let r = min(i.box.z, i.box.w) * 0.6;
    let q = abs(i.box.xy) - (i.box.zw - vec2(r));
    let d = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
    let t = clamp(0.5 - d / (2.0 * max(i.k.x, 1.0e-4)), 0.0, 1.0);
    let mask = t * t * (3.0 - 2.0 * t);
    if (i.k.y < 0.0) {
        let vis = model_ground_shadow(i.world, wp_dx, wp_dy, i.clip.xy);
        let dark = -i.k.y;
        return vec4(0.0, 0.0, 0.0, dark * (1.0 - vis) * mask);
    }
    return vec4(0.0, 0.0, 0.0, i.k.y * mask);
}

// map cells: many placements merged per area (see cells.rs). Base colour
// only, from a 64 px texture array; each vertex carries its placement's
// centre and distance range, outside which the placement is dropped.
@group(1) @binding(0) var t_cell: texture_2d_array<f32>;
// per placement: centre (cell-local), near; far, fallback flag, fallback
// near; the centre far is measured to (the LOD parent's)
@group(1) @binding(1) var<storage, read> CE: array<vec4<f32>>;

struct CIn {
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) nrm: vec4<f32>,
    @location(3) base: vec4<f32>,
    @location(4) tint: vec4<f32>,
    @location(5) le: vec2<u32>,     // texture layer, placement
    @location(8) origin: vec4<f32>,
};

struct COut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) nrm: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) base: vec4<f32>,
    @location(4) tint: vec4<f32>,
    @location(5) @interpolate(flat) lf: vec2<u32>,     // texture layer, flags (alpha mode | class << 2)
};

@vertex
fn vs_cell(v: CIn) -> COut {
    return cell_vert(v, false);
}

// Coverage fallbacks: placements flagged in table slot 5 also draw nearer
// than their own range (no finer LOD replaces them); the pipeline's stencil
// test keeps them to pixels no real surface covers.
@vertex
fn vs_cell_fb(v: CIn) -> COut {
    return cell_vert(v, true);
}

fn cell_vert(v: CIn, fb: bool) -> COut {
    var o: COut;
    let w = v.pos + v.origin.xyz;
    let e0 = CE[v.le.y * 3u];
    let e1 = CE[v.le.y * 3u + 1u];
    let e2 = CE[v.le.y * 3u + 2u];
    let d = distance(e0.xyz + v.origin.xyz, F.cam_pos.xyz);
    let df = distance(e2.xyz + v.origin.xyz, F.cam_pos.xyz);
    let k = F.misc3.y;
    var cull = d < e0.w * k || df >= e1.x * k;
    if (fb) {
        cull = e1.y < 0.5 || d >= e0.w * k || df >= e1.x * k || d < e1.z * k;
    }
    if (cull) {
        // outside the placement's range: every vertex of it lands outside
        // the clip volume, so its triangles are culled
        o.clip = vec4(2.0, 2.0, 2.0, 1.0);
        return o;
    }
    o.clip = F.view_proj * vec4(w, 1.0);
    o.world = w;
    o.nrm = v.nrm.xyz;
    o.uv = v.uv;
    o.base = v.base;
    o.tint = v.tint;
    o.lf = vec2(v.le.x, u32(round(v.nrm.w * 127.0)));
    return o;
}

@fragment
fn fs_cell(i: COut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let fp = footprint(i.world);
    let uv_grad = max(length(dpdx(i.uv)), length(dpdy(i.uv)));
    let amode = i.lf.y & 3u;
    let cls = i.lf.y >> 2u;
    let base = i.base * textureSample(t_cell, samp, i.uv, i.lf.x);
    if (amode == 1u) {
        var cut = 0.5;
        if (hdr()) {
            let mip_est = clamp(log2(max(uv_grad * 256.0, 1.0)), 0.0, 4.0);
            cut = clamp(0.5 - 0.04 * mip_est, 0.34, 0.5);
        }
        if (base.a < cut) {
            discard;
        }
    }
    var n = safe_norm(i.nrm, vec3(0.0, 1.0, 0.0));
    if (!ff) { n = -n; }
    var albedo = base.rgb;
    if (F.misc3.x > 0.5) { albedo = albedo * i.tint.rgb; }
    var alpha = base.a;
    var rough = 0.75;
    var emissive = vec3(0.0);
    if (cls == 5u || cls == 6u) {
        rough = 0.05;
        alpha = min(alpha, 0.45);
        if (F.misc3.z > 0.5) {
            // architectural low-E reflective building glass (matches fs_mesh)
            albedo = albedo * 0.22 + vec3(0.045, 0.055, 0.07);
            alpha = 0.9;
        }
    } else if (cls == 8u) {
        albedo = vec3(0.04, 0.12, 0.16); rough = 0.05; alpha = 0.7;
    } else if (cls == 7u) {
        emissive = albedo * F.misc.y;
        let sat = 1.0 - min(albedo.r, min(albedo.g, albedo.b)) / max(max(albedo.r, max(albedo.g, albedo.b)), 1.0e-4);
        let peak = max(emissive.r, max(emissive.g, emissive.b)) * F.sky_hor.w;
        let cap = mix(1.0e4, 1.2, smoothstep(0.05, 0.3, sat));
        if (peak > cap) { emissive = emissive * (cap / peak); }
    }
    albedo = albedo * (1.0 - 0.45 * F.misc.x);
    let v = safe_norm(F.cam_pos.xyz - i.world, vec3(0.0, 1.0, 0.0));
    let l = safe_norm(F.sun_dir.xyz, vec3(0.0, 1.0, 0.0));
    let h = safe_norm(v + l, n);
    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 0.001);
    let ndh = max(dot(n, h), 0.0);
    // Geometric specular AA on mid/far cell geometry (prevents sub-pixel sun glints
    // on distant glass buildings from exploding into blooming white squares).
    let n_dx = dpdx(n);
    let n_dy = dpdy(n);
    var rough_spec = rough;
    if (hdr()) {
        let spec_var = min(0.5 * (dot(n_dx, n_dx) + dot(n_dy, n_dy)), 0.18);
        rough_spec = sqrt(clamp(rough * rough + spec_var, 0.0025, 1.0));
    }
    let a2 = rough_spec * rough_spec * rough_spec * rough_spec;
    let dd = ndh * ndh * (a2 - 1.0) + 1.0;
    let D = a2 / (3.14159 * dd * dd);
    let kk = (rough_spec + 1.0) * (rough_spec + 1.0) / 8.0;
    let G = (ndl / (ndl * (1.0 - kk) + kk)) * (ndv / (ndv * (1.0 - kk) + kk));
    var f0 = vec3(0.04);
    if (hdr() && F.misc3.z > 0.5 && (cls == 5u || cls == 6u)) {
        f0 = vec3(0.10);
    }
    let Fr = f0 + (1.0 - f0) * pow(1.0 - max(dot(h, v), 0.0), 5.0);
    var spec = D * G * Fr / max(4.0 * ndl * ndv, 0.001);
    if (hdr()) { spec = min(spec, vec3(24.0)); }
    let kd = 1.0 - Fr;
    var col = vec3(0.0);
    if (hdr() && cls == 8u && F.mode.x == 0u) {
        col = water_shade(i.world, fp, select(i.world.y, SEA_LEVEL, i.world.y < SEA_PLANE_BELOW), NO_BED - 1.0, 0.0, i.clip.xy);
        alpha = select(0.92, 1.0, amode != 2u);
    } else {
        let is_foliage = hdr() && cls == 3u && albedo.g > albedo.r * 0.98 && albedo.g > albedo.b * 1.12;
        let back_ndl = select(0.0, max(dot(-n, l), 0.0), is_foliage);
        var csun = vec3(0.0);
        if (ndl > 0.0 || back_ndl > 0.0) {
            csun = sun_e_n(i.world, n, max(ndl, back_ndl * 0.5), i.clip.xy);
        }
        var direct = (kd * albedo / 3.14159 + spec) * csun * ndl + kd * albedo / 3.14159 * local_e(i.world, n);
        if (back_ndl > 0.0) {
            direct = direct + (kd * albedo / 3.14159) * csun * (back_ndl * 0.28);
        }
        let amb_d = ambient(n);
        let et = env_tab(ndv, rough);
        let fr_v = (et.x * (1.0 - f0) + et.y * f0) * (1.0 + (1.0 / max(et.y, 0.001) - 1.0) * f0);
        var r_cell = reflect(-v, n);
        if (hdr() && F.misc3.z > 0.5 && (cls == 5u || cls == 6u)) {
            r_cell = normalize(vec3(r_cell.x, max(r_cell.y, 0.05 + 0.16 * abs(r_cell.y)), r_cell.z));
        }
        let env = environment(r_cell, rough) * F.misc.w;
        col = direct + kd * albedo * amb_d + env * fr_v + emissive;
    }
    let mode = F.mode.x;
    if (mode == 1u) { col = albedo; }
    else if (mode == 2u) { return vec4(n * 0.5 + 0.5, 1.0); }
    if (hdr() && mode == 0u) {
        col = map_finish(col, i.world);
    } else if (!hdr()) {
        let dist = length(F.cam_pos.xyz - i.world);
        let fog = 1.0 - exp(-dist * F.misc2.x);
        col = mix(col, neutral(sky(-v), 0.5) * 0.9, fog);
        if (mode != 1u) {
            let out_c = col * F.sky_hor.w;
            col = select(aces(out_c), safe_hdr(out_c), viewer_postfx());
        }
    }
    if (amode != 2u && cls != 5u && cls != 6u && cls != 8u) { alpha = 1.0; }
    return vec4(col, alpha);
}

@fragment
fn fs_shadow_cell(i: COut) {
    let a = i.base.a * textureSample(t_cell, samp, i.uv, i.lf.x).a;
    if ((i.lf.y & 3u) == 1u && a < 0.5) {
        discard;
    }
}

// Coronas of the map's placed lights (lights.rs `Glow`): a camera-facing
// sprite per light, added to the HDR target. The light's irradiance at the
// eye (intensity / d^2) is spread over a Gaussian of at least a pixel, so a
// far light shrinks to a dim point instead of flickering.
struct GlowIn {
    @location(0) pos: vec4<f32>,
    @location(1) col: vec4<f32>,
};
struct GlowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) rad: vec3<f32>,
    @location(2) world: vec3<f32>,
};

// brightest a corona's core gets (in exposed units; 1 is about white)
const GLOW_PEAK: f32 = 0.9;
// world radius of a corona's core (m)
const GLOW_R: f32 = 0.08;

@vertex
fn vs_glow(g: GlowIn, @builtin(vertex_index) vi: u32) -> GlowOut {
    var o: GlowOut;
    let corner = vec2(f32(vi & 1u), f32((vi >> 1u) & 1u)) * 2.0 - 1.0;
    let c = F.view_proj * vec4(g.pos.xyz, 1.0);
    let d = max(length(g.pos.xyz - F.cam_pos.xyz), 0.5);
    // angle of one pixel (rad), from the inverse view-projection
    let h = max(F.frame.z, 1.0);
    let a = F.inv_view_proj * vec4(0.0, 0.0, 1.0, 1.0);
    let b = F.inv_view_proj * vec4(0.0, 2.0 / h, 1.0, 1.0);
    let pix = length(normalize(b.xyz / b.w - F.cam_pos.xyz) - normalize(a.xyz / a.w - F.cam_pos.xyz));
    // sigma of the Gaussian in pixels; the sprite reaches 3 sigma
    // at least a pixel wide: a narrower core would clip to white in the
    // tone map and lose the lamp's colour
    let sig_px = max(GLOW_R / d / max(pix, 1e-6), 1.0);
    let half_px = 3.0 * sig_px;
    let w = max(F.frame.y, 1.0);
    o.clip = c + vec4(corner.x * half_px * 2.0 / w, corner.y * half_px * 2.0 / h, 0.0, 0.0) * c.w;
    o.uv = corner * 3.0;
    // radiance at the centre: the irradiance at the eye over the Gaussian's solid angle
    // floodlights capped, so one does not outshine a district
    let e_eye = g.col.rgb * (LIGHT_K * GLOW_K) * min(g.pos.w, 2500.0) / (d * d);
    let sig_rad = sig_px * pix;
    o.rad = e_eye / (2.0 * PI * sig_rad * sig_rad);
    o.world = g.pos.xyz;
    if (c.w <= 0.0) { o.clip = vec4(0.0, 0.0, -1.0, 1.0); }
    return o;
}

@fragment
fn fs_glow(i: GlowOut) -> @location(0) vec4<f32> {
    let r2 = dot(i.uv, i.uv);
    if (r2 > 9.0) { discard; }
    let l = i.rad * exp(-0.5 * r2);
    // each corona tone-mapped on its own (hue kept, brightest channel
    // eased towards GLOW_PEAK times the exposure's white), so its core
    // keeps the lamp's colour instead of clipping to white
    let c = select(l * F.sky_hor.w, map_finish_added(l, i.world), hdr());
    let m = max(max(c.r, c.g), max(c.b, 1e-6));
    let peak = select(GLOW_PEAK, 2.4, viewer_postfx());
    let k = peak * (1.0 - exp(-m / peak)) / m;
    return vec4(c * k, 0.0);
}

// Strand mask for the hair blur (hairblur.rs): the strands drawn again over the main pass's depth with an equal
// test, so a sample counts where a strand is the surface the main pass kept (the pixels the game marks with its
// strand stencil class). r: 1, g: the depth there (both averaged by the multisample resolve).
@fragment
fn fs_hair_mask(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4(1.0, p.z, 0.0, 1.0);
}
