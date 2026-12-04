//! OpenVR presentation for GPUI's Direct3D 11 renderer.
//!
//! Overlays can own an offscreen GPUI surface or mirror a native GPUI window.
//! The offscreen path renders directly into a D3D11 texture in the SteamVR
//! texture ring; it does not create a desktop window or copy the rendered frame.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CStr, CString},
    mem::size_of,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use gpui::{
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px,
};
use openvr_sys as vr;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::{Direct3D11::*, Dxgi::Common::*},
        UI::WindowsAndMessaging::*,
    },
    core::Interface,
};

use crate::DirectXRendererDevices;

const MAX_OVERLAY_DIMENSION: u32 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenVrOverlayKind {
    /// An always-available overlay, suitable for settings and utility panels.
    Overlay,
    /// A tab in the SteamVR dashboard. The thumbnail is created as well.
    Dashboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenVrTrackingOrigin {
    Seated,
    Standing,
    RawAndUncalibrated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenVrControllerRole {
    LeftHand,
    RightHand,
}

#[derive(Clone, Debug)]
pub struct OpenVrOverlayConfig {
    pub key: String,
    pub name: String,
    pub kind: OpenVrOverlayKind,
    pub width_meters: f32,
    /// For regular overlays, follow the HMD and appear this far in front of
    /// it. Dashboard overlays ignore these values.
    pub hmd_distance_meters: f32,
    pub hmd_height_meters: f32,
    /// Optional GPUI client-area size in physical pixels. GPUI receives the
    /// resulting `WM_SIZE` and recreates its Direct3D target automatically.
    pub resolution: Option<(u32, u32)>,
    pub show_immediately: bool,
}

impl OpenVrOverlayConfig {
    pub fn new(key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            kind: OpenVrOverlayKind::Overlay,
            width_meters: 1.0,
            hmd_distance_meters: 1.5,
            hmd_height_meters: 0.0,
            resolution: None,
            show_immediately: true,
        }
    }
}

struct Runtime {
    overlay: &'static vr::VR_IVROverlay_FnTable,
    system: &'static vr::VR_IVRSystem_FnTable,
}

thread_local! {
    static OPENVR_RUNTIME: RefCell<Weak<Runtime>> = RefCell::new(Weak::new());
}

impl Runtime {
    fn get() -> Result<Rc<Self>> {
        if let Some(runtime) = OPENVR_RUNTIME.with(|runtime| runtime.borrow().upgrade()) {
            return Ok(runtime);
        }
        unsafe {
            let mut error = vr::EVRInitError_VRInitError_None;
            vr::VR_InitInternal(&mut error, vr::EVRApplicationType_VRApplication_Overlay);
            ensure!(
                error == vr::EVRInitError_VRInitError_None,
                "OpenVR initialization failed: {error:?}"
            );
            if !vr::VR_IsInterfaceVersionValid(vr::IVROverlay_Version.as_ptr().cast()) {
                vr::VR_ShutdownInternal();
                return Err(anyhow!(
                    "SteamVR does not support the requested IVROverlay interface"
                ));
            }
            if !vr::VR_IsInterfaceVersionValid(vr::IVRSystem_Version.as_ptr().cast()) {
                vr::VR_ShutdownInternal();
                return Err(anyhow!(
                    "SteamVR does not support the requested IVRSystem interface"
                ));
            }

            let mut error = vr::EVRInitError_VRInitError_None;
            let table =
                vr::VR_GetGenericInterface(b"FnTable:IVROverlay_028\0".as_ptr().cast(), &mut error);
            if error != vr::EVRInitError_VRInitError_None || table == 0 {
                vr::VR_ShutdownInternal();
                return Err(anyhow!(
                    "Could not obtain OpenVR overlay interface: {error:?}"
                ));
            }
            let system_interface = CStr::from_bytes_with_nul(vr::IVRSystem_Version)
                .context("Invalid IVRSystem interface version")?
                .to_str()
                .context("IVRSystem interface version is not UTF-8")?;
            let system_interface = CString::new(format!("FnTable:{system_interface}"))?;
            let mut system_error = vr::EVRInitError_VRInitError_None;
            let system_table =
                vr::VR_GetGenericInterface(system_interface.as_ptr(), &mut system_error);
            if system_error != vr::EVRInitError_VRInitError_None || system_table == 0 {
                vr::VR_ShutdownInternal();
                return Err(anyhow!(
                    "Could not obtain OpenVR system interface: {system_error:?}"
                ));
            }
            let runtime = Rc::new(Self {
                overlay: &*(table as *const vr::VR_IVROverlay_FnTable),
                system: &*(system_table as *const vr::VR_IVRSystem_FnTable),
            });
            OPENVR_RUNTIME.with(|slot| *slot.borrow_mut() = Rc::downgrade(&runtime));
            Ok(runtime)
        }
    }

    fn check(&self, error: vr::EVROverlayError, operation: &str) -> Result<()> {
        ensure!(
            error == vr::EVROverlayError_VROverlayError_None,
            "OpenVR {operation} failed: {error:?}"
        );
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { vr::VR_ShutdownInternal() }
    }
}

/// OpenVR overlay handles and reusable D3D11 textures. This is deliberately
/// UI-thread-only, like GPUI's Windows platform and its immediate D3D context.
pub struct OpenVrOverlay {
    runtime: Rc<Runtime>,
    key: CString,
    kind: OpenVrOverlayKind,
    main: vr::VROverlayHandle_t,
    thumbnail: Option<vr::VROverlayHandle_t>,
    textures: Vec<ID3D11Texture2D>,
    thumbnail_texture: Option<ID3D11Texture2D>,
    next_texture: usize,
    device_identity: Option<isize>,
    resolution: Option<(u32, u32)>,
    hwnd: Option<HWND>,
    pressed_button: Option<MouseButton>,
    last_click: Option<(MouseButton, Instant, gpui::Point<gpui::Pixels>, usize)>,
    last_pointer_position: gpui::Point<gpui::Pixels>,
}

thread_local! {
    static ATTACHED_OVERLAYS: RefCell<HashMap<isize, Weak<RefCell<OpenVrOverlay>>>> = RefCell::default();
}

impl OpenVrOverlay {
    pub fn create(config: OpenVrOverlayConfig) -> Result<Rc<RefCell<Self>>> {
        ensure!(
            !config.key.is_empty(),
            "OpenVR overlay key must not be empty"
        );
        ensure!(
            config.width_meters.is_finite() && config.width_meters > 0.0,
            "Overlay width must be a positive number of meters"
        );
        ensure!(
            config.hmd_distance_meters.is_finite()
                && config.hmd_distance_meters > 0.0
                && config.hmd_height_meters.is_finite(),
            "HMD-relative overlay position must be finite and in front of the headset"
        );
        if let Some((width, height)) = config.resolution {
            ensure!(
                width > 0
                    && height > 0
                    && width <= MAX_OVERLAY_DIMENSION
                    && height <= MAX_OVERLAY_DIMENSION,
                "Overlay resolution must be between 1 and {MAX_OVERLAY_DIMENSION} pixels per dimension"
            );
        }

        let runtime = Runtime::get()?;
        let key = CString::new(config.key).context("OpenVR overlay key contains a NUL byte")?;
        let name = CString::new(config.name).context("OpenVR overlay name contains a NUL byte")?;
        let mut main = vr::k_ulOverlayHandleInvalid;
        let mut thumbnail = vr::k_ulOverlayHandleInvalid;
        unsafe {
            match config.kind {
                OpenVrOverlayKind::Overlay => runtime.check(
                    (runtime.overlay.CreateOverlay.unwrap())(
                        key.as_ptr().cast_mut(),
                        name.as_ptr().cast_mut(),
                        &mut main,
                    ),
                    "CreateOverlay",
                )?,
                OpenVrOverlayKind::Dashboard => runtime.check(
                    (runtime.overlay.CreateDashboardOverlay.unwrap())(
                        key.as_ptr().cast_mut(),
                        name.as_ptr().cast_mut(),
                        &mut main,
                        &mut thumbnail,
                    ),
                    "CreateDashboardOverlay",
                )?,
            }
            runtime.check(
                (runtime.overlay.SetOverlayWidthInMeters.unwrap())(main, config.width_meters),
                "SetOverlayWidthInMeters",
            )?;
            if config.kind == OpenVrOverlayKind::Overlay {
                // A new CreateOverlay handle has no useful display position
                // until a transform is assigned. Keep it visible in front of
                // the headset by default; apps can later replace this with an
                // absolute world transform using `set_transform_absolute`.
                let transform = vr::HmdMatrix34_t {
                    m: [
                        [1.0, 0.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0, config.hmd_height_meters],
                        [0.0, 0.0, 1.0, -config.hmd_distance_meters],
                    ],
                };
                runtime.check(
                    (runtime
                        .overlay
                        .SetOverlayTransformTrackedDeviceRelative
                        .unwrap())(
                        main,
                        vr::k_unTrackedDeviceIndex_Hmd as u32,
                        &transform as *const _ as *mut _,
                    ),
                    "SetOverlayTransformTrackedDeviceRelative(HMD)",
                )?;
            }
            runtime.check(
                (runtime.overlay.SetOverlayInputMethod.unwrap())(
                    main,
                    vr::VROverlayInputMethod_Mouse,
                ),
                "SetOverlayInputMethod",
            )?;
            if config.show_immediately {
                match config.kind {
                    OpenVrOverlayKind::Overlay => {
                        runtime
                            .check((runtime.overlay.ShowOverlay.unwrap())(main), "ShowOverlay")?;
                    }
                    OpenVrOverlayKind::Dashboard => {
                        (runtime.overlay.ShowDashboard.unwrap())(key.as_ptr().cast_mut());
                    }
                }
            }
        }

        Ok(Rc::new(RefCell::new(Self {
            runtime,
            key,
            kind: config.kind,
            main,
            thumbnail: (thumbnail != vr::k_ulOverlayHandleInvalid).then_some(thumbnail),
            textures: Vec::new(),
            thumbnail_texture: None,
            next_texture: 0,
            device_identity: None,
            resolution: config.resolution,
            hwnd: None,
            pressed_button: None,
            last_click: None,
            last_pointer_position: point(px(0.0), px(0.0)),
        })))
    }

    /// Attach overlay presentation to the GPUI window's Win32 handle. Use the
    /// handle returned by `raw_window_handle::HasWindowHandle` for `Window`.
    pub fn attach_to_window(overlay: &Rc<RefCell<Self>>, hwnd: HWND) -> Result<()> {
        ensure!(
            !hwnd.is_invalid(),
            "Cannot attach OpenVR overlay to an invalid HWND"
        );
        let mut overlay_state = overlay.borrow_mut();
        if let Some((width, height)) = overlay_state.resolution {
            resize_client_area(hwnd, width, height)?;
        }
        overlay_state.hwnd = Some(hwnd);
        ATTACHED_OVERLAYS.with(|attached| {
            attached
                .borrow_mut()
                .insert(hwnd.0 as isize, Rc::downgrade(overlay));
        });
        Ok(())
    }

    /// Convenience adapter for a `gpui::Window` inside an app/window update.
    pub fn attach_to_gpui_window(overlay: &Rc<RefCell<Self>>, window: &gpui::Window) -> Result<()> {
        use raw_window_handle::RawWindowHandle;
        let handle = raw_window_handle::HasWindowHandle::window_handle(window)
            .map_err(|_| anyhow!("GPUI window has no native handle"))?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return Err(anyhow!("OpenVR overlays require GPUI's Win32 platform"));
        };
        Self::attach_to_window(overlay, HWND(handle.hwnd.get() as *mut _))
    }

    pub fn detach(overlay: &Rc<RefCell<Self>>) {
        let mut state = overlay.borrow_mut();
        if let Some(hwnd) = state.hwnd.take() {
            ATTACHED_OVERLAYS.with(|attached| {
                attached.borrow_mut().remove(&(hwnd.0 as isize));
            });
        }
    }

    pub fn show(&mut self) -> Result<()> {
        unsafe {
            match self.kind {
                OpenVrOverlayKind::Overlay => self.runtime.check(
                    (self.runtime.overlay.ShowOverlay.unwrap())(self.main),
                    "ShowOverlay",
                ),
                OpenVrOverlayKind::Dashboard => {
                    (self.runtime.overlay.ShowDashboard.unwrap())(self.key.as_ptr().cast_mut());
                    Ok(())
                }
            }
        }
    }

    pub fn hide(&mut self) -> Result<()> {
        self.runtime.check(
            unsafe { (self.runtime.overlay.HideOverlay.unwrap())(self.main) },
            "HideOverlay",
        )
    }

    pub fn is_visible(&self) -> bool {
        unsafe { (self.runtime.overlay.IsOverlayVisible.unwrap())(self.main) }
    }

    pub(crate) fn is_hover_target(&self) -> bool {
        unsafe { (self.runtime.overlay.IsHoverTargetOverlay.unwrap())(self.main) }
    }

    /// Position the overlay with a 3x4 OpenVR tracking transform in meters.
    pub fn set_transform_absolute(
        &mut self,
        origin: OpenVrTrackingOrigin,
        transform: [[f32; 4]; 3],
    ) -> Result<()> {
        let origin = match origin {
            OpenVrTrackingOrigin::Seated => vr::ETrackingUniverseOrigin_TrackingUniverseSeated,
            OpenVrTrackingOrigin::Standing => vr::ETrackingUniverseOrigin_TrackingUniverseStanding,
            OpenVrTrackingOrigin::RawAndUncalibrated => {
                vr::ETrackingUniverseOrigin_TrackingUniverseRawAndUncalibrated
            }
        };
        let mut transform = vr::HmdMatrix34_t { m: transform };
        self.runtime.check(
            unsafe {
                (self.runtime.overlay.SetOverlayTransformAbsolute.unwrap())(
                    self.main,
                    origin,
                    &mut transform,
                )
            },
            "SetOverlayTransformAbsolute",
        )
    }

    /// Positions the overlay relative to an OpenVR tracked device.
    /// The transform is expressed in meters in the tracked device's local space.
    pub fn set_transform_tracked_device_relative(
        &mut self,
        device_index: u32,
        transform: [[f32; 4]; 3],
    ) -> Result<()> {
        ensure!(
            device_index != vr::k_unTrackedDeviceIndexInvalid,
            "OpenVR tracked device index is invalid"
        );
        ensure!(
            transform.iter().flatten().all(|value| value.is_finite()),
            "Tracked-device transform must contain only finite values"
        );
        let mut transform = vr::HmdMatrix34_t { m: transform };
        self.runtime.check(
            unsafe {
                (self
                    .runtime
                    .overlay
                    .SetOverlayTransformTrackedDeviceRelative
                    .unwrap())(self.main, device_index, &mut transform)
            },
            "SetOverlayTransformTrackedDeviceRelative",
        )
    }

    /// Positions the overlay relative to the controller currently assigned to a hand.
    pub fn attach_to_controller(
        &mut self,
        role: OpenVrControllerRole,
        transform: [[f32; 4]; 3],
    ) -> Result<u32> {
        let role = match role {
            OpenVrControllerRole::LeftHand => {
                vr::ETrackedControllerRole_TrackedControllerRole_LeftHand
            }
            OpenVrControllerRole::RightHand => {
                vr::ETrackedControllerRole_TrackedControllerRole_RightHand
            }
        };
        let device_index = unsafe {
            (self
                .runtime
                .system
                .GetTrackedDeviceIndexForControllerRole
                .unwrap())(role)
        };
        ensure!(
            device_index != vr::k_unTrackedDeviceIndexInvalid,
            "No OpenVR controller is currently assigned to the requested hand"
        );
        self.set_transform_tracked_device_relative(device_index, transform)?;
        Ok(device_index)
    }

    pub fn set_width_meters(&mut self, width: f32) -> Result<()> {
        ensure!(
            width.is_finite() && width > 0.0,
            "Overlay width must be a positive number of meters"
        );
        self.runtime.check(
            unsafe { (self.runtime.overlay.SetOverlayWidthInMeters.unwrap())(self.main, width) },
            "SetOverlayWidthInMeters",
        )
    }

    /// Change the GPUI render resolution while the overlay is attached. `None`
    /// releases the explicit size and lets later app-controlled window resizes
    /// determine the texture dimensions.
    pub fn set_resolution(&mut self, resolution: Option<(u32, u32)>) -> Result<()> {
        if let Some((width, height)) = resolution {
            ensure!(
                width > 0 && height > 0,
                "Overlay resolution must be non-zero"
            );
            if let Some(hwnd) = self.hwnd {
                resize_client_area(hwnd, width, height)?;
            }
        }
        self.resolution = resolution;
        Ok(())
    }

    pub fn main_handle(&self) -> u64 {
        self.main
    }

    /// Explicit physical-pixel resolution, if one was configured.
    pub fn resolution(&self) -> Option<(u32, u32)> {
        self.resolution
    }

    /// Reserves the current ring texture as GPUI's render target.
    pub(crate) fn render_target(
        &mut self,
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D> {
        self.ensure_render_targets(devices, width, height)?;
        self.textures
            .get(self.next_texture)
            .cloned()
            .context("SteamVR render texture ring is empty")
    }

    /// Publishes the texture GPUI rendered into and advances the ring.
    pub(crate) fn submit_render_target(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        self.set_overlay_texture(texture)?;
        ensure!(
            !self.textures.is_empty(),
            "SteamVR render texture ring is empty"
        );
        self.next_texture = (self.next_texture + 1) % self.textures.len();
        Ok(())
    }

    pub fn thumbnail_handle(&self) -> Option<u64> {
        self.thumbnail
    }

    /// Set a dashboard tab icon directly from a D3D11 texture. The texture is
    /// retained until the dashboard overlay is destroyed.
    pub fn set_thumbnail_texture(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        let thumbnail = self
            .thumbnail
            .context("This overlay was created with CreateOverlay, not CreateDashboardOverlay")?;
        let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            texture.GetDesc(&mut texture_desc);
        }
        ensure!(
            texture_desc.SampleDesc.Count == 1,
            "OpenVR dashboard thumbnails must be single-sampled textures"
        );
        let vr_texture = vr::Texture_t {
            handle: texture.as_raw() as *mut _,
            eType: vr::ETextureType_TextureType_DirectX,
            eColorSpace: vr::EColorSpace_ColorSpace_Auto,
        };
        self.runtime.check(
            unsafe {
                (self.runtime.overlay.SetOverlayTexture.unwrap())(
                    thumbnail,
                    (&raw const vr_texture).cast_mut(),
                )
            },
            "SetOverlayTexture(thumbnail)",
        )?;
        self.thumbnail_texture = Some(texture.clone());
        Ok(())
    }

    /// Set the dashboard tab icon from an image file supported by OpenVR.
    pub fn set_thumbnail_from_file(&mut self, path: &std::path::Path) -> Result<()> {
        let thumbnail = self
            .thumbnail
            .context("This overlay was created with CreateOverlay, not CreateDashboardOverlay")?;
        let path = CString::new(path.to_string_lossy().as_bytes())
            .context("Thumbnail path contains a NUL byte")?;
        self.runtime.check(
            unsafe {
                (self.runtime.overlay.SetOverlayFromFile.unwrap())(
                    thumbnail,
                    path.as_ptr().cast_mut(),
                )
            },
            "SetOverlayFromFile(thumbnail)",
        )
    }

    /// Poll VR laser-pointer events and forward them as Win32 mouse messages
    /// to GPUI. Call this regularly from the app's event loop (about every
    /// 8-16ms) for responsive hover and click feedback.
    pub fn poll_and_forward_input(&mut self) -> Result<usize> {
        let Some(hwnd) = self.hwnd else { return Ok(0) };
        let mut count = 0;
        loop {
            let mut event = vr::VREvent_t::default();
            let has_event = unsafe {
                (self.runtime.overlay.PollNextOverlayEvent.unwrap())(
                    self.main,
                    &mut event,
                    size_of::<vr::VREvent_t>() as u32,
                )
            };
            if !has_event {
                break;
            }
            if !matches!(
                event.eventType,
                x if x == vr::EVREventType_VREvent_MouseMove as u32
                    || x == vr::EVREventType_VREvent_MouseButtonDown as u32
                    || x == vr::EVREventType_VREvent_MouseButtonUp as u32
            ) {
                continue;
            }
            let mouse = unsafe { event.data.mouse };
            let x = mouse.x.round() as i16;
            let y = self.gpui_mouse_y(mouse.y).round() as i16;
            let pos = LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as isize);
            let msg = match event.eventType {
                x if x == vr::EVREventType_VREvent_MouseMove as u32 => {
                    Some((WM_MOUSEMOVE, WPARAM(0), pos))
                }
                x if x == vr::EVREventType_VREvent_MouseButtonDown as u32 => {
                    mouse_button_message(mouse.button, true).map(|msg| (msg, WPARAM(0), pos))
                }
                x if x == vr::EVREventType_VREvent_MouseButtonUp as u32 => {
                    mouse_button_message(mouse.button, false).map(|msg| (msg, WPARAM(0), pos))
                }
                _ => None,
            };
            if let Some((message, wparam, lparam)) = msg {
                unsafe {
                    SendMessageW(hwnd, message, Some(wparam), Some(lparam));
                }
                count += 1;
            }
        }
        Ok(count)
    }

    /// Polls OpenVR pointer events for a GPUI surface that has no HWND.
    pub(crate) fn poll_platform_input(&mut self) -> Result<Vec<PlatformInput>> {
        let mut inputs = Vec::new();
        loop {
            let mut event = vr::VREvent_t::default();
            let has_event = unsafe {
                (self.runtime.overlay.PollNextOverlayEvent.unwrap())(
                    self.main,
                    &mut event,
                    size_of::<vr::VREvent_t>() as u32,
                )
            };
            if !has_event {
                break;
            }
            if !matches!(
                event.eventType,
                value if value == vr::EVREventType_VREvent_MouseMove as u32
                    || value == vr::EVREventType_VREvent_MouseButtonDown as u32
                    || value == vr::EVREventType_VREvent_MouseButtonUp as u32
                    || value == vr::EVREventType_VREvent_ScrollDiscrete as u32
                    || value == vr::EVREventType_VREvent_ScrollSmooth as u32
            ) {
                continue;
            }
            if event.eventType == vr::EVREventType_VREvent_ScrollDiscrete as u32
                || event.eventType == vr::EVREventType_VREvent_ScrollSmooth as u32
            {
                let scroll = unsafe { event.data.scroll };
                inputs.push(PlatformInput::Scroll(ScrollEvent {
                    position: self.last_pointer_position,
                    delta: ScrollDelta::Lines(point(scroll.xdelta, scroll.ydelta)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }));
                continue;
            }
            let mouse = unsafe { event.data.mouse };
            let position = point(px(mouse.x), px(self.gpui_mouse_y(mouse.y)));
            self.last_pointer_position = position;
            match event.eventType {
                value if value == vr::EVREventType_VREvent_MouseMove as u32 => {
                    inputs.push(PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: self.pressed_button,
                        modifiers: Modifiers::default(),
                    }));
                }
                value if value == vr::EVREventType_VREvent_MouseButtonDown as u32 => {
                    if let Some(button) = openvr_mouse_button(mouse.button) {
                        self.pressed_button = Some(button);
                        let now = Instant::now();
                        let click_count = self
                            .last_click
                            .as_ref()
                            .filter(|(last_button, last_time, last_position, _)| {
                                *last_button == button
                                    && now.duration_since(*last_time) <= Duration::from_millis(500)
                                    && (last_position.x - position.x).as_f32().abs() <= 4.0
                                    && (last_position.y - position.y).as_f32().abs() <= 4.0
                            })
                            .map(|(_, _, _, count)| count + 1)
                            .unwrap_or(1);
                        self.last_click = Some((button, now, position, click_count));
                        inputs.push(PlatformInput::MouseDown(MouseDownEvent {
                            button,
                            position,
                            modifiers: Modifiers::default(),
                            click_count,
                            first_mouse: false,
                        }));
                    }
                }
                value if value == vr::EVREventType_VREvent_MouseButtonUp as u32 => {
                    if let Some(button) = openvr_mouse_button(mouse.button) {
                        self.pressed_button = None;
                        inputs.push(PlatformInput::MouseUp(MouseUpEvent {
                            button,
                            position,
                            modifiers: Modifiers::default(),
                            click_count: self
                                .last_click
                                .as_ref()
                                .filter(|(last_button, _, _, _)| *last_button == button)
                                .map(|(_, _, _, count)| *count)
                                .unwrap_or(1),
                        }));
                    }
                }
                _ => {}
            }
        }
        Ok(inputs)
    }

    fn submit_frame(
        &mut self,
        devices: &DirectXRendererDevices,
        source: &ID3D11Texture2D,
    ) -> Result<()> {
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut source_desc) };
        self.ensure_render_targets(devices, source_desc.Width, source_desc.Height)?;
        let texture = self
            .textures
            .get(self.next_texture)
            .cloned()
            .context("SteamVR render texture ring is empty")?;
        unsafe {
            devices.device_context.CopyResource(&texture, source);
        }
        self.set_overlay_texture(&texture)?;
        self.next_texture = (self.next_texture + 1) % self.textures.len();
        Ok(())
    }

    fn ensure_render_targets(
        &mut self,
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
    ) -> Result<()> {
        ensure!(
            width > 0 && height > 0,
            "SteamVR texture size must be non-zero"
        );
        let device_identity = devices.device.as_raw() as isize;
        if self.device_identity == Some(device_identity)
            && self.resolution == Some((width, height))
            && self.textures.len() == 3
        {
            return Ok(());
        }
        if !self.textures.is_empty() {
            self.runtime.check(
                unsafe { (self.runtime.overlay.ClearOverlayTexture.unwrap())(self.main) },
                "ClearOverlayTexture before resize/device recovery",
            )?;
        }
        self.textures.clear();
        self.next_texture = 0;
        self.resolution = Some((width, height));
        self.device_identity = Some(device_identity);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        };
        for _ in 0..3 {
            let mut texture = None;
            unsafe {
                devices
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut texture))?
            };
            self.textures
                .push(texture.context("Creating an offscreen D3D11 texture for SteamVR")?);
        }
        let mut scale = vr::HmdVector2_t {
            v: [width as f32, height as f32],
        };
        self.runtime.check(
            unsafe { (self.runtime.overlay.SetOverlayMouseScale.unwrap())(self.main, &mut scale) },
            "SetOverlayMouseScale",
        )
    }

    /// Convert OpenVR's bottom-left-origin mouse coordinate to GPUI's
    /// top-left-origin window coordinate.
    fn gpui_mouse_y(&self, openvr_y: f32) -> f32 {
        self.resolution
            .map(|(_, height)| height as f32 - openvr_y)
            .unwrap_or(openvr_y)
    }

    fn set_overlay_texture(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        let vr_texture = vr::Texture_t {
            handle: texture.as_raw() as *mut _,
            eType: vr::ETextureType_TextureType_DirectX,
            eColorSpace: vr::EColorSpace_ColorSpace_Auto,
        };
        self.runtime.check(
            unsafe {
                (self.runtime.overlay.SetOverlayTexture.unwrap())(
                    self.main,
                    (&raw const vr_texture).cast_mut(),
                )
            },
            "SetOverlayTexture",
        )
    }
}

