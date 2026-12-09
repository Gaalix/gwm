//! Pure HDR10 & color-management domain model (`wp_color_management_v1` + DRM `HDR_OUTPUT_METADATA`).
//!
//! Keeps `DP-1` (LG `UltraGear` 27GS95QE WOLED) in 100% pure 10-bit SDR sRGB on the desktop and
//! enables automatic hardware HDR10 (`Colorspace=BT2020_RGB` + CTA-861.G Static Metadata Type 1)
//! strictly when a fullscreen client on `DP-1` presents an HDR image description.

use serde::{Deserialize, Serialize};

use crate::ids::MonitorRole;

/// Default SDR reference white luminance (cd/m²) used when compositing SDR UI/OSD elements onto
/// an active HDR10 PQ output (ITU-R BT.2408-7 reference white).
pub const DEFAULT_HDR_SDR_WHITE_NITS: u16 = 203;
/// Minimum clamped SDR-in-HDR reference white luminance (cd/m²).
pub const MIN_HDR_SDR_WHITE_NITS: u16 = 80;
/// Maximum clamped SDR-in-HDR reference white luminance (cd/m²).
pub const MAX_HDR_SDR_WHITE_NITS: u16 = 400;
/// Default `DP-1` (LG `UltraGear` 27GS95QE) EDID peak luminance (cd/m²).
pub const DEFAULT_HDR_MAX_LUMINANCE_NITS: u16 = 604;
/// Default `DP-1` (LG `UltraGear` 27GS95QE) EDID `MaxFALL` luminance (cd/m²).
pub const DEFAULT_HDR_MAX_FALL_NITS: u16 = 277;
/// Default `DP-1` WOLED minimum luminance in `0.0001 cd/m²` units (`0.0001 cd/m²`).
pub const DEFAULT_HDR_MIN_LUMINANCE_10K: u32 = 1;

/// CTA-861.G / Linux DRM `HDR_OUTPUT_METADATA` blob byte length (`sizeof(struct hdr_output_metadata)`).
pub const DRM_HDR_OUTPUT_METADATA_LEN: usize = 32;
/// Linux DRM `HDMI_STATIC_METADATA_TYPE1`.
pub const DRM_HDMI_STATIC_METADATA_TYPE1: u8 = 0;
/// Linux DRM `HDMI_EOTF_SMPTE_ST2084` (HDR10 Perceptual Quantizer).
pub const DRM_HDMI_EOTF_SMPTE_ST2084: u8 = 2;

/// Policy controlling when `DP-1` hardware HDR10 (`Colorspace=BT2020_RGB` + `HDR_OUTPUT_METADATA`)
/// may engage.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrMode {
    /// Keep the desktop 100% pure 10-bit SDR sRGB and automatically switch `DP-1` into native
    /// HDR10 strictly when a fullscreen surface on `DP-1` attaches an HDR image description.
    /// Windowed HDR surfaces (e.g. non-fullscreen `YouTube` HDR) are tone-mapped to SDR in GLES.
    #[default]
    Fullscreen,
    /// Disable HDR output switching completely (`DP-1` stays SDR and advertises SDR capability).
    Off,
}

/// Live-reloadable `[hdr]` configuration section in `config.toml`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrConfig {
    /// Auto-HDR10 activation policy (`"fullscreen"` default, or `"off"`).
    pub mode: HdrMode,
    /// Reference white luminance (cd/m²) for SDR overlays/controls composited during HDR10 (`80..=400`).
    pub sdr_white_nits: u16,
    /// Peak display luminance advertised via `wp_color_management_v1` & fallback DRM metadata (cd/m²).
    pub max_luminance_nits: u16,
    /// Maximum frame-average light level advertised via `wp_color_management_v1` & fallback DRM metadata (cd/m²).
    pub max_fall_nits: u16,
    /// Minimum display luminance in `0.0001 cd/m²` units (e.g. `1` = `0.0001 cd/m²` for WOLED).
    pub min_luminance_10k: u32,
}

