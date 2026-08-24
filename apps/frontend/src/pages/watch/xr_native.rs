//! "View in XR" for the desktop client — the native-OpenXR counterpart to
//! the wasm32 web player's WebXR `xr_mode.rs`. Same end-user feature (put
//! the currently-playing packed-stereo SBS/HSBS frame on a flat virtual
//! cinema screen inside an immersive session, left half of the frame to the
//! left eye, right half to the right), driven by a **real** OpenXR runtime
//! (SteamVR, the Oculus/Meta runtime, etc.) via the `openxr` crate and a
//! D3D11 graphics binding, instead of a browser's `navigator.xr`. No
//! WebXR, no browser, nothing from `web_sys`/`wasm-bindgen` anywhere in
//! this file — see `native_player.rs`'s own doc comment for why that split
//! exists in this codebase at all.
//!
//! **Wired into the watch page's UI** — `mod.rs`'s desktop `WatchPage`
//! feature-detects [`NativeXrSession::is_supported`] once per page load,
//! creates a session via [`NativeXrSession::start`] from its "View in XR"
//! button, and runs a dedicated tick (separate from `native_player.rs`'s own
//! always-running 2D present thread) that calls [`NativeXrSession::poll_events`]
//! every iteration and [`NativeXrSession::present_stereo_frame`] once the
//! session reaches `Running`. This module itself still doesn't call into
//! `native_player.rs` or `mod.rs` — the wiring is one-directional, `mod.rs`
//! driving this module's public API — and there's no integration test for
//! "does the UI actually show an XR button and hand it real frames" (that
//! would need a real OpenXR runtime and headset), only for the pure,
//! host-testable math below.
//!
//! **immersive-vr semantics, opaque blend mode preferred**: same rationale
//! `xr_mode.rs` documents at length for WebXR — a private virtual room with
//! nothing but the movie screen in it, not a passthrough/AR overlay onto
//! the real one. [`NativeXrSession::start`] asks the runtime for
//! [`openxr::EnvironmentBlendMode::OPAQUE`] when it's offered (every real
//! VR headset runtime offers it) and only falls back to whatever the
//! runtime lists first if it somehow isn't.
//!
//! **A flat screen, not a 3D scene — implemented as OpenXR's purpose-built
//! layer type for exactly that.** Where the WebXR version hand-rolls a
//! textured quad and per-eye view/projection matrices inside its own
//! render loop (because WebGL has no higher-level concept of "a flat panel
//! floating in a virtual room"), OpenXR does: `XrCompositionLayerQuad`
//! *is* "a flat, textured rectangle positioned in a reference space,"
//! composited by the runtime with correct per-eye stereo parallax without
//! the app supplying any view/projection math of its own. So
//! [`NativeXrSession::present_stereo_frame`] submits two quad layers (one
//! `EyeVisibility::LEFT`, one `EyeVisibility::RIGHT`, same fixed pose/size,
//! each pointed at its own half of one array-swapchain) instead of a
//! `CompositionLayerProjection` scene — the more idiomatic OpenXR shape for
//! "one cinema screen," and it needs no `session.locate_views` call or
//! hand-written MVP math at all.
//!
//! **Honesty about what's verified vs. assumed, same as `xr_mode.rs`'s own
//! disclosure**: every `openxr`/`windows` call below was cross-checked
//! against the real crate source at the paths this workflow was given
//! (`openxr-0.21.1/src`, especially `graphics/d3d.rs`, `session.rs`,
//! `frame_stream.rs`'s own doc-tested example, and `examples/vulkan.rs` for
//! the overall instance/session/swapchain/event-loop shape; `windows-0.61.3/src`
//! for `D3D11CreateDevice`, `ID3D11DeviceContext::UpdateSubresource`, and
//! the DXGI adapter-enumeration types) — but this dev machine has **no
//! OpenXR runtime installed and no physical headset attached**, so none of
//! it has actually run. [`NativeXrSession::is_supported`] returning `false`
//! here is expected, not a bug. Specific spots that are "matches the spec
//! and the real source signatures, but never executed" rather than
//! "compiled and observed working" are called out at their call sites
//! below and summarized in this workflow's final report.

