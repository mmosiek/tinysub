use std::ffi::{CStr, CString, c_void};
use std::num::NonZeroU32;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use glow::HasContext;
use libmpv2::Mpv;
use libmpv2::render::{OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType};
use slint::{BorrowedOpenGLTextureBuilder, ComponentHandle, GraphicsAPI, RenderingState};

use crate::MainWindow;

type GlLoader = &'static dyn Fn(&CStr) -> *const c_void;

pub struct Player {
    mpv: &'static Mpv,
}

impl Player {
    /// Shows its video in the window.
    pub fn with_picture(ui: &MainWindow) -> Result<Self> {
        let mpv = Mpv::with_initializer(|options| {
            options.set_option("vo", "libmpv")?;
            options.set_option("gpu-hwdec-interop", "no")?;
            // Rendering happens on the UI thread, so mpv must not wait for the frame's display time.
            options.set_option("video-timing-offset", "0")?;
            options.set_option("keep-open", "yes")?;
            options.set_option("sid", "no")
        })
        .map_err(|error| anyhow!("Could not start mpv: {error}"))?;

        // The player lives as long as the program, and the render context has to borrow it.
        let mpv = Box::leak(Box::new(mpv));
        render_into_window(ui, mpv)?;
        Ok(Self { mpv })
    }

    pub fn audio_only() -> Result<Self> {
        let mpv = Mpv::with_initializer(|options| {
            options.set_option("vid", "no")?;
            options.set_option("keep-open", "yes")
        })
        .map_err(|error| anyhow!("Could not start mpv: {error}"))?;
        Ok(Self { mpv: Box::leak(Box::new(mpv)) })
    }

    /// Opens a file or the address of a file on the internet.
    pub fn open(&self, path: &Path, position: i32) -> Result<()> {
        let path = path.to_str().context("The file name is not valid Unicode.")?;
        let _ = self.mpv.set_property("start", seconds(position));
        self.mpv.command("loadfile", &[path]).map_err(|_| anyhow!("Could not open {path}"))?;
        self.set_paused(false);
        Ok(())
    }

    pub fn close(&self) {
        let _ = self.mpv.command("stop", &[]);
    }

    /// True once after a file turned out not to be playable.
    pub fn take_load_error(&self) -> bool {
        let mut failed = false;
        while let Some(event) = self.mpv.wait_event(0.0) {
            failed |= event.is_err();
        }
        failed
    }

    pub fn toggle_play(&self) {
        if self.flag("eof-reached") {
            self.seek(0);
            self.set_paused(false);
        } else {
            self.set_paused(self.is_playing());
        }
    }

    pub fn seek(&self, position: i32) {
        // Fails when no file is loaded, where there is nothing to seek in.
        let _ = self.mpv.command("seek", &[&seconds(position), "absolute+exact"]);
    }

    pub fn set_speed(&self, speed: f64) {
        let _ = self.mpv.set_property("speed", speed);
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.mpv.set_property("volume", f64::from(volume));
    }

    pub fn toggle_mute(&self) {
        let _ = self.mpv.set_property("mute", !self.is_muted());
    }

    pub fn is_muted(&self) -> bool {
        self.flag("mute")
    }

    pub fn use_gpu(&self, enabled: bool) {
        let _ = self.mpv.set_property("hwdec", if enabled { "auto-copy" } else { "no" });
    }

    pub fn is_playing(&self) -> bool {
        !self.flag("pause")
    }

    pub fn position(&self) -> i32 {
        self.milliseconds("time-pos")
    }

    pub fn duration(&self) -> i32 {
        self.milliseconds("duration")
    }

    /// FFmpeg's index of the audio stream being played.
    pub fn audio_stream(&self) -> Option<i64> {
        self.mpv.get_property("current-tracks/audio/ff-index").ok()
    }

    /// False for audio files without a cover image.
    pub fn has_picture(&self) -> bool {
        self.mpv.get_property::<i64>("current-tracks/video/id").is_ok()
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.mpv.set_property("pause", paused);
    }

    fn flag(&self, name: &str) -> bool {
        self.mpv.get_property(name).unwrap_or(false)
    }

