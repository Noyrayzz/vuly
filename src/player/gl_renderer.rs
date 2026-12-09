use std::ffi::{CStr, c_int, c_void};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glow::HasContext;
use libmpv2::Mpv;
use slint::{
    BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, ComponentHandle, GraphicsAPI,
    RenderingState, Weak,
};

use crate::AppWindow;

/// Holds the OpenGL FBO, color attachment texture, and raw `libmpv` render context.
///
/// We drive `mpv_render_context_*` via `libmpv2_sys` directly so we pass the exact
/// C-ABI `mpv_opengl_fbo { fbo, w, h, internal_format }` struct (avoiding a missing
/// `internal_format` / `#[repr(C)]` layout bug in `libmpv2::render::FBO`).
struct GlVideoSurface {
    render_ctx: *mut libmpv2_sys::mpv_render_context,
    update_cb_ptr: *mut Box<dyn Fn() + Send + 'static>,
    gl: glow::Context,
    fbo: glow::NativeFramebuffer,
    texture: glow::NativeTexture,
    width: u32,
    height: u32,
    _mpv: Arc<Mpv>,
}

/// Type-erased pointer to Slint's `get_proc_address` closure, valid strictly
/// for the synchronous `mpv_render_context_create` call.
struct GlProcLoader(*const ());

unsafe extern "C" fn mpv_get_proc_address(
    ctx: *mut c_void,
    name: *const std::ffi::c_char,
) -> *mut c_void {
    if ctx.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    let loader_box = unsafe { &*(ctx as *const GlProcLoader) };
    let loader = unsafe { &*(loader_box.0 as *const &dyn Fn(&CStr) -> *const c_void) };
    let cstr = unsafe { CStr::from_ptr(name) };
    loader(cstr) as *mut c_void
}

