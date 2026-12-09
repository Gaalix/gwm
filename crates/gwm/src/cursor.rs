//! Compositor-side cursor subsystem: `wl_pointer::set_cursor`, `wp_cursor_shape_v1`,
//! `XCursor` theme loading with procedural fallback, and cached GLES render-buffer upload.

use std::collections::HashMap;
use std::env;
use std::fs;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Scale, Size, Transform};
use smithay::wayland::compositor::with_states;
use tracing::{debug, info, trace, warn};
use xcursor::CursorTheme;
use xcursor::parser::{Image as XCursorImage, parse_xcursor};

/// Default `XCursor` theme used when `XCURSOR_THEME` is unset or empty.
pub(crate) const DEFAULT_XCURSOR_THEME: &str = "Adwaita";
/// Default nominal cursor size in logical pixels when `XCURSOR_SIZE` is unset or invalid.
pub(crate) const DEFAULT_XCURSOR_SIZE: u32 = 24;
const MIN_XCURSOR_SIZE: u32 = 8;
const MAX_XCURSOR_SIZE: u32 = 128;

/// Crisp 16x24 fallback pointer arrow (`.` = transparent, `#` = `#0D0D10` outline, `@` = `#F4F6FA` fill).
/// Hotspot sits at `(1, 1)` on the pointer tip.
const FALLBACK_ARROW_WIDTH: u32 = 16;
const FALLBACK_ARROW_HEIGHT: u32 = 24;
const FALLBACK_ARROW_HOTSPOT: (u32, u32) = (1, 1);
const FALLBACK_ARROW_BITMAP: [&str; 24] = [
    "##..............",
    "#@#.............",
    "#@@#............",
    "#@@@#...........",
    "#@@@@#..........",
    "#@@@@@#.........",
    "#@@@@@@#........",
    "#@@@@@@@#.......",
    "#@@@@@@@@#......",
    "#@@@@@@@@@#.....",
    "#@@@@@@@@@@#....",
    "#@@@@@@@@@@@#...",
    "#@@@@@@@@@@@@#..",
    "#@@@@@@@@@@@@@#.",
    "#@@@@@@########.",
    "#@@@@@@#........",
    "#@@##@@@#.......",
    "#@#.#@@@#.......",
    "##...#@@@#......",
    ".....#@@@#......",
    "......#@@@#.....",
    "......#@@@#.....",
    ".......###......",
    "................",
];

/// Single frame of a themed or procedural cursor backed by a cached [`MemoryRenderBuffer`].
///
/// Smithay's [`MemoryRenderBuffer`] lazily imports its `GlesTexture` once per renderer
/// context and reuses it on every subsequent frame with zero per-frame GPU uploads.
#[derive(Clone, Debug)]
struct CursorFrame {
    buffer: MemoryRenderBuffer,
    hotspot: Point<i32, Logical>,
    #[cfg(test)]
    size: (u32, u32),
    delay_ms: u32,
}

/// Cached themed (or fallback) cursor consisting of one or more animation frames.
#[derive(Clone, Debug)]
struct CachedCursor {
    frames: Vec<CursorFrame>,
    total_duration_ms: u32,
    is_fallback: bool,
}

impl CachedCursor {
    fn from_frames(frames: Vec<CursorFrame>, is_fallback: bool) -> Option<Self> {
        if frames.is_empty() {
            return None;
        }
        let total_duration_ms = if frames.len() > 1 {
            frames.iter().fold(0_u32, |acc, frame| {
                acc.saturating_add(frame.delay_ms.max(1))
            })
        } else {
            0
        };
        Some(Self {
            frames,
            total_duration_ms,
            is_fallback,
        })
    }

    fn is_animated(&self) -> bool {
        self.frames.len() > 1 && self.total_duration_ms > 0
    }

    fn frame_at(&self, elapsed_ms: u32) -> Option<&CursorFrame> {
        if self.frames.is_empty() {
            return None;
        }
        if !self.is_animated() {
            return self.frames.first();
        }
        let target = elapsed_ms % self.total_duration_ms;
        let mut cursor_ms = 0_u32;
        for frame in &self.frames {
            cursor_ms = cursor_ms.saturating_add(frame.delay_ms.max(1));
            if target < cursor_ms {
                return Some(frame);
            }
        }
        self.frames.last()
    }
}