impl Default for HdrConfig {
    fn default() -> Self {
        Self {
            mode: HdrMode::Fullscreen,
            sdr_white_nits: DEFAULT_HDR_SDR_WHITE_NITS,
            max_luminance_nits: DEFAULT_HDR_MAX_LUMINANCE_NITS,
            max_fall_nits: DEFAULT_HDR_MAX_FALL_NITS,
            min_luminance_10k: DEFAULT_HDR_MIN_LUMINANCE_10K,
        }
    }
}

impl HdrConfig {
    /// Returns [`Self::sdr_white_nits`] clamped to `[80, 400]` cd/m².
    #[must_use]
    pub const fn clamped_sdr_white_nits(&self) -> u16 {
        if self.sdr_white_nits < MIN_HDR_SDR_WHITE_NITS {
            MIN_HDR_SDR_WHITE_NITS
        } else if self.sdr_white_nits > MAX_HDR_SDR_WHITE_NITS {
            MAX_HDR_SDR_WHITE_NITS
        } else {
            self.sdr_white_nits
        }
    }

    /// Returns [`Self::max_luminance_nits`] clamped to `[250, 10000]` cd/m².
    #[must_use]
    pub const fn clamped_max_luminance_nits(&self) -> u16 {
        if self.max_luminance_nits < 250 {
            250
        } else if self.max_luminance_nits > 10_000 {
            10_000
        } else {
            self.max_luminance_nits
        }
    }

    /// Returns [`Self::max_fall_nits`] clamped to `[100, max_luminance_nits]` cd/m².
    #[must_use]
    pub const fn clamped_max_fall_nits(&self) -> u16 {
        let max_lum = self.clamped_max_luminance_nits();
        if self.max_fall_nits < 100 {
            100
        } else if self.max_fall_nits > max_lum {
            max_lum
        } else {
            self.max_fall_nits
        }
    }

    /// Returns `true` when `role` is allowed to engage hardware HDR10 under this config.
    #[must_use]
    pub const fn allows_fullscreen_hdr(&self, role: MonitorRole) -> bool {
        matches!(role, MonitorRole::Primary) && matches!(self.mode, HdrMode::Fullscreen)
    }
}

/// Live runtime state of `DP-1` WOLED Fullscreen Auto-HDR10 exposed over IPC (`gwmctl hdr status`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrState {
    /// Active HDR activation policy (`"fullscreen"` default, or `"off"`).
    pub mode: HdrMode,
    /// Reference white luminance (cd/m²) used for SDR-in-HDR overlays (`80..=400`).
    pub sdr_white_nits: u16,
    /// Configured `DP-1` peak display luminance (cd/m²).
    pub max_luminance_nits: u16,
    /// Configured `DP-1` `MaxFALL` luminance (cd/m²).
    pub max_fall_nits: u16,
    /// `true` when the `DP-1` DRM connector exposes both `Colorspace` (`BT2020_RGB`) and
    /// `HDR_OUTPUT_METADATA` properties.
    pub dp1_hdr_capable: bool,
    /// `true` when `DP-1` hardware is currently scanning out native HDR10 (`BT2020_RGB` + ST2084 PQ).
    pub dp1_hdr_active: bool,
    /// Active content `MaxCLL` (cd/m²) currently sent in `HDR_OUTPUT_METADATA`, if HDR10 is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_max_cll: Option<u16>,
    /// Active content `MaxFALL` (cd/m²) currently sent in `HDR_OUTPUT_METADATA`, if HDR10 is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_max_fall: Option<u16>,
}

impl HdrState {
    /// Constructs a live [`HdrState`] from [`HdrConfig`] and live `DP-1` DRM telemetry.
    #[must_use]
    pub const fn from_config(
        cfg: &HdrConfig,
        dp1_hdr_capable: bool,
        dp1_hdr_active: bool,
        active_max_cll: Option<u16>,
        active_max_fall: Option<u16>,
    ) -> Self {
        Self {
            mode: cfg.mode,
            sdr_white_nits: cfg.clamped_sdr_white_nits(),
            max_luminance_nits: cfg.clamped_max_luminance_nits(),
            max_fall_nits: cfg.clamped_max_fall_nits(),
            dp1_hdr_capable,
            dp1_hdr_active,
            active_max_cll,
            active_max_fall,
        }
    }
}