#![cfg(not(target_arch = "wasm32"))]

use std::ffi::c_void;

use openxr as xr;
use streamit_media_player::VideoFrame;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

/// The in-headset screen's size/placement, in meters, in the session's
/// reference space — same numbers `xr_mode.rs` uses for its WebXR quad, so
/// switching between the web and desktop clients doesn't change how big or
/// how far away the movie screen looks.
const SCREEN_WIDTH_M: f32 = 3.0;
const SCREEN_DISTANCE_M: f32 = 3.0;

/// The application identity handed to `xrCreateInstance` — cosmetic
/// (surfaces in some runtimes' own overlay/logging), not a compatibility
/// gate.
const APP_NAME: &str = "StreamIt";

/// Result of draining OpenXR's event queue for one [`NativeXrSession::poll_events`]
/// call. OpenXR requires the app pump this every frame regardless of
/// whether anything is being presented yet — session state transitions
/// (in particular the `READY` → call `xrBeginSession` step) only happen in
/// response to these events, not automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XrSessionState {
    /// Normal — call [`NativeXrSession::present_stereo_frame`] on the next
    /// decoded frame.
    Running,
    /// The user exited from inside the headset (system menu, runtime's own
    /// "quit" UI) or the runtime is otherwise winding the session down
    /// gracefully. The caller should stop presenting and drop this
    /// session.
    UserRequestedExit,
    /// The runtime or instance is gone (headset unplugged, runtime
    /// crashed, `XR_ERROR_INSTANCE_LOST`). Nothing left to clean up
    /// gracefully — drop this session.
    Lost,
}

impl XrSessionState {
    /// `Running < UserRequestedExit < Lost` — used by `poll_events` so a
    /// less severe event drained later in the same batch (e.g. a stray
    /// `IDLE` transition after `EXITING`) can't downgrade an
    /// already-observed exit/loss back to "carry on as normal."
    fn severity(self) -> u8 {
        match self {
            XrSessionState::Running => 0,
            XrSessionState::UserRequestedExit => 1,
            XrSessionState::Lost => 2,
        }
    }
}

/// A running native OpenXR stereo presentation session. See this module's
/// doc comment for the overall design; see each method below for what's
/// been cross-checked against the real `openxr`/`windows` source versus
/// what's spec-correct-but-unverified.
///
/// Field order matters for `Drop`: Rust drops a struct's fields
/// top-to-bottom, and the OpenXR handles above `d3d_context`/`_d3d_device`
/// each run their own `xrDestroy*` call in their generated `Drop` impls.
/// Keeping every OpenXR field declared before the D3D11 device/context
/// guarantees those `xrDestroy*` calls all happen while the graphics
/// device they were created against (and whose texture memory the
/// runtime's compositor may still be touching) is still alive — the same
/// ordering requirement `openxr`'s own `examples/vulkan.rs` calls out
/// explicitly for its Vulkan resources.
pub struct NativeXrSession {
    instance: xr::Instance,
    session: xr::Session<xr::D3D11>,
    frame_waiter: xr::FrameWaiter,
    frame_stream: xr::FrameStream<xr::D3D11>,
    ref_space: xr::Space,
    swapchain: xr::Swapchain<xr::D3D11>,
    /// Raw per-array-slice swapchain image pointers from
    /// `Swapchain::enumerate_images` — OpenXR owns these for the
    /// swapchain's lifetime, so they're reconstituted into a borrowed
    /// `ID3D11Texture2D` view (via `Interface::from_raw_borrowed`, no
    /// `AddRef`/`Release`) each time [`present_stereo_frame`](Self::present_stereo_frame)
    /// needs to write into one, rather than wrapped once into an owning
    /// handle this struct would incorrectly `Release` on drop.
    swapchain_images: Vec<*mut c_void>,
    eye_width: u32,
    eye_height: u32,
    blend_mode: xr::EnvironmentBlendMode,
    session_running: bool,
    d3d_context: ID3D11DeviceContext,
    /// Never read after construction — see the struct-level doc comment
    /// above for why it's still a field (and specifically the *last* one)
    /// rather than a local `start` drops at the end of the function.
    _d3d_device: ID3D11Device,
}