/// Raw cursor image buffer, dimensions, and hotspot for `X11Wm::set_cursor`.
///
/// Both `XCursor` files (`xcursor::parser::Image::pixels_rgba`) and X11 `XRender` depth-32
/// (`PictStandardARGB32`) use premultiplied little-endian 32-bit `0xAARRGGBB` (`[B, G, R, A]`
/// bytes in memory on little-endian hosts).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct X11CursorImage {
    pub(crate) pixels: Vec<u8>,
    pub(crate) size: Size<u16, Logical>,
    pub(crate) hotspot: Point<u16, Logical>,
}

/// Active cursor status and lazily cached `XCursor` theme assets.
///
/// Designed for the 240 Hz render hot path: after the first render of a [`CursorIcon`],
/// both its parsed frames and its uploaded `GlesTexture` stay resident in memory with
/// zero per-frame disk I/O or heap allocations.
pub(crate) struct CursorState {
    status: CursorImageStatus,
    theme_name: String,
    nominal_size: u32,
    theme: CursorTheme,
    cache: HashMap<CursorIcon, CachedCursor>,
    fallback: CachedCursor,
    default_x11_image: X11CursorImage,
}

impl CursorState {
    /// Initializes cursor state from `XCURSOR_THEME` and `XCURSOR_SIZE`
    /// (defaulting to `Adwaita` at `24px`, with a procedural arrow fallback).
    pub(crate) fn new_from_env() -> Self {
        let theme_name = env::var("XCURSOR_THEME")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| String::from(DEFAULT_XCURSOR_THEME));
        let nominal_size = parse_cursor_size(env::var("XCURSOR_SIZE").ok().as_deref());
        Self::new(theme_name, nominal_size)
    }

    /// Initializes cursor state for an explicit theme name and nominal pixel size.
    pub(crate) fn new(theme_name: impl Into<String>, nominal_size: u32) -> Self {
        let theme_name = theme_name.into();
        let nominal_size = nominal_size.clamp(MIN_XCURSOR_SIZE, MAX_XCURSOR_SIZE);
        let theme = CursorTheme::load(&theme_name);
        let fallback = build_procedural_fallback_cursor();
        let default_x11_image = load_default_x11_cursor_image(&theme, nominal_size);

        let mut state = Self {
            status: CursorImageStatus::default_named(),
            theme_name,
            nominal_size,
            theme,
            cache: HashMap::with_capacity(16),
            fallback,
            default_x11_image,
        };

        // Pre-warm the default cursor at startup so the very first frame never touches disk.
        let default_cursor = state.load_or_fallback(CursorIcon::Default);
        let used_fallback = default_cursor.is_fallback;
        state.cache.insert(CursorIcon::Default, default_cursor);
        info!(
            theme = %state.theme_name,
            size = state.nominal_size,
            used_fallback,
            "initialized cursor theme"
        );
        state
    }

    /// Returns the active `XCursor` theme name (for `X11Wm::set_xsettings` and diagnostics).
    #[must_use]
    pub(crate) fn theme_name(&self) -> &str {
        &self.theme_name
    }

    /// Returns the active nominal `XCursor` size in logical pixels.
    #[must_use]
    pub(crate) const fn nominal_size(&self) -> u32 {
        self.nominal_size
    }

    /// Returns the preloaded default cursor pixel buffer, size, and hotspot for `X11Wm::set_cursor`.
    #[must_use]
    pub(crate) const fn default_x11_cursor(&self) -> &X11CursorImage {
        &self.default_x11_image
    }

    /// Returns the currently active [`CursorImageStatus`].
    #[allow(dead_code)] // Public subsystem API consumed by tests and upcoming backends.
    pub(crate) const fn status(&self) -> &CursorImageStatus {
        &self.status
    }

    /// Updates the active [`CursorImageStatus`] in response to `wl_pointer::set_cursor`
    /// or `wp_cursor_shape_v1`.
    pub(crate) fn set_status(&mut self, status: CursorImageStatus) {
        if self.status != status {
            trace!(?status, "updated cursor image status");
            self.status = status;
        }
    }

    /// Reverts a dead client cursor [`WlSurface`] back to the default themed cursor.
    pub(crate) fn refresh(&mut self) {
        if let CursorImageStatus::Surface(ref surface) = self.status
            && !surface.alive()
        {
            debug!("client cursor surface died; reverting to default themed cursor");
            self.status = CursorImageStatus::default_named();
        }
    }

    /// Returns the live client cursor [`WlSurface`], if a client surface cursor is active.
    pub(crate) fn active_surface(&self) -> Option<&WlSurface> {
        match &self.status {
            CursorImageStatus::Surface(surface) if surface.alive() => Some(surface),
            _ => None,
        }
    }

    /// Returns `true` when the active themed cursor has multiple animation frames.
    pub(crate) fn is_animated(&self) -> bool {
        match self.status {
            CursorImageStatus::Named(icon) => {
                self.cache.get(&icon).is_some_and(CachedCursor::is_animated)
            }
            CursorImageStatus::Hidden | CursorImageStatus::Surface(_) => false,
        }
    }

    /// Appends cursor render elements in output-local physical coordinates for a pointer
    /// positioned at `pointer_local` (relative to the target output or canvas origin).
    pub(crate) fn push_render_elements<E>(
        &mut self,
        renderer: &mut GlesRenderer,
        pointer_local: Point<f64, Logical>,
        scale: Scale<f64>,
        elapsed_ms: u32,
        out: &mut Vec<E>,
    ) where
        E: From<WaylandSurfaceRenderElement<GlesRenderer>>
            + From<MemoryRenderBufferRenderElement<GlesRenderer>>,
    {
        self.refresh();

        match &self.status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let hotspot = read_surface_hotspot(surface);
                let origin_logical = Point::<f64, Logical>::new(
                    pointer_local.x - f64::from(hotspot.x),
                    pointer_local.y - f64::from(hotspot.y),
                );
                let origin_physical: Point<i32, _> =
                    origin_logical.to_physical_precise_round(scale);
                let surface_elements: Vec<E> = render_elements_from_surface_tree(
                    renderer,
                    surface,
                    origin_physical,
                    scale,
                    1.0,
                    Kind::Cursor,
                );
                out.extend(surface_elements);
            }
            CursorImageStatus::Named(icon) => {
                let icon = *icon;
                let cached = self.cached_cursor_mut(icon);
                let Some(frame) = cached.frame_at(elapsed_ms) else {
                    return;
                };
                let origin_logical = Point::<f64, Logical>::new(
                    pointer_local.x - f64::from(frame.hotspot.x),
                    pointer_local.y - f64::from(frame.hotspot.y),
                );
                let origin_physical: Point<i32, _> =
                    origin_logical.to_physical_precise_round(scale);
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    origin_physical.to_f64(),
                    &frame.buffer,
                    Some(1.0),
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    Ok(element) => out.push(E::from(element)),
                    Err(err) => {
                        warn!(?err, ?icon, "failed to upload cursor render buffer");
                    }
                }
            }
        }
    }

    fn cached_cursor_mut(&mut self, icon: CursorIcon) -> &CachedCursor {
        if !self.cache.contains_key(&icon) {
            let loaded = self.load_or_fallback(icon);
            self.cache.insert(icon, loaded);
        }
        self.cache.get(&icon).unwrap_or(&self.fallback)
    }

    fn load_or_fallback(&self, icon: CursorIcon) -> CachedCursor {
        if let Some(loaded) = load_icon_from_theme(&self.theme, icon, self.nominal_size) {
            return loaded;
        }
        if icon != CursorIcon::Default {
            if let Some(default_cached) = self.cache.get(&CursorIcon::Default) {
                return default_cached.clone();
            }
            if let Some(loaded_default) =
                load_icon_from_theme(&self.theme, CursorIcon::Default, self.nominal_size)
            {
                return loaded_default;
            }
        }
        self.fallback.clone()
    }
}

