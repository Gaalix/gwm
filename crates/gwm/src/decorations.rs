//! Crisp Obsidian Server-Side Window Decorations (SSD) and GPU anti-aliased rounded corners.
//!
//! Provides:
//! - Cached `MemoryRenderBuffer` rendering of `32px` Obsidian titlebars (`#0D0D10` focused /
//!   `#09090C` unfocused, anti-aliased `10px` top corners when floating/snapped, `0px` when
//!   maximized, `Inter` title text via `ab_glyph` with bitmap fallback, and analytic-SDF vector
//!   Minimize/Maximize/Restore/Close buttons aligned 1:1 with `gwm_core::SsdLayout`).
//! - Lazily compiled GLES `PixelShaderElement` rendering a continuous `1px` anti-aliased rounded
//!   hairline frame around floating/snapped windows without clashing with rounded corners.
//! - Lazily compiled GLES `GlesTexProgram` + [`RoundedSurfaceElement`] clipping floating/snapped
//!   window surfaces to exact `(top_radius, bottom_radius)` rounded corners in physical output
//!   space (working identically under `udev` `Transform::Normal`, `screencopy`, and `winit`
//!   `Transform::Flipped180`).

use std::fs;

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use gwm_core::{LogicalRect, SsdButton, SsdLayout, WindowId, WindowMode};
use slotmap::SecondaryMap;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::utils::{
    Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Transform,
};
use tracing::{debug, warn};

/// Focused SSD titlebar background (`#0D0D10`).
const TITLEBAR_BG_FOCUSED: [u8; 3] = [0x0D, 0x0D, 0x10];
/// Unfocused SSD titlebar background (`#09090C`).
const TITLEBAR_BG_UNFOCUSED: [u8; 3] = [0x09, 0x09, 0x0C];
/// Focused title text (`#F2F2F7`).
const TITLE_TEXT_FOCUSED: [u8; 3] = [0xF2, 0xF2, 0xF7];
/// Unfocused title text (`#9A9AAA`).
const TITLE_TEXT_UNFOCUSED: [u8; 3] = [0x9A, 0x9A, 0xAA];
/// Focused button icon stroke (`#D0D0DC`).
const ICON_FOCUSED: [u8; 3] = [0xD0, 0xD0, 0xDC];
/// Unfocused button icon stroke (`#6E6E80`).
const ICON_UNFOCUSED: [u8; 3] = [0x6E, 0x6E, 0x80];
/// Hovered Minimize/Maximize icon stroke (`#FFFFFF`).
const ICON_HOVER_NEUTRAL: [u8; 3] = [0xFF, 0xFF, 0xFF];
/// Hovered Close icon stroke & pill tint (`#FF5F6D`).
const ICON_HOVER_CLOSE: [u8; 3] = [0xFF, 0x5F, 0x6D];

/// Subtle bottom titlebar separator opacity (`rgba(255, 255, 255, 0.06)`).
const SEPARATOR_ALPHA: f32 = 0.06;
/// Neutral button hover pill opacity (`rgba(255, 255, 255, 0.09)`).
const HOVER_PILL_NEUTRAL_ALPHA: f32 = 0.09;
/// Close button hover pill opacity (`rgba(255, 95, 109, 0.22)`).
const HOVER_PILL_CLOSE_ALPHA: f32 = 0.22;
/// Focused outer rounded hairline (`rgba(255, 255, 255, 0.10)`).
pub(crate) const BORDER_RGBA_FOCUSED: [f32; 4] = [1.0, 1.0, 1.0, 0.10];
/// Unfocused outer rounded hairline (`rgba(255, 255, 255, 0.05)`).
pub(crate) const BORDER_RGBA_UNFOCUSED: [f32; 4] = [1.0, 1.0, 1.0, 0.05];

/// Left padding for title text inside the `32px` SSD titlebar.
const TITLE_LEFT_PADDING_PX: f32 = 14.0;
/// Right gap between elided title text and the leftmost titlebar button.
const TITLE_RIGHT_GAP_PX: f32 = 12.0;
/// Optical font scale (`~12px` visual Inter cap-height inside a `32px` bar).
const TITLE_FONT_PX_SCALE: f32 = 15.5;

/// Candidate system font paths loaded once at startup (zero per-frame disk I/O).
const CANDIDATE_FONT_PATHS: [&str; 4] = [
    "/usr/share/fonts/opentype/inter/Inter-Medium.otf",
    "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
];

/// GLES 2.0 fragment shader rendering a crisp `1px` anti-aliased rounded border for a perimeter
/// strip (`size` at `u_box_offset` inside the full `u_box_size` window outer rect), avoiding any
/// fragment shader overdraw across the window interior.
const ROUNDED_BORDER_FRAG_SHADER: &str = r"
precision mediump float;

uniform vec2 size;
uniform float alpha;
uniform vec2 u_box_size;
uniform vec2 u_box_offset;
uniform float u_radius;
uniform float u_border_width;
uniform vec4 u_border_color;

varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float rounded_box_sdf(vec2 p, vec2 half_size, float r) {
    vec2 q = abs(p) - half_size + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

void main() {
    vec2 half_size = u_box_size * 0.5;
    vec2 pos = (v_coords * size + u_box_offset) - half_size;
    float r = clamp(u_radius, 0.0, min(half_size.x, half_size.y));
    float d = rounded_box_sdf(pos, half_size, r);

    float outer = 1.0 - smoothstep(-0.5, 0.5, d);
    float inner = 1.0 - smoothstep(-0.5, 0.5, d + u_border_width);
    float cov = clamp(outer - inner, 0.0, 1.0) * u_border_color.a * alpha;

    vec4 color = vec4(u_border_color.rgb * cov, cov);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
";

/// GLES 2.0 custom texture fragment shader applying anti-aliased per-corner rounded clipping
/// in physical output pixel coordinates (supports `EXTERNAL`, `NO_ALPHA`, and `DEBUG_FLAGS`).
const ROUNDED_CLIP_TEX_FRAG_SHADER: &str = r"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform vec4 u_clip_rect;
uniform vec2 u_radii;
uniform vec2 u_frame_y;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float rounded_box_sdf(vec2 p, vec2 half_size, float r) {
    vec2 q = abs(p) - half_size + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

    vec2 phys_pos = vec2(
        gl_FragCoord.x,
        mix(gl_FragCoord.y, u_frame_y.x - gl_FragCoord.y, u_frame_y.y)
    );
    vec2 half_size = u_clip_rect.zw * 0.5;
    vec2 local = phys_pos - (u_clip_rect.xy + half_size);
    float raw_r = local.y < 0.0 ? u_radii.x : u_radii.y;
    float r = clamp(raw_r, 0.0, min(half_size.x, half_size.y));
    float d = rounded_box_sdf(local, half_size, r);
    float clip_alpha = 1.0 - smoothstep(-0.5, 0.5, d);
    color *= clip_alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
";

/// Loaded titlebar font (Inter Medium/Regular via `ab_glyph`), falling back cleanly to a built-in
/// crisp 5x7 bitmap renderer if no system font file is present.
pub(crate) struct TitleFont {
    font: Option<FontArc>,
}

impl TitleFont {
    /// Loads the highest-priority available system font once at startup.
    pub(crate) fn load_system() -> Self {
        for path in CANDIDATE_FONT_PATHS {
            if let Ok(bytes) = fs::read(path)
                && let Ok(font) = FontArc::try_from_vec(bytes)
            {
                debug!(path, "loaded SSD titlebar font");
                return Self { font: Some(font) };
            }
        }
        warn!("no system Inter/Sans font found for SSD titlebars; using crisp bitmap fallback");
        Self { font: None }
    }

    #[cfg(test)]
    fn bitmap_only() -> Self {
        Self { font: None }
    }
}

/// Cached `MemoryRenderBuffer` entry for one window's Obsidian SSD titlebar.
struct CachedTitlebar {
    width: i32,
    title: String,
    focused: bool,
    maximized: bool,
    corner_radius: i32,
    hovered_button: Option<SsdButton>,
    buffer: MemoryRenderBuffer,
}

impl CachedTitlebar {
    fn matches(
        &self,
        width: i32,
        title: &str,
        focused: bool,
        maximized: bool,
        corner_radius: i32,
        hovered_button: Option<SsdButton>,
    ) -> bool {
        self.width == width
            && self.focused == focused
            && self.maximized == maximized
            && self.corner_radius == corner_radius
            && self.hovered_button == hovered_button
            && self.title == title
    }
}

/// Perimeter-only rounded border pieces that frame a floating/snapped window without overlapping
/// a single pixel of its interior (`top_cap` + `bottom_cap` + optional `1px` `left`/`right` sides).
pub(crate) struct RoundedBorderPieces {
    pub(crate) top_cap: PixelShaderElement,
    pub(crate) bottom_cap: Option<PixelShaderElement>,
    pub(crate) sides: [Option<SolidColorRenderElement>; 2],
}

/// Pure perimeter layout decomposing `area` (`w x h`, corner `radius`, stroke `bw`) into
/// non-overlapping top/bottom rounded caps and left/right `1px` side strips.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct PerimeterBorderLayout {
    pub(crate) top_cap: Rectangle<i32, Logical>,
    pub(crate) bottom_cap: Option<Rectangle<i32, Logical>>,
    pub(crate) left_side: Option<Rectangle<i32, Logical>>,
    pub(crate) right_side: Option<Rectangle<i32, Logical>>,
    pub(crate) bottom_offset_y: i32,
}

/// Computes non-overlapping perimeter-only border rectangles for `area` so the window interior
/// is completely untouched by border elements.
#[must_use]
pub(crate) fn compute_perimeter_border_layout(
    area: Rectangle<i32, Logical>,
    radius: i32,
    border_width: i32,
) -> PerimeterBorderLayout {
    let bw = border_width.max(1);
    let cap_h = radius.max(bw).min(area.size.h);
    let remaining_h = area.size.h.saturating_sub(cap_h);
    if remaining_h == 0 {
        return PerimeterBorderLayout {
            top_cap: area,
            bottom_cap: None,
            left_side: None,
            right_side: None,
            bottom_offset_y: 0,
        };
    }

    let bottom_h = cap_h.min(remaining_h);
    let bottom_offset_y = area.size.h - bottom_h;
    let top_cap = Rectangle::new(area.loc, (area.size.w, cap_h).into());
    let bottom_cap = Some(Rectangle::new(
        (area.loc.x, area.loc.y + bottom_offset_y).into(),
        (area.size.w, bottom_h).into(),
    ));

    let middle_h = bottom_offset_y - cap_h;
    let (left_side, right_side) = if middle_h > 0 && area.size.w >= bw * 2 {
        (
            Some(Rectangle::new(
                (area.loc.x, area.loc.y + cap_h).into(),
                (bw, middle_h).into(),
            )),
            Some(Rectangle::new(
                (area.loc.x + area.size.w - bw, area.loc.y + cap_h).into(),
                (bw, middle_h).into(),
            )),
        )
    } else {
        (None, None)
    };

    PerimeterBorderLayout {
        top_cap,
        bottom_cap,
        left_side,
        right_side,
        bottom_offset_y,
    }
}

/// Cached perimeter border elements for one window (top/bottom caps + stable side strip `Id`s).
struct CachedRoundedBorder {
    area: Rectangle<i32, Logical>,
    radius: i32,
    focused: bool,
    top_cap: PixelShaderElement,
    bottom_cap: PixelShaderElement,
    side_ids: [Id; 2],
    side_commit: CommitCounter,
}

impl CachedRoundedBorder {
    fn new(
        program: GlesPixelProgram,
        area: Rectangle<i32, Logical>,
        layout: PerimeterBorderLayout,
        radius: i32,
        focused: bool,
        border_color: [f32; 4],
    ) -> Self {
        let top_cap = PixelShaderElement::new(
            program.clone(),
            layout.top_cap,
            None,
            1.0,
            border_uniforms(area.size, 0, radius, SsdLayout::BORDER_WIDTH, border_color),
            Kind::Unspecified,
        );
        let bot_rect = layout.bottom_cap.unwrap_or(layout.top_cap);
        let bottom_cap = PixelShaderElement::new(
            program,
            bot_rect,
            None,
            1.0,
            border_uniforms(
                area.size,
                layout.bottom_offset_y,
                radius,
                SsdLayout::BORDER_WIDTH,
                border_color,
            ),
            Kind::Unspecified,
        );
        Self {
            area,
            radius,
            focused,
            top_cap,
            bottom_cap,
            side_ids: [Id::new(), Id::new()],
            side_commit: CommitCounter::default(),
        }
    }

    fn update(
        &mut self,
        area: Rectangle<i32, Logical>,
        layout: PerimeterBorderLayout,
        radius: i32,
        focused: bool,
        border_color: [f32; 4],
    ) {
        let size_changed = self.area.size != area.size;
        let focus_changed = self.focused != focused;
        let changed_uniforms = size_changed || self.radius != radius || focus_changed;
        if self.area != area || self.radius != radius {
            self.top_cap.resize(layout.top_cap, None);
            if let Some(bot_rect) = layout.bottom_cap {
                self.bottom_cap.resize(bot_rect, None);
            }
            self.area = area;
        }
        if focus_changed {
            self.side_commit.increment();
        }
        if changed_uniforms {
            self.top_cap.update_uniforms(border_uniforms(
                area.size,
                0,
                radius,
                SsdLayout::BORDER_WIDTH,
                border_color,
            ));
            self.bottom_cap.update_uniforms(border_uniforms(
                area.size,
                layout.bottom_offset_y,
                radius,
                SsdLayout::BORDER_WIDTH,
                border_color,
            ));
            self.radius = radius;
            self.focused = focused;
        }
    }
}

/// Holds lazily compiled GLES decoration shaders, loaded font, and per-window cached buffers.
pub(crate) struct DecorationRenderCache {
    font: TitleFont,
    titlebars: SecondaryMap<WindowId, CachedTitlebar>,
    borders: SecondaryMap<WindowId, CachedRoundedBorder>,
    border_program: Option<GlesPixelProgram>,
    border_program_failed: bool,
    clip_program: Option<GlesTexProgram>,
    clip_program_failed: bool,
}

impl Default for DecorationRenderCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DecorationRenderCache {
    /// Creates a new decoration cache, loading the system Inter font once.
    pub(crate) fn new() -> Self {
        Self {
            font: TitleFont::load_system(),
            titlebars: SecondaryMap::new(),
            borders: SecondaryMap::new(),
            border_program: None,
            border_program_failed: false,
            clip_program: None,
            clip_program_failed: false,
        }
    }

    /// Prunes cached titlebar and rounded-border entries for unmapped windows.
    pub(crate) fn prune(&mut self, mut is_mapped: impl FnMut(WindowId) -> bool) {
        self.titlebars.retain(|id, _| is_mapped(id));
        self.borders.retain(|id, _| is_mapped(id));
    }

    /// Returns a `MemoryRenderBufferRenderElement` for `window_id`'s Obsidian SSD titlebar,
    /// reusing the cached buffer with zero allocations whenever key state is unchanged.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn titlebar_element(
        &mut self,
        renderer: &mut GlesRenderer,
        window_id: WindowId,
        loc: Point<i32, Logical>,
        width: i32,
        title: &str,
        focused: bool,
        maximized: bool,
        corner_radius: i32,
        hovered_button: Option<SsdButton>,
        alpha: f32,
        scale: Scale<f64>,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        if width <= 0 {
            return None;
        }

        let needs_rebuild = self.titlebars.get(window_id).is_none_or(|entry| {
            !entry.matches(
                width,
                title,
                focused,
                maximized,
                corner_radius,
                hovered_button,
            )
        });

        if needs_rebuild {
            let pixels = render_titlebar_pixels(
                &self.font,
                width,
                title,
                focused,
                maximized,
                corner_radius,
                hovered_button,
            );
            let buffer = MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Argb8888,
                (width, SsdLayout::TITLEBAR_HEIGHT),
                1,
                Transform::Normal,
                None,
            );
            self.titlebars.insert(
                window_id,
                CachedTitlebar {
                    width,
                    title: title.to_owned(),
                    focused,
                    maximized,
                    corner_radius,
                    hovered_button,
                    buffer,
                },
            );
        }

        let entry = self.titlebars.get(window_id)?;
        let phys_loc: Point<i32, Physical> = loc.to_physical_precise_round(scale);
        match MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            phys_loc.to_f64(),
            &entry.buffer,
            Some(alpha),
            None,
            None,
            Kind::Unspecified,
        ) {
            Ok(elem) => Some(elem),
            Err(err) => {
                warn!(
                    ?window_id,
                    ?err,
                    "failed to upload SSD titlebar render buffer"
                );
                None
            }
        }
    }

    /// Returns cached perimeter-only rounded-border pieces for `window_id` (zero overdraw across
    /// the window interior), compiling the GLES pixel shader lazily on first use.
    pub(crate) fn rounded_border_pieces(
        &mut self,
        renderer: &mut GlesRenderer,
        window_id: WindowId,
        area: Rectangle<i32, Logical>,
        radius: i32,
        focused: bool,
        scale: Scale<f64>,
    ) -> Option<RoundedBorderPieces> {
        if area.size.w <= 0 || area.size.h <= 0 {
            return None;
        }

        let program = self.ensure_border_program(renderer)?.clone();
        let border_color = if focused {
            BORDER_RGBA_FOCUSED
        } else {
            BORDER_RGBA_UNFOCUSED
        };
        let layout = compute_perimeter_border_layout(area, radius, SsdLayout::BORDER_WIDTH);
        let premul_side = [
            border_color[0] * border_color[3],
            border_color[1] * border_color[3],
            border_color[2] * border_color[3],
            border_color[3],
        ];

        let (top_cap, bottom_cap, side_ids, side_commit) =
            if let Some(cached) = self.borders.get_mut(window_id) {
                cached.update(area, layout, radius, focused, border_color);
                (
                    cached.top_cap.clone(),
                    layout.bottom_cap.map(|_| cached.bottom_cap.clone()),
                    cached.side_ids.clone(),
                    cached.side_commit,
                )
            } else {
                let entry =
                    CachedRoundedBorder::new(program, area, layout, radius, focused, border_color);
                let result = (
                    entry.top_cap.clone(),
                    layout.bottom_cap.map(|_| entry.bottom_cap.clone()),
                    entry.side_ids.clone(),
                    entry.side_commit,
                );
                self.borders.insert(window_id, entry);
                result
            };

        let left = layout.left_side.map(|rect| {
            SolidColorRenderElement::new(
                side_ids[0].clone(),
                rect.to_physical_precise_round(scale),
                side_commit,
                premul_side,
                Kind::Unspecified,
            )
        });
        let right = layout.right_side.map(|rect| {
            SolidColorRenderElement::new(
                side_ids[1].clone(),
                rect.to_physical_precise_round(scale),
                side_commit,
                premul_side,
                Kind::Unspecified,
            )
        });

        Some(RoundedBorderPieces {
            top_cap,
            bottom_cap,
            sides: [left, right],
        })
    }

    /// Returns the lazily compiled GLES rounded-corner clipping texture program.
    pub(crate) fn rounded_clip_program(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Option<GlesTexProgram> {
        if let Some(ref prog) = self.clip_program {
            return Some(prog.clone());
        }
        if self.clip_program_failed {
            return None;
        }

        let uniforms = [
            UniformName::new("u_clip_rect", UniformType::_4f),
            UniformName::new("u_radii", UniformType::_2f),
            UniformName::new("u_frame_y", UniformType::_2f),
        ];
        match renderer.compile_custom_texture_shader(ROUNDED_CLIP_TEX_FRAG_SHADER, &uniforms) {
            Ok(prog) => {
                debug!("compiled GLES rounded-corner window clip shader");
                self.clip_program = Some(prog.clone());
                Some(prog)
            }
            Err(err) => {
                warn!(
                    ?err,
                    "failed to compile GLES rounded-corner clip shader; falling back to unclipped surfaces"
                );
                self.clip_program_failed = true;
                None
            }
        }
    }

    fn ensure_border_program(&mut self, renderer: &mut GlesRenderer) -> Option<&GlesPixelProgram> {
        if self.border_program.is_some() {
            return self.border_program.as_ref();
        }
        if self.border_program_failed {
            return None;
        }

        let uniforms = [
            UniformName::new("u_box_size", UniformType::_2f),
            UniformName::new("u_box_offset", UniformType::_2f),
            UniformName::new("u_radius", UniformType::_1f),
            UniformName::new("u_border_width", UniformType::_1f),
            UniformName::new("u_border_color", UniformType::_4f),
        ];
        match renderer.compile_custom_pixel_shader(ROUNDED_BORDER_FRAG_SHADER, &uniforms) {
            Ok(prog) => {
                debug!("compiled GLES perimeter rounded window border shader");
                self.border_program = Some(prog);
                self.border_program.as_ref()
            }
            Err(err) => {
                warn!(
                    ?err,
                    "failed to compile GLES rounded border shader; falling back to solid strips"
                );
                self.border_program_failed = true;
                None
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn border_uniforms(
    box_size: smithay::utils::Size<i32, Logical>,
    offset_y: i32,
    radius: i32,
    border_width: i32,
    color: [f32; 4],
) -> Vec<Uniform<'static>> {
    vec![
        Uniform::new("u_box_size", [box_size.w as f32, box_size.h as f32]),
        Uniform::new("u_box_offset", [0.0_f32, offset_y as f32]),
        Uniform::new("u_radius", radius.max(0) as f32),
        Uniform::new("u_border_width", border_width.max(1) as f32),
        Uniform::new("u_border_color", color),
    ]
}

/// Computes `(output_height_px, y_flip_flag)` directly from `GlesFrame::projection()` so
/// `gl_FragCoord.y` maps accurately to top-down physical output pixels across both
/// `Transform::Normal` (`udev`, `screencopy`) and `Transform::Flipped180` (`winit`).
#[must_use]
pub(crate) fn compute_frame_y_params(projection: &[f32; 9]) -> (f32, f32) {
    let m11 = projection[4];
    let output_h = if m11.abs() > 1e-6 {
        2.0 / m11.abs()
    } else {
        1.0
    };
    let y_flip = if m11 < 0.0 { 1.0 } else { 0.0 };
    (output_h, y_flip)
}

/// Computes the 0..4 small corner squares (in element-local physical coordinates) where the
/// rounded-corner clip shader produces fractional or zero alpha, so the remaining 99.9%+ window
/// interior stays marked opaque (preserving `GL_BLEND` skip and occlusion culling!).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn rounded_corner_non_opaque_rects(
    elem_loc: Point<i32, Physical>,
    clip_rect: Rectangle<i32, Physical>,
    top_radius_px: f32,
    bottom_radius_px: f32,
) -> Vec<Rectangle<i32, Physical>> {
    let mut corners = Vec::with_capacity(4);
    let local_x = clip_rect.loc.x - elem_loc.x;
    let local_y = clip_rect.loc.y - elem_loc.y;
    let w = clip_rect.size.w;
    let h = clip_rect.size.h;
    if w <= 0 || h <= 0 {
        return corners;
    }

    let top_r = (top_radius_px.ceil() as i32 + 1).clamp(0, w.min(h));
    if top_radius_px > 0.0 && top_r > 0 {
        corners.push(Rectangle::new(
            (local_x, local_y).into(),
            (top_r, top_r).into(),
        ));
        corners.push(Rectangle::new(
            (local_x + w - top_r, local_y).into(),
            (top_r, top_r).into(),
        ));
    }

    let bot_r = (bottom_radius_px.ceil() as i32 + 1).clamp(0, w.min(h));
    if bottom_radius_px > 0.0 && bot_r > 0 {
        corners.push(Rectangle::new(
            (local_x, local_y + h - bot_r).into(),
            (bot_r, bot_r).into(),
        ));
        corners.push(Rectangle::new(
            (local_x + w - bot_r, local_y + h - bot_r).into(),
            (bot_r, bot_r).into(),
        ));
    }

    corners
}

/// Wraps a [`WaylandSurfaceRenderElement<GlesRenderer>`] to clip it cleanly with anti-aliased
/// per-corner rounded geometry (`top_radius_px`, `bottom_radius_px`) inside `clip_rect_phys`.
pub(crate) struct RoundedSurfaceElement {
    inner: WaylandSurfaceRenderElement<GlesRenderer>,
    program: GlesTexProgram,
    clip_rect_i32: Rectangle<i32, Physical>,
    clip_rect_phys: [f32; 4],
    radii_phys: [f32; 2],
}

impl RoundedSurfaceElement {
    /// Creates a rounded-corner clipped wrapper for `inner`.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn new(
        inner: WaylandSurfaceRenderElement<GlesRenderer>,
        program: GlesTexProgram,
        clip_rect_phys: Rectangle<i32, Physical>,
        top_radius_px: f32,
        bottom_radius_px: f32,
    ) -> Self {
        Self {
            inner,
            program,
            clip_rect_i32: clip_rect_phys,
            clip_rect_phys: [
                clip_rect_phys.loc.x as f32,
                clip_rect_phys.loc.y as f32,
                clip_rect_phys.size.w as f32,
                clip_rect_phys.size.h as f32,
            ],
            radii_phys: [top_radius_px.max(0.0), bottom_radius_px.max(0.0)],
        }
    }
}

impl Element for RoundedSurfaceElement {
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
        // Keep the entire window interior opaque (preserving GL_BLEND skip & occlusion culling)
        // while excluding ONLY the 4 tiny corner squares so rounded corners alpha-blend cleanly.
        let inner_opaque = self.inner.opaque_regions(scale);
        if inner_opaque.is_empty() {
            return inner_opaque;
        }
        let elem_loc = self.inner.geometry(scale).loc;
        let clip_local = Rectangle::new(
            (
                self.clip_rect_i32.loc.x - elem_loc.x,
                self.clip_rect_i32.loc.y - elem_loc.y,
            )
                .into(),
            self.clip_rect_i32.size,
        );
        let clipped: Vec<Rectangle<i32, Physical>> = inner_opaque
            .into_iter()
            .filter_map(|r| r.intersection(clip_local))
            .collect();
        let corners = rounded_corner_non_opaque_rects(
            elem_loc,
            self.clip_rect_i32,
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

impl RenderElement<GlesRenderer> for RoundedSurfaceElement {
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
            Uniform::new("u_clip_rect", self.clip_rect_phys),
            Uniform::new("u_radii", self.radii_phys),
            Uniform::new("u_frame_y", [output_h, y_flip]),
        ];
        frame.override_default_tex_program(self.program.clone(), uniforms);
        let result = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

/// Rasterizes a `width x 32` premultiplied little-endian `Argb8888` (`[B, G, R, A]`) Obsidian
/// SSD titlebar buffer with anti-aliased top corners, bottom hairline, Inter title text, and
/// right-aligned Minimize/Maximize/Close vector buttons positioned from [`SsdLayout`].
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn render_titlebar_pixels(
    title_font: &TitleFont,
    width: i32,
    title: &str,
    focused: bool,
    maximized: bool,
    corner_radius: i32,
    hovered_button: Option<SsdButton>,
) -> Vec<u8> {
    let height = SsdLayout::TITLEBAR_HEIGHT;
    let Ok(w_usize) = usize::try_from(width) else {
        return Vec::new();
    };
    let Ok(h_usize) = usize::try_from(height) else {
        return Vec::new();
    };
    let Some(byte_len) = w_usize
        .checked_mul(h_usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return Vec::new();
    };

    let mut pixels = vec![0_u8; byte_len];
    let bg = if focused {
        TITLEBAR_BG_FOCUSED
    } else {
        TITLEBAR_BG_UNFOCUSED
    };
    let radius = if maximized {
        0.0_f32
    } else {
        (corner_radius.max(0) as f32)
            .min(height as f32)
            .min(width as f32 * 0.5)
    };

    // 1. Fill background with anti-aliased top-left & top-right rounded corners.
    fill_titlebar_background(&mut pixels, w_usize, h_usize, bg, radius);

    // 2. Subtle `1px` bottom separator hairline (`rgba(255, 255, 255, 0.06)`).
    if h_usize > 0 {
        let sep_y = h_usize - 1;
        for x in 0..w_usize {
            blend_over_premul(
                &mut pixels,
                w_usize,
                x,
                sep_y,
                [255, 255, 255],
                SEPARATOR_ALPHA,
            );
        }
    }

    // 3. Compute exact button rects from `gwm-core::SsdLayout` (relative to titlebar origin).
    let mode = if maximized {
        WindowMode::Maximized
    } else {
        WindowMode::Floating(LogicalRect::new(0, 0, width, height + 100))
    };
    let layout = SsdLayout::compute(LogicalRect::new(0, 0, width, height + 100), true, mode);

    // 4. Draw right-aligned vector buttons + rounded hover pills.
    let mut leftmost_button_x = width as f32;
    for (button, rect_opt) in [
        (SsdButton::Minimize, layout.minimize_rect),
        (SsdButton::Maximize, layout.maximize_rect),
        (SsdButton::Close, layout.close_rect),
    ] {
        let Some(rect) = rect_opt else {
            continue;
        };
        leftmost_button_x = leftmost_button_x.min(rect.x as f32);
        let hovered = hovered_button == Some(button);
        draw_titlebar_button(
            &mut pixels,
            w_usize,
            h_usize,
            rect,
            button,
            focused,
            maximized,
            hovered,
            radius,
        );
    }

    // 5. Render crisp left-aligned title text, cleanly elided before the buttons.
    let text_max_x = (leftmost_button_x - TITLE_RIGHT_GAP_PX).max(TITLE_LEFT_PADDING_PX);
    let text_color = if focused {
        TITLE_TEXT_FOCUSED
    } else {
        TITLE_TEXT_UNFOCUSED
    };
    if !title.is_empty() && text_max_x > TITLE_LEFT_PADDING_PX + 8.0 {
        draw_elided_title(
            &mut pixels,
            w_usize,
            h_usize,
            title_font,
            title,
            TITLE_LEFT_PADDING_PX,
            text_max_x,
            text_color,
            radius,
        );
    }

    pixels
}

/// Computes the top-rounded corner alpha coverage `[0.0, 1.0]` for pixel center `(px, py)` inside
/// a `w x h` titlebar with top-left and top-right corner radius `r`.
#[must_use]
fn top_corner_coverage(px: f32, py: f32, w: f32, r: f32) -> f32 {
    if r <= 0.0 || py >= r {
        return 1.0;
    }
    if px < r {
        let dx = r - px;
        let dy = r - py;
        let dist = dx.hypot(dy) - r;
        return (0.5 - dist).clamp(0.0, 1.0);
    }
    if px > w - r {
        let dx = px - (w - r);
        let dy = r - py;
        let dist = dx.hypot(dy) - r;
        return (0.5 - dist).clamp(0.0, 1.0);
    }
    1.0
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn fill_titlebar_background(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    bg: [u8; 3],
    radius: f32,
) {
    let wf = width as f32;
    for y in 0..height {
        let py = y as f32 + 0.5;
        let row_base = y * width * 4;
        for x in 0..width {
            let px = x as f32 + 0.5;
            let cov = top_corner_coverage(px, py, wf, radius);
            if cov <= 0.0 {
                continue;
            }
            let idx = row_base + x * 4;
            let a = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            let r = (f32::from(bg[0]) * cov).round().clamp(0.0, 255.0) as u8;
            let g = (f32::from(bg[1]) * cov).round().clamp(0.0, 255.0) as u8;
            let b = (f32::from(bg[2]) * cov).round().clamp(0.0, 255.0) as u8;
            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }
}

/// Blends straight RGB `color` at `src_alpha` over the premultiplied `Argb8888` pixel at `(x, y)`,
/// respecting the pixel's existing mask alpha (so anti-aliased top corners never leak).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blend_over_premul(
    pixels: &mut [u8],
    width: usize,
    x: usize,
    y: usize,
    color: [u8; 3],
    src_alpha: f32,
) {
    let sa = src_alpha.clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let idx = (y * width + x) * 4;
    if idx + 3 >= pixels.len() {
        return;
    }
    let dst_a = f32::from(pixels[idx + 3]) / 255.0;
    if dst_a <= 0.0 {
        return;
    }
    // Mask source coverage by destination corner coverage so rounded corners stay spotless.
    let eff_a = sa * dst_a;
    let inv = 1.0 - sa;
    let out_b = f32::from(color[2]) * eff_a + f32::from(pixels[idx]) * inv;
    let out_g = f32::from(color[1]) * eff_a + f32::from(pixels[idx + 1]) * inv;
    let out_r = f32::from(color[0]) * eff_a + f32::from(pixels[idx + 2]) * inv;
    pixels[idx] = out_b.round().clamp(0.0, 255.0) as u8;
    pixels[idx + 1] = out_g.round().clamp(0.0, 255.0) as u8;
    pixels[idx + 2] = out_r.round().clamp(0.0, 255.0) as u8;
}

/// Analytic signed distance from `p` to a rounded box centered at `(0, 0)` with `half_size` and `r`.
#[must_use]
fn sdf_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - r
}

/// Analytic distance from point `p` to line segment `a -> b`.
#[must_use]
fn dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let t = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * t).hypot(pay - bay * t)
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn draw_titlebar_button(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    rect: LogicalRect,
    button: SsdButton,
    focused: bool,
    maximized: bool,
    hovered: bool,
    _corner_radius: f32,
) {
    let w_i32 = i32::try_from(width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    let x0 = usize::try_from(rect.x.max(0)).unwrap_or(0);
    let y0 = usize::try_from(rect.y.max(0)).unwrap_or(0);
    let x1 = usize::try_from(rect.right().clamp(0, w_i32)).unwrap_or(0);
    let y1 = usize::try_from(rect.bottom().clamp(0, h_i32)).unwrap_or(0);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;

    // 1. Rounded hover pill (`28x24px`, `6px` radius) inside the `36x32` hit zone.
    if hovered {
        let (pill_rgb, pill_alpha) = match button {
            SsdButton::Close => (ICON_HOVER_CLOSE, HOVER_PILL_CLOSE_ALPHA),
            SsdButton::Minimize | SsdButton::Maximize => {
                ([255, 255, 255], HOVER_PILL_NEUTRAL_ALPHA)
            }
        };
        let hx = (rect.w as f32 * 0.5 - 4.0).max(4.0);
        let hy = (rect.h as f32 * 0.5 - 4.0).max(4.0);
        let pr = 6.0_f32.min(hx).min(hy);

        for y in y0..y1 {
            let py = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let px = x as f32 + 0.5 - cx;
                let d = sdf_rounded_box(px, py, hx, hy, pr);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over_premul(pixels, width, x, y, pill_rgb, cov * pill_alpha);
                }
            }
        }
    }

    // 2. Crisp anti-aliased `1.5px` vector icon.
    let icon_rgb = if hovered {
        match button {
            SsdButton::Close => ICON_HOVER_CLOSE,
            SsdButton::Minimize | SsdButton::Maximize => ICON_HOVER_NEUTRAL,
        }
    } else if focused {
        ICON_FOCUSED
    } else {
        ICON_UNFOCUSED
    };

    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        for x in x0..x1 {
            let px = x as f32 + 0.5 - cx;
            let cov = match button {
                SsdButton::Minimize => {
                    let d = dist_point_to_segment(px, py, -5.0, 0.5, 5.0, 0.5) - 0.72;
                    (0.5 - d).clamp(0.0, 1.0)
                }
                SsdButton::Maximize if !maximized => {
                    let d_box = sdf_rounded_box(px, py, 4.5, 4.5, 1.3);
                    let d_stroke = d_box.abs() - 0.72;
                    (0.5 - d_stroke).clamp(0.0, 1.0)
                }
                SsdButton::Maximize => {
                    // Restore icon: front `7x7` rounded square + offset back L-frame.
                    let front = sdf_rounded_box(px + 1.0, py - 1.0, 3.4, 3.4, 1.0);
                    let front_stroke = (0.5 - (front.abs() - 0.65)).clamp(0.0, 1.0);
                    let back = sdf_rounded_box(px - 1.2, py + 1.2, 3.4, 3.4, 1.0);
                    let outside_front = (front - 0.5).clamp(0.0, 1.0);
                    let back_stroke = (0.5 - (back.abs() - 0.65)).clamp(0.0, 1.0) * outside_front;
                    front_stroke.max(back_stroke)
                }
                SsdButton::Close => {
                    let d1 = dist_point_to_segment(px, py, -4.2, -4.2, 4.2, 4.2) - 0.75;
                    let d2 = dist_point_to_segment(px, py, -4.2, 4.2, 4.2, -4.2) - 0.75;
                    (0.5 - d1.min(d2)).clamp(0.0, 1.0)
                }
            };
            if cov > 0.0 {
                blend_over_premul(pixels, width, x, y, icon_rgb, cov);
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn draw_elided_title(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    title_font: &TitleFont,
    title: &str,
    start_x: f32,
    max_x: f32,
    color: [u8; 3],
    _corner_radius: f32,
) {
    let Some(ref font) = title_font.font else {
        draw_bitmap_fallback_title(pixels, width, height, title, start_x, max_x, color);
        return;
    };

    let scale = PxScale::from(TITLE_FONT_PX_SCALE);
    let scaled = font.as_scaled(scale);
    let ellipsis_id = font.glyph_id('…');
    let ellipsis_advance = scaled.h_advance(ellipsis_id);

    // Measure and elide cleanly with `…` if title exceeds available horizontal span.
    let mut glyphs: Vec<(GlyphId, f32)> = Vec::new();
    let mut pen_x = start_x;
    let mut prev: Option<GlyphId> = None;
    let mut truncated = false;

    for ch in title.chars() {
        let gid = font.glyph_id(ch);
        let kern = prev.map_or(0.0, |p| scaled.kern(p, gid));
        let adv = scaled.h_advance(gid);
        if pen_x + kern + adv > max_x {
            truncated = true;
            break;
        }
        pen_x += kern;
        glyphs.push((gid, pen_x));
        pen_x += adv;
        prev = Some(gid);
    }

    if truncated {
        while let Some((gid, gx)) = glyphs.last().copied() {
            let kern_to_ellipsis = scaled.kern(gid, ellipsis_id);
            let next_end = gx + scaled.h_advance(gid) + kern_to_ellipsis + ellipsis_advance;
            if next_end <= max_x {
                break;
            }
            glyphs.pop();
        }
        let ex = glyphs.last().map_or(start_x, |&(gid, gx)| {
            gx + scaled.h_advance(gid) + scaled.kern(gid, ellipsis_id)
        });
        if ex + ellipsis_advance <= max_x {
            glyphs.push((ellipsis_id, ex));
        }
    }

    // Optically center baseline inside the `32px` titlebar using ascent + descent.
    let baseline_y = ((height as f32) + scaled.ascent() + scaled.descent()) * 0.5 - 0.5;

    for (gid, gx) in glyphs {
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(gx, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|rx, ry, cov| {
                if cov <= 0.01 {
                    return;
                }
                let px = bounds.min.x as i32 + rx.cast_signed();
                let py = bounds.min.y as i32 + ry.cast_signed();
                if px >= 0
                    && py >= 0
                    && (px as usize) < width
                    && (py as usize) < height
                    && (px as f32) < max_x
                {
                    blend_over_premul(pixels, width, px as usize, py as usize, color, cov);
                }
            });
        }
    }
}

/// Minimal crisp 5x7 ASCII bitmap fallback used only when no system TrueType/OpenType font exists.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn draw_bitmap_fallback_title(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    title: &str,
    start_x: f32,
    max_x: f32,
    color: [u8; 3],
) {
    let mut x = start_x.round() as i32;
    let max_i = max_x.floor() as i32;
    let h_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    let y0 = (h_i32 - 7) / 2;

    for ch in title.chars() {
        if x + 6 > max_i {
            break;
        }
        let rows = fallback_glyph_5x7(ch);
        for (ry, bits) in rows.iter().enumerate() {
            let py = y0 + i32::try_from(ry).unwrap_or(0);
            if py < 0 || py as usize >= height {
                continue;
            }
            for rx in 0..5_i32 {
                if (bits & (1_u8 << (4 - rx))) != 0 {
                    let px = x + rx;
                    if px >= 0 && (px as usize) < width {
                        blend_over_premul(pixels, width, px as usize, py as usize, color, 0.92);
                    }
                }
            }
        }
        x += 6;
    }
}

/// Compact 5x7 glyph bitmap for ASCII fallback rendering when no system font file is available.
const fn fallback_glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        ' ' => [0, 0, 0, 0, 0, 0, 0],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        '.' => [0, 0, 0, 0, 0, 0b00100, 0b00100],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' | '0' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10101, 0b11011, 0b10001,
        ],
        _ => [
            0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
        ],
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp))]
mod tests {
    use super::*;