impl NativeXrSession {
    /// Feature-detects a usable OpenXR runtime without starting a session:
    /// loads the OpenXR loader, creates a throwaway instance with just the
    /// D3D11 extension requested, and confirms a head-mounted-display
    /// `system` exists for it. Everything is dropped again immediately —
    /// this never touches D3D11, never opens a session, and never talks to
    /// the headset's actual display/tracking.
    ///
    /// Every fallible step below is matched rather than `?`-propagated or
    /// `.unwrap()`ed specifically so a missing `openxr_loader.dll` (the
    /// expected, common case on a machine with no VR runtime installed —
    /// this dev machine included) degrades to `false`, not a panic.
    pub fn is_supported() -> bool {
        // Cross-checked: `Entry::load()` (dynamic-load `openxr_loader.dll`
        // at the target's conventional name/search path) is the only
        // constructor this crate actually has enabled — `Entry::linked()`
        // exists in the source but is `#[cfg(feature = "linked")]`, and
        // this workspace's `openxr = "0.21"` dependency only turns on the
        // crate's `default = ["loaded"]` feature set. `unsafe` per its own
        // signature; the only real precondition is "if a DLL named that
        // gets found, it should actually implement the OpenXR loader
        // ABI," which is exactly the thing this function exists to
        // probe safely.
        let entry = match unsafe { xr::Entry::load() } {
            Ok(entry) => entry,
            Err(_) => return false,
        };

        let available = match entry.enumerate_extensions() {
            Ok(exts) => exts,
            Err(_) => return false,
        };
        if !available.khr_d3d11_enable {
            return false;
        }

        let mut enabled = xr::ExtensionSet::default();
        enabled.khr_d3d11_enable = true;
        let instance = match entry.create_instance(&app_info(), &enabled, &[]) {
            Ok(instance) => instance,
            Err(_) => return false,
        };

        instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY).is_ok()
    }

    /// Creates an OpenXR instance + HMD system + D3D11-backed session, and
    /// a stereo (`array_size: 2`) swapchain sized `eye_width x eye_height`
    /// per eye. Returns once the session exists — actual presentation
    /// starts once the runtime's event stream reaches the `READY` state
    /// (see [`poll_events`](Self::poll_events)) and the caller starts
    /// calling [`present_stereo_frame`](Self::present_stereo_frame).
    ///
    /// Cross-checked against real source: the whole
    /// instance/system/graphics-requirements/session/reference-space/
    /// swapchain sequence mirrors `openxr-0.21.1/examples/vulkan.rs`
    /// one-for-one (substituting the D3D11 graphics binding from
    /// `graphics/d3d.rs` for Vulkan's), and the per-eye stereo array
    /// swapchain shape (one swapchain, `array_size: 2`, one array slice per
    /// eye) is the same layout that example uses for its own multiview
    /// swapchain. **Unverified**: nothing here has actually run against a
    /// real runtime (see module doc comment) — the adapter-matching and
    /// `D3D11CreateDevice` call in particular are new code written against
    /// the `windows` crate's generated signatures, not copied from a
    /// working example (the `openxr` crate ships a Vulkan example but no
    /// D3D11 one).
    pub fn start(eye_width: u32, eye_height: u32) -> Result<Self, String> {
        let entry =
            unsafe { xr::Entry::load() }.map_err(|e| format!("couldn't load openxr_loader.dll: {e}"))?;

        let available = entry
            .enumerate_extensions()
            .map_err(|e| format!("couldn't query OpenXR extensions: {e}"))?;
        if !available.khr_d3d11_enable {
            return Err("this OpenXR runtime doesn't support D3D11 (XR_KHR_D3D11_enable)".to_string());
        }

        let mut enabled = xr::ExtensionSet::default();
        enabled.khr_d3d11_enable = true;
        let instance = entry
            .create_instance(&app_info(), &enabled, &[])
            .map_err(|e| format!("xrCreateInstance failed: {e}"))?;

        let system = instance
            .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
            .map_err(|e| format!("no head-mounted-display system on this runtime: {e}"))?;

        let blend_modes = instance
            .enumerate_environment_blend_modes(system, xr::ViewConfigurationType::PRIMARY_STEREO)
            .map_err(|e| format!("couldn't enumerate environment blend modes: {e}"))?;
        let blend_mode = if blend_modes.contains(&xr::EnvironmentBlendMode::OPAQUE) {
            xr::EnvironmentBlendMode::OPAQUE
        } else {
            *blend_modes
                .first()
                .ok_or("runtime reported zero supported environment blend modes")?
        };

        let reqs = instance
            .graphics_requirements::<xr::D3D11>(system)
            .map_err(|e| format!("couldn't query D3D11 graphics requirements: {e}"))?;

        let (d3d_device, d3d_context) = create_d3d11_device(&reqs)?;

        // Safety: `device` is a live `ID3D11Device` just created above
        // against the exact adapter `reqs.adapter_luid` named, satisfying
        // `XR_KHR_D3D11_enable`'s documented precondition for
        // `xrCreateSession`.
        let (session, frame_waiter, frame_stream) = unsafe {
            instance.create_session::<xr::D3D11>(
                system,
                &xr::d3d::SessionCreateInfoD3D11 {
                    device: d3d_device.as_raw() as *mut _,
                },
            )
        }
        .map_err(|e| format!("xrCreateSession failed: {e}"))?;

        // `LOCAL` (viewer's tracked position/orientation relative to where
        // it started, i.e. room-scale-independent) is one of
        // `immersive-vr`'s two guaranteed-supported reference spaces per
        // spec, `VIEW` (locked to the headset itself, so the screen would
        // follow head rotation like a HUD) being the other — same
        // documented fallback `xr_mode.rs` uses for the identical reason:
        // "shouldn't need it" isn't "can't."
        let ref_space = match session.create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY) {
            Ok(space) => space,
            Err(_) => session
                .create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)
                .map_err(|e| format!("xrCreateReferenceSpace failed for both LOCAL and VIEW: {e}"))?,
        };

        let available_formats = session
            .enumerate_swapchain_formats()
            .map_err(|e| format!("couldn't enumerate swapchain formats: {e}"))?;
        let bgra_format = DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32;
        let format = if available_formats.contains(&bgra_format) {
            bgra_format
        } else {
            // `upload_eye` below copies `VideoFrame::bgra`'s bytes into the
            // swapchain texture verbatim, which is only correct if the
            // texture format's byte order actually is B,G,R,A. Every D3D11
            // OpenXR runtime this was checked against in the source/spec
            // advertises `B8G8R8A8_UNORM` (it's the natural Windows
            // compositor format), so this fallback is believed
            // unreachable — but if it is ever reached, colors will come
            // out with red/blue swapped, silently. Documented follow-up
            // rather than guessed-at: either byte-swap in `upload_eye` when
            // this branch is taken, or reject it outright here instead of
            // falling back.
            *available_formats
                .first()
                .ok_or("runtime reported zero supported swapchain formats")?
        };

        let swapchain = session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
                format,
                sample_count: 1,
                width: eye_width,
                height: eye_height,
                face_count: 1,
                array_size: 2,
                mip_count: 1,
            })
            .map_err(|e| format!("xrCreateSwapchain failed: {e}"))?;

        let swapchain_images = swapchain
            .enumerate_images()
            .map_err(|e| format!("couldn't enumerate swapchain images: {e}"))?;

        Ok(Self {
            instance,
            session,
            frame_waiter,
            frame_stream,
            ref_space,
            swapchain,
            swapchain_images,
            eye_width,
            eye_height,
            blend_mode,
            session_running: false,
            d3d_context,
            _d3d_device: d3d_device,
        })
    }

    /// Drains every pending OpenXR event since the last call, advancing the
    /// session state machine as needed (in particular, calling
    /// `xrBeginSession` the moment the runtime reports `READY` — OpenXR
    /// requires this before any `wait_frame`/`begin_frame` call, and it
    /// only ever happens in response to this event, never automatically).
    /// Call this every UI tick regardless of whether a video frame is
    /// ready to present; OpenXR expects the event queue pumped continuously
    /// for the lifetime of the session, not just while actively rendering.
    ///
    /// Cross-checked directly against `examples/vulkan.rs`'s own event
    /// loop, which handles exactly these three `Event` variants
    /// (`SessionStateChanged`, `InstanceLossPending`, `EventsLost`) the
    /// same way. The `SessionState` → [`XrSessionState`] mapping beyond
    /// that example's own `READY`/`STOPPING`/`EXITING`/`LOSS_PENDING`
    /// handling (i.e. treating `SYNCHRONIZED`/`VISIBLE`/`FOCUSED`/`IDLE` as
    /// "still running") is this module's own reading of the OpenXR spec's
    /// state-machine diagram, not copied from an example — plausible, not
    /// example-verified.
    pub fn poll_events(&mut self) -> XrSessionState {
        let mut result = XrSessionState::Running;
        let mut buffer = xr::EventDataBuffer::new();
        loop {
            let event = match self.instance.poll_event(&mut buffer) {
                Ok(Some(event)) => event,
                Ok(None) => break,
                // A polling failure this deep into a session's life (as
                // opposed to at `start()`, which surfaces its own errors
                // directly) means the instance itself is no longer usable.
                Err(_) => {
                    self.session_running = false;
                    result = raise(result, XrSessionState::Lost);
                    break;
                }
            };
            match event {
                xr::Event::SessionStateChanged(changed) => match changed.state() {
                    xr::SessionState::READY => {
                        if self.session.begin(xr::ViewConfigurationType::PRIMARY_STEREO).is_ok() {
                            self.session_running = true;
                        }
                    }
                    xr::SessionState::STOPPING => {
                        // `xrEndSession` is the documented, required
                        // response to `STOPPING` before the runtime will
                        // consider the session cleanly wound down (as
                        // opposed to `EXITING`/`LOSS_PENDING` below, which
                        // don't call for it).
                        let _ = self.session.end();
                        self.session_running = false;
                        result = raise(result, XrSessionState::UserRequestedExit);
                    }
                    xr::SessionState::EXITING => {
                        self.session_running = false;
                        result = raise(result, XrSessionState::UserRequestedExit);
                    }
                    xr::SessionState::LOSS_PENDING => {
                        self.session_running = false;
                        result = raise(result, XrSessionState::Lost);
                    }
                    // SYNCHRONIZED/VISIBLE/FOCUSED/IDLE, and any raw state
                    // value a future OpenXR/runtime version adds that this
                    // crate's enum doesn't name yet — all still "the
                    // session exists and hasn't been asked to stop."
                    _ => {}
                },
                xr::Event::InstanceLossPending(_) => {
                    self.session_running = false;
                    result = raise(result, XrSessionState::Lost);
                }
                // Diagnostic-only (how many events the runtime dropped
                // because this loop wasn't draining fast enough) — nothing
                // for the session state machine to react to.
                xr::Event::EventsLost(_) => {}
                _ => {}
            }
        }
        result
    }

    /// Samples the left half of `frame`'s packed BGRA buffer for the left
    /// eye and the right half for the right eye, uploads each half into its
    /// array slice of the swapchain's current image, and submits both
    /// halves as a pair of `EyeVisibility::LEFT`/`RIGHT`
    /// `CompositionLayerQuad`s — see this module's doc comment for why a
    /// quad pair rather than a `CompositionLayerProjection` scene.
    ///
    /// Returns an error (rather than panicking or silently no-op-ing) if
    /// called before [`poll_events`](Self::poll_events) has observed
    /// `READY` — `xrWaitFrame`/`xrBeginFrame` are only valid once
    /// `xrBeginSession` has actually been called, which `poll_events` does
    /// on the caller's behalf.
    ///
    /// Cross-checked against real source: the
    /// wait→begin→(should_render check)→acquire→wait_image→…→release_image→end
    /// sequence is copied structurally from `frame_stream.rs`'s own
    /// **doc-tested** example (`cargo test --doc` type-checks it, `no_run`
    /// only skips *executing* it) — including the exact
    /// `CompositionLayerProjectionView`/`SwapchainSubImage` builder call
    /// shapes this function's `CompositionLayerQuad` builder calls mirror.
    /// **Unverified**: the `ID3D11DeviceContext::UpdateSubresource` call in
    /// [`upload_eye`] and the sub-rectangle source-pointer arithmetic
    /// feeding it are new code checked against `windows-0.61.3`'s generated
    /// signature, not against a working D3D11 example — nothing has
    /// confirmed the runtime's compositor actually reads back a
    /// correctly-textured, correctly-separated stereo image from this on
    /// real hardware.
    pub fn present_stereo_frame(&mut self, frame: &VideoFrame) -> Result<(), String> {
        if !self.session_running {
            return Err("XR session isn't running yet (waiting for the runtime to reach READY)".to_string());
        }
        if frame.width < self.eye_width * 2 || frame.height < self.eye_height {
            return Err(format!(
                "decoded frame ({}x{}) is smaller than this session's per-eye swapchain size \
                 ({}x{}) — mid-stream resolution changes aren't supported yet; OpenXR swapchains \
                 are fixed-size for their lifetime and recreating one on the fly is a documented \
                 follow-up, not implemented here",
                frame.width, frame.height, self.eye_width, self.eye_height
            ));
        }

        let state = self
            .frame_waiter
            .wait()
            .map_err(|e| format!("xrWaitFrame failed: {e}"))?;
        self.frame_stream.begin().map_err(|e| format!("xrBeginFrame failed: {e}"))?;

        if !state.should_render {
            self.frame_stream
                .end(state.predicted_display_time, self.blend_mode, &[])
                .map_err(|e| format!("xrEndFrame failed: {e}"))?;
            return Ok(());
        }

        let image_index = self
            .swapchain
            .acquire_image()
            .map_err(|e| format!("xrAcquireSwapchainImage failed: {e}"))?;
        self.swapchain
            .wait_image(xr::Duration::INFINITE)
            .map_err(|e| format!("xrWaitSwapchainImage failed: {e}"))?;

        let raw = self.swapchain_images[image_index as usize];
        // Safety: `raw` came straight from `Swapchain::enumerate_images`
        // and is non-null for the swapchain's whole lifetime; `from_raw_borrowed`
        // (as opposed to `from_raw`) deliberately doesn't take ownership,
        // since OpenXR — not this struct — owns the swapchain images.
        let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }
            .ok_or("OpenXR returned a null swapchain image")?;
        upload_eye(&self.d3d_context, texture, frame, 0, 0, self.eye_width, self.eye_height);
        upload_eye(
            &self.d3d_context,
            texture,
            frame,
            self.eye_width,
            1,
            self.eye_width,
            self.eye_height,
        );

        self.swapchain
            .release_image()
            .map_err(|e| format!("xrReleaseSwapchainImage failed: {e}"))?;

        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di {
                width: self.eye_width as i32,
                height: self.eye_height as i32,
            },
        };
        let pose = xr::Posef {
            orientation: xr::Quaternionf::IDENTITY,
            position: xr::Vector3f {
                x: 0.0,
                y: 0.0,
                z: -SCREEN_DISTANCE_M,
            },
        };
        let size = xr::Extent2Df {
            width: SCREEN_WIDTH_M,
            height: SCREEN_WIDTH_M * (self.eye_height as f32 / self.eye_width as f32),
        };

        let left_quad = xr::CompositionLayerQuad::new()
            .space(&self.ref_space)
            .eye_visibility(xr::EyeVisibility::LEFT)
            .pose(pose)
            .size(size)
            .sub_image(
                xr::SwapchainSubImage::new()
                    .swapchain(&self.swapchain)
                    .image_array_index(0)
                    .image_rect(rect),
            );
        let right_quad = xr::CompositionLayerQuad::new()
            .space(&self.ref_space)
            .eye_visibility(xr::EyeVisibility::RIGHT)
            .pose(pose)
            .size(size)
            .sub_image(
                xr::SwapchainSubImage::new()
                    .swapchain(&self.swapchain)
                    .image_array_index(1)
                    .image_rect(rect),
            );

        self.frame_stream
            .end(state.predicted_display_time, self.blend_mode, &[&left_quad, &right_quad])
            .map_err(|e| format!("xrEndFrame failed: {e}"))?;
        Ok(())
    }
}