/// Parses `XCURSOR_SIZE`, falling back to [`DEFAULT_XCURSOR_SIZE`] and clamping to a safe range.
pub(crate) fn parse_cursor_size(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .map_or(DEFAULT_XCURSOR_SIZE, |v| {
            v.clamp(MIN_XCURSOR_SIZE, MAX_XCURSOR_SIZE)
        })
}

/// Clamps an `XCursor` hotspot `(xhot, yhot)` to valid logical pixel coordinates inside
/// `[0..width, 0..height]` without overflowing `i32`.
pub(crate) fn clamp_hotspot(xhot: u32, yhot: u32, width: u32, height: u32) -> Point<i32, Logical> {
    if width == 0 || height == 0 {
        return Point::new(0, 0);
    }
    let max_x = width.saturating_sub(1);
    let max_y = height.saturating_sub(1);
    let x = i32::try_from(xhot.min(max_x)).unwrap_or(0);
    let y = i32::try_from(yhot.min(max_y)).unwrap_or(0);
    Point::new(x, y)
}

/// Selects all animation frames from `images` whose nominal `size` is closest to `target_size`.
fn select_images_for_size(images: Vec<XCursorImage>, target_size: u32) -> Vec<XCursorImage> {
    let Some(best_size) = images
        .iter()
        .filter(|img| img.width > 0 && img.height > 0)
        .min_by_key(|img| (img.size.abs_diff(target_size), std::cmp::Reverse(img.size)))
        .map(|img| img.size)
    else {
        return Vec::new();
    };

    images
        .into_iter()
        .filter(|img| img.size == best_size && img.width > 0 && img.height > 0)
        .collect()
}

