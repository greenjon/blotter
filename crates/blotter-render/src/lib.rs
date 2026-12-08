//! Draws a [`Project`]'s surfaces with OpenGL 3.3 core or OpenGL ES 3.0.
//!
//! Each surface is a unit square whose vertices go through the surface's
//! homography in the vertex shader. The shader outputs the homogeneous `w`
//! as `gl_Position.w`, so the GPU's perspective-correct interpolation makes
//! the warp exact with only two triangles per surface.

mod fade;
mod mask;
mod overlay;
mod shader;
mod test_pattern;

use std::collections::{BTreeSet, HashMap};

use blotter_core::{
    BlendMode, ColorAdjust, Homography, Mesh, Project, Source, Surface, SurfaceId, UNIT_SQUARE,
    Vec2, WhenLost,
};
use glow::HasContext;

pub use overlay::Outline;

/// Which GL variant the context is. Chooses the shader `#version` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlFlavor {
    /// Desktop OpenGL 3.3 core profile.
    Core33,
    /// OpenGL ES 3.0 (Android, Raspberry Pi, some ARM Linux drivers).
    Es30,
}

/// A rectangle in framebuffer pixels, origin bottom-left (GL convention).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Where the output's (or source's) unit square lies within the viewport,
/// in viewport-normalised coordinates (`(0, 0)` top-left): the editor's
/// zoom and pan. Applied before the perspective maps, so it is exact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub offset: [f32; 2],
    pub scale: [f32; 2],
}

impl View {
    /// The unit square fills the viewport.
    pub const FULL: Self = Self {
        offset: [0.0, 0.0],
        scale: [1.0, 1.0],
    };

    fn apply(&self, p: Vec2) -> Vec2 {
        Vec2::new(
            self.offset[0] + p.x * self.scale[0],
            self.offset[1] + p.y * self.scale[1],
        )
    }

    /// The unit square's rectangle in framebuffer pixels, clipped to `viewport`.
    fn canvas(&self, viewport: Viewport) -> Option<(i32, i32, i32, i32)> {
        let (vx, vy, vw, vh) = (
            viewport.x as f32,
            viewport.y as f32,
            viewport.width as f32,
            viewport.height as f32,
        );
        let left = (vx + self.offset[0] * vw).max(vx);
        let right = (vx + (self.offset[0] + self.scale[0]) * vw).min(vx + vw);
        // GL rows count up from the bottom.
        let top = (vy + vh - self.offset[1] * vh).min(vy + vh);
        let bottom = (vy + vh - (self.offset[1] + self.scale[1]) * vh).max(vy);
        (right > left && top > bottom).then(|| {
            let (l, b) = (left.round() as i32, bottom.round() as i32);
            (l, b, right.round() as i32 - l, top.round() as i32 - b)
        })
    }
}

/// A video frame to upload: 4 bytes per pixel, tightly packed rows, top row first.
pub struct FrameRef<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes are B, G, R, A/X rather than R, G, B, A/X.
    pub bgr: bool,
    /// The fourth byte is padding, not alpha.
    pub opaque: bool,
    pub data: &'a [u8],
}

/// The key under which a live source's frames are stored, or `None` for
/// built-in sources.
pub fn source_key(source: &Source) -> Option<String> {
    match source {
        Source::TestPattern | Source::Grid | Source::Solid { .. } => None,
        Source::PipeWire { node } => Some(format!("pipewire:{node}")),
        Source::Camera { id } => Some(format!("camera:{id}")),
        Source::Image { path } => Some(format!("image:{}", path.display())),
        // One player per file, whatever its playback settings.
        Source::Video { path, .. } => Some(format!("video:{}", path.display())),
    }
}

struct SourceTexture {
    texture: glow::Texture,
    width: u32,
    height: u32,
    bgr: bool,
    opaque: bool,
}

pub struct Renderer {
    program: glow::Program,
    meshes: HashMap<SurfaceId, GpuMesh>,
    /// A plain unit square, for showing a whole source.
    quad: GpuMesh,
    masks: mask::MaskRenderer,
    overlay: overlay::OverlayRenderer,
    fader: fade::Fader,
    u_mask: Option<glow::UniformLocation>,
    test_pattern: glow::Texture,
    /// Shown on surfaces whose source has not delivered a frame.
    no_signal: glow::Texture,
    sources: HashMap<String, SourceTexture>,
    /// Live sources that are lost: surfaces showing them follow their
    /// "when lost" setting.
    lost: BTreeSet<String>,
    u_homography: Option<glow::UniformLocation>,
    u_input: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_texture: Option<glow::UniformLocation>,
    u_bgr: Option<glow::UniformLocation>,
    u_opaque: Option<glow::UniformLocation>,
    u_multiply: Option<glow::UniformLocation>,
    u_solid: Option<glow::UniformLocation>,
    u_use_solid: Option<glow::UniformLocation>,
    u_adjust: Option<glow::UniformLocation>,
    u_grid: Option<glow::UniformLocation>,
    u_tint: Option<glow::UniformLocation>,
}

