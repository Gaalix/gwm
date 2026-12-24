# In-Repo Icon & Cursor Themes (gwm-scoped)

Downloaded third-party themes installed here are gitignored (`config/share/icons/*/`) and scoped exclusively to `gwm` sessions via `XDG_DATA_DIRS` and `XCURSOR_PATH` so host `~/.config/` and `~/.local/share/icons/` stay untouched.

## Active Themes
- **Cursor theme (`macOS-White`, 24px):** `ful1e5/apple_cursor` `v2.0.1` (`macOS-White.tar.xz`)
  - Pure white macOS pointer with crisp dark outline, 14 embedded HiDPI sizes (16–96px), full XCursor + `wp_cursor_shape_v1` coverage (`all-resize` symlinked to `all-scroll`).
  - Re-install:
    ```bash
    curl -fsSL https://github.com/ful1e5/apple_cursor/releases/download/v2.0.1/macOS-White.tar.xz | tar -xJ -C config/share/icons/
    ln -sf all-scroll config/share/icons/macOS-White/cursors/all-resize
    ```
- **Obsidian icon overlay:** in-repo `config/share/icons/Obsidian/` (`Inherits=breeze-dark,adwaita,hicolor`), providing flat Obsidian window-control symbolic overrides.
- **Optional `WhiteSur-dark`:** not required; if installed, it inherits `breeze-dark,hicolor`.
  - Re-install:
    ```bash
    git clone --depth 1 https://github.com/vinceliuice/WhiteSur-icon-theme.git /tmp/WhiteSur-icon-theme
    /tmp/WhiteSur-icon-theme/install.sh -d config/share/icons -t default
    rm -rf /tmp/WhiteSur-icon-theme config/share/icons/WhiteSur-light
    sed -i 's/^Inherits=.*/Inherits=breeze-dark,hicolor/' config/share/icons/WhiteSur-dark/index.theme
    gtk-update-icon-cache -f -t config/share/icons/WhiteSur-dark
    ```