/// Extra CSS/Wayland and legacy X11/macOS/KDE cursor-name aliases consulted after
/// `CursorIcon::name()` and `CursorIcon::alt_names()` so every Wayland `wp_cursor_shape_v1`
/// state resolves cleanly in third-party `XCursor` themes (such as `macOS-White`, `WhiteSur`,
/// or `Bibata`).
#[must_use]
pub(crate) const fn extra_cursor_aliases(icon: CursorIcon) -> &'static [&'static str] {
    match icon {
        CursorIcon::Default => &["left_ptr", "arrow", "top_left_arrow", "default"],
        CursorIcon::ContextMenu => &["context-menu", "left_ptr", "default"],
        CursorIcon::Help => &["help", "question_arrow", "whats_this", "left_ptr_help"],
        CursorIcon::Pointer => &["pointer", "hand2", "pointing_hand", "hand1", "hand"],
        CursorIcon::Progress => &["progress", "left_ptr_watch", "half-busy", "wait", "watch"],
        CursorIcon::Wait => &["wait", "watch", "progress", "left_ptr_watch"],
        CursorIcon::Cell => &["cell", "plus", "crosshair", "tcross"],
        CursorIcon::Crosshair => &["crosshair", "cross", "tcross", "cross_reverse", "plus"],
        CursorIcon::Text => &["text", "xterm", "ibeam"],
        CursorIcon::VerticalText => &["vertical-text", "text", "xterm", "ibeam"],
        CursorIcon::Alias => &["alias", "dnd-link", "link"],
        CursorIcon::Copy => &["copy", "dnd-copy", "plus"],
        CursorIcon::Move => &["move", "fleur", "all-scroll", "size_all", "dnd-move"],
        CursorIcon::NoDrop => &[
            "no-drop",
            "dnd-no-drop",
            "not-allowed",
            "crossed_circle",
            "forbidden",
            "circle",
        ],
        CursorIcon::NotAllowed => &[
            "not-allowed",
            "crossed_circle",
            "forbidden",
            "no-drop",
            "dnd-no-drop",
            "circle",
        ],
        CursorIcon::Grab => &["grab", "openhand", "hand1", "hand", "dnd-none"],
        CursorIcon::Grabbing => &["grabbing", "closedhand", "dnd-move", "move", "fleur"],
        CursorIcon::AllScroll => &["all-scroll", "size_all", "fleur", "move"],
        CursorIcon::AllResize => &["all-resize", "move", "fleur", "size_all", "all-scroll"],
        CursorIcon::ZoomIn => &["zoom-in", "zoom_in", "plus"],
        CursorIcon::ZoomOut => &["zoom-out", "zoom_out"],
        CursorIcon::DndAsk => &["dnd-ask", "copy", "question_arrow", "help"],
        resize => extra_resize_cursor_aliases(resize),
    }
}