impl Renderer {
    /// Creates GL resources. The context must be current.
    pub fn new(gl: &glow::Context, flavor: GlFlavor) -> Result<Self, String> {
        // SAFETY: plain GL calls on a current context; every object is created here
        // and deleted in `destroy`.
        unsafe {
            let program = shader::link(gl, flavor, shader::WARP_VERT, shader::WARP_FRAG)?;

            let test_pattern = test_pattern::upload(gl)?;
            let no_signal = gl.create_texture()?;
            upload_rgba(gl, no_signal, 1, 1, &[28, 30, 40, 255]);

            Ok(Self {
                u_homography: gl.get_uniform_location(program, "u_homography"),
                u_input: gl.get_uniform_location(program, "u_input"),
                quad: GpuMesh::new(gl, &Mesh::default())?,
                u_opacity: gl.get_uniform_location(program, "u_opacity"),
                u_texture: gl.get_uniform_location(program, "u_texture"),
                u_bgr: gl.get_uniform_location(program, "u_bgr"),
                u_opaque: gl.get_uniform_location(program, "u_opaque"),
                u_multiply: gl.get_uniform_location(program, "u_multiply"),
                u_solid: gl.get_uniform_location(program, "u_solid"),
                u_use_solid: gl.get_uniform_location(program, "u_use_solid"),
                u_adjust: gl.get_uniform_location(program, "u_adjust"),
                u_grid: gl.get_uniform_location(program, "u_grid"),
                u_tint: gl.get_uniform_location(program, "u_tint"),
                program,
                meshes: HashMap::new(),
                masks: mask::MaskRenderer::new(gl, flavor)?,
                overlay: overlay::OverlayRenderer::new(gl, flavor)?,
                fader: fade::Fader::new(gl, flavor)?,
                u_mask: gl.get_uniform_location(program, "u_mask"),
                test_pattern,
                no_signal,
                sources: HashMap::new(),
                lost: BTreeSet::new(),
            })
        }
    }