/// Partial update payload for [`crate::IpcRequest::SetHdrState`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrPatch {
    /// Optional new HDR activation mode (`"fullscreen"` or `"off"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<HdrMode>,
    /// Optional new SDR-in-HDR reference white luminance (`80..=400` cd/m²).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdr_white_nits: Option<u16>,
}

/// Named electro-optical transfer function supported by `gwm`'s `wp_color_management_v1` pipeline.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferFunction {
    /// Standard IEC 61966-2-1 sRGB / BT.1886 / gamma 2.2 SDR transfer characteristic.
    #[default]
    Srgb,
    /// Pure power-law gamma 2.2 transfer characteristic (SDR).
    Gamma22,
    /// Pure power-law gamma 2.8 transfer characteristic (SDR).
    Gamma28,
    /// Extended linear light (`Windows-scRGB` / FP16 linear, `1.0 = 80 cd/m²`).
    ExtLinear,
    /// SMPTE ST 2084 Perceptual Quantizer (HDR10, `0..10000 cd/m²`).
    St2084Pq,
    /// ARIB STD-B67 / ITU-R BT.2100 Hybrid Log-Gamma (HLG HDR).
    Hlg,
}

impl TransferFunction {
    /// Returns `true` when this transfer function represents High Dynamic Range content.
    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::St2084Pq | Self::Hlg | Self::ExtLinear)
    }
}

/// Named color primary gamut supported by `gwm`'s color pipeline.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorPrimaries {
    /// Rec. ITU-R BT.709 / IEC 61966-2-1 sRGB primaries (D65 white).
    #[default]
    Srgb,
    /// Rec. ITU-R BT.2020 / BT.2100 wide-gamut primaries (D65 white).
    Bt2020,
    /// Apple Display-P3 primaries (D65 white).
    DisplayP3,
    /// SMPTE RP 431-2 DCI-P3 primaries.
    DciP3,
}

/// CIE 1931 xy chromaticity coordinates scaled by `1_000_000` (6 decimal digits, matching
/// `wp_color_management_v1`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct ChromaticityPrimaries {
    /// Red primary `(x, y) * 1_000_000`.
    pub red: (i32, i32),
    /// Green primary `(x, y) * 1_000_000`.
    pub green: (i32, i32),
    /// Blue primary `(x, y) * 1_000_000`.
    pub blue: (i32, i32),
    /// White point `(x, y) * 1_000_000`.
    pub white: (i32, i32),
}

impl ChromaticityPrimaries {
    /// Rec. ITU-R BT.709 / sRGB primaries (`D65`).
    pub const SRGB: Self = Self {
        red: (640_000, 330_000),
        green: (300_000, 600_000),
        blue: (150_000, 60_000),
        white: (312_700, 329_000),
    };

    /// Rec. ITU-R BT.2020 / BT.2100 primaries (`D65`).
    pub const BT2020: Self = Self {
        red: (708_000, 292_000),
        green: (170_000, 797_000),
        blue: (131_000, 46_000),
        white: (312_700, 329_000),
    };

    /// Display-P3 primaries (`D65`).
    pub const DISPLAY_P3: Self = Self {
        red: (680_000, 320_000),
        green: (265_000, 690_000),
        blue: (150_000, 60_000),
        white: (312_700, 329_000),
    };

    /// DCI-P3 primaries (`SMPTE RP 431-2`).
    pub const DCI_P3: Self = Self {
        red: (680_000, 320_000),
        green: (265_000, 690_000),
        blue: (150_000, 60_000),
        white: (314_000, 351_000),
    };

    /// Returns canonical CIE 1931 xy coordinates for a named [`ColorPrimaries`] gamut.
    #[must_use]
    pub const fn from_named(primaries: ColorPrimaries) -> Self {
        match primaries {
            ColorPrimaries::Srgb => Self::SRGB,
            ColorPrimaries::Bt2020 => Self::BT2020,
            ColorPrimaries::DisplayP3 => Self::DISPLAY_P3,
            ColorPrimaries::DciP3 => Self::DCI_P3,
        }
    }