const fn extra_resize_cursor_aliases(icon: CursorIcon) -> &'static [&'static str] {
    match icon {
        CursorIcon::EResize => &[
            "e-resize",
            "right_side",
            "ew-resize",
            "sb_h_double_arrow",
            "h_double_arrow",
            "size_hor",
        ],
        CursorIcon::WResize => &[
            "w-resize",
            "left_side",
            "ew-resize",
            "sb_h_double_arrow",
            "h_double_arrow",
            "size_hor",
        ],
        CursorIcon::NResize => &[
            "n-resize",
            "top_side",
            "ns-resize",
            "sb_v_double_arrow",
            "v_double_arrow",
            "size_ver",
        ],
        CursorIcon::SResize => &[
            "s-resize",
            "bottom_side",
            "ns-resize",
            "sb_v_double_arrow",
            "v_double_arrow",
            "size_ver",
        ],
        CursorIcon::NeResize => &[
            "ne-resize",
            "top_right_corner",
            "nesw-resize",
            "fd_double_arrow",
            "size_bdiag",
        ],
        CursorIcon::SwResize => &[
            "sw-resize",
            "bottom_left_corner",
            "nesw-resize",
            "fd_double_arrow",
            "size_bdiag",
        ],
        CursorIcon::NwResize => &[
            "nw-resize",
            "top_left_corner",
            "nwse-resize",
            "bd_double_arrow",
            "size_fdiag",
        ],
        CursorIcon::SeResize => &[
            "se-resize",
            "bottom_right_corner",
            "nwse-resize",
            "bd_double_arrow",
            "size_fdiag",
        ],
        other => extra_bidirectional_resize_aliases(other),
    }
}

const fn extra_bidirectional_resize_aliases(icon: CursorIcon) -> &'static [&'static str] {
    match icon {
        CursorIcon::EwResize => &[
            "ew-resize",
            "sb_h_double_arrow",
            "h_double_arrow",
            "size_hor",
            "col-resize",
            "e-resize",
            "w-resize",
        ],
        CursorIcon::NsResize => &[
            "ns-resize",
            "sb_v_double_arrow",
            "v_double_arrow",
            "size_ver",
            "row-resize",
            "n-resize",
            "s-resize",
        ],
        CursorIcon::NeswResize => &[
            "nesw-resize",
            "fd_double_arrow",
            "size_bdiag",
            "ne-resize",
            "sw-resize",
            "top_right_corner",
            "bottom_left_corner",
        ],
        CursorIcon::NwseResize => &[
            "nwse-resize",
            "bd_double_arrow",
            "size_fdiag",
            "nw-resize",
            "se-resize",
            "top_left_corner",
            "bottom_right_corner",
        ],
        CursorIcon::ColResize => &[
            "col-resize",
            "split_h",
            "sb_h_double_arrow",
            "h_double_arrow",
            "ew-resize",
            "size_hor",
        ],
        CursorIcon::RowResize => &[
            "row-resize",
            "split_v",
            "sb_v_double_arrow",
            "v_double_arrow",
            "ns-resize",
            "size_ver",
        ],
        _ => &["left_ptr", "default"],
    }
}

fn load_icon_from_theme(
    theme: &CursorTheme,
    icon: CursorIcon,
    target_size: u32,
) -> Option<CachedCursor> {
    let icon_path = std::iter::once(icon.name())
        .chain(icon.alt_names().iter().copied())
        .chain(extra_cursor_aliases(icon).iter().copied())
        .find_map(|name| theme.load_icon(name))?;

    let bytes = fs::read(&icon_path).ok()?;
    let images = parse_xcursor(&bytes)?;
    let selected = select_images_for_size(images, target_size);
    let mut frames = Vec::with_capacity(selected.len());

    for img in selected {
        let Ok(w) = i32::try_from(img.width) else {
            continue;
        };
        let Ok(h) = i32::try_from(img.height) else {
            continue;
        };
        let expected_len = usize::try_from(img.width)
            .ok()
            .and_then(|uw| {
                usize::try_from(img.height)
                    .ok()
                    .and_then(|uh| uw.checked_mul(uh))
            })
            .and_then(|px| px.checked_mul(4));
        if expected_len != Some(img.pixels_rgba.len()) {
            continue;
        }

        // XCursor binary format stores little-endian 0xAARRGGBB (`[B, G, R, A]` in memory),
        // which `xcursor::parser` exposes verbatim in `pixels_rgba` and maps to `Fourcc::Argb8888`.
        let buffer = MemoryRenderBuffer::from_slice(
            &img.pixels_rgba,
            Fourcc::Argb8888,
            (w, h),
            1,
            Transform::Normal,
            None,
        );
        let hotspot = clamp_hotspot(img.xhot, img.yhot, img.width, img.height);
        frames.push(CursorFrame {
            buffer,
            hotspot,
            #[cfg(test)]
            size: (img.width, img.height),
            delay_ms: img.delay,
        });
    }

    CachedCursor::from_frames(frames, false)
}