impl Drop for NativeXrSession {
    /// Best-effort: ask the runtime to end the session before this
    /// struct's fields run their own `Drop` impls (see the struct-level
    /// doc comment for why field declaration order is what actually
    /// sequences the `xrDestroy*` calls correctly). Not followed by
    /// draining the resulting `STOPPING` event and calling `session.end()`
    /// the way [`poll_events`](Self::poll_events) normally would — there's
    /// no event pump left to drive from inside `drop`, and
    /// `xrDestroySession` is specified to be valid regardless of the
    /// session's current state, so skipping that handshake here is
    /// expected (per spec, not per observation — see module doc comment)
    /// to still tear down cleanly. The error is ignored deliberately:
    /// there's nothing left to report a failure to by this point, and the
    /// request is advisory even when it succeeds.
    fn drop(&mut self) {
        let _ = self.session.request_exit();
    }
}

fn app_info() -> xr::ApplicationInfo<'static> {
    xr::ApplicationInfo {
        application_name: APP_NAME,
        application_version: 0,
        engine_name: APP_NAME,
        engine_version: 0,
        api_version: xr::Version::new(1, 0, 0),
    }
}

/// Never downgrades `current` to a less severe state — see
/// [`XrSessionState::severity`].
fn raise(current: XrSessionState, candidate: XrSessionState) -> XrSessionState {
    if candidate.severity() > current.severity() {
        candidate
    } else {
        current
    }
}