    /// Classifies arbitrary client-provided CIE 1931 xy coordinates into the nearest supported
    /// [`ColorPrimaries`] gamut for GLES matrix selection.
    #[must_use]
    pub const fn classify_nearest(self) -> ColorPrimaries {
        // Distinguish BT.2020 (green y ~0.797), Display/DCI-P3 (red x ~0.680, green y ~0.690),
        // and sRGB/BT.709 (red x ~0.640, green y ~0.600).
        if self.green.1 >= 740_000 || self.red.0 >= 695_000 {
            ColorPrimaries::Bt2020
        } else if self.green.1 >= 645_000 || self.red.0 >= 660_000 {
            if self.white.1 >= 340_000 {
                ColorPrimaries::DciP3
            } else {
                ColorPrimaries::DisplayP3
            }
        } else {
            ColorPrimaries::Srgb
        }
    }
}

/// Optional SMPTE ST 2086 / CTA-861.G static HDR mastering metadata supplied by a Wayland client.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct MasteringDisplayMetadata {
    /// Mastering display CIE 1931 primaries (`* 1_000_000`), if supplied.
    pub primaries: Option<ChromaticityPrimaries>,
    /// Mastering display minimum luminance in `0.0001 cd/m²` units, if supplied.
    pub min_luminance_10k: Option<u32>,
    /// Mastering display maximum luminance in `cd/m²`, if supplied.
    pub max_luminance_nits: Option<u32>,
    /// Maximum Content Light Level (`MaxCLL`) in `cd/m²`, if supplied.
    pub max_cll: Option<u32>,
    /// Maximum Frame-Average Light Level (`MaxFALL`) in `cd/m²`, if supplied.
    pub max_fall: Option<u32>,
}

/// Committed per-surface color description derived from `wp_color_management_v1`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct SurfaceImageDescription {
    /// Surface transfer function.
    pub transfer_function: TransferFunction,
    /// Primary color volume gamut.
    pub primaries: ColorPrimaries,
    /// Exact primary color volume chromaticities (`* 1_000_000`).
    pub primaries_xy: ChromaticityPrimaries,
    /// Reference white luminance (`cd/m²`) for this surface (default `80` SDR, `203` HDR).
    pub reference_white_nits: u16,
    /// Optional SMPTE ST 2086 / CTA-861.G mastering & light-level metadata.
    pub mastering: MasteringDisplayMetadata,
}

impl Default for SurfaceImageDescription {
    fn default() -> Self {
        Self::sdr_srgb()
    }
}

impl SurfaceImageDescription {
    /// Standard SDR sRGB surface image description.
    #[must_use]
    pub const fn sdr_srgb() -> Self {
        Self {
            transfer_function: TransferFunction::Srgb,
            primaries: ColorPrimaries::Srgb,
            primaries_xy: ChromaticityPrimaries::SRGB,
            reference_white_nits: 80,
            mastering: MasteringDisplayMetadata {
                primaries: None,
                min_luminance_10k: None,
                max_luminance_nits: None,
                max_cll: None,
                max_fall: None,
            },
        }
    }

    /// Windows-scRGB extended-linear image description (`BT.709` primaries, `1.0 = 80 cd/m²`).
    #[must_use]
    pub const fn windows_scrgb() -> Self {
        Self {
            transfer_function: TransferFunction::ExtLinear,
            primaries: ColorPrimaries::Srgb,
            primaries_xy: ChromaticityPrimaries::SRGB,
            reference_white_nits: DEFAULT_HDR_SDR_WHITE_NITS,
            mastering: MasteringDisplayMetadata {
                primaries: None,
                min_luminance_10k: None,
                max_luminance_nits: None,
                max_cll: None,
                max_fall: None,
            },
        }
    }