/// Converts a parsed [`XCursorImage`] into an [`X11CursorImage`] suitable for `X11Wm::set_cursor`.
///
/// Rejects zero-area, oversized (`> u16::MAX`), or truncated pixel buffers, and clamps hotspots
/// strictly inside `[0..width, 0..height]`.
pub(crate) fn xcursor_image_to_x11(img: &XCursorImage) -> Option<X11CursorImage> {
    if img.width == 0 || img.height == 0 {
        return None;
    }
    let w = u16::try_from(img.width).ok()?;
    let h = u16::try_from(img.height).ok()?;
    let expected_len = usize::from(w).checked_mul(usize::from(h))?.checked_mul(4)?;
    if img.pixels_rgba.len() != expected_len {
        return None;
    }
    let clamped = clamp_hotspot(img.xhot, img.yhot, img.width, img.height);
    let hot_x = u16::try_from(clamped.x).unwrap_or(0);
    let hot_y = u16::try_from(clamped.y).unwrap_or(0);
    Some(X11CursorImage {
        pixels: img.pixels_rgba.clone(),
        size: Size::from((w, h)),
        hotspot: Point::from((hot_x, hot_y)),
    })
}

/// Loads the first matching frame of [`CursorIcon::Default`] from `theme` for `X11Wm::set_cursor`,
/// falling back to the built-in procedural arrow when the theme cannot be resolved.
fn load_default_x11_cursor_image(theme: &CursorTheme, target_size: u32) -> X11CursorImage {
    let loaded = std::iter::once(CursorIcon::Default.name())
        .chain(CursorIcon::Default.alt_names().iter().copied())
        .chain(extra_cursor_aliases(CursorIcon::Default).iter().copied())
        .find_map(|name| theme.load_icon(name))
        .and_then(|icon_path| fs::read(icon_path).ok())
        .and_then(|bytes| parse_xcursor(&bytes))
        .and_then(|images| {
            select_images_for_size(images, target_size)
                .iter()
                .find_map(xcursor_image_to_x11)
        });

    loaded.unwrap_or_else(build_procedural_fallback_x11_image)
}

/// Builds raw premultiplied little-endian ARGB8888 (`[B, G, R, A]`) pixels for the procedural arrow.
fn build_procedural_fallback_pixels() -> Vec<u8> {
    let mut pixels =
        Vec::with_capacity((FALLBACK_ARROW_WIDTH * FALLBACK_ARROW_HEIGHT * 4) as usize);

    for row in FALLBACK_ARROW_BITMAP {
        for ch in row.bytes() {
            // Premultiplied little-endian ARGB8888 (`[B, G, R, A]`):
            let bgra: [u8; 4] = match ch {
                b'#' => [0x10, 0x0D, 0x0D, 0xFF], // #0D0D10 dark outline
                b'@' => [0xFA, 0xF6, 0xF4, 0xFF], // #F4F6FA crisp white fill
                _ => [0x00, 0x00, 0x00, 0x00],    // transparent
            };
            pixels.extend_from_slice(&bgra);
        }
    }

    pixels
}

/// Builds an [`X11CursorImage`] from the procedural fallback arrow cursor.
fn build_procedural_fallback_x11_image() -> X11CursorImage {
    let w = u16::try_from(FALLBACK_ARROW_WIDTH).unwrap_or(16);
    let h = u16::try_from(FALLBACK_ARROW_HEIGHT).unwrap_or(24);
    let clamped = clamp_hotspot(
        FALLBACK_ARROW_HOTSPOT.0,
        FALLBACK_ARROW_HOTSPOT.1,
        FALLBACK_ARROW_WIDTH,
        FALLBACK_ARROW_HEIGHT,
    );
    X11CursorImage {
        pixels: build_procedural_fallback_pixels(),
        size: Size::from((w, h)),
        hotspot: Point::from((
            u16::try_from(clamped.x).unwrap_or(0),
            u16::try_from(clamped.y).unwrap_or(0),
        )),
    }
}