/// Finds the DXGI adapter OpenXR itself named (`reqs.adapter_luid`) and
/// creates a D3D11 device + immediate context on it. OpenXR requires this —
/// creating a device on whatever adapter `D3D11CreateDevice(None, ...)`
/// picks by default would be wrong on a multi-GPU machine (e.g. a laptop
/// whose desktop runs on an integrated GPU while the headset's link is
/// wired to the discrete one).
///
/// `openxr_sys::platform::LUID` (what `reqs.adapter_luid` is typed as) and
/// `windows::Win32::Foundation::LUID` are two independently-defined structs
/// with the same `#[repr(C)]` `{ LowPart: u32, HighPart: i32 }` shape —
/// confirmed by reading both definitions directly rather than assumed —
/// hence the field-by-field comparison below instead of a type-level one.
fn create_d3d11_device(reqs: &xr::d3d::Requirements) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;

    let mut adapter = None;
    for index in 0.. {
        let candidate = match unsafe { factory.EnumAdapters(index) } {
            Ok(a) => a,
            // `DXGI_ERROR_NOT_FOUND` — ran off the end of the adapter list.
            Err(_) => break,
        };
        let desc = unsafe { candidate.GetDesc() }.map_err(|e| format!("IDXGIAdapter::GetDesc failed: {e}"))?;
        if desc.AdapterLuid.LowPart == reqs.adapter_luid.LowPart
            && desc.AdapterLuid.HighPart == reqs.adapter_luid.HighPart
        {
            adapter = Some(candidate);
            break;
        }
    }
    let adapter = adapter.ok_or("couldn't find the DXGI adapter the OpenXR runtime asked for")?;

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    let mut achieved_level = D3D_FEATURE_LEVEL_11_0;
    // Safety: `adapter` is a live `IDXGIAdapter`; `ppdevice`/`pfeaturelevel`/
    // `ppimmediatecontext` are valid out-pointers to locals declared above.
    // `D3D_DRIVER_TYPE_UNKNOWN` is required (not `HARDWARE`) whenever an
    // explicit adapter is supplied, per `D3D11CreateDevice`'s documented
    // contract.
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            // `windows`'s generated signature takes raw out-pointers
            // (`Option<*mut T>`, not `Option<&mut T>`) for these three —
            // explicit casts here rather than relying on reference-to-pointer
            // coercion reaching inside the `Some(..)` constructor.
            Some(&mut device as *mut _),
            Some(&mut achieved_level as *mut _),
            Some(&mut context as *mut _),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

    if achieved_level.0 < reqs.min_feature_level {
        return Err(format!(
            "OpenXR runtime requires D3D feature level >= {}, this GPU/driver only offers {}",
            reqs.min_feature_level, achieved_level.0
        ));
    }

    let device = device.ok_or("D3D11CreateDevice reported success but returned no device")?;
    let context = context.ok_or("D3D11CreateDevice reported success but returned no immediate context")?;
    Ok((device, context))
}

