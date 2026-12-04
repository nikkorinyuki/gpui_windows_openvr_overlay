use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, ensure};
use gpui::*;
use gpui_util::ResultExt;
use raw_window_handle as rwh;
use windows::Win32::Foundation::HWND;

use crate::{Callbacks, DirectXDevices, DirectXRenderer, OpenVrOverlay, WindowsDisplay};

pub(crate) struct OpenVrWindow(Rc<OpenVrWindowInner>);

struct OpenVrWindowInner {
    bounds: Cell<Bounds<Pixels>>,
    renderer: RefCell<DirectXRenderer>,
    overlay: Rc<RefCell<OpenVrOverlay>>,
    callbacks: Callbacks,
    input_handler: Cell<Option<PlatformInputHandler>>,
    mouse_position: Cell<Point<Pixels>>,
    hovered: Cell<bool>,
    visible: Cell<bool>,
    background_appearance: Cell<WindowBackgroundAppearance>,
    appearance: WindowAppearance,
    foreground_executor: ForegroundExecutor,
    background_executor: BackgroundExecutor,
    opened: Rc<Cell<bool>>,
}

impl OpenVrWindow {
    pub(crate) fn new(
        params: WindowParams,
        directx_devices: &DirectXDevices,
        foreground_executor: ForegroundExecutor,
        background_executor: BackgroundExecutor,
        overlay: Rc<RefCell<OpenVrOverlay>>,
        appearance: WindowAppearance,
        opened: Rc<Cell<bool>>,
    ) -> Result<Self> {
        let configured_resolution = overlay.borrow().resolution();
        let width = configured_resolution
            .map(|resolution| resolution.0)
            .unwrap_or_else(|| params.bounds.size.width.as_f32().max(1.0) as u32)
            .max(1);
        let height = configured_resolution
            .map(|resolution| resolution.1)
            .unwrap_or_else(|| params.bounds.size.height.as_f32().max(1.0) as u32)
            .max(1);
        ensure!(
            width <= 16_384 && height <= 16_384,
            "OpenVR surface resolution cannot exceed 16384 pixels per dimension"
        );
        overlay.borrow_mut().set_resolution(Some((width, height)))?;
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(width as f32), px(height as f32)),
        };
        let renderer =
            DirectXRenderer::new_offscreen(directx_devices, overlay.clone(), width, height)?;
        let visible = overlay.borrow().is_visible();
        let inner = Rc::new(OpenVrWindowInner {
            bounds: Cell::new(bounds),
            renderer: RefCell::new(renderer),
            overlay,
            callbacks: Callbacks::default(),
            input_handler: Cell::new(None),
            mouse_position: Cell::new(point(px(0.0), px(0.0))),
            hovered: Cell::new(false),
            visible: Cell::new(visible),
            background_appearance: Cell::new(WindowBackgroundAppearance::Opaque),
            appearance,
            foreground_executor,
            background_executor,
            opened,
        });
        start_frame_pump(Rc::downgrade(&inner));
        Ok(Self(inner))
    }
}

fn start_frame_pump(inner: Weak<OpenVrWindowInner>) {
    let Some(window) = inner.upgrade() else {
        return;
    };
    window
        .foreground_executor
        .spawn(async move {
            loop {
                let Some(window) = inner.upgrade() else { break };
                let background_executor = window.background_executor.clone();
                drop(window);
                background_executor.timer(Duration::from_millis(12)).await;
                let Some(window) = inner.upgrade() else { break };
                if let Err(error) = dispatch_openvr_events(&window) {
                    log::error!("OpenVR event polling failed: {error:#}");
                    break;
                }
                if window.overlay.borrow().is_visible() {
                    if let Some(mut callback) = window.callbacks.request_frame.take() {
                        callback(RequestFrameOptions {
                            require_presentation: true,
                            signal_source: FrameRequestSource::LocalSchedule,
                            ..Default::default()
                        });
                        window.callbacks.request_frame.set(Some(callback));
                    }
                }
            }
        })
        .detach();
}