/// Builds a crisp, high-contrast procedural arrow cursor used when no `XCursor` theme file exists.
fn build_procedural_fallback_cursor() -> CachedCursor {
    let pixels = build_procedural_fallback_pixels();

    let w = i32::try_from(FALLBACK_ARROW_WIDTH).unwrap_or(16);
    let h = i32::try_from(FALLBACK_ARROW_HEIGHT).unwrap_or(24);
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (w, h),
        1,
        Transform::Normal,
        None,
    );
    let hotspot = clamp_hotspot(
        FALLBACK_ARROW_HOTSPOT.0,
        FALLBACK_ARROW_HOTSPOT.1,
        FALLBACK_ARROW_WIDTH,
        FALLBACK_ARROW_HEIGHT,
    );
    let frame = CursorFrame {
        buffer,
        hotspot,
        #[cfg(test)]
        size: (FALLBACK_ARROW_WIDTH, FALLBACK_ARROW_HEIGHT),
        delay_ms: 0,
    };

    CachedCursor {
        frames: vec![frame],
        total_duration_ms: 0,
        is_fallback: true,
    }
}

fn read_surface_hotspot(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
            .unwrap_or_default()
    })
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))]
mod tests {
    use super::*;

    fn synthetic_xcursor_image(size: u32, delay: u32) -> XCursorImage {
        let len = (size * size * 4) as usize;
        XCursorImage {
            size,
            width: size,
            height: size,
            xhot: 2,
            yhot: 3,
            delay,
            pixels_rgba: vec![0xFF; len],
            pixels_argb: vec![0xFF; len],
        }
    }

    #[test]
    fn procedural_fallback_used_when_theme_missing() {
        let mut cursor = CursorState::new("__gwm_nonexistent_theme_9999__", 24);
        let default_cached = cursor.cached_cursor_mut(CursorIcon::Default);
        let frame = default_cached.frame_at(0).unwrap();

        assert_eq!(frame.size, (FALLBACK_ARROW_WIDTH, FALLBACK_ARROW_HEIGHT));
        assert_eq!(frame.hotspot, Point::new(1, 1));
        assert!(!default_cached.is_animated());

        // Missing secondary icons fall back cleanly without panicking and cache the result.
        let pointer_cached = cursor.cached_cursor_mut(CursorIcon::Pointer);
        assert!(pointer_cached.frame_at(0).is_some());
        assert!(cursor.cache.contains_key(&CursorIcon::Pointer));
    }

    #[test]
    fn clamp_hotspot_handles_in_bounds_overflow_and_zero_dimensions() {
        assert_eq!(clamp_hotspot(0, 0, 24, 24), Point::new(0, 0));
        assert_eq!(clamp_hotspot(5, 7, 24, 24), Point::new(5, 7));
        assert_eq!(clamp_hotspot(23, 23, 24, 24), Point::new(23, 23));
        assert_eq!(clamp_hotspot(24, 99, 24, 24), Point::new(23, 23));
        assert_eq!(
            clamp_hotspot(u32::MAX, u32::MAX, 16, 24),
            Point::new(15, 23)
        );
        assert_eq!(clamp_hotspot(4, 4, 0, 24), Point::new(0, 0));
        assert_eq!(clamp_hotspot(4, 4, 24, 0), Point::new(0, 0));
    }

    #[test]
    fn status_transitions_track_named_and_hidden_states() {
        let mut cursor = CursorState::new("__gwm_nonexistent_theme_9999__", 24);
        assert_eq!(
            cursor.status(),
            &CursorImageStatus::Named(CursorIcon::Default)
        );

        cursor.set_status(CursorImageStatus::Hidden);
        assert_eq!(cursor.status(), &CursorImageStatus::Hidden);

        cursor.set_status(CursorImageStatus::Named(CursorIcon::Text));
        assert_eq!(cursor.status(), &CursorImageStatus::Named(CursorIcon::Text));

        cursor.set_status(CursorImageStatus::Named(CursorIcon::Pointer));
        assert_eq!(
            cursor.status(),
            &CursorImageStatus::Named(CursorIcon::Pointer)
        );

        // Refresh leaves non-surface statuses untouched.
        cursor.refresh();
        assert_eq!(
            cursor.status(),
            &CursorImageStatus::Named(CursorIcon::Pointer)
        );
    }

    #[test]
    fn parse_cursor_size_clamps_and_defaults() {
        assert_eq!(parse_cursor_size(None), DEFAULT_XCURSOR_SIZE);
        assert_eq!(parse_cursor_size(Some("")), DEFAULT_XCURSOR_SIZE);
        assert_eq!(
            parse_cursor_size(Some("not-a-number")),
            DEFAULT_XCURSOR_SIZE
        );
        assert_eq!(parse_cursor_size(Some("2")), MIN_XCURSOR_SIZE);
        assert_eq!(parse_cursor_size(Some("32")), 32);
        assert_eq!(parse_cursor_size(Some("512")), MAX_XCURSOR_SIZE);
    }