    /// Uploads a new frame for the live source `key` (see [`source_key`]).
    pub fn update_source(&mut self, gl: &glow::Context, key: &str, frame: FrameRef) {
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.data.len() != expected || frame.width == 0 || frame.height == 0 {
            log::warn!("ignoring malformed frame for {key}");
            return;
        }
        // SAFETY: GL calls on a current context; `data` holds width * height RGBA8 pixels.
        unsafe {
            let entry = match self.sources.get_mut(key) {
                Some(e) => e,
                None => {
                    let Ok(texture) = gl.create_texture() else {
                        return;
                    };
                    self.sources.entry(key.to_owned()).or_insert(SourceTexture {
                        texture,
                        width: 0,
                        height: 0,
                        bgr: false,
                        opaque: false,
                    })
                }
            };
            if (entry.width, entry.height) == (frame.width, frame.height) {
                gl.bind_texture(glow::TEXTURE_2D, Some(entry.texture));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    frame.width as i32,
                    frame.height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(frame.data)),
                );
                gl.bind_texture(glow::TEXTURE_2D, None);
            } else {
                upload_rgba(gl, entry.texture, frame.width, frame.height, frame.data);
                entry.width = frame.width;
                entry.height = frame.height;
            }
            entry.bgr = frame.bgr;
            entry.opaque = frame.opaque;
        }
    }

    /// Frees textures of live sources not in `keys`.
    pub fn retain_sources(&mut self, gl: &glow::Context, keys: &BTreeSet<String>) {
        self.sources.retain(|key, s| {
            let keep = keys.contains(key);
            if !keep {
                // SAFETY: deletes a texture this renderer created.
                unsafe { gl.delete_texture(s.texture) };
            }
            keep
        });
    }

    /// Clears `viewport` to black and draws every visible surface into it.
    ///
    /// Sets all the GL state it needs, so it can be interleaved with other
    /// renderers (such as egui's) on the same context.
    pub fn draw(&mut self, gl: &glow::Context, project: &Project, viewport: Viewport, view: View) {
        self.sync_meshes(gl, project);
        self.masks.sync(gl, project);
        self.draw_surfaces(gl, project, viewport, view);
    }

    /// Like [`Self::draw`], for a crossfade between two looks of the same
    /// mapping: `t` 0 shows `from`, 1 shows `to`. Meshes and masks come
    /// from `to`.
    pub fn draw_fade(
        &mut self,
        gl: &glow::Context,
        from: &Project,
        to: &Project,
        t: f32,
        viewport: Viewport,
        view: View,
    ) {
        self.sync_meshes(gl, to);
        self.masks.sync(gl, to);
        let size = (viewport.width, viewport.height);
        let at_origin = Viewport {
            x: 0,
            y: 0,
            width: viewport.width,
            height: viewport.height,
        };
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe {
            for (which, project) in [from, to].into_iter().enumerate() {
                if !self.fader.bind(gl, size, which) {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    return self.draw_surfaces(gl, to, viewport, view);
                }
                self.draw_surfaces(gl, project, at_origin, view);
            }
            self.fader.composite(gl, viewport, t);
        }
    }

    /// Darkens what [`Self::draw`] drew to `level` (1 leaves it, 0 is black):
    /// the master level and blackout.
    pub fn draw_level(&self, gl: &glow::Context, viewport: Viewport, view: View, level: f32) {
        if level >= 1.0 {
            return;
        }
        let Some((x, y, width, height)) = view.canvas(viewport) else {
            return;
        };
        let canvas = Viewport {
            x,
            y,
            width,
            height,
        };
        let alpha = 1.0 - level.clamp(0.0, 1.0);
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe { self.overlay.fill(gl, canvas, [0.0, 0.0, 0.0, alpha]) };
    }

    /// Frees the memory used for crossfades, when none is running.
    pub fn release_fade_buffers(&mut self, gl: &glow::Context) {
        // SAFETY: deletes objects this renderer created, on a current context.
        unsafe { self.fader.release(gl) };
    }

    fn draw_surfaces(&self, gl: &glow::Context, project: &Project, viewport: Viewport, view: View) {
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe {
            self.begin(gl, viewport, view);
            for surface in project.drawn_surfaces() {
                let corners = surface.corners.map(|c| to_ndc(view.apply(c)));
                let Some(h) = Homography::unit_square_to_quad(corners) else {
                    continue; // Degenerate or folded quad: nothing sensible to draw.
                };
                let Some(mesh) = self.meshes.get(&surface.id) else {
                    continue;
                };
                // A folded input region (only from a hand-edited file) shows
                // the whole source rather than garbage.
                let input = surface.input_homography().unwrap_or(IDENTITY);
                let quad = DrawQuad {
                    vao: mesh.vao,
                    index_count: mesh.index_count,
                    homography: h,
                    input,
                    mask: self.masks.texture(surface.id),
                    opacity: surface.opacity,
                    blend: surface.blend,
                    color: surface.color.clamped(),
                };
                self.draw_quad(gl, self.shown_source(surface), &quad);
            }
            Self::end(gl);
        }
    }

    /// Clears `viewport` to black and draws the whole image of `source` into
    /// it, for choosing an input region.
    pub fn draw_source(
        &mut self,
        gl: &glow::Context,
        source: &Source,
        viewport: Viewport,
        view: View,
    ) {
        let corners = UNIT_SQUARE.map(|c| to_ndc(view.apply(c)));
        let Some(h) = Homography::unit_square_to_quad(corners) else {
            return;
        };
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe {
            self.begin(gl, viewport, view);
            let quad = DrawQuad {
                vao: self.quad.vao,
                index_count: self.quad.index_count,
                homography: h,
                input: IDENTITY,
                mask: self.masks.white(),
                opacity: 1.0,
                blend: BlendMode::Normal,
                color: ColorAdjust::default(),
            };
            self.draw_quad(gl, source, &quad);
            Self::end(gl);
        }
    }

    /// Draws editing outlines over what is already in `viewport` (call after
    /// [`Self::draw`]).
    pub fn draw_outlines(&self, gl: &glow::Context, outlines: &[Outline], viewport: Viewport) {
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe { self.overlay.draw(gl, outlines, viewport) };
    }

    /// Sets which live sources (by [`source_key`]) are lost.
    pub fn set_lost_sources(&mut self, lost: BTreeSet<String>) {
        self.lost = lost;
    }

    /// What a surface shows: its source, or while that is lost, what it
    /// should show instead.
    fn shown_source<'a>(&self, surface: &'a Surface) -> &'a Source {
        const BLACK: &Source = &Source::Solid { color: [0; 3] };
        let lost = source_key(&surface.source).is_some_and(|k| self.lost.contains(&k));
        match &surface.when_lost {
            WhenLost::Black if lost => BLACK,
            WhenLost::Show(other) if lost => other,
            _ => &surface.source,
        }
    }

    /// Whether the live source `key` (see [`source_key`]) has a picture.
    pub fn has_source(&self, key: &str) -> bool {
        self.sources.contains_key(key)
    }

    /// Width and height of a source's current image, if it has one.
    pub fn source_size(&self, source: &Source) -> Option<(u32, u32)> {
        match source {
            Source::TestPattern => Some((test_pattern::SIZE as u32, test_pattern::SIZE as u32)),
            Source::Solid { .. } | Source::Grid => None,
            _ => {
                let key = source_key(source)?;
                self.sources.get(&key).map(|s| (s.width, s.height))
            }
        }
    }

    /// # Safety
    /// A GL context must be current.
    unsafe fn begin(&self, gl: &glow::Context, viewport: Viewport, view: View) {
        unsafe {
            gl.viewport(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(viewport.x, viewport.y, viewport.width, viewport.height);
            if view != View::FULL {
                // Around the canvas: the editor's background.
                gl.clear_color(0.1, 0.1, 0.1, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            if let Some((x, y, w, h)) = view.canvas(viewport) {
                gl.scissor(x, y, w, h);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.scissor(viewport.x, viewport.y, viewport.width, viewport.height);

            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);

            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.u_texture.as_ref(), 0);
            gl.uniform_1_i32(self.u_mask.as_ref(), 1);
        }
    }

    /// # Safety
    /// A GL context must be current, after [`Self::begin`].
    unsafe fn draw_quad(&self, gl: &glow::Context, source: &Source, q: &DrawQuad) {
        let (texture, bgr, opaque) = match source_key(source) {
            None => (self.test_pattern, false, false),
            Some(key) => match self.sources.get(&key) {
                Some(s) => (s.texture, s.bgr, s.opaque),
                None => (self.no_signal, false, false),
            },
        };
        let solid = match source {
            Source::Solid { color } => Some(color.map(|c| f32::from(c) / 255.0)),
            _ => None,
        };
        unsafe {
            if let Some([r, g, b]) = solid {
                gl.uniform_4_f32(self.u_solid.as_ref(), r, g, b, 1.0);
            }
            gl.uniform_1_f32(
                self.u_use_solid.as_ref(),
                f32::from(u8::from(solid.is_some())),
            );
            let grid = f32::from(u8::from(*source == Source::Grid));
            gl.uniform_1_f32(self.u_grid.as_ref(), grid);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(q.mask));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.uniform_1_f32(self.u_bgr.as_ref(), f32::from(u8::from(bgr)));
            gl.uniform_1_f32(self.u_opaque.as_ref(), f32::from(u8::from(opaque)));
            gl.uniform_matrix_3_f32_slice(self.u_homography.as_ref(), false, &q.homography.0);
            gl.uniform_matrix_3_f32_slice(self.u_input.as_ref(), false, &q.input.0);
            gl.uniform_1_f32(self.u_opacity.as_ref(), q.opacity);
            let c = &q.color;
            gl.uniform_4_f32(
                self.u_adjust.as_ref(),
                c.brightness,
                c.contrast,
                c.saturation,
                c.gamma,
            );
            let [r, g, b] = c.tint.map(|v| f32::from(v) / 255.0);
            gl.uniform_3_f32(self.u_tint.as_ref(), r, g, b);
            self.set_blend(gl, q.blend);
            gl.bind_vertex_array(Some(q.vao));
            gl.draw_elements(glow::TRIANGLES, q.index_count, glow::UNSIGNED_INT, 0);
        }
    }

    /// Blend state for a mode. The shader outputs premultiplied colour (or,
    /// for multiply, the factor to multiply by), so every mode is a single
    /// fixed-function blend. Alpha always accumulates as "over".
    ///
    /// # Safety
    /// A GL context must be current, with this renderer's program in use.
    unsafe fn set_blend(&self, gl: &glow::Context, blend: BlendMode) {
        let (src, dst) = match blend {
            BlendMode::Normal => (glow::ONE, glow::ONE_MINUS_SRC_ALPHA),
            BlendMode::Add => (glow::ONE, glow::ONE),
            BlendMode::Screen => (glow::ONE, glow::ONE_MINUS_SRC_COLOR),
            BlendMode::Multiply => (glow::ZERO, glow::SRC_COLOR),
        };
        let multiply = f32::from(u8::from(blend == BlendMode::Multiply));
        unsafe {
            gl.uniform_1_f32(self.u_multiply.as_ref(), multiply);
            gl.blend_func_separate(src, dst, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        }
    }

    /// # Safety
    /// A GL context must be current.
    unsafe fn end(gl: &glow::Context) {
        unsafe {
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// Deletes GL resources. The context must be current.
    pub fn destroy(&mut self, gl: &glow::Context) {
        // SAFETY: deletes objects created in `new`; `self` is not used afterwards.
        unsafe {
            gl.delete_program(self.program);
            for m in self.meshes.values() {
                m.delete(gl);
            }
            self.quad.delete(gl);
            self.masks.destroy(gl);
            self.overlay.destroy(gl);
            self.fader.destroy(gl);
            gl.delete_texture(self.test_pattern);
            gl.delete_texture(self.no_signal);
            for s in self.sources.values() {
                gl.delete_texture(s.texture);
            }
        }
    }
}

const IDENTITY: Homography = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

/// Everything [`Renderer::draw_quad`] needs besides the source.
struct DrawQuad {
    vao: glow::VertexArray,
    index_count: i32,
    homography: Homography,
    input: Homography,
    mask: glow::Texture,
    opacity: f32,
    blend: BlendMode,
    color: ColorAdjust,
}

/// A surface's tessellated mesh on the GPU.
struct GpuMesh {
    /// The mesh these buffers were built from, to detect changes.
    mesh: Mesh,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    index_count: i32,
}

impl GpuMesh {
    /// # Safety
    /// A GL context must be current.
    unsafe fn new(gl: &glow::Context, mesh: &Mesh) -> Result<Self, String> {
        unsafe {
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            let ebo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            // The element buffer binding is part of the VAO's state.
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            let mut m = Self {
                mesh: mesh.clone(),
                vao,
                vbo,
                ebo,
                index_count: 0,
            };
            m.upload(gl, mesh);
            Ok(m)
        }
    }

    /// # Safety
    /// A GL context must be current.
    unsafe fn upload(&mut self, gl: &glow::Context, mesh: &Mesh) {
        let (vertices, indices) = mesh.tessellate();
        let vertices: Vec<f32> = vertices.into_iter().flatten().collect();
        unsafe {
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&vertices), glow::DYNAMIC_DRAW);
            gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                u32_bytes(&indices),
                glow::DYNAMIC_DRAW,
            );
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
        self.mesh = mesh.clone();
        self.index_count = indices.len() as i32;
    }

    /// # Safety
    /// A GL context must be current; `self` must not be used afterwards.
    unsafe fn delete(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_buffer(self.ebo);
        }
    }
}