    /// Returns `true` when this surface carries a High Dynamic Range transfer function
    /// (`ST2084 PQ`, `HLG`, or `ExtLinear`).
    ///
    /// Note that some clients (notably Chromium on Wayland) compose even pure SDR fullscreen
    /// content into an `ST2084 PQ` primary plane while advertising `max_cll <= reference_white_nits`
    /// and `max_luminance_nits <= reference_white_nits`. Use [`Self::has_hdr_headroom`] to check
    /// whether hardware HDR10 output mode should be engaged.
    #[must_use]
    pub const fn is_hdr(&self) -> bool {
        self.transfer_function.is_hdr()
    }

    /// Returns `true` when this surface uses an HDR transfer function **and** actually requires
    /// luminance headroom above SDR reference white.
    ///
    /// Clients that omit both `max_cll` and `mastering.max_luminance_nits` (e.g. `mpv` or Vulkan
    /// HDR apps without static metadata) are treated as real HDR. Clients that explicitly set
    /// content/mastering peak luminance at or below `reference_white_nits` (e.g. Chromium's
    /// `ComputePrimaryPlaneHDRMetadata` for `ContentColorUsage::kSRGB` where `peak == sdr_white`)
    /// return `false` so `DP-1` stays in pure 10-bit SDR.
    #[must_use]
    pub const fn has_hdr_headroom(&self) -> bool {
        if !self.is_hdr() {
            return false;
        }
        let ref_white = if self.reference_white_nits > 0 {
            self.reference_white_nits as u32
        } else {
            DEFAULT_HDR_SDR_WHITE_NITS as u32
        };
        match (self.mastering.max_cll, self.mastering.max_luminance_nits) {
            (None, None) => true,
            (Some(cll), Some(max_lum)) => cll > ref_white || max_lum > ref_white,
            (Some(cll), None) => cll > ref_white,
            (None, Some(max_lum)) => max_lum > ref_white,
        }
    }

    /// Returns `true` when this surface is already encoded in native `BT.2020 + ST2084 PQ` and
    /// therefore eligible for zero-copy primary-plane Direct Scanout while `DP-1` is in HDR10.
    #[must_use]
    pub const fn is_direct_hdr10_passthrough(&self) -> bool {
        matches!(self.transfer_function, TransferFunction::St2084Pq)
            && matches!(self.primaries, ColorPrimaries::Bt2020)
    }

    /// Resolves effective `(max_cll, max_fall)` in cd/m² for DRM `HDR_OUTPUT_METADATA` and IPC
    /// telemetry, falling back cleanly to `display_cfg` when a client omits, zeros, or sends an
    /// SDR-only placeholder (`<= sdr_white_nits`, e.g. Chromium's initial PQ frame before video
    /// metadata arrives).
    #[must_use]
    pub const fn resolved_light_levels(&self, display_cfg: &HdrConfig) -> (u16, u16) {
        let fallback_max = display_cfg.clamped_max_luminance_nits();
        let fallback_fall = display_cfg.clamped_max_fall_nits();
        let sdr_white = display_cfg.clamped_sdr_white_nits() as u32;

        let max_cll = match self.mastering.max_cll {
            Some(v) if v > sdr_white => clamp_u32_to_u16(v, 10_000),
            _ => match self.mastering.max_luminance_nits {
                Some(v) if v > sdr_white => clamp_u32_to_u16(v, 10_000),
                _ => fallback_max,
            },
        };
        let raw_fall = match self.mastering.max_fall {
            Some(v) if v > sdr_white => clamp_u32_to_u16(v, 10_000),
            _ => fallback_fall,
        };
        let max_fall = if raw_fall > max_cll {
            max_cll
        } else {
            raw_fall
        };
        (max_cll, max_fall)
    }

