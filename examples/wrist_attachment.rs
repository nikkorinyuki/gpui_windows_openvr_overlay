use std::rc::Rc;

#[path = "example_support/interaction_demo.rs"]
mod interaction_demo;

use gpui::{
    App, AppContext, Bounds, WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
use gpui_windows_openvr_overlay::{
    OpenVrControllerRole, OpenVrOverlay, OpenVrOverlayConfig, WindowsPlatform,
};
use interaction_demo::InteractionDemo;

fn main() -> anyhow::Result<()> {
    let mut config = OpenVrOverlayConfig::new("com.example.gpui-wrist-panel", "GPUI Wrist Panel");
    config.width_meters = 0.18;
    config.resolution = Some((512, 256));

    let overlay = OpenVrOverlay::create(config)?;
    let role = if std::env::args().any(|argument| argument == "--left") {
        OpenVrControllerRole::LeftHand
    } else {
        OpenVrControllerRole::RightHand
    };

    // This rotates the panel face toward the top of the hand and offsets it
    // slightly above and in front of the controller's tracked origin.
    // Tune this transform for the controller model and the way it is held.
    let controller_to_panel = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.06],
        [0.0, -1.0, 0.0, -0.03],
    ];
    let device_index = overlay
        .borrow_mut()
        .attach_to_controller(role, controller_to_panel)?;
    println!("Attached to {role:?} controller (tracked device {device_index}).");
    println!("The overlay follows the tracked controller, not VRChat's avatar skeleton.");

    let platform = Rc::new(WindowsPlatform::new_openvr(overlay)?);
    gpui::Application::with_platform(platform).run(move |cx: &mut App| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(512.0), px(256.0)),
                cx,
            ))),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        cx.open_window(options, move |_window, cx| {
            cx.new(|_| {
                InteractionDemo::new(
                    "Controller wrist panel",
                    "Follows the controller, not the VRChat avatar bone.",
                )
            })
        })
        .expect("open offscreen GPUI wrist surface");
    });

    Ok(())
}