/// Uploads one eye's `eye_width x eye_height` crop of `frame`'s packed BGRA
/// buffer — starting `src_x_offset` pixels into each row — into array slice
/// `array_slice` of `texture`, via `UpdateSubresource` directly (no staging
/// texture/`Map`+`Unmap`+`CopySubresourceRegion` round trip): passing a
/// `src_row_pitch` equal to the *source frame's* full row stride, with
/// `psrcdata` already offset to the desired column, is the standard D3D11
/// technique for uploading a sub-rectangle out of a larger source buffer —
/// the runtime steps `src_row_pitch` bytes per destination row regardless
/// of where `psrcdata` itself started.
///
/// Safety of the pointer arithmetic: `present_stereo_frame` already checked
/// `frame.width >= eye_width * 2` and `frame.height >= eye_height` before
/// either call, which keeps every byte this reads (up to
/// `src_x_offset*4 + eye_width*4 + (eye_height-1) * frame.width*4` bytes
/// past the start of `frame.bgra`) inside that `Arc<[u8]>`'s real
/// `width * height * 4`-byte length.
fn upload_eye(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    frame: &VideoFrame,
    src_x_offset: u32,
    array_slice: u32,
    eye_width: u32,
    eye_height: u32,
) {
    let dst_box = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: eye_width,
        bottom: eye_height,
        back: 1,
    };
    const BYTES_PER_PIXEL: u32 = 4;
    let src_row_pitch = frame.width * BYTES_PER_PIXEL;
    let src_ptr = unsafe { frame.bgra.as_ptr().add((src_x_offset * BYTES_PER_PIXEL) as usize) };
    unsafe {
        // mip_count == 1 for this swapchain, so the subresource index is
        // just the array slice (D3D11's subresource formula collapses to
        // that when there's only one mip level).
        context.UpdateSubresource(
            texture,
            array_slice,
            Some(&dst_box as *const D3D11_BOX),
            src_ptr as *const c_void,
            src_row_pitch,
            0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_orders_running_below_exit_below_lost() {
        assert!(XrSessionState::Running.severity() < XrSessionState::UserRequestedExit.severity());
        assert!(XrSessionState::UserRequestedExit.severity() < XrSessionState::Lost.severity());
    }

    #[test]
    fn raise_never_downgrades() {
        assert_eq!(raise(XrSessionState::Lost, XrSessionState::Running), XrSessionState::Lost);
        assert_eq!(
            raise(XrSessionState::UserRequestedExit, XrSessionState::Lost),
            XrSessionState::Lost
        );
        assert_eq!(raise(XrSessionState::Running, XrSessionState::Lost), XrSessionState::Lost);
    }
}