    fn milliseconds(&self, name: &str) -> i32 {
        let seconds: f64 = self.mpv.get_property(name).unwrap_or(0.0);
        (seconds * 1000.0).round() as i32
    }
}

fn seconds(milliseconds: i32) -> String {
    (f64::from(milliseconds) / 1000.0).to_string()
}

fn render_into_window(ui: &MainWindow, mpv: &'static Mpv) -> Result<()> {
    let weak = ui.as_weak();
    let mut renderer = None;
    ui.window()
        .set_rendering_notifier(move |state, api| {
            let Some(ui) = weak.upgrade() else { return };
            match (state, api) {
                (RenderingState::RenderingSetup, GraphicsAPI::NativeOpenGL { get_proc_address }) => {
                    match Renderer::new(&ui, mpv, *get_proc_address) {
                        Ok(created) => {
                            renderer = Some(created);
                            ui.invoke_video_output_ready();
                        }
                        Err(error) => ui.set_status(format!("Video output failed: {error}").into()),
                    }
                }
                (RenderingState::BeforeRendering, _) => {
                    if let Some(renderer) = &mut renderer {
                        renderer.draw(&ui);
                    }
                }
                (RenderingState::RenderingTeardown, _) => renderer = None,
                _ => {}
            }
        })
        .map_err(|error| anyhow!("Embedded video needs OpenGL: {error}"))
}

/// Draws mpv's current frame into a texture shown by the window.
struct Renderer {
    gl: glow::Context,
    context: RenderContext<'static>,
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    size: (i32, i32),
}

impl Renderer {
    fn new(ui: &MainWindow, mpv: &'static Mpv, loader: &dyn Fn(&CStr) -> *const c_void) -> Result<Self> {
        // SAFETY: mpv resolves its OpenGL functions while the render context is being created. Later
        // lookups only happen for hardware interop, which is turned off.
        let loader: GlLoader = unsafe { std::mem::transmute(loader) };
        let mut context = mpv
            .create_render_context([
                RenderParam::ApiType(RenderParamApiType::OpenGl),
                RenderParam::InitParams(OpenGLInitParams { get_proc_address, ctx: loader }),
            ])
            .map_err(|error| anyhow!("{error}"))?;

        let weak = ui.as_weak();
        context.set_update_callback(move || {
            let _ = weak.upgrade_in_event_loop(|ui| ui.window().request_redraw());
        });

        // SAFETY: Slint keeps its OpenGL context current while it calls the rendering notifier.
        unsafe {
            let gl = glow::Context::from_loader_function_cstr(loader);
            let framebuffer = gl.create_framebuffer().map_err(|error| anyhow!(error))?;
            let texture = gl.create_texture().map_err(|error| anyhow!(error))?;
            Ok(Self { gl, context, framebuffer, texture, size: (0, 0) })
        }
    }

    fn draw(&mut self, ui: &MainWindow) {
        let scale = ui.window().scale_factor();
        let width = (ui.get_video_width() * scale) as i32;
        let height = (ui.get_video_height() * scale) as i32;
        if width < 1 || height < 1 {
            return;
        }
        if self.size != (width, height) {
            self.resize(width, height);
            ui.set_frame(self.image());
        }
        let framebuffer = self.framebuffer.0.get() as i32;
        let _ = self.context.render::<GlLoader>(framebuffer, width, height, false);
    }

    fn resize(&mut self, width: i32, height: i32) {
        let gl = &self.gl;
        // SAFETY: called from the rendering notifier, with the context current. Slint's bindings are restored.
        unsafe {
            let old_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let old_framebuffer = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);

            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width,
                height,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );

            gl.bind_texture(glow::TEXTURE_2D, old_texture);
            gl.bind_framebuffer(glow::FRAMEBUFFER, old_framebuffer);
        }
        self.size = (width, height);
    }

    fn image(&self) -> slint::Image {
        let texture: NonZeroU32 = self.texture.0;
        let size = [self.size.0 as u32, self.size.1 as u32];
        // SAFETY: the texture was created in Slint's own context and lives as long as the renderer.
        unsafe { BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(texture, size.into()) }.build()
    }
}

fn get_proc_address(loader: &GlLoader, name: &str) -> *mut c_void {
    CString::new(name).map_or(std::ptr::null_mut(), |name| loader(&name).cast_mut())
}