fn dispatch_openvr_events(window: &OpenVrWindowInner) -> Result<()> {
    let inputs = window.overlay.borrow_mut().poll_platform_input()?;
    for input in inputs {
        match &input {
            PlatformInput::MouseMove(event) => window.mouse_position.set(event.position),
            PlatformInput::MouseDown(event) => window.mouse_position.set(event.position),
            PlatformInput::MouseUp(event) => window.mouse_position.set(event.position),
            _ => {}
        }
        dispatch_input(window, input);
    }

    let visible = window.overlay.borrow().is_visible();
    if window.visible.replace(visible) != visible {
        if let Some(mut callback) = window.callbacks.active_status_change.take() {
            callback(visible);
            window.callbacks.active_status_change.set(Some(callback));
        }
        if let Some(mut callback) = window.callbacks.visibility_change.take() {
            callback(if visible {
                WindowVisibility::Visible
            } else {
                WindowVisibility::Hidden
            });
            window.callbacks.visibility_change.set(Some(callback));
        }
    }

    let hovered = window.overlay.borrow().is_hover_target();
    if window.hovered.replace(hovered) != hovered {
        if let Some(mut callback) = window.callbacks.hovered_status_change.take() {
            callback(hovered);
            window.callbacks.hovered_status_change.set(Some(callback));
        }
        if !hovered {
            dispatch_input(
                window,
                PlatformInput::MouseExited(MouseExitEvent {
                    position: window.mouse_position.get(),
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
            );
        } else {
            dispatch_input(
                window,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: window.mouse_position.get(),
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
            );
        }
    }
    Ok(())
}

fn dispatch_input(window: &OpenVrWindowInner, input: PlatformInput) {
    if let Some(mut callback) = window.callbacks.input.take() {
        callback(input);
        window.callbacks.input.set(Some(callback));
    }
}

impl rwh::HasWindowHandle for OpenVrWindow {
    fn window_handle(&self) -> std::result::Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        Err(rwh::HandleError::Unavailable)
    }
}

impl rwh::HasDisplayHandle for OpenVrWindow {
    fn display_handle(&self) -> std::result::Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::windows())
    }
}

impl PlatformWindow for OpenVrWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.bounds.get()
    }
    fn is_maximized(&self) -> bool {
        false
    }
    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }
    fn content_size(&self) -> Size<Pixels> {
        self.0.bounds.get().size
    }

    fn resize(&mut self, new_size: Size<Pixels>) {
        let width = new_size.width.as_f32().max(1.0).round() as u32;
        let height = new_size.height.as_f32().max(1.0).round() as u32;
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(width as f32), px(height as f32)),
        };
        self.0.bounds.set(bounds);
        self.0
            .overlay
            .borrow_mut()
            .set_resolution(Some((width, height)))
            .log_err();
        let device_size = size(DevicePixels(width as i32), DevicePixels(height as i32));
        self.0.renderer.borrow_mut().resize(device_size).log_err();
        if let Some(mut callback) = self.0.callbacks.resize.take() {
            callback(bounds.size, 1.0);
            self.0.callbacks.resize.set(Some(callback));
        }
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }
    fn appearance(&self) -> WindowAppearance {
        self.0.appearance
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::primary_monitor().map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }
    fn mouse_position(&self) -> Point<Pixels> {
        self.0.mouse_position.get()
    }
    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }
    fn capslock(&self) -> Capslock {
        Capslock::default()
    }
    fn set_input_handler(&mut self, handler: PlatformInputHandler) {
        self.0.input_handler.set(Some(handler));
    }
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.take()
    }
    fn prompt(
        &self,
        _: PromptLevel,
        _: &str,
        _: Option<&str>,
        _: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }
    fn activate(&self) {
        self.0.overlay.borrow_mut().show().log_err();
    }
    fn is_active(&self) -> bool {
        self.0.overlay.borrow().is_visible()
    }
    fn visibility(&self) -> WindowVisibility {
        if self.0.overlay.borrow().is_visible() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }
    fn is_hovered(&self) -> bool {
        self.0.hovered.get()
    }
    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.background_appearance.get()
    }
    fn set_title(&mut self, _: &str) {}
    fn set_background_appearance(&self, appearance: WindowBackgroundAppearance) {
        self.0.background_appearance.set(appearance);
    }
    fn minimize(&self) {
        self.0.overlay.borrow_mut().hide().log_err();
    }
    fn zoom(&self) {
        self.activate();
    }
    fn toggle_fullscreen(&self) {}
    fn is_fullscreen(&self) -> bool {
        false
    }
    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.callbacks.request_frame.set(Some(callback));
    }
    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.0.callbacks.input.set(Some(callback));
    }
    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.active_status_change.set(Some(callback));
    }
    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.callbacks.visibility_change.set(Some(callback));
    }
    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.hovered_status_change.set(Some(callback));
    }
    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.callbacks.resize.set(Some(callback));
    }
    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.moved.set(Some(callback));
    }
    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.display_changed.set(Some(callback));
    }
    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.callbacks.should_close.set(Some(callback));
    }
    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.0.callbacks.hit_test_window_control.set(Some(callback));
    }
    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.callbacks.close.set(Some(callback));
    }
    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.appearance_changed.set(Some(callback));
    }
    fn draw(&self, scene: &Scene) {
        self.0
            .renderer
            .borrow_mut()
            .draw(scene, self.background_appearance())
            .log_err();
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas()
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.0.renderer.borrow().gpu_specs().log_err()
    }
    fn update_ime_position(&self, _: Bounds<Pixels>) {}
    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }
    fn get_raw_handle(&self) -> HWND {
        HWND::default()
    }
}

impl Drop for OpenVrWindowInner {
    fn drop(&mut self) {
        self.opened.set(false);
        if let Some(callback) = self.callbacks.close.take() {
            callback();
        }
    }
}
