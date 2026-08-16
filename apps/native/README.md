# MoonSnap GPUI

This workspace is the native GPUI migration target. It is additive: the current
Tauri/React desktop application remains the production application while native
vertical slices are implemented and verified here.

## Boundaries

- `crates/ui` owns MoonSnap design tokens, reusable controls, and GPUI views.
- `crates/desktop` owns process startup, key bindings, windows, and shutdown.
- Existing headless Rust crates under `../desktop/src-tauri/crates` remain the
  intended domain, media, rendering, and export services.
- Editor canvases and timelines will live in dedicated feature modules after a
  working vertical slice proves their ownership and rendering requirements.

## Pinned foundation

- `gpui-base`: `d598c6c0a61c23650dd933d58d046c0708085531`
- GPUI/Zed: `cc053a4a6fa2fd0e8793201ed9099466af1be0b1`
- Rust: `1.95.0`

The revisions match the `gpui-component` lockfile at the selected Base commit.
Update them together and re-run compile, interaction, launch, and visual checks.

## Run

```powershell
cargo run --manifest-path apps/native/Cargo.toml --bin moonsnap-gpui
cargo run --manifest-path apps/native/Cargo.toml --bin moonsnap-ui-gallery
cargo run --manifest-path apps/native/Cargo.toml --bin moonsnap-capture-toolbar
```

The first binary is the native MoonSnap shell. The second starts directly in
the component-gallery view. The third opens the standalone capture-toolbar
vertical slice for focused interaction and visual validation.

## Current product contract

- Product: MoonSnap
- Native binary: `moonsnap-gpui`
- Application identity: `com.moonsnap.app` (shared with the existing desktop app)
- Initially verified target: Windows x86-64
- Window policy: opaque, resizable, 1180x760 default, 860x560 minimum
- Distribution, signing, updater ownership, persistence migration, and removal
  of Tauri remain later migration gates.