unsafe extern "C" fn mpv_render_update_trampoline(ctx: *mut c_void) {
    if !ctx.is_null() {
        let cb = unsafe { &*(ctx as *const Box<dyn Fn() + Send + 'static>) };
        cb();
    }
}

impl GlVideoSurface {
    unsafe fn new(
        mpv: Arc<Mpv>,
        get_proc_address: &dyn Fn(&CStr) -> *const c_void,
        ui_weak: Weak<AppWindow>,
        frame_dirty: Arc<AtomicBool>,
        redraw_queued: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| get_proc_address(name))
        };

        // Create OpenGL texture + FBO for libmpv to render into.
        let (fbo, texture) = unsafe { create_fbo_and_texture(&gl, 2, 2)? };

        let loader_ref: &dyn Fn(&CStr) -> *const c_void = get_proc_address;
        let loader_ptr: *const &dyn Fn(&CStr) -> *const c_void = &loader_ref;
        let mut proc_loader = GlProcLoader(loader_ptr as *const ());

        let mut gl_init = libmpv2_sys::mpv_opengl_init_params {
            get_proc_address: Some(mpv_get_proc_address),
            get_proc_address_ctx: (&mut proc_loader as *mut GlProcLoader) as *mut c_void,
        };

        let api_type = c"opengl";
        let mut params = [
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE,
                data: api_type.as_ptr() as *mut c_void,
            },
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut gl_init as *mut libmpv2_sys::mpv_opengl_init_params) as *mut c_void,
            },
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let mut render_ctx: *mut libmpv2_sys::mpv_render_context = ptr::null_mut();
        let err = unsafe {
            libmpv2_sys::mpv_render_context_create(
                &mut render_ctx,
                mpv.ctx.as_ptr(),
                params.as_mut_ptr(),
            )
        };
        if err < 0 || render_ctx.is_null() {
            unsafe {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(texture);
            }
            return Err(format!("mpv_render_context_create failed with code {err}"));
        }

        // libmpv invokes this callback from its internal render thread whenever a new
        // video frame is ready. We coalesce redraw requests with an atomic flag to avoid
        // flooding Slint's event loop.
        let update_cb: Box<dyn Fn() + Send + 'static> = Box::new(move || {
            frame_dirty.store(true, Ordering::Release);
            if !redraw_queued.swap(true, Ordering::AcqRel) {
                let ui_weak_cb = ui_weak.clone();
                let redraw_flag = Arc::clone(&redraw_queued);
                let redraw_flag_err = Arc::clone(&redraw_queued);
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    redraw_flag.store(false, Ordering::Release);
                    if let Some(ui) = ui_weak_cb.upgrade() {
                        ui.window().request_redraw();
                    }
                }) {
                    redraw_flag_err.store(false, Ordering::Release);
                    eprintln!("[vuly][gl] failed to queue redraw: {err}");
                }
            }
        });
        let update_cb_ptr = Box::into_raw(Box::new(update_cb));

        unsafe {
            libmpv2_sys::mpv_render_context_set_update_callback(
                render_ctx,
                Some(mpv_render_update_trampoline),
                update_cb_ptr as *mut c_void,
            );
        }

        Ok(Self {
            render_ctx,
            update_cb_ptr,
            gl,
            fbo,
            texture,
            width: 2,
            height: 2,
            _mpv: mpv,
        })
    }

    unsafe fn ensure_size(&mut self, width: u32, height: u32) -> bool {
        let width = width.max(2);
        let height = height.max(2);
        if self.width == width && self.height == height {
            return false;
        }

        unsafe {
            self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            self.gl.bind_texture(glow::TEXTURE_2D, None);

            // Re-attach resized texture to FBO so drivers refresh attachment metadata.
            let prev_fbo = self.gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
            let restore_fbo =
                NonZeroU32::new(prev_fbo.max(0) as u32).map(glow::NativeFramebuffer);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, restore_fbo);
        }

        self.width = width;
        self.height = height;
        true
    }

    fn has_new_frame(&self) -> bool {
        let flags = unsafe { libmpv2_sys::mpv_render_context_update(self.render_ctx) };
        (flags & (libmpv2_sys::mpv_render_update_flag_MPV_RENDER_UPDATE_FRAME as u64)) != 0
    }

    unsafe fn render_frame(&mut self) {
        // Save OpenGL state that mpv modifies and FemtoVG relies on, and reset
        // FemtoVG's active pipeline state (notably GL_CULL_FACE, GL_BLEND,
        // GL_STENCIL_TEST) so libplacebo's fullscreen video quad is never culled.
        let prev_fbo = unsafe { self.gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) };
        let mut prev_viewport = [0i32; 4];
        unsafe {
            self.gl
                .get_parameter_i32_slice(glow::VIEWPORT, &mut prev_viewport);
            self.gl.disable(glow::CULL_FACE);
            self.gl.disable(glow::BLEND);
            self.gl.disable(glow::DEPTH_TEST);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.disable(glow::STENCIL_TEST);
            self.gl.color_mask(true, true, true, true);
            self.gl.bind_vertex_array(None);
            self.gl.bind_buffer(glow::ARRAY_BUFFER, None);
            self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
            self.gl.use_program(None);
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            self.gl.active_texture(glow::TEXTURE1);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            self.gl.active_texture(glow::TEXTURE0);
            // Drain any prior GL error so libplacebo starts from a clean error state.
            while self.gl.get_error() != glow::NO_ERROR {}
        }

        let mut fbo_param = libmpv2_sys::mpv_opengl_fbo {
            fbo: self.fbo.0.get() as c_int,
            w: self.width as c_int,
            h: self.height as c_int,
            internal_format: glow::RGBA8 as c_int,
        };
        let mut flip_y: c_int = 0;
        let mut block_for_target_time: c_int = 0;

        let mut params = [
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut fbo_param as *mut libmpv2_sys::mpv_opengl_fbo) as *mut c_void,
            },
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip_y as *mut c_int) as *mut c_void,
            },
            // Never block Slint's UI thread waiting for audio-sync frame timestamps.
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&mut block_for_target_time as *mut c_int) as *mut c_void,
            },
            libmpv2_sys::mpv_render_param {
                type_: libmpv2_sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let err = unsafe {
            libmpv2_sys::mpv_render_context_render(self.render_ctx, params.as_mut_ptr())
        };
        if err < 0 {
            eprintln!("[vuly][gl] mpv_render_context_render failed: {err}");
        }

        // Restore OpenGL state cleanly for Slint's FemtoVG renderer.
        unsafe {
            let restore_fbo = NonZeroU32::new(prev_fbo.max(0) as u32).map(glow::NativeFramebuffer);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, restore_fbo);
            self.gl.viewport(
                prev_viewport[0],
                prev_viewport[1],
                prev_viewport[2],
                prev_viewport[3],
            );
            // Clear sampler objects and pixel-unpack state that libmpv binds.
            self.gl.bind_sampler(0, None);
            self.gl.bind_sampler(1, None);
            self.gl.bind_sampler(2, None);
            self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            self.gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
            self.gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            self.gl.use_program(None);
            self.gl.bind_vertex_array(None);
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    fn report_swap(&self) {
        if !self.render_ctx.is_null() {
            unsafe { libmpv2_sys::mpv_render_context_report_swap(self.render_ctx) };
        }
    }

    fn texture_id(&self) -> NonZeroU32 {
        self.texture.0
    }
}