    fn pixel_at(buf: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * width + x) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    #[test]
    fn titlebar_rasterizer_rounds_top_corners_when_floating_and_keeps_sharp_when_maximized() {
        let font = TitleFont::load_system();
        let w_i32 = 480_i32;
        let w = 480_usize;
        let h = usize::try_from(SsdLayout::TITLEBAR_HEIGHT).unwrap_or(32);

        // Floating titlebar: top-left (0, 0) & top-right (w-1, 0) are transparent;
        // interior background pixel matches `#0D0D10` (`[0x10, 0x0D, 0x0D, 0xFF]`).
        let floating = render_titlebar_pixels(
            &font,
            w_i32,
            "Slack — Engineering",
            true,
            false,
            SsdLayout::CORNER_RADIUS,
            None,
        );
        assert_eq!(floating.len(), w * h * 4);
        assert_eq!(pixel_at(&floating, w, 0, 0)[3], 0);
        assert_eq!(pixel_at(&floating, w, w - 1, 0)[3], 0);
        assert_eq!(pixel_at(&floating, w, 240, 16), [0x10, 0x0D, 0x0D, 0xFF]);
        // Bottom-left corner is square (joins seamlessly with window content).
        assert_eq!(pixel_at(&floating, w, 0, h - 1)[3], 0xFF);

        // Maximized titlebar: top-left (0, 0) is opaque (0px corner radius).
        let maximized = render_titlebar_pixels(
            &font,
            w_i32,
            "Slack — Engineering",
            true,
            true,
            SsdLayout::CORNER_RADIUS,
            None,
        );
        assert_eq!(pixel_at(&maximized, w, 0, 0)[3], 0xFF);
        assert_eq!(pixel_at(&maximized, w, w - 1, 0)[3], 0xFF);
    }

