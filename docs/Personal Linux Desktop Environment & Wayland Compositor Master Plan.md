# **Personal Linux Desktop Environment & Wayland Compositor Master Plan**

# **1\. Executive Summary & Project Philosophy**

General-purpose desktop environments like GNOME and KDE Plasma are engineered to solve a dynamic, hyper-varied hardware landscape. They must support laptop battery management, dynamic display hotplug matrices, hybrid GPU switching topologies, accessibility frameworks, internationalization engines, dynamic scaling abstractions, and complex graphical configuration tools. This breadth incurs significant architectural complexity, runtime overhead, and compromises in edge-case user experiences.

This engineering master plan outlines the strategic rationale, technical architecture, and implementation roadmap for building a personal, single-machine Wayland compositor and desktop environment using Rust and the Smithay library.

## **Core Thesis**

Targeting a single, fully known hardware configuration eliminates approximately 70% of traditional desktop environment codebase complexity. By explicitly designing for a fixed desktop PC architecture (single NVIDIA GPU, fixed physical screen positions, dedicated desktop peripheral inputs), we bypass entire classes of runtime abstraction layers:

* No dynamic GPU hotplug matrix or runtime hybrid graphics switching paths.  
* No battery, power profile, lid-switch, or dynamic backlight control daemons.  
* No settings GUI or dynamic dbus configuration daemons; system state is driven purely by code and minimal static configuration files.  
* No dynamic multi-touchpad, dynamic tablet, or dynamic layout internationalization engines.

## **Primary Goals**

1. **Eliminate Dual-Monitor UX Friction:** Resolve physical and logical pixel mismatches between a 27" 1440p 240Hz OLED primary monitor and a 27" 1080p 100Hz IPS secondary monitor. Implement proportional Y-axis cursor edge-mapping, live window auto-rescaling during cross-monitor drags, percentage-based window size memory, deterministic primary login assignment, and absolute zero window scrambling upon DPMS monitor sleep/wake events.  
2. **Maximize Typography & Visual Fidelity across Mismatched Panels:** Implement an Apple-inspired typography rendering pipeline combining custom FreeType properties, linear-gamma alpha blending within compositor UI layers, and per-output sRGB color-clamping shaders tailored specifically for LG's RWBG subpixel layout on OLED.  
3. **Deliver Zero-Compromise 240 Hz Gaming & OLED Longevity:** Enforce hardcoded DRM node targeting (`card1`), explicit Wayland synchronization (`linux-drm-syncobj-v1`), direct scanout paths, sub-100 MB compositor RAM footprint, and conditional fullscreen-only Variable Refresh Rate (VRR) to completely avoid WOLED dark-scene gamma flickering on the desktop.

---

# **2\. Hardware Baseline & Upgrade Audit**

## **2.1 Verified System Baseline**

| Hardware Component | Specification Details | System Identifier / DRM Node |
| :---- | :---- | :---- |
| **Motherboard** | MSI MAG B650 TOMAHAWK WIFI (MS-7D75, Socket AM5, B650, 4x DDR5, 3x M.2 PCIe 4.0, Realtek 2.5G LAN, Wi-Fi 6E, ALC4080) | System Board |
| **CPU** | AMD Ryzen 9 7900X (12 cores / 24 threads, Zen 4, AVX-512, Integrated RDNA 2 iGPU) | `/dev/cpu` |
| **Memory** | 64 GiB DDR5-6000 MT/s (2x32 GB, Dual-Channel Unbuffered, 1DPC AM5 layout) | System RAM |
| **GPU** | NVIDIA GeForce RTX 4070 Ti SUPER (16 GB VRAM, Ada Lovelace) | `/dev/dri/card1` |
| **Storage** | 4.0 TB NVMe PCIe 4.0 High-Performance SSD Storage | `/dev/nvme0n1` |
| **Primary Display** | LG UltraGear 27GS95QE — 27" 2560x1440, 240 Hz WOLED, \~110 PPI, RWBG subpixel layout | `card1-DP-1` (EDID: `GSM5C7C`) |
| **Secondary Display** | AOC 27B3HA2 — 27" 1920x1080, 100 Hz IPS, \~82 PPI, RGB subpixel layout | `card1-HDMI-A-1` (EDID: `9987`) |
| **Host OS** | Ubuntu 26.10 | Linux Kernel 6.x+ |

## 

## **2.2 Hardware-Aware Software Upgrades (What GNOME & KDE Cannot Ship)**

### **A. LG 27GS95QE (27" 1440p 240 Hz WOLED, RWBG) Exclusive Upgrades**