    /// Serializes a Linux DRM UAPI `struct hdr_output_metadata` (32 bytes, native endianness)
    /// targeting CTA-861.G Static Metadata Type 1 (`SMPTE ST 2084 PQ` + `BT.2020`), suitable for
    /// `drm::control::Device::create_property_blob`.
    ///
    /// Exact C ABI verified against `/usr/include/drm/drm_mode.h`:
    /// - `0..4`: `u32 metadata_type = 0` (`HDMI_STATIC_METADATA_TYPE1`)
    /// - `4`: `u8 eotf = 2` (`HDMI_EOTF_SMPTE_ST2084`)
    /// - `5`: `u8 infoframe.metadata_type = 0`
    /// - `6..18`: `display_primaries[3]` (`[(r.x, r.y), (g.x, g.y), (b.x, b.y)]`, `u16` in `0.00002` units)
    /// - `18..22`: `white_point` (`(w.x, w.y)`, `u16` in `0.00002` units)
    /// - `22..24`: `max_display_mastering_luminance` (`u16`, cd/m²)
    /// - `24..26`: `min_display_mastering_luminance` (`u16`, `0.0001 cd/m²` units)
    /// - `26..28`: `max_cll` (`u16`, cd/m²)
    /// - `28..30`: `max_fall` (`u16`, cd/m²)
    /// - `30..32`: trailing C union/struct alignment padding (`0`)
    #[must_use]
    pub fn to_drm_hdr_metadata_blob(
        &self,
        display_cfg: &HdrConfig,
    ) -> [u8; DRM_HDR_OUTPUT_METADATA_LEN] {
        let mut buf = [0_u8; DRM_HDR_OUTPUT_METADATA_LEN];

        let primaries = self
            .mastering
            .primaries
            .unwrap_or(ChromaticityPrimaries::BT2020);
        let max_mastering = match self.mastering.max_luminance_nits {
            Some(v) if v > 0 => clamp_u32_to_u16(v, 10_000),
            _ => display_cfg.clamped_max_luminance_nits(),
        };
        let min_mastering = match self.mastering.min_luminance_10k {
            Some(v) => clamp_u32_to_u16(v, u32::from(u16::MAX)),
            None => clamp_u32_to_u16(display_cfg.min_luminance_10k, u32::from(u16::MAX)),
        };
        let (max_cll, max_fall) = self.resolved_light_levels(display_cfg);

        // `metadata_type` (u32 = 0: HDMI_STATIC_METADATA_TYPE1).
        buf[0..4].copy_from_slice(&0_u32.to_ne_bytes());
        // `hdmi_metadata_type1.eotf` (u8 = 2: SMPTE ST 2084 PQ).
        buf[4] = DRM_HDMI_EOTF_SMPTE_ST2084;
        // `hdmi_metadata_type1.metadata_type` (u8 = 0: Static Metadata Type 1).
        buf[5] = DRM_HDMI_STATIC_METADATA_TYPE1;

        write_u16_ne(&mut buf, 6, xy_1m_to_drm_50k(primaries.red.0));
        write_u16_ne(&mut buf, 8, xy_1m_to_drm_50k(primaries.red.1));
        write_u16_ne(&mut buf, 10, xy_1m_to_drm_50k(primaries.green.0));
        write_u16_ne(&mut buf, 12, xy_1m_to_drm_50k(primaries.green.1));
        write_u16_ne(&mut buf, 14, xy_1m_to_drm_50k(primaries.blue.0));
        write_u16_ne(&mut buf, 16, xy_1m_to_drm_50k(primaries.blue.1));
        write_u16_ne(&mut buf, 18, xy_1m_to_drm_50k(primaries.white.0));
        write_u16_ne(&mut buf, 20, xy_1m_to_drm_50k(primaries.white.1));

        write_u16_ne(&mut buf, 22, max_mastering);
        write_u16_ne(&mut buf, 24, min_mastering);
        write_u16_ne(&mut buf, 26, max_cll);
        write_u16_ne(&mut buf, 28, max_fall);
        // Bytes 30..32 remain zero padding.
        buf
    }
}

/// Converts a CIE 1931 chromaticity coordinate scaled by `1_000_000` into CTA-861.G / DRM
/// `0.00002` units (`0..=50_000`, where `0xC350 = 50_000` represents `1.0000`).
#[must_use]
const fn xy_1m_to_drm_50k(val_1m: i32) -> u16 {
    if val_1m <= 0 {
        return 0;
    }
    #[allow(clippy::cast_sign_loss)]
    let rounded = (val_1m as u64 + 10) / 20;
    if rounded > 50_000 {
        50_000
    } else {
        #[allow(clippy::cast_possible_truncation)]
        {
            rounded as u16
        }
    }
}

