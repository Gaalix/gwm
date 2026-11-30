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

use gwm_core::{MonitorRole, OutputId, ShaderState};
use slotmap::SecondaryMap;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{
    CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions,
};
use smithay::backend::renderer::{Bind, Color32F, Offscreen, Texture};
use smithay::utils::{Buffer as BufferCoord, Logical, Physical, Rectangle, Scale, Size, Transform};
use tracing::{debug, info, warn};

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
    targets: SecondaryMap<OutputId, CachedOutputTarget>,
}

impl OutputShaderPipeline {
    /// Creates an uncompiled pipeline (call [`Self::precompile`] at renderer init to compile once).
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Eagerly compiles both `DP-1` OLED and `HDMI-A-1` CAS shaders once at renderer startup,
    /// logging structured info/warnings and never panicking if a driver rejects a shader.
    pub(crate) fn precompile(&mut self, renderer: &mut GlesRenderer) {
        let oled_ok = self.ensure_oled_program(renderer).is_some();
        let cas_ok = self.ensure_ips_cas_program(renderer).is_some();
        info!(
            oled_shader_ready = oled_ok,
            ips_cas_shader_ready = cas_ok,
            "initialized per-output GLES shader pipeline"
        );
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
    }
}