* **Conditional Fullscreen-Only VRR (Anti-Flicker Guard):** Lock DP-1 to a fixed 240 Hz on the desktop to eliminate WOLED dark-scene VRR gamma flicker, dynamically engaging VRR \+ Direct Scanout only when a fullscreen game surface is active.  
* **Refresh-Cycle CRT Beam Simulator Shader (60fps Motion Clarity):** Because you have a fast-response 240 Hz OLED and RTX 4070 Ti SUPER, integrate a toggleable per-output GLSL refresh-cycle shader based on the [Blur Busters CRT Beam Simulator](https://github.com/blurbusters/crt-beam-simulator) (see the [Blur Busters Open Source Display Initiative](https://blurbusters.com/blur-busters-open-source-display-initiative-refresh-cycle-shaders/)). At 240 Hz native refresh, rolling-scan CRT beam simulation cuts 60fps sample-and-hold motion blur by up to 75% on locked-60fps games, emulators, and video without full-frame 60 Hz BFI eyestrain—something GNOME and KDE will never ship because it requires a fast GPU and predictable OLED GtG response.  
* **Per-Output Wide-Gamut sRGB Clamping & Linear-Gamma Blending:** Clamp SDR desktop apps to accurate sRGB via a lightweight fragment shader exclusively on DP-1 (bypassed automatically for HDR/10-bit surfaces) and render all compositor shell UI in true linear gamma to match macOS dark-mode crispness.  
* **Active OLED Burn-In & ABL Mitigation:** True \#000000 shell backgrounds on DP-1, automatic idle dimming of static shell panels/borders after 15–30 seconds, subtle periodic 1–2 px pixel shifting of static indicators, and optional inactive-window brightness attenuation to minimize Aggressive Brightness Limiter (ABL) pumping and burn-in.  
* **Experimental RWBG Subpixel Fringe Mitigation:** Because DP-1's exact RWBG subpixel order is known, run an optional post-processing shader pass exclusively on DP-1 without ever worrying about breaking BGR, Pentile, or standard RGB panels.

### **B. Dual-Monitor Mismatch (27" 1440p OLED \+ 27" 1080p IPS) Exclusive Upgrades**

1. **Physical-Seam Proportional Cursor Mapping & Live Auto-Rescaling:** Hardcode the exact 1440p-to-1080p height ratio (0.75x / 1.333x) across the shared 27" bezel seam and rescale dragged windows in real time while preserving the cursor's grab point.  
2. **Per-Output Asymmetric Image Processing:** Apply RWBG-friendly grayscale/sRGB clamping exclusively on DP-1 while running an optional subtle contrast/sharpening pass exclusively on the softer 82 PPI AOC panel (HDMI-A-1) so both screens feel visually balanced.  
3. **Decoupled Vblank Loops & Fullscreen Game Isolation:** Drive 240 Hz DP-1 and 100 Hz HDMI-A-1 on completely independent DRM vblank timers, park windows during DPMS wake so layouts never scramble, and automatically route notifications, popups, and focus-stealing dialogs to HDMI-A-1 whenever DP-1 has a fullscreen game running.

### **C. RTX 4070 Ti SUPER (Ada Lovelace) Exclusive Upgrades**

4. **Single-GPU Hardcoded DRM Node & Zero Hybrid-Copy Paths:** Bind directly to the RTX 4070 Ti SUPER DRM device (`card1`, or `card0` if the Ryzen iGPU is disabled in BIOS) with zero multi-GPU probing or accidental PCIe DMABUF bounce-copies through the integrated AMD GPU.  
5. **Direct Scanout \+ Explicit Sync \+ Tearing Control:** Pair `linux-drm-syncobj-v1` (explicit sync) with zero-copy fullscreen direct scanout and optional `wp-tearing-control-v1` (immediate async page flips) for competitive titles where sub-frame latency matters more than vsync.  
6. **Always-Warm GPU Shader Pipeline:** With 16 GB of fast VRAM and massive Ada Lovelace shader throughput, pre-compile and keep custom display/animation shaders resident in VRAM so 240 Hz frame times stay well below the 4.17 ms budget.

### **D. AMD Ryzen 9 7900X (Dual-CCD Zen 4, 12C/24T) Exclusive Upgrades**

7. **Dual-CCD Topology Awareness (Zero Cross-CCD Thrashing):** Unlike monolithic CPUs, the Ryzen 9 7900X splits its 12 cores across two 6-core CCDs connected via Infinity Fabric. Mainstream DEs treat all 24 threads identically, letting games and latency-critical compositor threads bounce across CCDs and suffer L3 cache miss spikes. Your session can pin the compositor, XWayland, and PipeWire cleanly to one CCD (e.g., CCD 1\) while automatically launching fullscreen games pinned to the dedicated gaming CCD (CCD 0\) via `sched_setaffinity` or systemd cgroup slices—isolating frame pacing even while heavy compilation or background tasks run.  
8. **Real-Time Compositor Scheduling (`CAP_SYS_NICE` \+ `SCHED_RR`):** Grant the minimal compositor binary `CAP_SYS_NICE` so its input and DRM page-flip loop runs under low-priority `SCHED_RR` (following the same proven principle as [KWin Wayland real-time scheduling](https://blog.martin-graesslin.com/blog/2017/09/kwinwayland-goes-real-time/)). Even if a 24-thread Rust or frontend build saturates 100% CPU, cursor movement and 240 Hz frame flips stay completely stutter-free.  
9. **Zen 4 Native Binary Compilation (`target-cpu=znver4`):** Compile your compositor and helper daemons specifically for Zen 4 (including AVX-512 and Zen 4 instruction scheduling) rather than distro-generic `x86-64` baselines.

### **E. 64 GiB DDR5-6000 Memory-Abundance Upgrades**

10. **Page-Locked Compositor Memory (`mlockall`):** Mainstream DEs cannot lock their memory because they must run on 4–8 GB laptops. With 64 GB of DDR5-6000, locking your tiny (\~30–80 MB) compositor's working set in RAM with `mlockall(MCL_CURRENT | MCL_FUTURE)` guarantees zero page-fault stalls during input or page flips, even under heavy memory pressure.  
11. **RAM-Resident Instant Caches:** Keep shader caches, workspace/window thumbnails, launcher app indices, and icon atlases hot in memory or `tmpfs` so workspace previews, launcher searches, and window swaps happen in microseconds with zero disk I/O jitter.

---

# **3\. Typography & Apple-Style Font Rendering Strategy**

## **3.1 The Physics of macOS Rendering vs. Dual Mismatched Monitors**

On Wayland, applications (web browsers, GTK/Qt toolkits, electron shells, terminals) rasterize text independently using FreeType, HarfBuzz, Cairo, or Skia, passing completed pixel surfaces to the compositor. The custom compositor directly renders text only within its internal UI shell, but dictates platform-wide font rendering via system configuration files and environment overrides.

```
+--------------------------------------------------------------------+
|                         Wayland Application                        |
|   (FreeType / HarfBuzz / Cairo)  --> Rasterizes Text to Surface    |
+--------------------------------------------------------------------+
                                   | (Wayland Buffer Commit)
                                   v
+--------------------------------------------------------------------+
|                    Custom Smithay Compositor                       |
|  Compositor Shell UI (Linear-Gamma Blend) | App Surfaces Pass-thru |
|  Per-Output Custom OpenGL Shaders (sRGB Clamp / Subpixel Filter)   |
+--------------------------------------------------------------------+
```

The distinct visual appearance of macOS font rendering relies on four technical pillars:

1. **No Grid Hinting:** Font glyph outlines retain their original geometric shapes rather than snapping grid points to exact integer display pixels.  
2. **Grayscale Antialiasing:** Subpixel RGB rendering is completely avoided, preventing color fringing around characters.  
3. **Stem Darkening:** Algorithmic thickening applied to vector paths at small point sizes to prevent thin font stems from appearing washed out.  
4. **Linear-Gamma Blending:** Color blending during text rasterization and compositing occurs in linear color space rather than gamma 2.2 space, preventing dark text from appearing thin on white backgrounds and white text from blooming on dark backgrounds.

### **Panel Physics & Configuration Strategy**

* **LG 27GS95QE (110 PPI, RWBG WOLED):** Traditional RGB subpixel antialiasing produces severe red/cyan chromatic aberrations due to the white subpixel stripe layout. The optimal setup requires **Grayscale AA \+ `hintslight`** (which snaps vertical metrics to pixel bounds while preserving horizontal character spacing) \+ **Stem Darkening** \+ **Inter font family** for uniform optical weights.  
* **AOC 27B3HA2 (82 PPI, RGB IPS):** Per-output compositor sharpening on HDMI-A-1 helps compensate for the 82 PPI density while keeping global fontconfig optimized for the LG OLED.

## **3.2 Production Ubuntu 26.10 Font Configuration (Active Baseline)**

To enforce clean grayscale rendering, deploy the following system baseline configurations:

### **File 1: `~/.config/fontconfig/fonts.conf`**

```
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <!-- Force antialiasing and disable subpixel RGB geometry -->
  <match target="font">
    <edit name="antialias" mode="assign"><bool>true</bool></edit>
    <edit name="hinting" mode="assign"><bool>true</bool></edit>
    <edit name="hintstyle" mode="assign"><const>hintslight</const></edit>
    <edit name="rgba" mode="assign"><const>none</const></edit>
    <edit name="lcdfilter" mode="assign"><const>lcdnone</const></edit>
  </match>

  <!-- Default UI Font Overrides -->
  <alias>
    <family>sans-serif</family>
    <prefer><family>Inter</family></prefer>
  </alias>
  <alias>
    <family>monospace</family>
    <prefer><family>JetBrains Mono</family></prefer>
  </alias>
</fontconfig>
```

Execute `fc-cache -fv` following configuration deployment to refresh font caches.

### **File 2: `~/.config/environment.d/freetype.conf`**

```
FREETYPE_PROPERTIES="cff:no-stem-darkening=0 type1:no-stem-darkening=0 t1cid:no-stem-darkening=0 autofitter:no-stem-darkening=0"
```

### **Tooling & System Synchronization**

Ensure GNOME settings reflect these parameters:

```
gsettings set org.gnome.desktop.interface font-antialiasing 'grayscale'
gsettings set org.gnome.desktop.interface font-hinting 'slight'
gsettings set org.gnome.desktop.interface font-name 'Inter 10'
```

## **3.3 Future Compositor-Level Typography & Processing**

* **Linear-Gamma Compositor Shell Rendering:** In the custom Rust desktop shell, all UI text rendering and background alpha-blending will operate in linear color space (sRGB \-\> Linear \-\> Blend \-\> sRGB) to eliminate dark-on-light font thinning.  
* **Per-Output Custom Shaders:** Execute output-specific GLES fragment shaders during compositing passes: applying an sRGB color space clamp on `DP-1` to avoid wide-gamut oversaturation in SDR apps, alongside an optional low-overhead spatial sharpening filter for low-density panels on `HDMI-A-1`.

---

# **4\. System & NVIDIA Wayland Foundation (Ubuntu 26.10)**

## **4.1 NVIDIA RTX 4070 Ti SUPER Driver & Kernel Requirements**

Building a high-performance Wayland compositor on modern NVIDIA hardware relies on recent driver stack advancements:

* **Open Kernel Modules (`nvidia-open`):** Fully standard on the [NVIDIA 560 driver branch](https://www.nvidia.com/en-us/drivers/details/230918/) and recommended for the Ada Lovelace architecture on 580/590+ production branches ([NVIDIA 580/590 Linux drivers](https://www.nvidia.com/en-us/drivers/details/267258/)).  
* **Multi-Monitor VRR Support:** Historically restricted under Linux drivers, native multi-monitor Variable Refresh Rate support was introduced in the [NVIDIA 570 Linux driver series](https://9to5linux.com/nvidia-570-linux-graphics-driver-promises-vrr-support-on-multi-monitor-setups). This allows high-refresh VRR gaming on `DP-1` while `HDMI-A-1` remains operational at a fixed 100 Hz refresh rate.  
* **Explicit Synchronization (`linux-drm-syncobj-v1` & `IN_FENCE_FD`):** Critical protocol infrastructure on NVIDIA driver stacks to guarantee proper frame ordering and completely prevent buffer swapping stutter across XWayland applications, native Wayland surfaces, and high-framerate games.  
* **Kernel & Driver Verification Checklist:**  
  * Verify KMS modesetting parameter: `cat /sys/module/nvidia_drm/parameters/modeset` must return `Y`.  
  * Verify DRM framebuffer device support: `cat /sys/module/nvidia_drm/parameters/fbdev` should return `Y`.  
  * Ensure system packages `libnvidia-egl-wayland1` and `libnvidia-egl-gbm1` are installed to support EGL external platform allocations within Smithay.  
  * *NVIDIA Driver Caveat:* The `nvidia-drm` driver currently lacks support for standard DRM plane properties `COLOR_ENCODING` and `COLOR_RANGE`. Color transforms must be executed directly within the GPU compositor's OpenGL fragment shaders.

## **4.2 Build Toolchain & Zen 4 Native Optimization**

Install the required system libraries and dependencies on Ubuntu 26.10:

```
sudo apt update && sudo apt install -y \
  build-essential \
  pkg-config \
  clang \
  libclang-dev \
  libseat-dev \
  libinput-dev \
  libudev-dev \
  libgbm-dev \
  libxkbcommon-dev \
  libegl1-mesa-dev \
  libgles2-mesa-dev \
  libwayland-dev \
  libpixman-1-dev \
  xwayland
```

Ensure modern Rust (1.88+) is installed via `rustup`. Configure compilation flags tailored specifically to the AMD Ryzen 9 7900X Zen 4 architecture by creating .cargo/config.toml within the project root:

```
[build]
rustflags = ["-C", "target-cpu=znver4"]
```

## **4.3 Login Manager Migration (`greetd` \+ `tuigreet`)**

GDM dynamic screen detection often spawns login interfaces on arbitrary secondary screens and lacks fine-grained environment variable control. Replace GDM with greetd and tuigreet.

Configure `/etc/greetd/config.toml`:

```
[default_session]
command = "tuigreet --time --cmd 'env FREETYPE_PROPERTIES=\"cff:no-stem-darkening=0 type1:no-stem-darkening=0 t1cid:no-stem-darkening=0 autofitter:no-stem-darkening=0\" ENABLE_VAMPIRE_COMPOSITOR=1 my-compositor-binary'"
user = "greeter"
```

---

# **5\. Custom Wayland Compositor Architecture (Rust \+ Smithay)**

## **5.1 Why Smithay & Pinning Strategy**

Smithay provides modular abstractions over DRM/KMS, EGL/GBM, `libinput`, and core Wayland protocols via a safe, idiomatic Rust architecture driven by the `calloop` event loop.

### **Crate Pinning Strategy**

* Target the **Smithay `0.7.0` release** (published on crates.io), which incorporates stable abstractions for [Smithay drm\_syncobj docs](https://smithay.github.io/smithay/smithay/wayland/drm_syncobj/index.html) (`smithay::wayland::drm_syncobj`), DMA-BUF feedback v4, `OutputDamageTracker`, seat input mechanisms, and modular XWayland integration.  
* Use Smithay's minimalist `smallvil` example as the core application scaffold, utilizing the larger `anvil` reference implementation for DRM/udev physical hardware initialization patterns ([Smithay 0.7.0 vs master audit](https://github.com/tuna-os/tuna-desktop/issues/1047)).  
* *Protocol Note:* Color management protocols (`wp-color-management-v1`) are undergoing continuous upstream stabilization; perform sRGB adjustments via explicit fragment shaders within the rendering pipeline.

## **5.2 Module & Directory Structure**

```
my-compositor/
├── .cargo/
│   └── config.toml             # target-cpu = "znver4"
├── Cargo.toml
└── src/
    ├── main.rs                 # Calloop loop, CLI options (--winit vs --udev)
    ├── state.rs                # CompositorState, Space, Seat, OutputMap, WindowMemory
    ├── outputs.rs              # DP-1 & HDMI-A-1 topology, EDID matching, refresh loops
    ├── input.rs                # Libinput events, hotkeys, proportional Y edge-mapping
    ├── window_ops.rs           # PointerGrab move/resize, auto-rescaling, workspace swap
    ├── memory.rs               # JSON window geometry store (~/.local/state/window_memory.json)
    ├── protocols.rs            # xdg-shell, layer-shell, drm-syncobj, xwayland
    ├── shaders.rs              # OpenGL ES shaders (sRGB clamp, dimming, filter)
    └── ipc.rs                  # Unix domain socket server for status & control commands
```

## **5.3 Deep Dive: The 4 Dual-Monitor Innovations**

```
        Physical Monitor Setup (Both 27" Diagonal Height)
+-----------------------------------+-----------------------------+
|                                   |                             |
|       LG 27GS95QE (WOLED)         |      AOC 27B3HA2 (IPS)      |
|       2560 x 1440 @ 240Hz         |     1920 x 1080 @ 100Hz     |
|             (DP-1)                |         (HDMI-A-1)          |
|                                   |                             |
+-----------------------------------+-----------------------------+
 0,0                            2560,0  2560,0                4480,0
 [ Y: 0 .. 1440 ]                       [ Y: 0 .. 1080 ]
```

### **1\. Deterministic Output Topology & Zero-Scramble Wake**

Hardcode the exact physical output mapping inside `src/outputs.rs` by cross-referencing connector names and EDID details:

```
pub fn setup_outputs(space: &mut Space<Window>) {
    // DP-1: LG OLED 1440p 240Hz at Logical (0, 0)
    // HDMI-A-1: AOC IPS 1080p 100Hz at Logical (2560, 0)
}
```

Each display output executes its rendering loop independently on its respective hardware vblank signals. If an output triggers a temporary DPMS sleep state or disconnect signal, windows located on that space remain anchored at their logical coordinates within the compositor's internal topology matrix. Surfaces are never collapsed onto surviving monitors.

### **2\. Proportional Physical Edge-Mapping**

Because both displays feature identical 27" vertical physical dimensions, crossing the border between the 1440p and 1080p outputs requires mapping the mouse cursor's relative physical position across the boundary:

```
// Mapped calculation when cursor crosses from LG (1440p) to AOC (1080p)
if current_x < 2560 && next_x >= 2560 {
    let normalized_y = current_y / 1440.0;
    let mapped_y = (normalized_y * 1080.0).clamp(0.0, 1079.0);
    seat.get_pointer().warp(Point::from((2560.0, mapped_y)));
}
// Mapped calculation when cursor crosses from AOC (1080p) to LG (1440p)
else if current_x >= 2560 && next_x < 2560 {
    let normalized_y = current_y / 1080.0;
    let mapped_y = (normalized_y * 1440.0).clamp(0.0, 1439.0);
    seat.get_pointer().warp(Point::from((2559.0, mapped_y)));
}
```

This math eliminates the 360-pixel dead-zone boundary along the bottom-right display edge, allowing the cursor to glide across the physical bezel seam without obstruction.

### **3\. Percentage-Based Window Memory (window\_memory.json)**

Window geometry persistence relies on normalized percentages rather than absolute pixel coordinates, allowing layout restoration across differing screen resolutions:

```
{
  "org.pwmt.zathura": {
    "output_edid": "GSM5C7C",
    "x_pct": 0.05,
    "y_pct": 0.05,
    "w_pct": 0.40,
    "h_pct": 0.90,
    "maximized": false
  }
}
```

Target bounds are provided to clients during initial `xdg_toplevel::configure` events before surface mapping, eliminating visual resize flashing. Window state mutations trigger debounced background writes to disk via dedicated worker threads.

### **4\. Live Auto-Rescaling Drags & Instant Monitor Swap**

During interactive window movement grabs across display boundaries, the compositor dynamically rescales window bounds based on output scale ratios:

* Moving from `DP-1` (1440p) to `HDMI-A-1` (1080p): Scale factor \= 1080 / 1440 \= 0.75  
* Moving from `HDMI-A-1` (1080p) to `DP-1` (1440p): Scale factor \= 1440 / 1080 \= 1.333

Window dimensions dynamically scale to match target density, adjusting top-left frame offsets to keep the cursor centered on the window titlebar. Single-key hotkey combinations swap active workspaces between outputs instantly while automatically recalculating proportional geometries.

## **5.4 Shell UI & Ecosystem Delegation**

To maintain focus on core compositor engineering, delegate standard desktop shell components to external Wayland utilities via established protocols:

| Task / Domain | Technical Approach & Recommended Tools | Protocol / Infrastructure |
| :---- | :---- | :---- |
| **Desktop Shell UI** | Minimal **Waybar** \+ **Fuzzel** for initial bring-up. Transition to **AGS / Astal** (TypeScript/GTK4) or **Quickshell** (QML/Qt6) for custom UI development. | `zwlr_layer_shell_v1`, Custom IPC Socket |
| **Session Locking** | **hyprlock** or custom `layer-shell` lock screen | `ext-session-lock-v1` |
| **Screen Sharing / Portals** | **xdg-desktop-portal-wlr** alongside `xdg-desktop-portal-gtk` for standard browser/OBS desktop recording | `org.freedesktop.portal.ScreenCast` |
| **X11 App Support** | Embedded XWayland management | `smithay::xwayland` bridge |

## **5.5 Visual Design & UX Blueprint: Zero-Chrome OLED \+ IPS Mission Control**

### **Core Philosophy: Asymmetric Screen Roles**

Mainstream desktop environments (GNOME, KDE) force one UI philosophy across both monitors, wasting screen space and exposing OLED panels to static burn-in chrome. This desktop splits the two monitors into distinct asymmetric roles:

* **LG 27GS95QE (`DP-1`) — Zero-Chrome Active Focus Canvas:** No permanent top bar, dock, or static status badges. Every pixel is reserved for active apps and games.  
* **AOC 27B3HA2 (`HDMI-A-1`) — Chrome-Heavy Mission Control:** Permanent top bar, system stats, MPRIS Spotify controls, always-on comms (Discord, Slack), and all notification toasts and unread badges with zero burn-in anxiety.

### **Primary Display Spec (`DP-1` — LG 27" 1440p 240 Hz WOLED)**

* **Zero Permanent Chrome:** Reclaims 100% of the 1440px vertical space and eliminates static WOLED burn-in vectors from pinned docks or bright notification badges.  
* **100% Maximized Default Mode:** Edge-to-edge `2560x1440` (`xdg_toplevelMaximized` state) is the primary default mode on `DP-1`, stripping drop shadows and outer padding for VS Code, Android Studio, Chrome, and terminals. Apps can persist `"maximized": true` defaults in `window_memory.json`.  
* **Zero Border When Solo (Free Direct Scanout):** When a single window is maximized at 100% with no HUD open, the compositor omits even the 1px border—preventing static edge lines on the OLED and letting Smithay's `DrmCompositor` pass the window straight through via zero-copy Direct Scanout.  
* **Maximized vs. Fullscreen Separation:** Keeping `Maximized` distinct from `Fullscreen` ensures maximizing dev apps never triggers fullscreen-only OLED VRR or gaming notification routing; those remain reserved strictly for fullscreen games and video.  
* **Hybrid Floating \+ Snap Presets (No Rigid Auto-Tiling):** Avoids strict BSP/master-stack tiling that crushes multi-pane apps (Android Studio, VS Code sidebars, Chrome DevTools). Supports instant hotkey presets (**100% Maximize**, **65/35 Dev Split**, **50/50 Balanced Split**) with borderless windows separated only by a muted `1px #1E1E2E` boundary when split.  
* **On-Demand Hover Command Palette HUD:** Summoned via hotkey (`Super + Space`) as a centered floating overlay (`#0D0D10` elevated surface, Inter font, 120–180 ms 240 Hz spring animation) for launching apps, switching windows, and quick commands; dismisses immediately on `Esc` or focus loss.

### **Secondary Display Spec (`HDMI-A-1` — AOC 27" 1080p 100 Hz IPS)**

* **Permanent Mission Control Top Bar:** Spans the full 1920px top edge with clock, network/audio controls, system meters, system tray, and an embedded **MPRIS Spotify controller** (track title, play/pause, scroll volume) so media never interrupts `DP-1`.  
* **Always-On Comms & Reference Layout:** Dedicated home for Discord, Slack, Spotify, docs, or terminal/emulator logs with zero burn-in risk.  
* **Centralized Notifications & Unread Badges:** All D-Bus notification toasts and `StatusNotifierItem` / launcher-entry unread badge counts (Slack pings, Discord DMs, finished AI editor runs) are routed strictly to `HDMI-A-1`.

### **Visual Tokens & Shell Toolkit**

* **OLED Canvas:**`#000000` (true black, turns WOLED pixels off)  
* **Elevated HUD & Panels:**`#0D0D10`  
* **Split Window Boundary:**`1px #1E1E2E` (omitted when a single window is 100% maximized)  
* **Typography:**`Inter` (UI) \+ `JetBrains Mono` (code and telemetry)  
* **Motion:** 120–180 ms spring curves tuned for 240 Hz  
* **Shell Toolkit Choice:** Build the asymmetric layer-shell UI in **AGS / Astal** (TypeScript/JSX \+ GTK4, fastest TypeScript/CSS iteration with built-in PipeWire/MPRIS/Tray services) or **Quickshell** (Qt6/QML, instant hot-reload, smoother GPU-accelerated animations, live window previews, and better gamma-aware Qt text rendering).

---

# **6\. Hardware-Exclusive Optimizations (Performance, OLED & Gaming)**

## **6.1 Performance Benchmarks & Targets**

| Metric | Mainstream DE (GNOME / KDE) | Dedicated Custom Compositor |
| :---- | :---- | :---- |
| **Idle Memory Footprint** | \~400 MB – 1.2 GB | **\~30 MB – 80 MB** |
| **Idle CPU Utilization** | \~1.0% – 3.0% background poll | **\~0.0%** (Fully event-driven `calloop`) |
| **240 Hz Frame Budget** | 4.17 ms (Shared with shell layout engines) | **4.17 ms** (Dedicated native Rust path) |
| **XWayland Latency** | Dependent on dynamic compositing mode | Zero-copy Direct Scanout \+ Explicit Sync |

## **6.2 Zero-Overhead Gaming Pipeline**

```
          [ Render Loop Logic ]
                   |
     Is Focused Surface Fullscreen?
                  / \
                 /   \
               YES    NO
               /       \
              v         v
    [ Direct Scanout ] [ Output Damage Tracker ]
    Bypass Compositor   Render only changed regions
    Hand DMABUF to DRM  Keep GPU power states low
    Enable VRR (DP-1)   Lock DP-1 at static 240Hz
```

* **Direct Scanout Path:** When a single fullscreen opaque surface occupies `DP-1`, the compositor bypasses composition rendering entirely, submitting the application's underlying DMABUF directly to the primary hardware DRM plane.  
* **Damage Tracking:** Integration of Smithay's `OutputDamageTracker` ensures screen regions are only redrawn when damaged, keeping GPU core clocks at low power states during desktop idle.  
* **Conditional Fullscreen-Only VRR (OLED Flicker Prevention):** OLED panels experience minor gamma fluctuations when refresh rates dynamically shift across dark scenes. To prevent this, `DP-1` is held at a static 240 Hz mode during standard desktop usage. Variable Refresh Rate (Adaptive Sync) is activated exclusively when a whitelisted fullscreen game occupies the display.  
* **Notification Isolation:** While gaming mode is active on `DP-1`, background notifications and dialog overlays automatically route to `HDMI-A-1` to prevent focus stealing.

## **6.3 OLED Longevity & Visual Polish**

* **True Black Surfaces:** Enforce pure `#000000` dark background tokens across shell panels to take advantage of OLED pixel-off capabilities.  
* **Idle Panel Dimming:** Automatically lower brightness output on static shell components following 30 seconds of input inactivity, accompanied by subtles 1-pixel positional shifts over time to mitigate static image retention.  
* **Custom sRGB Fragment Shader:** Load custom OpenGL ES fragment shaders on `DP-1` to map standard SDR colors accurately into the sRGB color space, preventing unwanted wide-gamut saturation.

```
// Minimal GLES Fragment Shader for sRGB Color Clamping
precision mediump float;
varying vec2 v_texcoord;
uniform sampler2d tex;

void main() {
    vec4 color = texture2D(tex, v_texcoord);
    // Apply gamut clamping transformations for standard SDR surfaces
    gl_FragColor = vec4(clamp(color.rgb, 0.0, 1.0), color.a);
}
```

---

# **7\. Phased Implementation Roadmap & Verification Checkpoints**

```
[ Phase 0: Baseline ] ──> [ Phase 1: Prototype ] ──> [ Phase 2: Core Infrastructure ]
                                                                   │
[ Phase 4: Full Cutover ] <── [ Phase 3: Hardware Bring-Up ] <─────┘
```

## **Phase 0: Immediate Baseline & Environment Prep (Day 1\)**

1. Deploy updated font rendering configurations (`~/.config/fontconfig/fonts.conf` and `~/.config/environment.d/freetype.conf`).  
2. Verify NVIDIA driver parameters (`nvidia-drm.modeset=1`, `nvidia-drm.fbdev=1`).  
3. Check and set `CAP_SYS_NICE` readiness and inspect the Ryzen 9 7900X CCD core map via `lscpu -e` (keeping optional BIOS iGPU disable noted only as a zero-cost software hygiene option).  
4. Install system build dependencies and set up the Rust native target toolchain (`znver4`).  
* **Verification Checkpoint:** `fc-match -v` confirms grayscale antialiasing and `hintslight` defaults; `/sys/module/nvidia_drm/parameters/modeset` returns `Y`; native Rust builds execute properly.

## **Phase 1: Nested Dual-Monitor Prototype (Weekend 1\)**

1. Fork Smithay's `smallvil` running on the `winit` backend inside an active Ubuntu desktop session.  
2. Initialize two simulated output surfaces (`1280x720` and `960x540`) matching the exact 4:3 scale ratio of the target displays.  
3. Implement proportional Y-axis pointer edge-mapping within `input.rs`.  
4. Implement live auto-rescaling within `window_ops.rs` pointer grabs.  
* **Verification Checkpoint:** Launch two terminal windows inside the nested window. Moving the cursor across the vertical output boundary demonstrates smooth transitions across the seam. Dragging windows between target displays scales bounds dynamically while maintaining top-left frame alignment under the cursor.

## **Phase 2: Persistence, Layer Shell & IPC Integration (Weekend 2\)**

1. Build percentage-based geometry storage (`memory.rs`) backed by asynchronous JSON reads/writes (`window_memory.json`).  
2. Integrate protocols for `zwlr_layer_shell_v1` and set up the Unix domain socket IPC system (`ipc.rs`).  
3. Directly construct the asymmetric shell layout via layer-shell protocols: attach the Mission Control Top Bar, MPRIS Spotify controller, and central notification hub to `HDMI-A-1`, attach the `Super + Space` Hover Command Palette HUD to `DP-1`, and wire 100% maximize (`"maximized": true` per-app defaults) plus 65/35 and 50/50 window snap presets.  
* **Verification Checkpoint:** Closing and launching applications restores relative canvas coordinates. Workspace monitor swaps execute through single hotkeys.

## **Phase 3: Native TTY3 DRM/NVIDIA Bring-Up (Weekend 3\)**

1. Adapt the compositor execution model to Smithay's `udev` and DRM/GBM backends, targeted directly at hardware node `card1`.  
2. Configure explicit Wayland synchronization (`smithay::wayland::drm_syncobj`), `OutputDamageTracker`, `pointer-constraints`, `relative-pointer`, and XWayland integrations.  
3. Safely test compositor bring-up on `TTY3` (`Ctrl+Alt+F3`), preserving the standard GNOME session on `TTY2` for fallback access.  
* **Verification Checkpoint:** Smooth 240 Hz output rendering on `DP-1` with concurrent 100 Hz display rendering on `HDMI-A-1`. Zero surface flickering in XWayland windows, with clean state retention across DPMS monitor sleep/wake cycles.

## **Phase 4: OLED Shaders, Direct Scanout & Final Cutover (Ongoing Polish)**

1. Implement direct scanout logic alongside conditional fullscreen VRR toggles for `DP-1`.  
2. Integrate sRGB color-clamping OpenGL fragment shaders and screen-dimming mechanisms.  
3. Build out custom desktop UI shells using AGS/Astal or Quickshell. Configure `xdg-desktop-portal-wlr` for system screen sharing capabilities.  
4. Configure Dual-CCD CPU affinity rules, `SCHED_RR` \+ `mlockall` compositor hardening, `wp-tearing-control-v1`, and the optional 240 Hz OLED CRT beam simulator shader toggle. Polish 240 Hz spring animations for the Hover HUD and verify zero-border Direct Scanout pass-through on solo 100%-maximized windows on `DP-1`.  
5. Replace GDM with `greetd` \+ `tuigreet` configured to launch the custom compositor on boot.  
* **Verification Checkpoint:** Fullscreen applications bypass compositing overhead to trigger native VRR on `DP-1` without desktop gamma flickering. System cold boots cleanly into `greetd` on `DP-1` and launches the custom environment.

---

# **8\. Quick Reference: Key Protocols & Resources**

| Functionality Domain | Required Protocol Specification | Wayland Protocol Identifier | Smithay Module / Crate Architecture |
| :---- | :---- | :---- | :---- |
| **Core Windowing** | XDG Shell | `xdg-shell` | `smithay::wayland::shell::xdg` |
| **Explicit Synchronization** | DRM Render Node Sync Objects | `linux-drm-syncobj-v1` | `smithay::wayland::drm_syncobj` |
| **Desktop Shell Components** | WLR Layer Shell Protocol | `zwlr_layer_shell_v1` | `smithay::wayland::shell::wlr_layer` |
| **Session Locking** | Wayland Session Lock Protocol | `ext-session-lock-v1` | `smithay::wayland::session_lock` |
| **Gaming Pointer Capture** | Pointer Constraints & Relative Pointer | `pointer-constraints-unstable-v1` | `smithay::wayland::pointer_constraints` |
| **Screen Cast / Portals** | Desktop Portal ScreenCast | `org.freedesktop.portal.ScreenCast` | `xdg-desktop-portal-wlr` |
| **X11 Legacy Support** | Direct XWayland Bridge | `xwayland` protocol | `smithay::xwayland` |
| **Color Management** | Color Management Protocol | `wp-color-management-v1` | Handled via GLES Custom Shaders **Async Tearing Control** Async Page Flips / Tearing Control `wp-tearing-control-v1` `smithay::wayland::tearing_control` **Real-Time / CCD Pinning** Real-Time Scheduling & CPU Affinity `CAP_SYS_NICE` / `SCHED_RR` `sched_setaffinity` \+ `mlockall`  |

