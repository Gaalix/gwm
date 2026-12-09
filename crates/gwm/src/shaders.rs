//! Per-output GLES post-process shader pipeline (`Milestone 4B.2`) and pure Direct Scanout /
//! VRR / async-tearing eligibility decisions (`Milestone 4B.1`).
//!
//! Shaders are compiled once per `GlesRenderer` context and execute against a cached per-output
//! offscreen [`GlesTexture`] (reused across frames with zero per-frame GPU texture allocations):
//! - **`DP-1` (`MonitorRole::Primary`, LG WOLED):** Unified linear-light OLED pass combining
//!   accurate Display-P3 -> sRGB gamut clamping and smooth OLED idle dimming.
//! - **`HDMI-A-1` (`MonitorRole::Secondary`, AOC IPS):** Lightweight 5-tap Contrast-Adaptive
//!   Sharpening (CAS) pass tuned for 82 PPI text & Mission Control UI legibility.
//!
//! If any shader fails to compile on a driver, the pipeline logs a structured `tracing::warn!`
//! and degrades cleanly to direct passthrough without panicking.

use gwm_core::{
    ColorPrimaries, MonitorRole, OutputId, ShaderState, SurfaceImageDescription, TransferFunction,
};
use slotmap::SecondaryMap;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{
    Buffer as WaylandBuffer, CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions,
};
use smithay::backend::renderer::{Bind, Color32F, Offscreen, Texture};
use smithay::utils::{
    Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use tracing::{debug, info, warn};

use crate::decorations::{compute_frame_y_params, rounded_corner_non_opaque_rects};

/// Minimum allowed OLED idle dimming brightness multiplier (never blacks out completely).
pub(crate) const MIN_OLED_DIM_FACTOR: f32 = 0.2;
/// Maximum allowed OLED idle dimming brightness multiplier (full brightness).
pub(crate) const MAX_OLED_DIM_FACTOR: f32 = 1.0;
/// History depth kept by each output's offscreen [`DamageBag`] so interleaved `wlr-screencopy`
/// reads and triple-buffered `DrmCompositor` swapchains never lose incremental damage history.
const OFFSCREEN_DAMAGE_HISTORY_LEN: usize = 8;

/// Priority-ordered offscreen FBO texture formats for per-output GLES post-processing shaders.
///
/// Prefers FP16 (`GL_RGBA16F` -> `Abgr16161616f`) for sub-10-bit dark-gradient precision during
/// `srgb_clamp` + OLED dimming, falling back gracefully to 10-bit (`GL_RGB10_A2` -> `Abgr2101010`)
/// and finally 8-bit (`GL_RGBA8` -> `Abgr8888`) if the GLES driver rejects FBO allocation/binding.
pub(crate) const OFFSCREEN_SHADER_FORMATS: [Fourcc; 3] =
    [Fourcc::Abgr16161616f, Fourcc::Abgr2101010, Fourcc::Abgr8888];

/// Unified GLES 2.0/3.0 fragment shader for `DP-1` (WOLED):
/// 1. Exact IEC 61966-2-1 sRGB -> linear light decode (safe on pure `#000000` black).
/// 2. Optional wide-gamut Display-P3 -> sRGB gamut clamp matrix in linear light (D65-preserving).
/// 3. Smooth linear-light OLED idle dimming multiplier (`u_dim_factor`).
/// 4. Exact linear -> sRGB encode.
const OLED_POST_FRAG_SHADER: &str = r"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform float u_srgb_clamp;
uniform float u_dim_factor;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow((max(clamped, vec3(0.04045)) + 0.055) / 1.055, vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

vec3 linear_to_srgb(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped * 12.92;
    vec3 hi = 1.055 * pow(max(clamped, vec3(0.0031308)), vec3(1.0 / 2.4)) - 0.055;
    return mix(lo, hi, step(vec3(0.0031308), clamped));
}

vec3 clamp_srgb_to_display_p3(vec3 lin) {
    // CIE XYZ-derived linear sRGB -> Display-P3 matrix (row sums == 1.0000, preserves D65 white).
    return vec3(
        0.822462 * lin.r + 0.177538 * lin.g,
        0.033194 * lin.r + 0.966806 * lin.g,
        0.017083 * lin.r + 0.072397 * lin.g + 0.910520 * lin.b
    );
}

void main() {
    vec4 sample_color = texture2D(tex, v_coords);
    vec3 lin = srgb_to_linear(sample_color.rgb);

    if (u_srgb_clamp > 0.5) {
        lin = clamp_srgb_to_display_p3(lin);
    }

    lin *= clamp(u_dim_factor, 0.2, 1.0);

    vec3 out_rgb = linear_to_srgb(lin);

#if defined(NO_ALPHA)
    vec4 color = vec4(out_rgb, 1.0) * alpha;
#else
    vec4 color = vec4(out_rgb, sample_color.a) * alpha;
#endif

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
";

/// Lightweight 5-tap Contrast-Adaptive Sharpening (CAS) GLES 2.0/3.0 fragment shader for
/// `HDMI-A-1` (82 PPI IPS Mission Control display).
const IPS_CAS_FRAG_SHADER: &str = r"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform vec2 u_texel_size;
uniform float u_strength;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 center = texture2D(tex, v_coords);
    vec3 e = center.rgb;
    vec3 b = texture2D(tex, clamp(v_coords + vec2(0.0, -u_texel_size.y), 0.0, 1.0)).rgb;
    vec3 h = texture2D(tex, clamp(v_coords + vec2(0.0,  u_texel_size.y), 0.0, 1.0)).rgb;
    vec3 d = texture2D(tex, clamp(v_coords + vec2(-u_texel_size.x, 0.0), 0.0, 1.0)).rgb;
    vec3 f = texture2D(tex, clamp(v_coords + vec2( u_texel_size.x, 0.0), 0.0, 1.0)).rgb;

    vec3 mn = min(e, min(min(b, h), min(d, f)));
    vec3 mx = max(e, max(max(b, h), max(d, f)));
    vec3 amp = clamp(min(mn, 1.0 - mx) / max(mx, vec3(0.0001)), 0.0, 1.0);
    amp = sqrt(amp);

    float peak = -mix(0.0, 0.20, clamp(u_strength, 0.0, 1.0));
    vec3 w = amp * peak;
    vec3 out_rgb = clamp((e + (b + d + f + h) * w) / (1.0 + 4.0 * w), 0.0, 1.0);

#if defined(NO_ALPHA)
    vec4 color = vec4(out_rgb, 1.0) * alpha;
#else
    vec4 color = vec4(out_rgb, center.a) * alpha;
#endif

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
";

/// Per-surface GLES 2.0/3.0 color-management fragment shader supporting:
/// - **Windowed HDR -> SDR desktop tone-mapping** (`u_dst_mode == 0.0`): decodes `ST2084 PQ`,
///   `HLG`, or `ExtLinear` (Windows-scRGB), converts BT.2020/Display-P3 -> linear BT.709, applies
///   a luminance-preserving Reinhard/shoulder tone-map anchored to `u_sdr_white_nits`, and encodes
///   to sRGB (with optional anti-aliased rounded-corner clipping).
/// - **HDR10 PQ compositing** (`u_dst_mode == 1.0`): converts SDR overlays/UI (`sRGB`), FP16
///   `Windows-scRGB` (`ExtLinear`), `HLG`, or non-BT.2020 `ST2084 PQ` surfaces into native
///   `BT.2020 ST2084 PQ` with accurate straight-alpha EOTF/OETF unpremultiply & re-premultiply.
const SURFACE_COLOR_TRANSFORM_FRAG_SHADER: &str = r"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
// 0.0 = sRGB/Gamma22 SDR, 1.0 = ExtLinear scRGB (1.0 = 80 nits), 2.0 = ST2084 PQ, 3.0 = HLG
uniform float u_src_tf;
// 0.0 = sRGB/BT.709, 1.0 = BT.2020, 2.0 = Display-P3/DCI-P3
uniform float u_src_primaries;
// 0.0 = SDR sRGB output (tone-map HDR -> SDR), 1.0 = HDR10 BT.2020 ST2084 PQ output
uniform float u_dst_mode;
// SDR reference white in cd/m^2 (e.g. 203.0)
uniform float u_sdr_white_nits;
// Estimated content peak / sdr_white_nits ratio for HDR -> SDR shoulder rolloff
uniform float u_peak_ratio;
// Optional rounded-corner clip rect (active when u_radii.x > 0.0 || u_radii.y > 0.0)
uniform vec4 u_clip_rect;
uniform vec2 u_radii;
uniform vec2 u_frame_y;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

const float PQ_M1 = 0.1593017578125;
const float PQ_M2 = 78.84375;
const float PQ_C1 = 0.8359375;
const float PQ_C2 = 18.8515625;
const float PQ_C3 = 18.6875;

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow((max(clamped, vec3(0.04045)) + 0.055) / 1.055, vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

vec3 linear_to_srgb(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped * 12.92;
    vec3 hi = 1.055 * pow(max(clamped, vec3(0.0031308)), vec3(1.0 / 2.4)) - 0.055;
    return mix(lo, hi, step(vec3(0.0031308), clamped));
}

vec3 pq_to_nits(vec3 pq) {
    vec3 v = clamp(pq, 0.0, 1.0);
    vec3 np = pow(v, vec3(1.0 / PQ_M2));
    vec3 num = max(np - PQ_C1, vec3(0.0));
    vec3 den = max(PQ_C2 - PQ_C3 * np, vec3(0.000001));
    return pow(num / den, vec3(1.0 / PQ_M1)) * 10000.0;
}

vec3 nits_to_pq(vec3 nits) {
    vec3 l = clamp(nits / 10000.0, 0.0, 1.0);
    vec3 lm = pow(l, vec3(PQ_M1));
    return pow((PQ_C1 + PQ_C2 * lm) / (1.0 + PQ_C3 * lm), vec3(PQ_M2));
}

vec3 hlg_to_nits(vec3 hlg) {
    vec3 e = clamp(hlg, 0.0, 1.0);
    vec3 lo = (e * e) / 3.0;
    vec3 hi = (exp((e - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    vec3 scene = mix(lo, hi, step(vec3(0.5), e));
    float ys = max(0.2627 * scene.r + 0.6780 * scene.g + 0.0593 * scene.b, 0.000001);
    return scene * pow(ys, 0.2) * 1000.0;
}

vec3 bt709_to_bt2020(vec3 c) {
    return vec3(
        0.627404 * c.r + 0.329283 * c.g + 0.043313 * c.b,
        0.069097 * c.r + 0.919540 * c.g + 0.011362 * c.b,
        0.016391 * c.r + 0.088013 * c.g + 0.895595 * c.b
    );
}

vec3 p3_to_bt2020(vec3 c) {
    return vec3(
        0.753833 * c.r + 0.198597 * c.g + 0.047570 * c.b,
        0.045744 * c.r + 0.941777 * c.g + 0.012479 * c.b,
       -0.001210 * c.r + 0.017602 * c.g + 0.983609 * c.b
    );
}

vec3 bt2020_to_bt709(vec3 c) {
    return vec3(
        1.660491 * c.r - 0.587641 * c.g - 0.072850 * c.b,
       -0.124550 * c.r + 1.132900 * c.g - 0.008349 * c.b,
       -0.018151 * c.r - 0.100579 * c.g + 1.118730 * c.b
    );
}

vec3 p3_to_bt709(vec3 c) {
    return vec3(
        1.224940 * c.r - 0.224940 * c.g,
       -0.042057 * c.r + 1.042057 * c.g,
       -0.019638 * c.r - 0.078636 * c.g + 1.098274 * c.b
    );
}

float rounded_box_sdf(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec4 sample_color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    float src_a = 1.0;
    vec3 src_rgb = sample_color.rgb;
#else
    float src_a = clamp(sample_color.a, 0.0, 1.0);
    vec3 src_rgb = (src_a > 0.0001) ? (sample_color.rgb / src_a) : vec3(0.0);
#endif

    // 1. Decode input electrical values into linear nits (cd/m^2) in source primaries.
    vec3 lin_nits;
    if (u_src_tf < 0.5) {
        lin_nits = srgb_to_linear(src_rgb) * u_sdr_white_nits;
    } else if (u_src_tf < 1.5) {
        lin_nits = src_rgb * 80.0;
    } else if (u_src_tf < 2.5) {
        lin_nits = pq_to_nits(src_rgb);
    } else {
        lin_nits = hlg_to_nits(src_rgb);
    }

    // 2. Gamut convert and encode for destination pipeline (HDR10 PQ vs SDR sRGB).
    vec3 out_rgb;
    if (u_dst_mode > 0.5) {
        vec3 bt2020_nits;
        if (u_src_primaries < 0.5) {
            bt2020_nits = bt709_to_bt2020(lin_nits);
        } else if (u_src_primaries > 1.5) {
            bt2020_nits = p3_to_bt2020(lin_nits);
        } else {
            bt2020_nits = lin_nits;
        }
        out_rgb = nits_to_pq(max(bt2020_nits, vec3(0.0)));
    } else {
        vec3 bt709_nits;
        if (u_src_primaries > 1.5) {
            bt709_nits = p3_to_bt709(lin_nits);
        } else if (u_src_primaries > 0.5) {
            bt709_nits = bt2020_to_bt709(lin_nits);
        } else {
            bt709_nits = lin_nits;
        }
        vec3 rel = max(bt709_nits, vec3(0.0)) / max(u_sdr_white_nits, 80.0);
        if (u_peak_ratio <= 1.05) {
            // SDR-in-PQ container (e.g. Chromium fullscreen SDR primary plane with
            // max_cll <= reference_white_nits): zero highlight rolloff, exact gamma 2.2
            // round-trip back to desktop SDR.
            out_rgb = pow(clamp(rel, 0.0, 1.0), vec3(1.0 / 2.2));
        } else {
            float lum = max(dot(rel, vec3(0.2126, 0.7152, 0.0722)), 0.0);
            // Preserve 0..0.80 SDR luminance 1:1 (zero darkening on white UI/midtones) and roll off
            // HDR highlights smoothly above the 0.80 knee so `u_peak_ratio` maps cleanly to 1.0
            // with C1 slope continuity at the knee.
            const float knee = 0.80;
            const float headroom = 1.0 - knee;
            float mapped_lum = lum;
            if (lum > knee) {
                float excess = lum - knee;
                float max_excess = max(max(u_peak_ratio, 1.5) - knee, headroom + 0.05);
                float k = (1.0 / headroom) - (1.0 / max_excess);
                mapped_lum = knee + (excess / (1.0 + excess * k));
            }
            vec3 sdr_lin = (lum > 0.0001) ? (rel * (mapped_lum / lum)) : vec3(0.0);
            out_rgb = linear_to_srgb(clamp(sdr_lin, 0.0, 1.0));
        }
    }

    float clip_alpha = 1.0;
    if (u_radii.x > 0.0 || u_radii.y > 0.0) {
        float phys_y = mix(gl_FragCoord.y, u_frame_y.x - gl_FragCoord.y, u_frame_y.y);
        vec2 phys_pos = vec2(gl_FragCoord.x, phys_y);
        vec2 half_size = u_clip_rect.zw * 0.5;
        vec2 local = phys_pos - (u_clip_rect.xy + half_size);
        float raw_r = local.y < 0.0 ? u_radii.x : u_radii.y;
        float r = clamp(raw_r, 0.0, min(half_size.x, half_size.y));
        float d = rounded_box_sdf(local, half_size, r);
        clip_alpha = 1.0 - smoothstep(-0.5, 0.5, d);
    }

    float out_a = src_a * clip_alpha * alpha;
    vec4 color = vec4(out_rgb * out_a, out_a);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
";

/// Pure inputs deciding whether `DP-1` may engage zero-copy primary-plane Direct Scanout.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct DirectScanoutEligibility {
    /// Physical role of the output (`Primary` = `DP-1`, `Secondary` = `HDMI-A-1`).
    pub(crate) role: MonitorRole,
    /// `true` when the output hosts a single visible fullscreen or zero-SSD solo maximized window.
    pub(crate) has_single_eligible_window: bool,
    /// `true` when any `Layer::Overlay` or `Layer::Top` surface is mapped on this output.
    pub(crate) has_blocking_layers: bool,
    /// `true` when a `wlr-screencopy` capture is queued for this output.
    pub(crate) has_pending_screencopy: bool,
    /// `true` when OLED idle dimming is actively attenuating brightness (`dim < 1.0`).
    pub(crate) oled_dim_active: bool,
}

/// Returns `true` when `DP-1` is eligible for zero-copy primary-plane Direct Scanout.
///
/// Note: `srgb_clamp` is intentionally excluded here so fullscreen games and solo zero-chrome
/// canvases ALWAYS bypass the sRGB post-process pass and get true zero-copy Direct Scanout; only
/// active OLED idle dimming forces composition.
#[must_use]
pub(crate) const fn is_direct_scanout_eligible(input: DirectScanoutEligibility) -> bool {
    matches!(input.role, MonitorRole::Primary)
        && input.has_single_eligible_window
        && !input.has_blocking_layers
        && !input.has_pending_screencopy
        && !input.oled_dim_active
}

/// Pure conditional fullscreen-only VRR policy for `DP-1`.
///
/// Keeps `VRR_ENABLED = 0` (locked static 240 Hz) on the desktop and for maximized/floating/snapped
/// windows to prevent WOLED dark-scene gamma flicker; engages VRR strictly when a
/// `WindowMode::Fullscreen { vrr_eligible: true }` window occupies a VRR-capable `DP-1`.
#[must_use]
pub(crate) const fn should_enable_vrr(
    role: MonitorRole,
    vrr_capable: bool,
    has_vrr_eligible_fullscreen: bool,
) -> bool {
    matches!(role, MonitorRole::Primary) && vrr_capable && has_vrr_eligible_fullscreen
}

/// Pure async tearing eligibility predicate (`wp-tearing-control-v1`).
///
/// Async page flips are mutually exclusive with VRR and strictly limited to fullscreen `DP-1`
/// surfaces that explicitly request `PresentationHint::Async`.
#[must_use]
pub(crate) const fn should_request_async_tearing(
    role: MonitorRole,
    is_fullscreen: bool,
    vrr_active: bool,
    surface_wants_tearing: bool,
) -> bool {
    matches!(role, MonitorRole::Primary) && is_fullscreen && !vrr_active && surface_wants_tearing
}

/// Clamps an OLED idle dimming multiplier into `[0.2, 1.0]` (non-finite -> `1.0`).
#[must_use]
pub(crate) fn clamp_dim_factor(dim: f32) -> f32 {
    if dim.is_finite() {
        dim.clamp(MIN_OLED_DIM_FACTOR, MAX_OLED_DIM_FACTOR)
    } else {
        MAX_OLED_DIM_FACTOR
    }
}

/// Clamps CAS sharpening strength into `[0.0, 1.0]` (non-finite -> `0.0`).
#[must_use]
pub(crate) fn clamp_sharpen_strength(strength: f32) -> f32 {
    if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Returns `true` when `DP-1`'s OLED post-process shader needs to execute on this frame.
#[must_use]
pub(crate) fn should_run_oled_shader(
    srgb_clamp: bool,
    dim_multiplier: f32,
    direct_scanout_bypass: bool,
) -> bool {
    let effective_srgb = srgb_clamp && !direct_scanout_bypass;
    let effective_dim = clamp_dim_factor(dim_multiplier) < 0.999;
    effective_srgb || effective_dim
}

/// Returns `true` when `HDMI-A-1`'s CAS sharpening shader needs to execute on this frame.
#[must_use]
pub(crate) fn should_run_ips_shader(ips_sharpen: bool, ips_sharpen_strength: f32) -> bool {
    ips_sharpen && clamp_sharpen_strength(ips_sharpen_strength) > 0.001
}

/// Resolved per-output shader parameters for one frame.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum OutputShaderPass {
    /// No post-processing needed on this output; render elements directly.
    None,
    /// Unified `DP-1` WOLED pass (sRGB clamp + OLED idle dim).
    Oled {
        srgb_clamp: bool,
        dim_multiplier: f32,
    },
    /// `HDMI-A-1` 5-tap Contrast-Adaptive Sharpening pass.
    IpsCas { strength: f32 },
}

/// Resolves which [`OutputShaderPass`] (if any) applies to an output with `role` on this frame.
#[must_use]
pub(crate) fn resolve_output_shader_pass(
    role: MonitorRole,
    shaders: &ShaderState,
    dim_multiplier: f32,
    direct_scanout_bypass: bool,
) -> OutputShaderPass {
    match role {
        MonitorRole::Primary => {
            let dim = clamp_dim_factor(dim_multiplier);
            if should_run_oled_shader(shaders.srgb_clamp, dim, direct_scanout_bypass) {
                OutputShaderPass::Oled {
                    srgb_clamp: shaders.srgb_clamp && !direct_scanout_bypass,
                    dim_multiplier: dim,
                }
            } else {
                OutputShaderPass::None
            }
        }
        MonitorRole::Secondary => {
            let strength = clamp_sharpen_strength(shaders.ips_sharpen_strength);
            if should_run_ips_shader(shaders.ips_sharpen, strength) {
                OutputShaderPass::IpsCas { strength }
            } else {
                OutputShaderPass::None
            }
        }
    }
}

/// Returns `true` when the offscreen post-process quad must report full-output damage instead of
/// incremental sub-rects (initial frame, recovery after `invalidate_output` / Direct Scanout
/// bypass, or a shader uniform / pass transition).
#[must_use]
pub(crate) fn should_force_full_post_damage(
    initialized: bool,
    last_pass: OutputShaderPass,
    next_pass: OutputShaderPass,
) -> bool {
    !initialized || last_pass != next_pass
}

/// Expands output-local physical damage rectangles by `1px` for 5-tap CAS sharpening (and `0px`
/// for per-pixel OLED transforms), clamping strictly inside `[0..bounds.w, 0..bounds.h]`.
#[must_use]
pub(crate) fn expand_damage_for_pass(
    damage: &[Rectangle<i32, Physical>],
    bounds: Size<i32, Physical>,
    pass: OutputShaderPass,
) -> Vec<Rectangle<i32, Physical>> {
    let pad = match pass {
        OutputShaderPass::IpsCas { .. } => 1,
        OutputShaderPass::None | OutputShaderPass::Oled { .. } => 0,
    };
    let clip = Rectangle::from_size(bounds);
    damage
        .iter()
        .filter_map(|rect| {
            let expanded = if pad > 0 {
                Rectangle::new(
                    (
                        rect.loc.x.saturating_sub(pad),
                        rect.loc.y.saturating_sub(pad),
                    )
                        .into(),
                    (
                        rect.size.w.saturating_add(pad * 2),
                        rect.size.h.saturating_add(pad * 2),
                    )
                        .into(),
                )
            } else {
                *rect
            };
            expanded.intersection(clip)
        })
        .collect()
}

/// Single full-output post-processed textured quad with a stable [`Id`] and incremental
/// [`DamageSnapshot`] so `OutputDamageTracker` / `DrmCompositor` only shades damaged pixels
/// and returns `is_empty = true` when the output is idle.
pub(crate) struct PostProcessElement {
    texture: GlesTexture,
    program: GlesTexProgram,
    id: Id,
    damage: DamageSnapshot<i32, Physical>,
    area_logical: Rectangle<i32, Logical>,
    uniforms: Vec<Uniform<'static>>,
}

impl Element for PostProcessElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area_logical.to_physical_precise_round(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.damage.damage_since(commit).unwrap_or_else(|| {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        })
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Element-local opaque bounds (relative to `geometry(scale).loc`).
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
    }

    fn alpha(&self) -> f32 {
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for PostProcessElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            Some(&self.program),
            &self.uniforms,
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Persistent offscreen texture and incremental damage tracker cached per output.
struct CachedOutputTarget {
    id: Id,
    texture: GlesTexture,
    size: Size<i32, BufferCoord>,
    scale: Scale<f64>,
    damage_tracker: OutputDamageTracker,
    damage_bag: DamageBag<i32, Physical>,
    last_pass: OutputShaderPass,
    initialized: bool,
}

/// Compiled per-output GLES post-process shaders and cached offscreen targets.
///
/// Compiled once per [`GlesRenderer`] context; zero per-frame GPU texture allocations after
/// initial output sizing.
#[derive(Default)]
pub(crate) struct OutputShaderPipeline {
    oled_program: Option<GlesTexProgram>,
    oled_compile_failed: bool,
    ips_cas_program: Option<GlesTexProgram>,
    ips_cas_compile_failed: bool,
    color_transform_program: Option<GlesTexProgram>,
    color_transform_compile_failed: bool,
    targets: SecondaryMap<OutputId, CachedOutputTarget>,
}

impl OutputShaderPipeline {
    /// Creates an uncompiled pipeline (call [`Self::precompile`] at renderer init to compile once).
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Eagerly compiles `DP-1` OLED, `HDMI-A-1` CAS, and per-surface HDR/SDR color-transform
    /// shaders once at renderer startup, logging structured info/warnings and never panicking.
    pub(crate) fn precompile(&mut self, renderer: &mut GlesRenderer) {
        let oled_ok = self.ensure_oled_program(renderer).is_some();
        let cas_ok = self.ensure_ips_cas_program(renderer).is_some();
        let color_ok = self.ensure_color_transform_program(renderer).is_some();
        info!(
            oled_shader_ready = oled_ok,
            ips_cas_shader_ready = cas_ok,
            color_transform_shader_ready = color_ok,
            "initialized per-output GLES shader pipeline"
        );
    }

    /// Returns the compiled per-surface HDR/SDR color-transform [`GlesTexProgram`], compiling
    /// lazily if `precompile` has not run yet.
    pub(crate) fn color_transform_program(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Option<GlesTexProgram> {
        self.ensure_color_transform_program(renderer).cloned()
    }

    /// Prunes offscreen targets for outputs no longer present in `Topology`.
    pub(crate) fn prune(&mut self, mut is_present: impl FnMut(OutputId) -> bool) {
        self.targets.retain(|id, _| is_present(id));
    }

    /// Invalidates `output_id`'s cached offscreen damage tracker and history when its shader pass
    /// is bypassed (e.g. Direct Scanout on solo maximized/fullscreen `DP-1` or shader toggle off)
    /// so re-entering a shader pass always performs a clean full-frame refresh with zero stale
    /// offscreen FBO pixels.
    pub(crate) fn invalidate_output(&mut self, output_id: OutputId) {
        if let Some(target) = self.targets.get_mut(output_id)
            && (target.initialized || !matches!(target.last_pass, OutputShaderPass::None))
        {
            let phys_size = Size::<i32, Physical>::from((target.size.w, target.size.h));
            target.damage_tracker =
                OutputDamageTracker::new(phys_size, target.scale, Transform::Normal);
            target.damage_bag = DamageBag::new(OFFSCREEN_DAMAGE_HISTORY_LEN);
            target.last_pass = OutputShaderPass::None;
            target.initialized = false;
        }
    }

    /// Returns the already-rendered offscreen [`PostProcessElement`] for `output_id` without
    /// rebuilding scene elements, binding the FBO, or running `OutputDamageTracker` when ONLY
    /// the cursor moved (`!scene_dirty`) and the cached offscreen texture + shader uniforms match.
    ///
    /// Returns `None` whenever the target is uninitialized, resized, scale-changed, or its shader
    /// pass/uniforms changed (callers transparently fall back to [`Self::render_output_pass`]).
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn cached_output_pass(
        &self,
        output_id: OutputId,
        dest_logical: Rectangle<i32, Logical>,
        render_scale: Scale<f64>,
        pass: OutputShaderPass,
    ) -> Option<PostProcessElement> {
        if matches!(pass, OutputShaderPass::None)
            || dest_logical.size.w <= 0
            || dest_logical.size.h <= 0
        {
            return None;
        }
        let program = match pass {
            OutputShaderPass::None => return None,
            OutputShaderPass::Oled { .. } => self.oled_program.as_ref()?.clone(),
            OutputShaderPass::IpsCas { .. } => self.ips_cas_program.as_ref()?.clone(),
        };
        let phys_size = dest_logical.size.to_physical_precise_round(render_scale);
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size = Size::<i32, BufferCoord>::from((phys_size.w, phys_size.h));
        let target_entry = self.targets.get(output_id)?;
        if !target_entry.initialized
            || target_entry.size != buf_size
            || target_entry.scale != render_scale
            || should_force_full_post_damage(target_entry.initialized, target_entry.last_pass, pass)
        {
            return None;
        }

        let uniforms = match pass {
            OutputShaderPass::None => return None,
            OutputShaderPass::Oled {
                srgb_clamp,
                dim_multiplier,
            } => vec![
                Uniform::new("u_srgb_clamp", if srgb_clamp { 1.0_f32 } else { 0.0_f32 }),
                Uniform::new("u_dim_factor", clamp_dim_factor(dim_multiplier)),
            ],
            OutputShaderPass::IpsCas { strength } => vec![
                Uniform::new(
                    "u_texel_size",
                    [1.0_f32 / phys_size.w as f32, 1.0_f32 / phys_size.h as f32],
                ),
                Uniform::new("u_strength", clamp_sharpen_strength(strength)),
            ],
        };

        Some(PostProcessElement {
            texture: target_entry.texture.clone(),
            program,
            id: target_entry.id.clone(),
            damage: target_entry.damage_bag.snapshot(),
            area_logical: dest_logical,
            uniforms,
        })
    }

    /// Renders `elements` into `output_id`'s cached offscreen [`GlesTexture`] and returns a
    /// [`PostProcessElement`] applying `pass` placed at `dest_logical`.
    ///
    /// Returns `None` if `pass` is [`OutputShaderPass::None`], shader compilation failed, or
    /// offscreen rendering errored (callers fall back transparently to direct element rendering).
    #[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
    pub(crate) fn render_output_pass<E>(
        &mut self,
        renderer: &mut GlesRenderer,
        output_id: OutputId,
        dest_logical: Rectangle<i32, Logical>,
        render_scale: Scale<f64>,
        clear_color: Color32F,
        elements: &[E],
        pass: OutputShaderPass,
    ) -> Option<PostProcessElement>
    where
        E: RenderElement<GlesRenderer>,
    {
        if matches!(pass, OutputShaderPass::None)
            || dest_logical.size.w <= 0
            || dest_logical.size.h <= 0
        {
            return None;
        }

        let program = match pass {
            OutputShaderPass::None => return None,
            OutputShaderPass::Oled { .. } => self.ensure_oled_program(renderer)?.clone(),
            OutputShaderPass::IpsCas { .. } => self.ensure_ips_cas_program(renderer)?.clone(),
        };

        let phys_size = dest_logical.size.to_physical_precise_round(render_scale);
        if phys_size.w <= 0 || phys_size.h <= 0 {
            return None;
        }
        let buf_size = Size::<i32, BufferCoord>::from((phys_size.w, phys_size.h));
        let target_entry =
            self.ensure_output_target(renderer, output_id, buf_size, phys_size, render_scale)?;

        // Buffer age is `1` once initialized because `target_entry.texture` persists across frames;
        // `OutputDamageTracker` therefore renders ONLY newly damaged pixels (e.g. a 12x24px
        // terminal cursor instead of all 2560x1440 pixels!).
        let age = usize::from(target_entry.initialized);
        let render_res = (|| -> Result<Option<Vec<Rectangle<i32, Physical>>>, GlesError> {
            let mut target = renderer.bind(&mut target_entry.texture)?;
            let out = target_entry
                .damage_tracker
                .render_output(renderer, &mut target, age, elements, clear_color)
                .map_err(|err| match err {
                    smithay::backend::renderer::damage::Error::Rendering(gles_err) => gles_err,
                    smithay::backend::renderer::damage::Error::OutputNoMode(_) => {
                        GlesError::MappingError
                    }
                })?;
            Ok(out.damage.cloned())
        })();

        let rendered_damage = match render_res {
            Ok(damage) => damage,
            Err(err) => {
                // Smithay resets `damage_tracker.last_state` on error; also reset our initialized
                // flag so the next successful pass forces `age = 0` + full-output damage.
                target_entry.initialized = false;
                target_entry.last_pass = OutputShaderPass::None;
                warn!(
                    ?output_id,
                    ?err,
                    "failed rendering incremental offscreen post-process pass; falling back to passthrough"
                );
                return None;
            }
        };

        let uniform_changed =
            should_force_full_post_damage(target_entry.initialized, target_entry.last_pass, pass);
        target_entry.initialized = true;
        target_entry.last_pass = pass;

        if uniform_changed {
            target_entry
                .damage_bag
                .add([Rectangle::from_size(phys_size)]);
        } else if let Some(rects) = rendered_damage.filter(|r| !r.is_empty()) {
            let expanded = expand_damage_for_pass(&rects, phys_size, pass);
            if !expanded.is_empty() {
                target_entry.damage_bag.add(expanded);
            }
        }

        let uniforms = match pass {
            OutputShaderPass::None => return None,
            OutputShaderPass::Oled {
                srgb_clamp,
                dim_multiplier,
            } => {
                vec![
                    Uniform::new("u_srgb_clamp", if srgb_clamp { 1.0_f32 } else { 0.0_f32 }),
                    Uniform::new("u_dim_factor", clamp_dim_factor(dim_multiplier)),
                ]
            }
            OutputShaderPass::IpsCas { strength } => {
                vec![
                    Uniform::new(
                        "u_texel_size",
                        [1.0_f32 / phys_size.w as f32, 1.0_f32 / phys_size.h as f32],
                    ),
                    Uniform::new("u_strength", clamp_sharpen_strength(strength)),
                ]
            }
        };

        Some(PostProcessElement {
            texture: target_entry.texture.clone(),
            program,
            id: target_entry.id.clone(),
            damage: target_entry.damage_bag.snapshot(),
            area_logical: dest_logical,
            uniforms,
        })
    }

    /// Reuses `output_id`'s cached offscreen [`GlesTexture`] and [`OutputDamageTracker`],
    /// allocating only on initial size or output resize/scale change.
    fn ensure_output_target(
        &mut self,
        renderer: &mut GlesRenderer,
        output_id: OutputId,
        buf_size: Size<i32, BufferCoord>,
        phys_size: Size<i32, Physical>,
        render_scale: Scale<f64>,
    ) -> Option<&mut CachedOutputTarget> {
        let needs_alloc = self
            .targets
            .get(output_id)
            .is_none_or(|t| t.size != buf_size || t.scale != render_scale);
        if needs_alloc {
            let texture = allocate_offscreen_shader_texture(renderer, output_id, buf_size)?;
            let existing_id = self
                .targets
                .get(output_id)
                .map_or_else(Id::new, |t| t.id.clone());
            self.targets.insert(
                output_id,
                CachedOutputTarget {
                    id: existing_id,
                    texture,
                    size: buf_size,
                    scale: render_scale,
                    damage_tracker: OutputDamageTracker::new(
                        phys_size,
                        render_scale,
                        Transform::Normal,
                    ),
                    damage_bag: DamageBag::new(OFFSCREEN_DAMAGE_HISTORY_LEN),
                    last_pass: OutputShaderPass::None,
                    initialized: false,
                },
            );
        }
        self.targets.get_mut(output_id)
    }

    fn ensure_oled_program(&mut self, renderer: &mut GlesRenderer) -> Option<&GlesTexProgram> {
        if self.oled_program.is_some() {
            return self.oled_program.as_ref();
        }
        if self.oled_compile_failed {
            return None;
        }
        let uniforms = [
            UniformName::new("u_srgb_clamp", UniformType::_1f),
            UniformName::new("u_dim_factor", UniformType::_1f),
        ];
        match renderer.compile_custom_texture_shader(OLED_POST_FRAG_SHADER, &uniforms) {
            Ok(prog) => {
                debug!("compiled DP-1 OLED post-process GLES shader (sRGB/idle-dim)");
                self.oled_program = Some(prog);
                self.oled_program.as_ref()
            }
            Err(err) => {
                warn!(
                    ?err,
                    "failed compiling DP-1 OLED post-process shader; continuing with passthrough"
                );
                self.oled_compile_failed = true;
                None
            }
        }
    }

    fn ensure_ips_cas_program(&mut self, renderer: &mut GlesRenderer) -> Option<&GlesTexProgram> {
        if self.ips_cas_program.is_some() {
            return self.ips_cas_program.as_ref();
        }
        if self.ips_cas_compile_failed {
            return None;
        }
        let uniforms = [
            UniformName::new("u_texel_size", UniformType::_2f),
            UniformName::new("u_strength", UniformType::_1f),
        ];
        match renderer.compile_custom_texture_shader(IPS_CAS_FRAG_SHADER, &uniforms) {
            Ok(prog) => {
                debug!("compiled HDMI-A-1 IPS CAS sharpening GLES shader");
                self.ips_cas_program = Some(prog);
                self.ips_cas_program.as_ref()
            }
            Err(err) => {
                warn!(
                    ?err,
                    "failed compiling HDMI-A-1 CAS sharpening shader; continuing with passthrough"
                );
                self.ips_cas_compile_failed = true;
                None
            }
        }
    }

    fn ensure_color_transform_program(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Option<&GlesTexProgram> {
        if self.color_transform_program.is_some() {
            return self.color_transform_program.as_ref();
        }
        if self.color_transform_compile_failed {
            return None;
        }
        let uniforms = [
            UniformName::new("u_src_tf", UniformType::_1f),
            UniformName::new("u_src_primaries", UniformType::_1f),
            UniformName::new("u_dst_mode", UniformType::_1f),
            UniformName::new("u_sdr_white_nits", UniformType::_1f),
            UniformName::new("u_peak_ratio", UniformType::_1f),
            UniformName::new("u_clip_rect", UniformType::_4f),
            UniformName::new("u_radii", UniformType::_2f),
            UniformName::new("u_frame_y", UniformType::_2f),
        ];
        match renderer.compile_custom_texture_shader(SURFACE_COLOR_TRANSFORM_FRAG_SHADER, &uniforms)
        {
            Ok(prog) => {
                debug!("compiled per-surface HDR/SDR color-transform GLES shader");
                self.color_transform_program = Some(prog);
                self.color_transform_program.as_ref()
            }
            Err(err) => {
                warn!(
                    ?err,
                    "failed compiling per-surface HDR/SDR color-transform shader; continuing with passthrough"
                );
                self.color_transform_compile_failed = true;
                None
            }
        }
    }
}

/// Pure shader uniform specification resolved from `(surface_desc, output_is_hdr10, sdr_white_nits)`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct SurfaceColorTransformSpec {
    pub(crate) src_tf: f32,
    pub(crate) src_primaries: f32,
    pub(crate) dst_mode: f32,
    pub(crate) sdr_white_nits: f32,
    pub(crate) peak_ratio: f32,
}

/// Resolves whether a Wayland surface with `desc` needs per-surface GLES color conversion on an
/// output whose current hardware scanout mode is `output_is_hdr10`.
///
/// Returns `None` for zero-overhead 1:1 passthrough in both common cases:
/// - SDR desktop (`!output_is_hdr10`) with SDR/unmanaged surface.
/// - HDR10 output (`output_is_hdr10`) with native `BT.2020 + ST2084 PQ` surface.
#[must_use]
pub(crate) fn resolve_surface_color_transform(
    desc: Option<SurfaceImageDescription>,
    output_is_hdr10: bool,
    sdr_white_nits: u16,
) -> Option<SurfaceColorTransformSpec> {
    let white = f32::from(sdr_white_nits.clamp(80, 400));
    match (output_is_hdr10, desc) {
        // Pure SDR desktop + normal SDR surface -> ZERO color-transform overhead!
        (false, None) => None,
        (false, Some(d)) if !d.is_hdr() => None,
        // Pure SDR desktop + windowed HDR surface (or SDR-in-PQ fullscreen primary plane) -> decode to SDR!
        (false, Some(d)) => {
            let surface_white = if d.reference_white_nits > 0 {
                f32::from(d.reference_white_nits.clamp(80, 400))
            } else {
                white
            };
            let peak_ratio = if d.has_hdr_headroom() {
                let content_peak = d
                    .mastering
                    .max_cll
                    .or(d.mastering.max_luminance_nits)
                    .filter(|&v| v > 0)
                    .map_or(1000.0, |v| {
                        f32::from(u16::try_from(v.min(4000)).unwrap_or(4000))
                    });
                (content_peak / surface_white).clamp(2.0, 12.0)
            } else {
                1.0
            };
            Some(SurfaceColorTransformSpec {
                src_tf: encode_src_tf(d.transfer_function),
                src_primaries: encode_src_primaries(d.primaries),
                dst_mode: 0.0,
                sdr_white_nits: surface_white,
                peak_ratio,
            })
        }
        // Active HDR10 output + native BT.2020 ST2084 PQ surface -> 1:1 passthrough!
        (true, Some(d)) if d.is_direct_hdr10_passthrough() => None,
        // Active HDR10 output + SDR/scRGB/HLG/non-BT2020 surface -> convert to BT.2020 ST2084 PQ!
        (true, maybe_d) => {
            let d = maybe_d.unwrap_or_else(SurfaceImageDescription::sdr_srgb);
            Some(SurfaceColorTransformSpec {
                src_tf: encode_src_tf(d.transfer_function),
                src_primaries: encode_src_primaries(d.primaries),
                dst_mode: 1.0,
                sdr_white_nits: white,
                peak_ratio: 4.0,
            })
        }
    }
}

const fn encode_src_tf(tf: TransferFunction) -> f32 {
    match tf {
        TransferFunction::Srgb | TransferFunction::Gamma22 | TransferFunction::Gamma28 => 0.0,
        TransferFunction::ExtLinear => 1.0,
        TransferFunction::St2084Pq => 2.0,
        TransferFunction::Hlg => 3.0,
    }
}

const fn encode_src_primaries(primaries: ColorPrimaries) -> f32 {
    match primaries {
        ColorPrimaries::Srgb => 0.0,
        ColorPrimaries::Bt2020 => 1.0,
        ColorPrimaries::DisplayP3 | ColorPrimaries::DciP3 => 2.0,
    }
}

/// Wraps a [`WaylandSurfaceRenderElement<GlesRenderer>`] to perform per-surface HDR/SDR color
/// space conversion (and optional anti-aliased rounded-corner clipping for windowed HDR surfaces).
///
/// Intentionally returns `None` from [`RenderElement::underlying_storage`] so `DrmCompositor`
/// never bypasses required GLES color conversion via zero-copy primary-plane direct scanout.
pub(crate) struct ColorTransformSurfaceElement {
    inner: WaylandSurfaceRenderElement<GlesRenderer>,
    program: GlesTexProgram,
    spec: SurfaceColorTransformSpec,
    clip_rect_i32: Option<Rectangle<i32, Physical>>,
    clip_rect_phys: [f32; 4],
    radii_phys: [f32; 2],
}

impl ColorTransformSurfaceElement {
    /// Creates a color-transforming surface wrapper with optional rounded-corner clip geometry.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn new(
        inner: WaylandSurfaceRenderElement<GlesRenderer>,
        program: GlesTexProgram,
        spec: SurfaceColorTransformSpec,
        rounded_clip: Option<(Rectangle<i32, Physical>, f32, f32)>,
    ) -> Self {
        let (clip_rect_i32, clip_rect_phys, radii_phys) = match rounded_clip {
            Some((rect, top_r, bot_r)) if top_r > 0.0 || bot_r > 0.0 => (
                Some(rect),
                [
                    rect.loc.x as f32,
                    rect.loc.y as f32,
                    rect.size.w as f32,
                    rect.size.h as f32,
                ],
                [top_r.max(0.0), bot_r.max(0.0)],
            ),
            _ => (None, [0.0; 4], [0.0; 2]),
        };
        Self {
            inner,
            program,
            spec,
            clip_rect_i32,
            clip_rect_phys,
            radii_phys,
        }
    }

    /// Returns a cloned handle to the underlying client [`WaylandBuffer`] for post-`VBlank`
    /// explicit-sync release retention while keeping [`RenderElement::underlying_storage`] as
    /// `None` so `DrmCompositor` never bypasses required GLES color conversion.
    pub(crate) fn retained_wayland_buffer(
        &self,
        renderer: &mut GlesRenderer,
    ) -> Option<WaylandBuffer> {
        match self.inner.underlying_storage(renderer) {
            Some(UnderlyingStorage::Wayland(buffer)) => Some(buffer.clone()),
            _ => None,
        }
    }
}

impl Element for ColorTransformSurfaceElement {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.inner.src()
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let inner_opaque = self.inner.opaque_regions(scale);
        let Some(clip_rect) = self.clip_rect_i32 else {
            return inner_opaque;
        };
        if inner_opaque.is_empty() {
            return inner_opaque;
        }
        let elem_loc = self.inner.geometry(scale).loc;
        let clip_local = Rectangle::new(
            (clip_rect.loc.x - elem_loc.x, clip_rect.loc.y - elem_loc.y).into(),
            clip_rect.size,
        );
        let clipped: Vec<Rectangle<i32, Physical>> = inner_opaque
            .into_iter()
            .filter_map(|r| r.intersection(clip_local))
            .collect();
        let corners = rounded_corner_non_opaque_rects(
            elem_loc,
            clip_rect,
            self.radii_phys[0],
            self.radii_phys[1],
        );
        let remaining = Rectangle::subtract_rects_many(clipped, corners);
        OpaqueRegions::from_slice(&remaining)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for ColorTransformSurfaceElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let (output_h, y_flip) = compute_frame_y_params(frame.projection());
        let uniforms = vec![
            Uniform::new("u_src_tf", self.spec.src_tf),
            Uniform::new("u_src_primaries", self.spec.src_primaries),
            Uniform::new("u_dst_mode", self.spec.dst_mode),
            Uniform::new("u_sdr_white_nits", self.spec.sdr_white_nits),
            Uniform::new("u_peak_ratio", self.spec.peak_ratio),
            Uniform::new("u_clip_rect", self.clip_rect_phys),
            Uniform::new("u_radii", self.radii_phys),
            Uniform::new("u_frame_y", [output_h, y_flip]),
        ];
        frame.override_default_tex_program(self.program.clone(), uniforms);
        let result = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Allocates a per-output offscreen shader FBO texture, preferring FP16 (`Abgr16161616f`) then
/// 10-bit (`Abgr2101010`) before falling back to 8-bit (`Abgr8888`).
///
/// Immediately validates FBO completeness via `renderer.bind(&mut tex)` so drivers lacking
/// `EXT_color_buffer_float` degrade cleanly to 10-bit or 8-bit on first allocation.
fn allocate_offscreen_shader_texture(
    renderer: &mut GlesRenderer,
    output_id: OutputId,
    buf_size: Size<i32, BufferCoord>,
) -> Option<GlesTexture> {
    for format in OFFSCREEN_SHADER_FORMATS {
        match renderer.create_buffer(format, buf_size) {
            Ok(mut tex) => {
                let bind_ok = match renderer.bind(&mut tex) {
                    Ok(target) => {
                        drop(target);
                        true
                    }
                    Err(err) => {
                        debug!(
                            ?output_id,
                            ?buf_size,
                            ?format,
                            ?err,
                            "offscreen shader FBO format failed bind/completeness check; trying fallback"
                        );
                        false
                    }
                };
                if bind_ok {
                    info!(
                        ?output_id,
                        ?buf_size,
                        ?format,
                        "allocated high-precision offscreen shader FBO texture"
                    );
                    return Some(tex);
                }
            }
            Err(err) => {
                debug!(
                    ?output_id,
                    ?buf_size,
                    ?format,
                    ?err,
                    "offscreen shader texture allocation failed; trying fallback"
                );
            }
        }
    }
    warn!(
        ?output_id,
        ?buf_size,
        "failed allocating offscreen shader texture across all candidate formats; falling back to passthrough"
    );
    None
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp))]
mod tests {
    use super::*;

    #[test]
    fn direct_scanout_bypasses_srgb_clamp_but_respects_idle_dim_layers_and_screencopy() {
        let base = DirectScanoutEligibility {
            role: MonitorRole::Primary,
            has_single_eligible_window: true,
            has_blocking_layers: false,
            has_pending_screencopy: false,
            oled_dim_active: false,
        };
        assert!(is_direct_scanout_eligible(base));

        let default_shaders = ShaderState::default();
        // Direct scanout bypasses sRGB clamp so DP-1 shader pass resolves to None.
        assert_eq!(
            resolve_output_shader_pass(MonitorRole::Primary, &default_shaders, 1.0, true),
            OutputShaderPass::None
        );

        // When NOT in direct scanout, sRGB clamp activates DP-1 OLED shader pass.
        assert_eq!(
            resolve_output_shader_pass(MonitorRole::Primary, &default_shaders, 1.0, false),
            OutputShaderPass::Oled {
                srgb_clamp: true,
                dim_multiplier: 1.0,
            }
        );

        assert!(!is_direct_scanout_eligible(DirectScanoutEligibility {
            oled_dim_active: true,
            ..base
        }));
        assert!(!is_direct_scanout_eligible(DirectScanoutEligibility {
            has_blocking_layers: true,
            ..base
        }));
        assert!(!is_direct_scanout_eligible(DirectScanoutEligibility {
            has_pending_screencopy: true,
            ..base
        }));
        assert!(!is_direct_scanout_eligible(DirectScanoutEligibility {
            role: MonitorRole::Secondary,
            ..base
        }));
    }

    #[test]
    fn vrr_and_async_tearing_engage_strictly_on_eligible_primary_fullscreen() {
        assert!(should_enable_vrr(MonitorRole::Primary, true, true));
        assert!(!should_enable_vrr(MonitorRole::Primary, true, false));
        assert!(!should_enable_vrr(MonitorRole::Primary, false, true));
        assert!(!should_enable_vrr(MonitorRole::Secondary, true, true));

        // Async tearing requires primary fullscreen, tearing hint, and VRR off.
        assert!(should_request_async_tearing(
            MonitorRole::Primary,
            true,
            false,
            true
        ));
        assert!(!should_request_async_tearing(
            MonitorRole::Primary,
            true,
            true,
            true
        ));
        assert!(!should_request_async_tearing(
            MonitorRole::Primary,
            false,
            false,
            true
        ));
        assert!(!should_request_async_tearing(
            MonitorRole::Secondary,
            true,
            false,
            true
        ));
    }

    #[test]
    fn shader_uniform_helpers_clamp_dim_and_cas_strength_accurately() {
        assert_eq!(clamp_dim_factor(0.05), MIN_OLED_DIM_FACTOR);
        assert_eq!(clamp_dim_factor(0.70), 0.70);
        assert_eq!(clamp_dim_factor(1.5), MAX_OLED_DIM_FACTOR);
        assert_eq!(clamp_dim_factor(f32::NAN), MAX_OLED_DIM_FACTOR);

        assert_eq!(clamp_sharpen_strength(-0.5), 0.0);
        assert_eq!(clamp_sharpen_strength(0.35), 0.35);
        assert_eq!(clamp_sharpen_strength(2.0), 1.0);
        assert_eq!(clamp_sharpen_strength(f32::INFINITY), 0.0);

        let ips_on = ShaderState {
            ips_sharpen: true,
            ips_sharpen_strength: 0.35,
            ..ShaderState::default()
        };
        assert_eq!(
            resolve_output_shader_pass(MonitorRole::Secondary, &ips_on, 0.5, false),
            OutputShaderPass::IpsCas { strength: 0.35 }
        );
        let ips_off = ShaderState {
            ips_sharpen: false,
            ips_sharpen_strength: 0.35,
            ..ShaderState::default()
        };
        assert_eq!(
            resolve_output_shader_pass(MonitorRole::Secondary, &ips_off, 0.5, false),
            OutputShaderPass::None
        );
        let ips_zero = ShaderState {
            ips_sharpen: true,
            ips_sharpen_strength: 0.0,
            ..ShaderState::default()
        };
        assert_eq!(
            resolve_output_shader_pass(MonitorRole::Secondary, &ips_zero, 0.5, false),
            OutputShaderPass::None
        );

        // Incremental damage expansion: 0px for OLED per-pixel pass, 1px clamped for 5-tap CAS.
        let cursor_dmg = [Rectangle::new((0, 100).into(), (16, 24).into())];
        let bounds = Size::new(2560, 1440);
        assert_eq!(
            expand_damage_for_pass(
                &cursor_dmg,
                bounds,
                OutputShaderPass::Oled {
                    srgb_clamp: true,
                    dim_multiplier: 1.0,
                }
            ),
            vec![Rectangle::new((0, 100).into(), (16, 24).into())]
        );
        assert_eq!(
            expand_damage_for_pass(
                &cursor_dmg,
                bounds,
                OutputShaderPass::IpsCas { strength: 0.35 }
            ),
            vec![Rectangle::new((0, 99).into(), (17, 26).into())]
        );

        // Full-output refresh triggers on uninitialized targets (including after Direct Scanout
        // invalidation) and shader pass changes, while steady-state frames stay incremental.
        let oled_full = OutputShaderPass::Oled {
            srgb_clamp: true,
            dim_multiplier: 1.0,
        };
        let oled_dim = OutputShaderPass::Oled {
            srgb_clamp: true,
            dim_multiplier: 0.6,
        };
        assert!(should_force_full_post_damage(
            false,
            OutputShaderPass::None,
            oled_full
        ));
        assert!(should_force_full_post_damage(false, oled_full, oled_full));
        assert!(should_force_full_post_damage(true, oled_full, oled_dim));
        assert!(!should_force_full_post_damage(true, oled_full, oled_full));
    }

    #[test]
    fn offscreen_shader_formats_prefer_fp16_then_10bit_then_8bit_with_highp_shaders() {
        assert_eq!(
            OFFSCREEN_SHADER_FORMATS,
            [Fourcc::Abgr16161616f, Fourcc::Abgr2101010, Fourcc::Abgr8888]
        );
        assert!(OLED_POST_FRAG_SHADER.contains("precision highp float;"));
        assert!(IPS_CAS_FRAG_SHADER.contains("precision highp float;"));
        assert!(SURFACE_COLOR_TRANSFORM_FRAG_SHADER.contains("precision highp float;"));
    }

    #[test]
    fn surface_color_transform_resolver_preserves_zero_overhead_passthrough_paths() {
        let sdr = SurfaceImageDescription::sdr_srgb();
        let scrgb = SurfaceImageDescription::windows_scrgb();
        let pq_bt2020 = SurfaceImageDescription {
            transfer_function: TransferFunction::St2084Pq,
            primaries: ColorPrimaries::Bt2020,
            primaries_xy: gwm_core::ChromaticityPrimaries::BT2020,
            reference_white_nits: 203,
            mastering: gwm_core::MasteringDisplayMetadata::default(),
        };

        // Desktop SDR output: normal SDR surfaces have ZERO color-transform wrapping.
        assert!(resolve_surface_color_transform(None, false, 203).is_none());
        assert!(resolve_surface_color_transform(Some(sdr), false, 203).is_none());

        // Desktop SDR output: windowed HDR PQ video tone-maps HDR -> SDR (dst_mode == 0.0).
        let windowed_pq = resolve_surface_color_transform(Some(pq_bt2020), false, 203);
        assert!(matches!(
            windowed_pq,
            Some(SurfaceColorTransformSpec {
                dst_mode,
                src_tf,
                src_primaries,
                peak_ratio,
                ..
            }) if dst_mode == 0.0 && src_tf == 2.0 && src_primaries == 1.0 && peak_ratio >= 2.0
        ));

        // Desktop SDR output: Chromium SDR-in-PQ fullscreen primary plane (`max_cll == ref_white`)
        // decodes PQ -> SDR 1:1 with `peak_ratio == 1.0` (zero highlight compression).
        let sdr_in_pq = SurfaceImageDescription {
            mastering: gwm_core::MasteringDisplayMetadata {
                primaries: Some(gwm_core::ChromaticityPrimaries::BT2020),
                min_luminance_10k: Some(0),
                max_luminance_nits: Some(203),
                max_cll: Some(203),
                max_fall: Some(203),
            },
            ..pq_bt2020
        };
        assert_eq!(
            resolve_surface_color_transform(Some(sdr_in_pq), false, 203),
            Some(SurfaceColorTransformSpec {
                src_tf: 2.0,
                src_primaries: 1.0,
                dst_mode: 0.0,
                sdr_white_nits: 203.0,
                peak_ratio: 1.0,
            })
        );

        // HDR10 output: native BT.2020 ST2084 PQ is 1:1 passthrough (None).
        assert!(resolve_surface_color_transform(Some(pq_bt2020), true, 203).is_none());

        // HDR10 output: SDR overlays & scRGB games convert cleanly to BT.2020 ST2084 PQ.
        assert_eq!(
            resolve_surface_color_transform(None, true, 203),
            Some(SurfaceColorTransformSpec {
                src_tf: 0.0,
                src_primaries: 0.0,
                dst_mode: 1.0,
                sdr_white_nits: 203.0,
                peak_ratio: 4.0,
            })
        );

        assert_eq!(
            resolve_surface_color_transform(Some(scrgb), true, 203),
            Some(SurfaceColorTransformSpec {
                src_tf: 1.0,
                src_primaries: 0.0,
                dst_mode: 1.0,
                sdr_white_nits: 203.0,
                peak_ratio: 4.0,
            })
        );
    }
}
