>This is made by ChatGPT

# gpui_windows_openvr_overlay

Windows GPUI backend with OpenVR overlay presentation. The OpenVR platform
creates a GPUI surface without a desktop render window and renders GPUI's
scene directly into one of three D3D11 textures submitted to SteamVR.

The package is Windows-only and currently targets the GPUI source revision
`95da82609153baead930e68fd862219dccc39dc1`.

## Depend on the crate

This backend uses GPUI platform APIs that are not present in the published
crates.io GPUI `0.2.2` package, so the crate is distributed from Git and pins
the compatible Zed source revision. Add GPUI from the same revision and the
overlay crate from your fork or release repository:

```toml
[target.'cfg(target_os = "windows")'.dependencies]
gpui = { git = "https://github.com/zed-industries/zed", rev = "95da82609153baead930e68fd862219dccc39dc1", package = "gpui" }
gpui_windows_openvr_overlay = { git = "https://github.com/<your-account>/zed", rev = "<release-commit>", package = "gpui_windows_openvr_overlay" }
```

Use `gpui_windows_openvr_overlay::WindowsPlatform` as the app's GPUI platform and pass
it an `OpenVrOverlay` created from `OpenVrOverlayConfig`. The overlay config
works for both regular overlays and SteamVR dashboard tabs; the handle also
supports HMD-, controller-, and absolute tracked-space transforms.

Use `WindowsPlatform::new_openvr(overlay)` for a windowless GPUI surface. The
GPUI `Window` remains as the framework's layout and input model, but it has no
native HWND and does not produce a desktop window. The platform uses an
invisible message-only HWND for the Windows dispatcher; it is not a render
surface and does not appear in the desktop window system.

## Run the sample

From the Zed workspace root on Windows with the SteamVR runtime installed,
CMake, LLVM/libclang, and the Visual C++ build tools available:

```powershell
cargo run -p gpui_windows_openvr_overlay --example overlay
```

Append `-- --dashboard` to create a dashboard tab instead of a regular overlay.
The sample renders at 1280 by 800 physical pixels. Leave `resolution` as
`None` to use the initial GPUI surface size. Point a controller at the button:
it changes color on hover and increments a click counter. A yellow crosshair
shows the cursor coordinates received by GPUI.

## Attach a panel to a VRChat hand

```powershell
cargo run -p gpui_windows_openvr_overlay --example wrist_attachment
cargo run -p gpui_windows_openvr_overlay --example wrist_attachment -- --left
```

The example asks OpenVR for the selected left- or right-hand controller and
sets a tracked-device-relative transform. The overlay then follows that
controller without per-frame pose updates. Its local transform in
`examples/wrist_attachment.rs` places the panel above the controller; adjust
the offset and rotation for your controller and grip.
It includes the same hover/click button and cursor crosshair as the regular
overlay example.

This follows the controller position and orientation. It does not read VRChat's
avatar skeleton or attach to the avatar's wrist bone. That would require a
separate VRChat pose-data integration.

## Create an offscreen GPUI surface

Create the overlay first and pass it to the dedicated platform. Opening a
GPUI window creates only the framework surface; no Win32 application window
is created:

```rust,ignore
let overlay = OpenVrOverlay::create(OpenVrOverlayConfig::new(
    "com.example.settings",
    "Settings",
))?;
let platform = Rc::new(WindowsPlatform::new_openvr(overlay)?);
let app = gpui::Application::with_platform(platform);
```

GPUI draws directly into the active D3D11 texture from a three-texture ring.
That same `ID3D11Texture2D` is passed to `IVROverlay::SetOverlayTexture`; there
is no intermediate desktop render target, GPU copy, or CPU readback. Use a
transparent `WindowBackgroundAppearance` for transparent areas. The texture
format is BGRA8.

The platform polls OpenVR mouse movement and button events and sends GPUI
`PlatformInput` events directly, so hover, click, and drag do not depend on a
Win32 mouse message or HWND. A `WindowsPlatform` created with
`new_openvr` hosts one GPUI surface; create a separate platform for each
overlay. Dashboard overlays also create a thumbnail handle; set its icon with
`set_thumbnail_texture` or `set_thumbnail_from_file`.

## Notes

- `gpui_windows_openvr_overlay` is a separate backend crate and does not replace
  `gpui_windows` in the workspace's default `gpui_platform` selection. An app
  using this backend must construct `WindowsPlatform` directly, as the sample
  does.
- SteamVR must be running before `OpenVrOverlay::create` is called.
- The first version targets Windows and OpenVR's current `IVROverlay` FnTable.
  Runtime/device behavior still needs validation with the target SteamVR setup.
