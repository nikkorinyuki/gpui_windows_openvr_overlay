use std::rc::Rc;

#[path = "example_support/interaction_demo.rs"]
mod interaction_demo;

use gpui::{
    App, AppContext, Bounds, WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
use gpui_windows_openvr_overlay::{OpenVrOverlay, OpenVrOverlayConfig, OpenVrOverlayKind, WindowsPlatform};

use interaction_demo::InteractionDemo;

fn main() -> anyhow::Result<()> {
    let mut config = OpenVrOverlayConfig::new("com.example.gpui-overlay", "GPUI Overlay");
    config.kind = if std::env::args().any(|arg| arg == "--dashboard") {
        OpenVrOverlayKind::Dashboard
    } else {
        OpenVrOverlayKind::Overlay
    };
    config.width_meters = 1.2;
    config.resolution = Some((1280, 800));
    let overlay = OpenVrOverlay::create(config)?;

    let platform = Rc::new(WindowsPlatform::new_openvr(overlay.clone())?);
    gpui::Application::with_platform(platform).run(move |cx: &mut App| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.0), px(800.0)),
                cx,
            ))),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        cx.open_window(options, move |_window, cx| {
            cx.new(|_| {
                InteractionDemo::new(
                    "GPUI → D3D11 → SteamVR",
                    "Point at the button: hover to highlight, click to count.",
                )
            })
        })
        .expect("open GPUI window");
    });
    Ok(())
}