impl Drop for GlVideoSurface {
    fn drop(&mut self) {
        // Free mpv's OpenGL render context first while the GL context is still current,
        // then drop the update callback box and delete our FBO and texture.
        unsafe {
            if !self.render_ctx.is_null() {
                libmpv2_sys::mpv_render_context_set_update_callback(
                    self.render_ctx,
                    None,
                    ptr::null_mut(),
                );
                libmpv2_sys::mpv_render_context_free(self.render_ctx);
                self.render_ctx = ptr::null_mut();
            }
            if !self.update_cb_ptr.is_null() {
                drop(Box::from_raw(self.update_cb_ptr));
                self.update_cb_ptr = ptr::null_mut();
            }
            self.gl.delete_framebuffer(self.fbo);
            self.gl.delete_texture(self.texture);
        }
    }
}

unsafe fn create_fbo_and_texture(
    gl: &glow::Context,
    width: u32,
    height: u32,
) -> Result<(glow::NativeFramebuffer, glow::NativeTexture), String> {
    unsafe {
        let texture = gl
            .create_texture()
            .map_err(|e| format!("glGenTextures failed: {e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.bind_texture(glow::TEXTURE_2D, None);

        let fbo = gl
            .create_framebuffer()
            .map_err(|e| format!("glGenFramebuffers failed: {e}"))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);

        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(texture);
            return Err(format!("OpenGL FBO incomplete: 0x{status:x}"));
        }

        Ok((fbo, texture))
    }
}

/// Attaches the `libmpv` OpenGL Render API bridge to the Slint window via
/// `Window::set_rendering_notifier`. Works natively on Windows, X11, and Wayland.
///
/// Invokes `ui.invoke_renderer_ready()` on the UI thread immediately after
/// `mpv_render_context_create` succeeds.
pub fn attach_mpv_gl_renderer(ui: &AppWindow, mpv_handle: Arc<Mpv>) -> Result<(), String> {
    let ui_weak = ui.as_weak();
    let frame_dirty = Arc::new(AtomicBool::new(true));
    let redraw_queued = Arc::new(AtomicBool::new(false));
    let mut surface: Option<GlVideoSurface> = None;

    ui.window()
        .set_rendering_notifier(move |state, graphics_api| match state {
            RenderingState::RenderingSetup => {
                if let GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api {
                    match unsafe {
                        GlVideoSurface::new(
                            Arc::clone(&mpv_handle),
                            get_proc_address,
                            ui_weak.clone(),
                            Arc::clone(&frame_dirty),
                            Arc::clone(&redraw_queued),
                        )
                    } {
                        Ok(s) => {
                            surface = Some(s);
                            let ui_ready = ui_weak.clone();
                            if let Err(err) = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui_ready.upgrade() {
                                    ui.invoke_renderer_ready();
                                }
                            }) {
                                eprintln!("[vuly][gl] failed to signal renderer-ready: {err}");
                            }
                        }
                        Err(err) => eprintln!("[vuly] OpenGL renderer setup failed: {err}"),
                    }
                } else {
                    eprintln!(
                        "[vuly] Expected NativeOpenGL graphics API for libmpv rendering; got unsupported API."
                    );
                }
            }
            RenderingState::BeforeRendering => {
                let (Some(surf), Some(ui)) = (surface.as_mut(), ui_weak.upgrade()) else {
                    return;
                };

                if !ui.get_has_media() {
                    return;
                }

                // Compute physical pixel dimensions for the video viewport.
                let scale = ui.window().scale_factor().max(1.0);
                let target_w = ((ui.get_video_viewport_width() * scale).round() as u32).max(2);
                let target_h = ((ui.get_video_viewport_height() * scale).round() as u32).max(2);

                let resized = unsafe { surf.ensure_size(target_w, target_h) };
                let dirty = frame_dirty.swap(false, Ordering::AcqRel);
                let mpv_has_frame = if dirty { surf.has_new_frame() } else { false };

                if mpv_has_frame || resized {
                    unsafe { surf.render_frame() };
                }

                // Borrow the FBO texture directly into Slint's Image element (zero CPU copy).
                let image = unsafe {
                    BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(
                        surf.texture_id(),
                        [surf.width, surf.height].into(),
                    )
                    .origin(BorrowedOpenGLTextureOrigin::TopLeft)
                    .build()
                };
                ui.set_video_frame(image);
            }
            RenderingState::AfterRendering => {
                if let Some(surf) = surface.as_ref() {
                    surf.report_swap();
                }
            }
            RenderingState::RenderingTeardown => {
                // Release borrowed texture reference before deleting the GL texture.
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_video_frame(slint::Image::default());
                }
                // Drop RenderContext + FBO + texture while the OpenGL context is still current.
                surface = None;
            }
            _ => {}
        })
        .map_err(|e| format!("Failed to register Slint OpenGL rendering notifier: {e:?}"))
}