    #[test]
    fn select_images_for_size_picks_nearest_nominal_and_preserves_animation_frames() {
        let images = vec![
            synthetic_xcursor_image(16, 100),
            synthetic_xcursor_image(24, 50),
            synthetic_xcursor_image(24, 75),
            synthetic_xcursor_image(48, 100),
        ];
        let picked = select_images_for_size(images, 24);
        assert_eq!(picked.len(), 2);
        assert!(picked.iter().all(|img| img.size == 24));
        assert_eq!(picked[0].delay, 50);
        assert_eq!(picked[1].delay, 75);
    }

    #[test]
    fn cursor_aliases_cover_all_interactive_resize_and_dnd_states() {
        assert!(extra_cursor_aliases(CursorIcon::Default).contains(&"left_ptr"));
        assert!(extra_cursor_aliases(CursorIcon::Pointer).contains(&"hand2"));
        assert!(extra_cursor_aliases(CursorIcon::Text).contains(&"xterm"));
        assert!(extra_cursor_aliases(CursorIcon::Move).contains(&"fleur"));
        assert!(extra_cursor_aliases(CursorIcon::Grab).contains(&"openhand"));
        assert!(extra_cursor_aliases(CursorIcon::Grabbing).contains(&"closedhand"));
        assert!(extra_cursor_aliases(CursorIcon::Wait).contains(&"watch"));
        assert!(extra_cursor_aliases(CursorIcon::Progress).contains(&"left_ptr_watch"));
        assert!(extra_cursor_aliases(CursorIcon::NotAllowed).contains(&"crossed_circle"));
        assert!(extra_cursor_aliases(CursorIcon::EwResize).contains(&"sb_h_double_arrow"));
        assert!(extra_cursor_aliases(CursorIcon::NsResize).contains(&"sb_v_double_arrow"));
        assert!(extra_cursor_aliases(CursorIcon::NwseResize).contains(&"bd_double_arrow"));
        assert!(extra_cursor_aliases(CursorIcon::NeswResize).contains(&"fd_double_arrow"));
        assert!(extra_cursor_aliases(CursorIcon::EResize).contains(&"ew-resize"));
        assert!(extra_cursor_aliases(CursorIcon::SeResize).contains(&"nwse-resize"));
    }

    #[test]
    fn default_x11_cursor_falls_back_to_procedural_arrow_and_exposes_theme_metadata() {
        let cursor = CursorState::new("__gwm_nonexistent_theme_9999__", 32);
        assert_eq!(cursor.theme_name(), "__gwm_nonexistent_theme_9999__");
        assert_eq!(cursor.nominal_size(), 32);

        let x11 = cursor.default_x11_cursor();
        assert_eq!(
            x11.size,
            Size::from((
                u16::try_from(FALLBACK_ARROW_WIDTH).unwrap(),
                u16::try_from(FALLBACK_ARROW_HEIGHT).unwrap(),
            ))
        );
        assert_eq!(x11.hotspot, Point::from((1, 1)));
        assert_eq!(
            x11.pixels.len(),
            usize::from(x11.size.w) * usize::from(x11.size.h) * 4
        );
    }

    #[test]
    fn xcursor_image_to_x11_validates_bounds_and_clamps_hotspot() {
        let mut valid = synthetic_xcursor_image(24, 0);
        valid.xhot = 999;
        valid.yhot = 5;
        let converted = xcursor_image_to_x11(&valid).unwrap();
        assert_eq!(converted.size, Size::from((24, 24)));
        assert_eq!(converted.hotspot, Point::from((23, 5)));
        assert_eq!(converted.pixels.len(), 24 * 24 * 4);

        let mut zero_dim = synthetic_xcursor_image(16, 0);
        zero_dim.width = 0;
        assert!(xcursor_image_to_x11(&zero_dim).is_none());

        let mut truncated = synthetic_xcursor_image(16, 0);
        truncated.pixels_rgba.pop();
        assert!(xcursor_image_to_x11(&truncated).is_none());

        let mut oversized = synthetic_xcursor_image(16, 0);
        oversized.width = u32::from(u16::MAX) + 1;
        assert!(xcursor_image_to_x11(&oversized).is_none());
    }
}