#[must_use]
const fn clamp_u32_to_u16(val: u32, max_val: u32) -> u16 {
    let capped = if val > max_val { max_val } else { val };
    #[allow(clippy::cast_possible_truncation)]
    {
        if capped > (u16::MAX as u32) {
            u16::MAX
        } else {
            capped as u16
        }
    }
}

fn write_u16_ne(buf: &mut [u8; DRM_HDR_OUTPUT_METADATA_LEN], offset: usize, val: u16) {
    buf[offset..offset + 2].copy_from_slice(&val.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_config_defaults_and_clamping_match_lg_woled_edid() {
        let cfg = HdrConfig::default();
        assert_eq!(cfg.mode, HdrMode::Fullscreen);
        assert_eq!(cfg.clamped_sdr_white_nits(), 203);
        assert_eq!(cfg.clamped_max_luminance_nits(), 604);
        assert_eq!(cfg.clamped_max_fall_nits(), 277);
        assert!(cfg.allows_fullscreen_hdr(MonitorRole::Primary));
        assert!(!cfg.allows_fullscreen_hdr(MonitorRole::Secondary));

        let off = HdrConfig {
            mode: HdrMode::Off,
            sdr_white_nits: 10,
            max_luminance_nits: 20_000,
            max_fall_nits: 9999,
            min_luminance_10k: 1,
        };
        assert!(!off.allows_fullscreen_hdr(MonitorRole::Primary));
        assert_eq!(off.clamped_sdr_white_nits(), MIN_HDR_SDR_WHITE_NITS);
        assert_eq!(off.clamped_max_luminance_nits(), 10_000);
        assert_eq!(off.clamped_max_fall_nits(), 9999);
    }

    #[test]
    fn surface_image_description_hdr_and_passthrough_predicates() {
        let sdr = SurfaceImageDescription::sdr_srgb();
        assert!(!sdr.is_hdr());
        assert!(!sdr.is_direct_hdr10_passthrough());

        let scrgb = SurfaceImageDescription::windows_scrgb();
        assert!(scrgb.is_hdr());
        assert!(!scrgb.is_direct_hdr10_passthrough());

        let pq_bt2020 = SurfaceImageDescription {
            transfer_function: TransferFunction::St2084Pq,
            primaries: ColorPrimaries::Bt2020,
            primaries_xy: ChromaticityPrimaries::BT2020,
            reference_white_nits: 203,
            mastering: MasteringDisplayMetadata::default(),
        };
        assert!(pq_bt2020.is_hdr());
        assert!(pq_bt2020.is_direct_hdr10_passthrough());

        let hlg = SurfaceImageDescription {
            transfer_function: TransferFunction::Hlg,
            primaries: ColorPrimaries::Bt2020,
            primaries_xy: ChromaticityPrimaries::BT2020,
            reference_white_nits: 203,
            mastering: MasteringDisplayMetadata::default(),
        };
        assert!(hlg.is_hdr());
        assert!(!hlg.is_direct_hdr10_passthrough());
    }

    #[test]
    fn drm_hdr_metadata_blob_matches_kernel_uapi_layout() {
        let cfg = HdrConfig::default();
        let desc = SurfaceImageDescription {
            transfer_function: TransferFunction::St2084Pq,
            primaries: ColorPrimaries::Bt2020,
            primaries_xy: ChromaticityPrimaries::BT2020,
            reference_white_nits: 203,
            mastering: MasteringDisplayMetadata {
                primaries: Some(ChromaticityPrimaries::BT2020),
                min_luminance_10k: Some(50),
                max_luminance_nits: Some(1000),
                max_cll: Some(1000),
                max_fall: Some(400),
            },
        };
        let blob = desc.to_drm_hdr_metadata_blob(&cfg);
        let read_u32 =
            |o: usize| u32::from_ne_bytes([blob[o], blob[o + 1], blob[o + 2], blob[o + 3]]);
        let read_u16 = |o: usize| u16::from_ne_bytes([blob[o], blob[o + 1]]);
        assert_eq!(blob.len(), 32);
        assert_eq!(read_u32(0), 0);
        assert_eq!(blob[4], DRM_HDMI_EOTF_SMPTE_ST2084);
        assert_eq!(blob[5], DRM_HDMI_STATIC_METADATA_TYPE1);
        // BT.2020 Red (0.708, 0.292) * 50000 = (35400, 14600)
        assert_eq!(read_u16(6), 35_400);
        assert_eq!(read_u16(8), 14_600);
        // BT.2020 Green (0.170, 0.797) * 50000 = (8500, 39850)
        assert_eq!(read_u16(10), 8_500);
        assert_eq!(read_u16(12), 39_850);
        // BT.2020 Blue (0.131, 0.046) * 50000 = (6550, 2300)
        assert_eq!(read_u16(14), 6_550);
        assert_eq!(read_u16(16), 2_300);
        // D65 White (0.3127, 0.3290) * 50000 = (15635, 16450)
        assert_eq!(read_u16(18), 15_635);
        assert_eq!(read_u16(20), 16_450);
        // Luminances & light levels
        assert_eq!(read_u16(22), 1000);
        assert_eq!(read_u16(24), 50);
        assert_eq!(read_u16(26), 1000);
        assert_eq!(read_u16(28), 400);
        assert_eq!(&blob[30..32], &[0, 0]);
    }

    #[test]
    fn chromaticity_classification_identifies_bt2020_p3_and_srgb() {
        assert_eq!(
            ChromaticityPrimaries::BT2020.classify_nearest(),
            ColorPrimaries::Bt2020
        );
        assert_eq!(
            ChromaticityPrimaries::DISPLAY_P3.classify_nearest(),
            ColorPrimaries::DisplayP3
        );
        assert_eq!(
            ChromaticityPrimaries::DCI_P3.classify_nearest(),
            ColorPrimaries::DciP3
        );
        assert_eq!(
            ChromaticityPrimaries::SRGB.classify_nearest(),
            ColorPrimaries::Srgb
        );
    }

    #[test]
    fn has_hdr_headroom_distinguishes_real_hdr_from_chromium_sdr_in_pq() {
        assert!(!SurfaceImageDescription::sdr_srgb().has_hdr_headroom());
        assert!(SurfaceImageDescription::windows_scrgb().has_hdr_headroom());

        // PQ without explicit light-level metadata (e.g. mpv/Vulkan) counts as real HDR.
        let pq_no_meta = SurfaceImageDescription {
            transfer_function: TransferFunction::St2084Pq,
            primaries: ColorPrimaries::Bt2020,
            primaries_xy: ChromaticityPrimaries::BT2020,
            reference_white_nits: 203,
            mastering: MasteringDisplayMetadata::default(),
        };
        assert!(pq_no_meta.is_hdr());
        assert!(pq_no_meta.has_hdr_headroom());

        // Chromium fullscreen SDR primary plane: ST2084 PQ with peak == sdr_white (203 nits).
        let chromium_sdr_in_pq = SurfaceImageDescription {
            mastering: MasteringDisplayMetadata {
                primaries: Some(ChromaticityPrimaries::BT2020),
                min_luminance_10k: Some(0),
                max_luminance_nits: Some(203),
                max_cll: Some(203),
                max_fall: Some(203),
            },
            ..pq_no_meta
        };
        assert!(chromium_sdr_in_pq.is_hdr());
        assert!(!chromium_sdr_in_pq.has_hdr_headroom());

        // Chromium fullscreen HDR video: peak > sdr_white (e.g. 604 or 1000 nits).
        let chromium_hdr_video = SurfaceImageDescription {
            mastering: MasteringDisplayMetadata {
                primaries: Some(ChromaticityPrimaries::BT2020),
                min_luminance_10k: Some(0),
                max_luminance_nits: Some(604),
                max_cll: Some(604),
                max_fall: Some(203),
            },
            ..pq_no_meta
        };
        assert!(chromium_hdr_video.has_hdr_headroom());
    }
}