    #[test]
    fn titlebar_close_hover_draws_red_pill_and_unfocused_dims_background() {
        let font = TitleFont::bitmap_only();
        let w_i32 = 320_i32;
        let w = 320_usize;
        let idle = render_titlebar_pixels(
            &font,
            w_i32,
            "Terminal",
            false,
            false,
            SsdLayout::CORNER_RADIUS,
            None,
        );
        // Unfocused background is `#09090C` (`[0x0C, 0x09, 0x09, 0xFF]`).
        assert_eq!(pixel_at(&idle, w, 150, 16), [0x0C, 0x09, 0x09, 0xFF]);

        let hovered_close = render_titlebar_pixels(
            &font,
            w_i32,
            "Terminal",
            true,
            false,
            SsdLayout::CORNER_RADIUS,
            Some(SsdButton::Close),
        );
        // Close button rect sits at right edge minus 4px inset (`w - 40 .. w - 4`), center `w - 22`.
        // Pick a pixel inside the close pill away from the `x` stroke: `(w - 30, 8)`.
        let px = pixel_at(&hovered_close, w, w - 30, 8);
        // Red channel (`px[2]`) must exceed blue channel (`px[0]`) because of `#FF5F6D` pill tint.
        assert!(
            px[2] > px[0] + 20,
            "expected red close-hover tint, got {px:?}"
        );
    }