impl Drop for OpenVrOverlay {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            ATTACHED_OVERLAYS.with(|attached| {
                attached.borrow_mut().remove(&(hwnd.0 as isize));
            });
        }
        unsafe {
            if let Some(thumbnail) = self.thumbnail.take() {
                (self.runtime.overlay.DestroyOverlay.unwrap())(thumbnail);
            }
            if self.main != vr::k_ulOverlayHandleInvalid {
                (self.runtime.overlay.DestroyOverlay.unwrap())(self.main);
            }
        }
    }
}

fn mouse_button_message(button: u32, down: bool) -> Option<u32> {
    match (button, down) {
        (1, true) => Some(WM_LBUTTONDOWN),
        (1, false) => Some(WM_LBUTTONUP),
        (2, true) => Some(WM_RBUTTONDOWN),
        (2, false) => Some(WM_RBUTTONUP),
        (4, true) => Some(WM_MBUTTONDOWN),
        (4, false) => Some(WM_MBUTTONUP),
        _ => None,
    }
}

fn openvr_mouse_button(button: u32) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Right),
        4 => Some(MouseButton::Middle),
        _ => None,
    }
}

fn resize_client_area(hwnd: HWND, width: u32, height: u32) -> Result<()> {
    let mut window_rect = RECT::default();
    let mut client_rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut window_rect)?;
        GetClientRect(hwnd, &mut client_rect)?;
    }
    let frame_width =
        (window_rect.right - window_rect.left) - (client_rect.right - client_rect.left);
    let frame_height =
        (window_rect.bottom - window_rect.top) - (client_rect.bottom - client_rect.top);
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width as i32 + frame_width,
            height as i32 + frame_height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .context("Resizing the GPUI client area for the requested OpenVR resolution")
}

pub(crate) fn submit_attached_frame(
    hwnd: HWND,
    devices: &DirectXRendererDevices,
    texture: &ID3D11Texture2D,
) -> Result<()> {
    let overlay = ATTACHED_OVERLAYS.with(|attached| {
        attached
            .borrow()
            .get(&(hwnd.0 as isize))
            .and_then(Weak::upgrade)
    });
    if let Some(overlay) = overlay {
        overlay.borrow_mut().submit_frame(devices, texture)?;
    }
    Ok(())
}