impl Renderer {
    /// Builds, updates or frees GPU meshes so they match the project.
    fn sync_meshes(&mut self, gl: &glow::Context, project: &Project) {
        // SAFETY: GL calls on a current context, on objects owned by `self.meshes`.
        unsafe {
            self.meshes.retain(|id, m| {
                let keep = project.surface(*id).is_some();
                if !keep {
                    m.delete(gl);
                }
                keep
            });
            for surface in &project.surfaces {
                match self.meshes.get_mut(&surface.id) {
                    Some(m) if m.mesh == surface.mesh => {}
                    Some(m) => m.upload(gl, &surface.mesh),
                    None => match GpuMesh::new(gl, &surface.mesh) {
                        Ok(m) => {
                            self.meshes.insert(surface.id, m);
                        }
                        Err(e) => log::error!("could not create mesh buffers: {e}"),
                    },
                }
            }
        }
    }
}

/// (Re)allocates `texture` as RGBA8 with linear filtering and fills it.
///
/// # Safety
/// A GL context must be current and `data` must hold `width * height` RGBA8 pixels.
unsafe fn upload_rgba(
    gl: &glow::Context,
    texture: glow::Texture,
    width: u32,
    height: u32,
    data: &[u8],
) {
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(data)),
        );
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

/// Normalized output coordinates (origin top-left, y down) to GL clip space.
fn to_ndc(p: Vec2) -> Vec2 {
    Vec2::new(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0)
}

fn u32_bytes(data: &[u32]) -> &[u8] {
    // SAFETY: u32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(data)) }
}

pub(crate) fn as_bytes(data: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(data)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndc_corners() {
        assert_eq!(to_ndc(Vec2::new(0.0, 0.0)), Vec2::new(-1.0, 1.0));
        assert_eq!(to_ndc(Vec2::new(1.0, 1.0)), Vec2::new(1.0, -1.0));
    }
}