    #[test]
    fn compute_frame_y_params_distinguishes_normal_and_flipped_projections() {
        // Transform::Normal (`udev` / `screencopy`): `m11 = +2 / 1440`.
        let mut normal_proj = [0.0_f32; 9];
        normal_proj[0] = 2.0 / 2560.0;
        normal_proj[4] = 2.0 / 1440.0;
        let (h_norm, flip_norm) = compute_frame_y_params(&normal_proj);
        assert!((h_norm - 1440.0).abs() < 1e-3);
        assert_eq!(flip_norm, 0.0);

        // Transform::Flipped180 (`winit`): `m11 = -2 / 720`.
        let mut flipped_proj = [0.0_f32; 9];
        flipped_proj[0] = 2.0 / 2240.0;
        flipped_proj[4] = -2.0 / 720.0;
        let (h_flip, flip_flag) = compute_frame_y_params(&flipped_proj);
        assert!((h_flip - 720.0).abs() < 1e-3);
        assert_eq!(flip_flag, 1.0);
    }

    #[test]
    fn perimeter_border_layout_leaves_window_interior_completely_untouched() {
        let area = Rectangle::new((100, 50).into(), (800, 600).into());
        let layout = compute_perimeter_border_layout(area, 10, 1);

        assert_eq!(
            layout.top_cap,
            Rectangle::new((100, 50).into(), (800, 10).into())
        );
        assert_eq!(
            layout.bottom_cap,
            Some(Rectangle::new((100, 640).into(), (800, 10).into()))
        );
        assert_eq!(
            layout.left_side,
            Some(Rectangle::new((100, 60).into(), (1, 580).into()))
        );
        assert_eq!(
            layout.right_side,
            Some(Rectangle::new((899, 60).into(), (1, 580).into()))
        );

        // Interior point `(500, 350)` is strictly outside all 4 perimeter border pieces.
        let interior = Point::new(500, 350);
        assert!(!layout.top_cap.contains(interior));
        assert!(!layout.bottom_cap.is_some_and(|r| r.contains(interior)));
        assert!(!layout.left_side.is_some_and(|r| r.contains(interior)));
        assert!(!layout.right_side.is_some_and(|r| r.contains(interior)));
    }

    #[test]
    fn rounded_corner_non_opaque_rects_preserve_opaque_interior_and_exclude_corners() {
        let clip = Rectangle::new((0, 0).into(), (1000, 800).into());
        let corners = rounded_corner_non_opaque_rects((0, 0).into(), clip, 10.0, 10.0);
        assert_eq!(corners.len(), 4);

        let opaque = Rectangle::subtract_rects_many([clip], corners);
        // Center of window remains strictly opaque; top-left & bottom-right corners do not.
        assert!(opaque.iter().any(|r| r.contains(Point::new(500, 400))));
        assert!(!opaque.iter().any(|r| r.contains(Point::new(2, 2))));
        assert!(!opaque.iter().any(|r| r.contains(Point::new(998, 798))));

        // SSD content (top_radius = 0, bottom_radius = 10) excludes only bottom 2 corners.
        let ssd_corners = rounded_corner_non_opaque_rects((0, 0).into(), clip, 0.0, 10.0);
        assert_eq!(ssd_corners.len(), 2);
    }
}
